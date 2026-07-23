use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::approval;
use crate::credential;
use crate::git;
use crate::local::{self, LogCallback};
use crate::model::*;
use crate::ssh::{self, RemoteSession};
use crate::store::{Store, validate_config};
use crate::template::{posix_quote, render, sha256_serialized};

const REMOTE_LOG_CHUNK_BYTES: usize = 256 * 1024;

pub trait EventSink: Send + Sync {
    fn emit(&self, event: RunEvent);
}

impl<F> EventSink for F
where
    F: Fn(RunEvent) + Send + Sync,
{
    fn emit(&self, event: RunEvent) {
        self(event);
    }
}

#[derive(Clone)]
pub struct DeployEngine {
    pub store: Store,
    pub cancel: CancellationToken,
}

impl DeployEngine {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            cancel: CancellationToken::new(),
        }
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn validate_pipeline(
        &self,
        project_id: &str,
        pipeline_id: &str,
        environment_id: &str,
    ) -> Result<()> {
        let config = self.store.load_config()?;
        validate_config(&config)?;
        let project = find_project(&config, project_id)?;
        let pipeline = find_pipeline(project, pipeline_id)?;
        anyhow::ensure!(
            pipeline.environment_id == environment_id,
            "流水线与指定环境不匹配"
        );
        find_environment(project, environment_id)?;
        Ok(())
    }

    pub async fn prepare_run(
        &self,
        project_id: &str,
        pipeline_id: &str,
        environment_id: &str,
        sink: Arc<dyn EventSink>,
    ) -> Result<PreparedRunPlan> {
        self.prepare_run_with_git(project_id, pipeline_id, environment_id, None, sink)
            .await
    }

    pub async fn inspect_git(
        &self,
        project_id: &str,
        pipeline_id: &str,
        refresh: bool,
        sink: Arc<dyn EventSink>,
    ) -> Result<GitInspection> {
        let config = self.store.load_config()?;
        let project = find_project(&config, project_id)?;
        let pipeline = find_pipeline(project, pipeline_id)?;
        let log = event_log_callback(sink, "git-inspect".into(), None, self.store.clone());
        git::inspect(
            &project.root,
            pipeline.git.clone(),
            refresh,
            &self.cancel,
            log,
        )
        .await
    }

    pub async fn prepare_run_with_git(
        &self,
        project_id: &str,
        pipeline_id: &str,
        environment_id: &str,
        overrides: Option<GitRunOverrides>,
        sink: Arc<dyn EventSink>,
    ) -> Result<PreparedRunPlan> {
        let config = self.store.load_config()?;
        let project = find_project(&config, project_id)?.clone();
        let pipeline = find_pipeline(&project, pipeline_id)?.clone();
        anyhow::ensure!(
            pipeline.environment_id == environment_id,
            "流水线与指定环境不匹配"
        );
        let environment = find_environment(&project, environment_id)?.clone();
        anyhow::ensure!(
            credential::exists(&environment.credential_id)?,
            "SSH 凭据不存在，请先在 TUI 中保存密码"
        );
        let host_key = ssh::host_key(&environment.host, environment.port);
        anyhow::ensure!(
            self.store.load_known_hosts()?.contains_key(&host_key),
            "SSH 主机尚未信任，请先执行 host inspect/trust"
        );

        let plan_id = Uuid::new_v4();
        let git_log =
            event_log_callback(sink.clone(), "git-prepare".into(), None, self.store.clone());
        let inspection = git::inspect(
            &project.root,
            pipeline.git.clone(),
            false,
            &self.cancel,
            git_log.clone(),
        )
        .await?;
        let git_selection = resolve_git_selection(&pipeline, overrides, inspection.detected)?;
        let mut git_workspace = if let Some(selection) = git_selection {
            Some(
                git::prepare_workspace(
                    &self.store.paths,
                    &project.root,
                    &selection,
                    plan_id,
                    &self.cancel,
                    git_log,
                )
                .await?,
            )
        } else {
            None
        };
        let local_root = git_workspace
            .as_ref()
            .map(|workspace| workspace.local_root.clone())
            .unwrap_or_else(|| project.root.clone());
        let mut artifacts = BTreeMap::new();
        let uploads = BTreeMap::new();
        let mut prepared_steps = 0;

        for step in &pipeline.steps {
            if !step.is_local_preparation() {
                break;
            }
            let step_id = step.id().to_string();
            sink.emit(RunEvent::StepStarted {
                step_id: step_id.clone(),
                name: step.name().to_string(),
            });
            let started = Utc::now();
            let result: Result<()> = match step {
                Step::LocalCommand {
                    shell,
                    command,
                    args,
                    cwd,
                    env,
                    timeout_secs,
                    ..
                } => {
                    let render_local = |value: &str| {
                        render(
                            value,
                            &local_root.to_string_lossy(),
                            &plan_id.to_string(),
                            &environment.name,
                            &artifacts,
                            &uploads,
                        )
                    };
                    let rendered = render_local(command)?;
                    let rendered_args = args
                        .iter()
                        .map(|value| render_local(value))
                        .collect::<Result<Vec<_>>>()?;
                    let rendered_env = env
                        .iter()
                        .map(|(key, value)| Ok((key.clone(), render_local(value)?)))
                        .collect::<Result<BTreeMap<_, _>>>()?;
                    let log =
                        event_log_callback(sink.clone(), step_id.clone(), None, self.store.clone());
                    let outcome = local::run_command(
                        &local_root,
                        *shell,
                        &rendered,
                        &rendered_args,
                        map_local_cwd(&project.root, &local_root, cwd.as_deref())?.as_deref(),
                        &rendered_env,
                        timeout_secs.unwrap_or(pipeline.default_local_timeout_secs),
                        &self.cancel,
                        log,
                    )
                    .await
                    .context("LOCAL: 本地命令执行失败")?;
                    anyhow::ensure!(
                        outcome.exit_code == 0,
                        "LOCAL: 本地命令退出码为 {}",
                        outcome.exit_code
                    );
                    Ok(())
                }
                Step::Artifact {
                    id,
                    pattern,
                    excludes,
                    ..
                } => {
                    let mapped_pattern = map_artifact_pattern(&project.root, &local_root, pattern)?;
                    let artifact =
                        local::resolve_artifact(&local_root, id, &mapped_pattern, excludes).await?;
                    sink.emit(RunEvent::Log {
                        step_id: step_id.clone(),
                        stream: LogStream::System,
                        message: format!(
                            "锁定产物 {}，SHA-256 {}",
                            artifact.path.display(),
                            artifact.sha256
                        ),
                    });
                    artifacts.insert(id.clone(), artifact);
                    Ok(())
                }
                _ => unreachable!(),
            };
            let (status, message) = match result {
                Ok(()) => (RunStatus::Success, None),
                Err(error) => (RunStatus::Failed, Some(error.to_string())),
            };
            sink.emit(RunEvent::StepFinished {
                step_id,
                status: status.clone(),
                exit_code: None,
                message: message.clone(),
            });
            if let Some(message) = message {
                return Err(anyhow!(message)).context(format!("步骤执行失败，开始于 {started}"));
            }
            prepared_steps += 1;
        }

        if let Some(workspace) = &git_workspace {
            git::verify_workspace(&workspace.snapshot, &self.cancel).await?;
        }

        let git_snapshot = git_workspace
            .as_ref()
            .map(|workspace| workspace.snapshot.clone());

        let plan = PreparedRunPlan {
            schema_version: SCHEMA_VERSION,
            id: plan_id,
            approval_code: approval::new_approval_code(),
            created_at: Utc::now(),
            expires_at: approval::expires_at(),
            used: false,
            config_revision: config.revision,
            project_snapshot_sha256: sha256_serialized(&project)?,
            project,
            environment,
            pipeline,
            prepared_steps,
            artifacts,
            git_snapshot,
            local_root: git_workspace
                .as_ref()
                .map(|workspace| workspace.local_root.clone()),
        };
        self.store.save_run_plan(&plan)?;
        if let Some(workspace) = &mut git_workspace {
            workspace.keep_for_plan();
        }
        Ok(plan)
    }

    pub fn discard_run_plan(&self, plan_id: Uuid) -> Result<()> {
        let plan = self.store.load_run_plan(plan_id)?;
        anyhow::ensure!(!plan.used, "发布计划已经使用，不能丢弃");
        if let Some(snapshot) = &plan.git_snapshot {
            git::cleanup_snapshot(&self.store.paths, snapshot)?;
        }
        self.store.delete_run_plan(plan_id)
    }

    fn invalidate_run_plan(&self, plan: &PreparedRunPlan) {
        if let Some(snapshot) = &plan.git_snapshot {
            let _ = git::cleanup_snapshot(&self.store.paths, snapshot);
        }
        let _ = self.store.delete_run_plan(plan.id);
    }

    pub async fn execute_run(
        &self,
        plan_id: Uuid,
        approval_code: &str,
        sink: Arc<dyn EventSink>,
    ) -> Result<RunRecord> {
        let mut plan = self
            .store
            .load_run_plan(plan_id)
            .context("APPROVAL: 无法读取发布计划")?;
        approval::verify(
            approval_code,
            &plan.approval_code,
            plan.expires_at,
            plan.used,
        )?;
        let current = self.store.load_config()?;
        if current.revision != plan.config_revision {
            self.invalidate_run_plan(&plan);
            return Err(anyhow!(
                "APPROVAL: 配置修订已变化，发布计划已失效，请重新生成"
            ));
        }
        let current_project = match find_project(&current, &plan.project.id) {
            Ok(project) => project,
            Err(error) => {
                self.invalidate_run_plan(&plan);
                return Err(error).context("APPROVAL: 项目已不存在，发布计划已失效");
            }
        };
        let current_project_sha256 = match sha256_serialized(current_project) {
            Ok(hash) => hash,
            Err(error) => {
                self.invalidate_run_plan(&plan);
                return Err(error).context("APPROVAL: 无法校验项目配置，发布计划已失效");
            }
        };
        if current_project_sha256 != plan.project_snapshot_sha256 {
            self.invalidate_run_plan(&plan);
            return Err(anyhow!(
                "APPROVAL: 项目配置已变化，发布计划已失效，请重新生成"
            ));
        }

        if let Some(snapshot) = &plan.git_snapshot
            && let Err(error) = git::verify_workspace(snapshot, &self.cancel).await
        {
            self.invalidate_run_plan(&plan);
            return Err(error).context("APPROVAL: Git 发布快照已变化");
        }

        for artifact in plan.artifacts.values() {
            let current_artifact = match local::resolve_artifact(
                artifact.path.parent().unwrap_or(Path::new(".")),
                &artifact.id,
                &artifact.path.to_string_lossy(),
                &[],
            )
            .await
            {
                Ok(current_artifact) => current_artifact,
                Err(error) => {
                    self.invalidate_run_plan(&plan);
                    return Err(error).context(format!(
                        "APPROVAL: 无法重新校验产物 {}，发布计划已失效",
                        artifact.path.display()
                    ));
                }
            };
            if current_artifact.sha256 != artifact.sha256 {
                self.invalidate_run_plan(&plan);
                return Err(anyhow!(
                    "APPROVAL: 产物 {} 已变化，发布计划已失效，请重新生成",
                    artifact.path.display()
                ));
            }
        }

        let hosts = self.store.load_known_hosts()?;
        let host_key = ssh::host_key(&plan.environment.host, plan.environment.port);
        let expected_fingerprint = hosts
            .get(&host_key)
            .cloned()
            .ok_or_else(|| anyhow!("SSH: 主机尚未信任"))?;
        let password = credential::get_password(&plan.environment.credential_id)?;
        self.store.mark_run_plan_used(&mut plan)?;

        let run_id = plan.id;
        let mut run = RunRecord {
            schema_version: SCHEMA_VERSION,
            id: run_id,
            plan_id: plan.id,
            project_id: plan.project.id.clone(),
            project_name: plan.project.name.clone(),
            pipeline_id: plan.pipeline.id.clone(),
            pipeline_name: plan.pipeline.name.clone(),
            environment: plan.environment.clone(),
            started_at: Utc::now(),
            finished_at: None,
            status: RunStatus::Running,
            artifacts: plan.artifacts.clone(),
            uploads: Vec::new(),
            steps: Vec::new(),
            rollback_steps: plan.pipeline.rollback_steps.clone(),
            git_snapshot: plan.git_snapshot.clone(),
            error: None,
        };
        self.store.save_run(&run)?;
        sink.emit(RunEvent::RunStarted {
            run_id,
            plan_id: plan.id,
        });

        let session = RemoteSession::connect(
            &plan.environment.host,
            plan.environment.port,
            &plan.environment.username,
            &password,
            expected_fingerprint,
            10,
        )
        .await;

        let result = match session {
            Ok(session) => {
                let result = self
                    .execute_steps(&plan, &session, &mut run, plan.prepared_steps, sink.clone())
                    .await;
                let _ = session.close().await;
                result
            }
            Err(error) => Err(error.context("SSH: 无法建立受信任会话")),
        };

        match result {
            Ok(()) => run.status = RunStatus::Success,
            Err(error) => {
                run.status = if self.cancel.is_cancelled() {
                    RunStatus::Cancelled
                } else {
                    RunStatus::Failed
                };
                run.error = Some(error.to_string());
            }
        }
        run.finished_at = Some(Utc::now());
        self.store.save_run(&run)?;
        sink.emit(RunEvent::RunFinished {
            run_id,
            status: run.status.clone(),
            error: run.error.clone(),
        });
        if let Some(snapshot) = &plan.git_snapshot
            && let Err(error) = git::cleanup_snapshot(&self.store.paths, snapshot)
        {
            sink.emit(RunEvent::Log {
                step_id: "git-cleanup".into(),
                stream: LogStream::System,
                message: format!("临时 worktree 清理失败，将由启动清理器重试：{error:#}"),
            });
        }
        Ok(run)
    }

    async fn execute_steps(
        &self,
        plan: &PreparedRunPlan,
        session: &RemoteSession,
        run: &mut RunRecord,
        start_index: usize,
        sink: Arc<dyn EventSink>,
    ) -> Result<()> {
        let mut uploads: BTreeMap<String, UploadRecord> = run
            .uploads
            .iter()
            .map(|u| (u.step_id.clone(), u.clone()))
            .collect();
        let mut log_offsets = BTreeMap::new();
        for (index, step) in plan.pipeline.steps.iter().enumerate().skip(start_index) {
            let step_id = step.id().to_string();
            let step_name = step.name().to_string();
            let started_at = Utc::now();
            sink.emit(RunEvent::StepStarted {
                step_id: step_id.clone(),
                name: step_name.clone(),
            });
            let baseline_log = event_log_callback(
                sink.clone(),
                step_id.clone(),
                Some(run.id),
                self.store.clone(),
            );
            let result = async {
                if matches!(step, Step::RemoteCommand { .. }) {
                    self.capture_run_log_baselines(
                        plan,
                        session,
                        run,
                        &uploads,
                        &plan.pipeline.steps[index + 1..],
                        &mut log_offsets,
                        baseline_log,
                    )
                    .await?;
                }
                self.execute_step(
                    plan,
                    session,
                    run,
                    &mut uploads,
                    &log_offsets,
                    step,
                    sink.clone(),
                )
                .await
            }
            .await;
            let finished_at = Utc::now();
            let (status, exit_code, message) = match &result {
                Ok(code) => (RunStatus::Success, *code, None),
                Err(error) => (RunStatus::Failed, None, Some(error.to_string())),
            };
            run.steps.push(StepRecord {
                step_id: step_id.clone(),
                name: step_name,
                status: status.clone(),
                started_at,
                finished_at,
                exit_code,
                message: message.clone(),
            });
            self.store.save_run(run)?;
            sink.emit(RunEvent::StepFinished {
                step_id,
                status,
                exit_code,
                message,
            });
            result?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn capture_run_log_baselines(
        &self,
        plan: &PreparedRunPlan,
        session: &RemoteSession,
        run: &RunRecord,
        uploads: &BTreeMap<String, UploadRecord>,
        following_steps: &[Step],
        offsets: &mut BTreeMap<String, u64>,
        log: LogCallback,
    ) -> Result<()> {
        for step in following_steps {
            if matches!(step, Step::RemoteCommand { .. }) {
                break;
            }
            if let Step::RemoteLogCheck {
                id,
                path,
                timeout_secs,
                ..
            } = step
            {
                let rendered = render_for_run(path, plan, run, uploads)?;
                let offset = session
                    .remote_file_size(&rendered, *timeout_secs, &self.cancel)
                    .await
                    .map_err(|error| {
                        anyhow!("HEALTH: 无法读取远程日志基线 {}: {error:#}", rendered)
                    })?
                    .unwrap_or(0);
                log(
                    LogStream::System,
                    format!("已记录远程日志基线：{rendered}，字节偏移 {offset}"),
                );
                offsets.insert(id.clone(), offset);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_step(
        &self,
        plan: &PreparedRunPlan,
        session: &RemoteSession,
        run: &mut RunRecord,
        uploads: &mut BTreeMap<String, UploadRecord>,
        log_offsets: &BTreeMap<String, u64>,
        step: &Step,
        sink: Arc<dyn EventSink>,
    ) -> Result<Option<i32>> {
        let step_id = step.id().to_string();
        let log = event_log_callback(
            sink.clone(),
            step_id.clone(),
            Some(run.id),
            self.store.clone(),
        );
        match step {
            Step::LocalCommand {
                shell,
                command,
                args,
                cwd,
                env,
                timeout_secs,
                ..
            } => {
                let command = render_for_run(command, plan, run, uploads)?;
                let outcome = local::run_command(
                    &plan.project.root,
                    *shell,
                    &command,
                    args,
                    cwd.as_deref(),
                    env,
                    timeout_secs.unwrap_or(plan.pipeline.default_local_timeout_secs),
                    &self.cancel,
                    log,
                )
                .await
                .context("LOCAL: 本地命令执行失败")?;
                anyhow::ensure!(
                    outcome.exit_code == 0,
                    "LOCAL: 本地命令退出码为 {}",
                    outcome.exit_code
                );
                Ok(Some(outcome.exit_code))
            }
            Step::Artifact {
                id,
                pattern,
                excludes,
                ..
            } => {
                let root = plan.local_root.as_ref().unwrap_or(&plan.project.root);
                let artifact = local::resolve_artifact(root, id, pattern, excludes).await?;
                run.artifacts.insert(id.clone(), artifact);
                Ok(None)
            }
            Step::Upload {
                id,
                artifact_id,
                remote_path,
                mode,
                timeout_secs,
                ..
            } => {
                let artifact = run
                    .artifacts
                    .get(artifact_id)
                    .cloned()
                    .ok_or_else(|| anyhow!("UPLOAD: 找不到产物 {artifact_id}"))?;
                let remote_final = render_for_run(remote_path, plan, run, uploads)?;
                let remote_temp = format!("{remote_final}.uploading-{}", run.id);
                let mut backup = matches!(mode, UploadMode::AtomicReplace)
                    .then(|| format!("{remote_final}.bak-{}", run.id));
                let progress_sink = sink.clone();
                let progress_step_id = step_id.clone();
                session
                    .upload(
                        &artifact.path,
                        &remote_temp,
                        *timeout_secs,
                        &self.cancel,
                        log.clone(),
                        Arc::new(move |sent_bytes, total_bytes| {
                            progress_sink.emit(RunEvent::UploadProgress {
                                step_id: progress_step_id.clone(),
                                sent_bytes,
                                total_bytes,
                            });
                        }),
                    )
                    .await
                    .context("UPLOAD: SFTP 上传失败")?;
                let verify = format!("sha256sum -- {}", posix_quote(&remote_temp));
                let outcome = session
                    .exec(
                        &verify,
                        plan.pipeline.default_remote_timeout_secs,
                        &self.cancel,
                        log.clone(),
                    )
                    .await
                    .context("UPLOAD: 无法计算远端 SHA-256")?;
                anyhow::ensure!(
                    outcome.exit_code == 0,
                    "UPLOAD: 远端 sha256sum 退出码为 {}",
                    outcome.exit_code
                );
                let remote_hash = outcome.stdout.split_whitespace().next().unwrap_or_default();
                anyhow::ensure!(
                    remote_hash.eq_ignore_ascii_case(&artifact.sha256),
                    "UPLOAD: 本地与远端 SHA-256 不一致"
                );

                if let Some(backup_path) = backup.clone() {
                    let activate = format!(
                        "set -eu; test -f {temp}; if test -e {final}; then cp -p -- {final} {backup}; printf '%s\\n' __LOCAL_DEPLOY_BACKUP_CREATED__; fi; mv -- {temp} {final}",
                        temp = posix_quote(&remote_temp),
                        final = posix_quote(&remote_final),
                        backup = posix_quote(&backup_path),
                    );
                    let outcome = session
                        .exec(
                            &activate,
                            plan.pipeline.default_remote_timeout_secs,
                            &self.cancel,
                            log.clone(),
                        )
                        .await
                        .context("UPLOAD: 激活产物失败")?;
                    anyhow::ensure!(
                        outcome.exit_code == 0,
                        "UPLOAD: 激活命令退出码为 {}",
                        outcome.exit_code
                    );
                    if !outcome.stdout.contains("__LOCAL_DEPLOY_BACKUP_CREATED__") {
                        backup = None;
                    }
                }

                let record = UploadRecord {
                    step_id: id.clone(),
                    artifact_id: artifact_id.clone(),
                    remote_temp,
                    remote_final,
                    backup,
                    sha256: artifact.sha256,
                };
                uploads.insert(id.clone(), record.clone());
                run.uploads.push(record);
                Ok(None)
            }
            Step::RemoteCommand {
                command,
                timeout_secs,
                ..
            } => {
                let command = render_for_run(command, plan, run, uploads)?;
                let outcome = session
                    .exec(
                        &command,
                        timeout_secs.unwrap_or(plan.pipeline.default_remote_timeout_secs),
                        &self.cancel,
                        log,
                    )
                    .await
                    .context("REMOTE: 远程命令失败")?;
                anyhow::ensure!(
                    outcome.exit_code == 0,
                    "REMOTE: 远程命令退出码为 {}，stderr: {}",
                    outcome.exit_code,
                    outcome.stderr.trim()
                );
                Ok(Some(outcome.exit_code as i32))
            }
            Step::RemoteLogCheck {
                id,
                path,
                success_marker,
                attempts,
                timeout_secs,
                interval_secs,
                ..
            } => {
                let path = render_for_run(path, plan, run, uploads)?;
                let initial_offset = log_offsets.get(id).copied().unwrap_or(0);
                remote_log_check(
                    session,
                    &path,
                    success_marker,
                    initial_offset,
                    *attempts,
                    *timeout_secs,
                    *interval_secs,
                    &self.cancel,
                    log,
                )
                .await?;
                Ok(None)
            }
            Step::HttpCheck {
                url,
                expected_status,
                body_contains,
                attempts,
                timeout_secs,
                interval_secs,
                ..
            } => {
                let url = render_for_run(url, plan, run, uploads)?;
                http_check(
                    &url,
                    *expected_status,
                    body_contains.as_deref(),
                    *attempts,
                    *timeout_secs,
                    *interval_secs,
                    &self.cancel,
                    log,
                )
                .await?;
                Ok(None)
            }
        }
    }

    pub fn prepare_rollback(&self, run_id: Uuid) -> Result<PreparedRollbackPlan> {
        let run = self.store.load_run(run_id)?;
        let targets: Vec<_> = run
            .uploads
            .iter()
            .filter_map(|upload| {
                upload.backup.as_ref().map(|backup| RollbackTarget {
                    remote_final: upload.remote_final.clone(),
                    backup: backup.clone(),
                })
            })
            .collect();
        anyhow::ensure!(!targets.is_empty(), "ROLLBACK: 本次运行没有可恢复的备份");
        anyhow::ensure!(
            !run.rollback_steps.is_empty(),
            "ROLLBACK: 流水线未配置回滚后的重启/检查步骤"
        );
        let plan = PreparedRollbackPlan {
            schema_version: SCHEMA_VERSION,
            id: Uuid::new_v4(),
            approval_code: approval::new_approval_code(),
            created_at: Utc::now(),
            expires_at: approval::expires_at(),
            used: false,
            source_run_id: run.id,
            environment: run.environment,
            rollback_steps: run.rollback_steps,
            targets,
        };
        self.store.save_rollback_plan(&plan)?;
        Ok(plan)
    }

    pub async fn execute_rollback(
        &self,
        plan_id: Uuid,
        code: &str,
        sink: Arc<dyn EventSink>,
    ) -> Result<RunRecord> {
        let mut plan = self
            .store
            .load_rollback_plan(plan_id)
            .context("ROLLBACK: 无法读取回滚计划")?;
        approval::verify(code, &plan.approval_code, plan.expires_at, plan.used)?;
        let hosts = self.store.load_known_hosts()?;
        let key = ssh::host_key(&plan.environment.host, plan.environment.port);
        let fingerprint = hosts
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow!("SSH: 主机尚未信任"))?;
        let password = credential::get_password(&plan.environment.credential_id)?;
        self.store.mark_rollback_plan_used(&mut plan)?;
        let mut run = self.store.load_run(plan.source_run_id)?;
        sink.emit(RunEvent::RunStarted {
            run_id: run.id,
            plan_id: plan.id,
        });
        let session = RemoteSession::connect(
            &plan.environment.host,
            plan.environment.port,
            &plan.environment.username,
            &password,
            fingerprint,
            10,
        )
        .await;
        let session = match session {
            Ok(session) => session,
            Err(error) => {
                let message = format!("ROLLBACK: 无法建立 SSH 会话: {error:#}");
                sink.emit(RunEvent::RunFinished {
                    run_id: run.id,
                    status: RunStatus::Failed,
                    error: Some(message.clone()),
                });
                return Err(anyhow!(message));
            }
        };

        let action_result = self
            .execute_rollback_actions(&plan, &session, run.id, sink.clone())
            .await;
        let close_result = session.close().await.context("ROLLBACK: 关闭 SSH 会话失败");
        let result = action_result.and(close_result);
        if let Err(error) = result {
            let status = if self.cancel.is_cancelled() {
                RunStatus::Cancelled
            } else {
                RunStatus::Failed
            };
            sink.emit(RunEvent::RunFinished {
                run_id: run.id,
                status,
                error: Some(error.to_string()),
            });
            return Err(error);
        }

        run.status = RunStatus::RolledBack;
        run.finished_at = Some(Utc::now());
        run.error = None;
        self.store.save_run(&run)?;
        sink.emit(RunEvent::RunFinished {
            run_id: run.id,
            status: run.status.clone(),
            error: None,
        });
        Ok(run)
    }

    async fn execute_rollback_actions(
        &self,
        plan: &PreparedRollbackPlan,
        session: &RemoteSession,
        run_id: Uuid,
        sink: Arc<dyn EventSink>,
    ) -> Result<()> {
        let empty_artifacts = BTreeMap::new();
        let empty_uploads = BTreeMap::new();
        let mut log_offsets = BTreeMap::new();
        for step in &plan.rollback_steps {
            if let Step::RemoteLogCheck {
                id,
                path,
                timeout_secs,
                ..
            } = step
            {
                let rendered = render(
                    path,
                    "",
                    &run_id.to_string(),
                    &plan.environment.name,
                    &empty_artifacts,
                    &empty_uploads,
                )?;
                let offset = session
                    .remote_file_size(&rendered, *timeout_secs, &self.cancel)
                    .await
                    .map_err(|error| {
                        anyhow!("ROLLBACK: 无法读取远程日志基线 {}: {error:#}", rendered)
                    })?
                    .unwrap_or(0);
                log_offsets.insert(id.clone(), offset);
            }
        }

        for (index, target) in plan.targets.iter().enumerate() {
            let step_id = format!("restore-{index}");
            let name = format!("恢复备份 {}", target.remote_final);
            sink.emit(RunEvent::StepStarted {
                step_id: step_id.clone(),
                name,
            });
            let log = event_log_callback(
                sink.clone(),
                step_id.clone(),
                Some(run_id),
                self.store.clone(),
            );
            let temporary = format!("{}.rollbacking-{}", target.remote_final, plan.id);
            let command = format!(
                "set -eu; test -f {backup}; cp -p -- {backup} {temporary}; mv -- {temporary} {final}",
                backup = posix_quote(&target.backup),
                temporary = posix_quote(&temporary),
                final = posix_quote(&target.remote_final),
            );
            let result = match session.exec(&command, 300, &self.cancel, log).await {
                Ok(outcome) if outcome.exit_code == 0 => Ok(Some(0)),
                Ok(outcome) => Err(anyhow!(
                    "ROLLBACK: 恢复备份命令退出码为 {}",
                    outcome.exit_code
                )),
                Err(error) => Err(error).context("ROLLBACK: 恢复备份失败"),
            };
            emit_step_finished(&sink, step_id, &result);
            result?;
        }

        for step in &plan.rollback_steps {
            let step_id = step.id().to_string();
            sink.emit(RunEvent::StepStarted {
                step_id: step_id.clone(),
                name: step.name().to_string(),
            });
            let log = event_log_callback(
                sink.clone(),
                step_id.clone(),
                Some(run_id),
                self.store.clone(),
            );
            let result = match step {
                Step::RemoteCommand {
                    command,
                    timeout_secs,
                    ..
                } => {
                    let rendered = render(
                        command,
                        "",
                        &run_id.to_string(),
                        &plan.environment.name,
                        &empty_artifacts,
                        &empty_uploads,
                    )?;
                    match session
                        .exec(
                            &rendered,
                            timeout_secs.unwrap_or(300),
                            &self.cancel,
                            log.clone(),
                        )
                        .await
                    {
                        Ok(outcome) if outcome.exit_code == 0 => Ok(Some(0)),
                        Ok(outcome) => {
                            Err(anyhow!("ROLLBACK: 回滚命令退出码为 {}", outcome.exit_code))
                        }
                        Err(error) => Err(error).context("ROLLBACK: 回滚命令执行失败"),
                    }
                }
                Step::RemoteLogCheck {
                    id,
                    path,
                    success_marker,
                    attempts,
                    timeout_secs,
                    interval_secs,
                    ..
                } => {
                    let rendered = render(
                        path,
                        "",
                        &run_id.to_string(),
                        &plan.environment.name,
                        &empty_artifacts,
                        &empty_uploads,
                    )?;
                    remote_log_check(
                        session,
                        &rendered,
                        success_marker,
                        log_offsets.get(id).copied().unwrap_or(0),
                        *attempts,
                        *timeout_secs,
                        *interval_secs,
                        &self.cancel,
                        log.clone(),
                    )
                    .await
                    .map(|_| None)
                    .map_err(|error| anyhow!("ROLLBACK: 远程日志检查失败: {error:#}"))
                }
                Step::HttpCheck {
                    url,
                    expected_status,
                    body_contains,
                    attempts,
                    timeout_secs,
                    interval_secs,
                    ..
                } => {
                    let rendered = render(
                        url,
                        "",
                        &run_id.to_string(),
                        &plan.environment.name,
                        &empty_artifacts,
                        &empty_uploads,
                    )?;
                    http_check(
                        &rendered,
                        *expected_status,
                        body_contains.as_deref(),
                        *attempts,
                        *timeout_secs,
                        *interval_secs,
                        &self.cancel,
                        log.clone(),
                    )
                    .await
                    .map(|_| None)
                }
                _ => Err(anyhow!("ROLLBACK: 非法回滚步骤")),
            };
            emit_step_finished(&sink, step_id, &result);
            result?;
        }
        Ok(())
    }
}

fn resolve_git_selection(
    pipeline: &Pipeline,
    overrides: Option<GitRunOverrides>,
    detected: bool,
) -> Result<Option<GitPolicy>> {
    if !detected {
        anyhow::ensure!(
            pipeline.git.is_none() && overrides.is_none(),
            "GIT: 流水线配置了 Git 发布，但项目目录不是 Git 仓库"
        );
        return Ok(None);
    }
    let target = overrides
        .as_ref()
        .and_then(|value| value.target.clone())
        .or_else(|| pipeline.git.as_ref().map(|value| value.target.clone()))
        .ok_or_else(|| anyhow!("GIT_SELECTION_REQUIRED: Git 仓库必须明确选择目标分支"))?;
    let merge_branches = overrides
        .and_then(|value| value.merge_branches)
        .or_else(|| {
            pipeline
                .git
                .as_ref()
                .map(|value| value.merge_branches.clone())
        })
        .unwrap_or_default();
    Ok(Some(GitPolicy {
        target,
        merge_branches,
    }))
}

fn map_local_cwd(
    project_root: &Path,
    local_root: &Path,
    cwd: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let Some(cwd) = cwd else {
        return Ok(None);
    };
    if !cwd.is_absolute() || project_root == local_root {
        return Ok(Some(cwd.to_path_buf()));
    }
    let relative = cwd.strip_prefix(project_root).map_err(|_| {
        anyhow!(
            "GIT: 本地命令绝对目录必须位于项目根目录内：{}",
            cwd.display()
        )
    })?;
    Ok(Some(local_root.join(relative)))
}

fn map_artifact_pattern(project_root: &Path, local_root: &Path, pattern: &str) -> Result<String> {
    let path = PathBuf::from(pattern);
    if !path.is_absolute() || project_root == local_root {
        return Ok(pattern.to_string());
    }
    let relative = path
        .strip_prefix(project_root)
        .map_err(|_| anyhow!("GIT: 产物绝对路径必须位于项目根目录内：{pattern}"))?;
    Ok(local_root.join(relative).to_string_lossy().to_string())
}

fn emit_step_finished(sink: &Arc<dyn EventSink>, step_id: String, result: &Result<Option<i32>>) {
    let (status, exit_code, message) = match result {
        Ok(exit_code) => (RunStatus::Success, *exit_code, None),
        Err(error) => (RunStatus::Failed, None, Some(error.to_string())),
    };
    sink.emit(RunEvent::StepFinished {
        step_id,
        status,
        exit_code,
        message,
    });
}

fn event_log_callback(
    sink: Arc<dyn EventSink>,
    step_id: String,
    run_id: Option<Uuid>,
    store: Store,
) -> LogCallback {
    Arc::new(move |stream, message| {
        let clean = crate::redaction::redact(&message);
        if let Some(run_id) = run_id {
            let _ = store.append_log(run_id, &format!("[{step_id}] {clean}"));
        }
        sink.emit(RunEvent::Log {
            step_id: step_id.clone(),
            stream,
            message: clean,
        });
    })
}

fn render_for_run(
    source: &str,
    plan: &PreparedRunPlan,
    run: &RunRecord,
    uploads: &BTreeMap<String, UploadRecord>,
) -> Result<String> {
    render(
        source,
        &plan
            .local_root
            .as_ref()
            .unwrap_or(&plan.project.root)
            .to_string_lossy(),
        &run.id.to_string(),
        &plan.environment.name,
        &run.artifacts,
        uploads,
    )
}

struct MarkerMatcher {
    success: Vec<u8>,
    pending: Vec<u8>,
    keep_bytes: usize,
}

impl MarkerMatcher {
    fn new(success: &str) -> Self {
        let success = success.as_bytes().to_vec();
        let keep_bytes = success.len().saturating_sub(1);
        Self {
            success,
            pending: Vec::new(),
            keep_bytes,
        }
    }

    fn reset(&mut self) {
        self.pending.clear();
    }

    fn push(&mut self, bytes: &[u8]) -> bool {
        self.pending.extend_from_slice(bytes);
        if contains_bytes(&self.pending, &self.success) {
            return true;
        }
        if self.pending.len() > self.keep_bytes {
            let keep_from = self.pending.len() - self.keep_bytes;
            self.pending.drain(..keep_from);
        }
        false
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[allow(clippy::too_many_arguments)]
async fn remote_log_check(
    session: &RemoteSession,
    path: &str,
    success_marker: &str,
    initial_offset: u64,
    attempts: u32,
    timeout_secs: u64,
    interval_secs: u64,
    cancel: &CancellationToken,
    log: LogCallback,
) -> Result<()> {
    let mut offset = initial_offset;
    let mut matcher = MarkerMatcher::new(success_marker);
    let mut last_error = "尚未产生新增日志".to_string();
    log(
        LogStream::System,
        format!("从字节偏移 {initial_offset} 开始检查远程日志 {path}"),
    );

    for attempt in 1..=attempts {
        if cancel.is_cancelled() {
            return Err(anyhow!("HEALTH: 远程日志检查已取消"));
        }
        let mut immediate_retry = false;
        match session
            .read_remote_file_chunk(path, offset, REMOTE_LOG_CHUNK_BYTES, timeout_secs, cancel)
            .await
        {
            Ok(chunk) => {
                if chunk.reset {
                    offset = 0;
                    matcher.reset();
                    log(
                        LogStream::System,
                        "检测到日志轮转或重建，已从文件开头继续检查".to_string(),
                    );
                }
                if !chunk.exists {
                    last_error = "日志文件尚不存在".to_string();
                } else if chunk.bytes.is_empty() {
                    last_error = "尚无新增日志".to_string();
                } else {
                    offset = chunk.next_offset;
                    immediate_retry = chunk.has_more;
                    for line in String::from_utf8_lossy(&chunk.bytes).lines() {
                        log(LogStream::Stdout, line.to_string());
                    }
                    if matcher.push(&chunk.bytes) {
                        log(
                            LogStream::System,
                            format!(
                                "远程日志成功标记匹配通过（第 {attempt} 次）：{success_marker:?}"
                            ),
                        );
                        return Ok(());
                    }
                    last_error = format!("新增日志中未找到 {success_marker:?}");
                }
            }
            Err(error) => last_error = format!("{error:#}"),
        }
        log(
            LogStream::System,
            format!("远程日志检查第 {attempt}/{attempts} 次未通过: {last_error}"),
        );
        if attempt < attempts && !immediate_retry {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
                _ = cancel.cancelled() => return Err(anyhow!("HEALTH: 远程日志检查已取消")),
            }
        }
    }
    Err(anyhow!(
        "HEALTH: 远程日志检查失败，未找到成功标记 {success_marker:?}: {last_error}"
    ))
}

#[allow(clippy::too_many_arguments)]
async fn http_check(
    url: &str,
    expected_status: u16,
    body_contains: Option<&str>,
    attempts: u32,
    timeout_secs: u64,
    interval_secs: u64,
    cancel: &CancellationToken,
    log: LogCallback,
) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()?;
    let mut last_error = String::new();
    for attempt in 1..=attempts {
        if cancel.is_cancelled() {
            return Err(anyhow!("HEALTH: HTTP 检查已取消"));
        }
        match client.get(url).send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let body = response.text().await.unwrap_or_default();
                let body_ok = body_contains.is_none_or(|needle| body.contains(needle));
                if status == expected_status && body_ok {
                    log(
                        LogStream::System,
                        format!("HTTP 健康检查通过（第 {attempt} 次）"),
                    );
                    return Ok(());
                }
                last_error = format!("状态码 {status}，正文条件满足={body_ok}");
            }
            Err(error) => last_error = format!("{error:#}"),
        }
        log(
            LogStream::System,
            format!("HTTP 健康检查第 {attempt}/{attempts} 次失败: {last_error}"),
        );
        if attempt < attempts {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
                _ = cancel.cancelled() => return Err(anyhow!("HEALTH: HTTP 检查已取消")),
            }
        }
    }
    Err(anyhow!("HEALTH: HTTP 健康检查失败: {last_error}"))
}

