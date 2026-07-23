use std::io::SeekFrom;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use russh::client;
use russh::keys::ssh_key::PublicKey;
use russh::{ChannelMsg, Disconnect};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::local::LogCallback;
use crate::model::LogStream;

pub type UploadProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;

#[derive(Clone)]
struct HostKeyHandler {
    expected: Option<String>,
    accept_for_inspection: bool,
    seen: Arc<Mutex<Option<String>>>,
}

impl client::Handler for HostKeyHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        let fingerprint = server_public_key
            .fingerprint(Default::default())
            .to_string();
        *self
            .seen
            .lock()
            .map_err(|_| anyhow!("主机指纹状态锁损坏"))? = Some(fingerprint.clone());
        if self.accept_for_inspection {
            return Ok(true);
        }
        match self.expected.as_deref() {
            Some(expected) if expected == fingerprint => Ok(true),
            Some(expected) => Err(anyhow!(
                "SSH 主机指纹发生变化：预期 {expected}，实际 {fingerprint}"
            )),
            None => Err(anyhow!("SSH 主机尚未信任，当前指纹为 {fingerprint}")),
        }
    }
}

pub fn host_key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

pub async fn inspect_host(host: &str, port: u16, timeout_secs: u64) -> Result<String> {
    let seen = Arc::new(Mutex::new(None));
    let handler = HostKeyHandler {
        expected: None,
        accept_for_inspection: true,
        seen: seen.clone(),
    };
    let config = Arc::new(client::Config::default());
    let connect = client::connect(config, (host, port), handler);
    let session = tokio::time::timeout(Duration::from_secs(timeout_secs), connect)
        .await
        .map_err(|_| anyhow!("SSH 连接超时"))??;
    let _ = session
        .disconnect(
            Disconnect::ByApplication,
            "fingerprint inspection",
            "English",
        )
        .await;
    let fingerprint = seen
        .lock()
        .map_err(|_| anyhow!("主机指纹状态锁损坏"))?
        .clone();
    fingerprint.ok_or_else(|| anyhow!("服务器未返回 SSH 主机公钥"))
}

pub struct RemoteSession {
    handle: client::Handle<HostKeyHandler>,
}

#[derive(Debug)]
pub struct RemoteCommandOutcome {
    pub exit_code: u32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub(crate) struct RemoteFileChunk {
    pub bytes: Vec<u8>,
    pub next_offset: u64,
    pub reset: bool,
    pub exists: bool,
    pub has_more: bool,
}

impl RemoteSession {
    pub async fn connect(
        host: &str,
        port: u16,
        username: &str,
        password: &str,
        expected_fingerprint: String,
        timeout_secs: u64,
    ) -> Result<Self> {
        let seen = Arc::new(Mutex::new(None));
        let handler = HostKeyHandler {
            expected: Some(expected_fingerprint),
            accept_for_inspection: false,
            seen,
        };
        let config = Arc::new(client::Config::default());
        let connect = client::connect(config, (host, port), handler);
        let mut handle = tokio::time::timeout(Duration::from_secs(timeout_secs), connect)
            .await
            .map_err(|_| anyhow!("SSH 连接超时"))??;
        let auth = handle
            .authenticate_password(username, password)
            .await
            .context("SSH 密码认证失败")?;
        anyhow::ensure!(auth.success(), "SSH 密码认证被服务器拒绝");
        Ok(Self { handle })
    }

