use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use glob::{Pattern, glob};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::model::{ArtifactRecord, LocalShell, LogStream};

pub type LogCallback = Arc<dyn Fn(LogStream, String) + Send + Sync>;

#[derive(Debug)]
pub struct CommandOutcome {
    pub exit_code: i32,
}

#[allow(clippy::too_many_arguments)]
pub async fn run_command(
    project_root: &Path,
    shell: LocalShell,
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
    timeout_secs: u64,
    cancel: &CancellationToken,
    log: LogCallback,
) -> Result<CommandOutcome> {
    let mut process = match shell {
        LocalShell::PowerShell => {
            let mut cmd = Command::new("powershell.exe");
            cmd.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                command,
            ]);
            cmd
        }
        LocalShell::Cmd => {
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/S", "/C", command]);
            cmd
        }
        LocalShell::Direct => {
            let mut cmd = Command::new(command);
            cmd.args(args);
            cmd
        }
    };
    let working_dir = cwd
        .map(|path| {
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                project_root.join(path)
            }
        })
        .unwrap_or_else(|| project_root.to_path_buf());
    process
        .current_dir(&working_dir)
        .envs(env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = process
        .spawn()
        .with_context(|| format!("无法启动本地命令，目录 {}", working_dir.display()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法捕获本地命令 stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("无法捕获本地命令 stderr"))?;
    let stdout_task = tokio::spawn(stream_output(stdout, LogStream::Stdout, log.clone()));
    let stderr_task = tokio::spawn(stream_output(stderr, LogStream::Stderr, log));

    let status = tokio::select! {
        result = child.wait() => result.context("等待本地命令失败"),
        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(anyhow!("本地命令执行超时（{timeout_secs} 秒）"))
        }
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(anyhow!("本地命令已取消"))
        }
    };

    stdout_task
        .await
        .context("本地命令 stdout 读取任务失败")??;
    stderr_task
        .await
        .context("本地命令 stderr 读取任务失败")??;
    let status = status?;
    Ok(CommandOutcome {
        exit_code: status.code().unwrap_or(-1),
    })
}

async fn stream_output<R>(reader: R, stream: LogStream, log: LogCallback) -> Result<()>
where
    R: AsyncRead + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if reader.read_until(b'\n', &mut bytes).await? == 0 {
            break;
        }
        while matches!(bytes.last(), Some(b'\n' | b'\r')) {
            bytes.pop();
        }
        log(stream, String::from_utf8_lossy(&bytes).to_string());
    }
    Ok(())
}

pub async fn resolve_artifact(
    project_root: &Path,
    id: &str,
    pattern: &str,
    excludes: &[String],
) -> Result<ArtifactRecord> {
    let expanded = PathBuf::from(pattern);
    let absolute_pattern = if expanded.is_absolute() {
        expanded
    } else {
        project_root.join(expanded)
    };
    let text_pattern = absolute_pattern.to_string_lossy().to_string();
    let exclude_patterns: Vec<Pattern> = excludes
        .iter()
        .map(|value| Pattern::new(value))
        .collect::<std::result::Result<_, _>>()?;
    let mut matches = Vec::new();
    for entry in glob(&text_pattern).with_context(|| format!("无效产物匹配规则: {pattern}"))?
    {
        let path = entry?;
        if !path.is_file() {
            continue;
        }
        let filename = path
            .file_name()
            .and_then(|x| x.to_str())
            .unwrap_or_default();
        if exclude_patterns
            .iter()
            .any(|exclude| exclude.matches(filename))
        {
            continue;
        }
        matches.push(path);
    }
    anyhow::ensure!(
        matches.len() == 1,
        "产物规则必须唯一匹配，当前匹配 {} 个: {:?}",
        matches.len(),
        matches
    );
    let path = std::fs::canonicalize(&matches[0]).context("无法解析产物绝对路径")?;
    let metadata = tokio::fs::metadata(&path).await?;
    let mut file = tokio::fs::File::open(&path).await?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let modified: DateTime<Utc> = metadata.modified()?.into();
    Ok(ArtifactRecord {
        id: id.to_string(),
        path,
        size: metadata.len(),
        sha256: hex::encode(hash.finalize()),
        modified_at: modified,
    })
}