fn find_project<'a>(config: &'a AppConfig, id: &str) -> Result<&'a Project> {
    config
        .projects
        .iter()
        .find(|project| project.id == id)
        .ok_or_else(|| anyhow!("找不到项目 {id}"))
}

fn find_environment<'a>(project: &'a Project, id: &str) -> Result<&'a Environment> {
    project
        .environments
        .iter()
        .find(|environment| environment.id == id)
        .ok_or_else(|| anyhow!("找不到环境 {id}"))
}

fn find_pipeline<'a>(project: &'a Project, id: &str) -> Result<&'a Pipeline> {
    project
        .pipelines
        .iter()
        .find(|pipeline| pipeline.id == id)
        .ok_or_else(|| anyhow!("找不到流水线 {id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn log_marker_matches_across_sftp_chunks() {
        let mut matcher = MarkerMatcher::new("Started Application");
        assert!(!matcher.push(b"2026 INFO Started Appli"));
        assert!(matcher.push(b"cation in 3.2 seconds\n"));
    }

    #[test]
    fn log_matcher_ignores_failure_text_and_reset_discards_old_bytes() {
        let mut matcher = MarkerMatcher::new("STARTED");
        assert!(!matcher.push(b"START"));
        matcher.reset();
        assert!(!matcher.push(b"ED"));
        assert!(matcher.push(b"\nFAILED to bind port\nSTARTED"));
    }

    #[tokio::test]
    async fn http_check_validates_status_and_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            let body = r#"{"status":"UP"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        http_check(
            &format!("http://{address}/health"),
            200,
            Some(r#""status":"UP""#),
            1,
            2,
            0,
            &CancellationToken::new(),
            Arc::new(|_, _| {}),
        )
        .await
        .unwrap();
        server.await.unwrap();
    }
}