    pub async fn exec(
        &self,
        command: &str,
        timeout_secs: u64,
        cancel: &CancellationToken,
        log: LogCallback,
    ) -> Result<RemoteCommandOutcome> {
        let future = async {
            let mut channel = self.handle.channel_open_session().await?;
            channel.exec(true, command).await?;
            let mut exit_code = None;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            while let Some(message) = channel.wait().await {
                match message {
                    ChannelMsg::Data { data } => {
                        stdout.extend_from_slice(&data);
                        for line in String::from_utf8_lossy(&data).lines() {
                            log(LogStream::Stdout, line.to_string());
                        }
                    }
                    ChannelMsg::ExtendedData { data, .. } => {
                        stderr.extend_from_slice(&data);
                        for line in String::from_utf8_lossy(&data).lines() {
                            log(LogStream::Stderr, line.to_string());
                        }
                    }
                    ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status),
                    _ => {}
                }
            }
            Ok::<_, anyhow::Error>(RemoteCommandOutcome {
                exit_code: exit_code.ok_or_else(|| anyhow!("远程命令未返回退出码"))?,
                stdout: String::from_utf8_lossy(&stdout).to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
            })
        };

        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(timeout_secs), future) => {
                result.map_err(|_| anyhow!("远程命令执行超时（{timeout_secs} 秒）"))?
            }
            _ = cancel.cancelled() => Err(anyhow!("远程命令已取消；服务器上的进程可能仍在运行")),
        }
    }

    pub async fn upload(
        &self,
        local_path: &std::path::Path,
        remote_path: &str,
        timeout_secs: u64,
        cancel: &CancellationToken,
        log: LogCallback,
        progress: UploadProgressCallback,
    ) -> Result<u64> {
        let future = async {
            let channel = self.handle.channel_open_session().await?;
            channel.request_subsystem(true, "sftp").await?;
            let sftp = SftpSession::new(channel.into_stream()).await?;
            sftp.set_timeout(timeout_secs);
            let mut source = tokio::fs::File::open(local_path).await?;
            let total_bytes = source.metadata().await?.len();
            let report_interval = (1024 * 1024_u64).max(total_bytes.div_ceil(100));
            let mut next_report = report_interval;
            let mut last_report = 0_u64;
            progress(0, total_bytes);
            let mut target = sftp.create(remote_path).await?;
            let mut buffer = vec![0_u8; 1024 * 1024];
            let mut total = 0_u64;
            loop {
                let count = source.read(&mut buffer).await?;
                if count == 0 {
                    break;
                }
                target.write_all(&buffer[..count]).await?;
                total += count as u64;
                if total >= next_report || total == total_bytes {
                    progress(total, total_bytes);
                    last_report = total;
                    while next_report <= total {
                        next_report = next_report.saturating_add(report_interval);
                    }
                }
            }
            if last_report != total {
                progress(total, total_bytes);
            }
            target.flush().await?;
            target.shutdown().await?;
            sftp.close().await?;
            log(LogStream::System, format!("SFTP 上传完成，共 {total} 字节"));
            Ok::<_, anyhow::Error>(total)
        };

        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(timeout_secs), future) => {
                result.map_err(|_| anyhow!("SFTP 上传超时（{timeout_secs} 秒）"))?
            }
            _ = cancel.cancelled() => Err(anyhow!("SFTP 上传已取消")),
        }
    }

    pub(crate) async fn remote_file_size(
        &self,
        remote_path: &str,
        timeout_secs: u64,
        cancel: &CancellationToken,
    ) -> Result<Option<u64>> {
        let future = async {
            let channel = self.handle.channel_open_session().await?;
            channel.request_subsystem(true, "sftp").await?;
            let sftp = SftpSession::new(channel.into_stream()).await?;
            sftp.set_timeout(timeout_secs);
            let size = if sftp.try_exists(remote_path).await? {
                Some(
                    sftp.metadata(remote_path)
                        .await?
                        .size
                        .ok_or_else(|| anyhow!("远程日志文件大小未知"))?,
                )
            } else {
                None
            };
            sftp.close().await?;
            Ok::<_, anyhow::Error>(size)
        };

        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(timeout_secs), future) => {
                result.map_err(|_| anyhow!("读取远程日志基线超时（{timeout_secs} 秒）"))?
            }
            _ = cancel.cancelled() => Err(anyhow!("读取远程日志基线已取消")),
        }
    }

    pub(crate) async fn read_remote_file_chunk(
        &self,
        remote_path: &str,
        offset: u64,
        max_bytes: usize,
        timeout_secs: u64,
        cancel: &CancellationToken,
    ) -> Result<RemoteFileChunk> {
        let future = async {
            let channel = self.handle.channel_open_session().await?;
            channel.request_subsystem(true, "sftp").await?;
            let sftp = SftpSession::new(channel.into_stream()).await?;
            sftp.set_timeout(timeout_secs);
            if !sftp.try_exists(remote_path).await? {
                sftp.close().await?;
                return Ok(RemoteFileChunk {
                    bytes: Vec::new(),
                    next_offset: 0,
                    reset: offset > 0,
                    exists: false,
                    has_more: false,
                });
            }

            let size = sftp
                .metadata(remote_path)
                .await?
                .size
                .ok_or_else(|| anyhow!("远程日志文件大小未知"))?;
            let reset = size < offset;
            let start_offset = if reset { 0 } else { offset };
            let read_limit = max_bytes.min(size.saturating_sub(start_offset) as usize);
            let mut bytes = Vec::with_capacity(read_limit);
            if read_limit > 0 {
                let mut file = sftp.open(remote_path).await?;
                file.seek(SeekFrom::Start(start_offset)).await?;
                let mut remaining = read_limit;
                let mut buffer = vec![0_u8; 64 * 1024];
                while remaining > 0 {
                    let requested = remaining.min(buffer.len());
                    let count = file.read(&mut buffer[..requested]).await?;
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                    remaining -= count;
                }
                file.shutdown().await?;
            }
            let next_offset = start_offset + bytes.len() as u64;
            sftp.close().await?;
            Ok::<_, anyhow::Error>(RemoteFileChunk {
                bytes,
                next_offset,
                reset,
                exists: true,
                has_more: size > next_offset,
            })
        };

        tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(timeout_secs), future) => {
                result.map_err(|_| anyhow!("读取远程日志超时（{timeout_secs} 秒）"))?
            }
            _ = cancel.cancelled() => Err(anyhow!("读取远程日志已取消")),
        }
    }

    pub async fn close(self) -> Result<()> {
        self.handle
            .disconnect(
                Disconnect::ByApplication,
                "local-deploy finished",
                "English",
            )
            .await?;
        Ok(())
    }
}
