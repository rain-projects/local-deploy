use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use clap::error::ErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use local_deploy::engine::EventSink;
use local_deploy::model::{
    ApiEnvelope, GitRefSpec, GitRunOverrides, RunEvent, RunRecord, RunStatus, SCHEMA_VERSION,
};
use local_deploy::{DeployEngine, Store};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(
    name = "local-deploy",
    version,
    about = "本地 TUI 与 Agent CLI 一键部署工具"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    Pipeline {
        #[command(subcommand)]
        command: PipelineCommand,
    },
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    Run {
        #[command(subcommand)]
        command: RunCommand,
    },
    History {
        #[command(subcommand)]
        command: HistoryCommand,
    },
    Rollback {
        #[command(subcommand)]
        command: RollbackCommand,
    },
    Credential {
        #[command(subcommand)]
        command: CredentialCommand,
    },
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ProjectCommand {
    List {
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    Export {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
    Prepare {
        #[arg(long)]
        input: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
    Apply {
        #[arg(long)]
        change_id: Uuid,
        #[arg(long)]
        approval_code: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum PipelineCommand {
    Validate {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pipeline: String,
        #[arg(long)]
        environment: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum GitCommand {
    Inspect {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pipeline: String,
        #[arg(long)]
        refresh: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum RunCommand {
    Prepare {
        #[arg(long)]
        project: String,
        #[arg(long)]
        pipeline: String,
        #[arg(long)]
        environment: String,
        #[arg(long)]
        git_target: Option<GitRefSpec>,
        #[arg(long = "git-merge")]
        git_merge: Vec<GitRefSpec>,
        #[arg(long, conflicts_with = "git_merge")]
        git_no_merge: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
    Execute {
        #[arg(long)]
        plan_id: Uuid,
        #[arg(long)]
        approval_code: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Jsonl)]
        format: OutputFormat,
    },
    Status {
        #[arg(long)]
        run_id: Uuid,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum HistoryCommand {
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
    Show {
        #[arg(long)]
        run_id: Uuid,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum RollbackCommand {
    Prepare {
        #[arg(long)]
        run_id: Uuid,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
    Execute {
        #[arg(long)]
        plan_id: Uuid,
        #[arg(long)]
        approval_code: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Jsonl)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum CredentialCommand {
    Status {
        #[arg(long)]
        credential_id: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Subcommand)]
enum HostCommand {
    Inspect {
        #[arg(long)]
        project: String,
        #[arg(long)]
        environment: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
    Trust {
        #[arg(long)]
        project: String,
        #[arg(long)]
        environment: String,
        #[arg(long)]
        fingerprint: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Json)]
        format: OutputFormat,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum OutputFormat {
    Json,
    Jsonl,
}

struct JsonlSink;

#[derive(Serialize)]
struct VersionedEvent<'a> {
    schema_version: u32,
    #[serde(flatten)]
    event: &'a RunEvent,
}

impl EventSink for JsonlSink {
    fn emit(&self, event: RunEvent) {
        let versioned = VersionedEvent {
            schema_version: SCHEMA_VERSION,
            event: &event,
        };
        if let Ok(line) = serde_json::to_string(&versioned) {
            println!("{line}");
        }
    }
}

#[derive(Default)]
struct BufferedSink(Mutex<Vec<RunEvent>>);

impl EventSink for BufferedSink {
    fn emit(&self, event: RunEvent) {
        if let Ok(mut events) = self.0.lock() {
            events.push(event);
        }
    }
}

#[tokio::main]
async fn main() {
    let code = match run().await {
        Ok(()) => 0,
        Err(error) => {
            let message = format!("{error:#}");
            let envelope: ApiEnvelope<serde_json::Value> = ApiEnvelope {
                schema_version: SCHEMA_VERSION,
                ok: false,
                command: "error".into(),
                data: None,
                error: Some(local_deploy::model::ApiError {
                    code: error_name(&message).into(),
                    message: message.clone(),
                    details: error
                        .downcast_ref::<local_deploy::git::GitConflictError>()
                        .map(|value| value.details()),
                }),
            };
            eprintln!(
                "{}",
                serde_json::to_string(&envelope).unwrap_or_else(|_| message.clone())
            );
            exit_code(&message)
        }
    };
    std::process::exit(code);
}

async fn run() -> Result<()> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            print!("{error}");
            return Ok(());
        }
        Err(error) => return Err(anyhow!("CLI: {error}")),
    };
    let store = Store::discover()?;
    let engine = DeployEngine::new(store.clone());
    let Some(command) = cli.command else {
        return local_deploy::tui::run(engine).await;
    };

    match command {
        Command::Project {
            command: ProjectCommand::List { format },
        } => {
            print_value("project.list", &store.load_config()?.projects, format)?;
        }
        Command::Config { command } => match command {
            ConfigCommand::Export { project, format } => {
                let config = store.load_config()?;
                if let Some(id) = project {
                    anyhow::ensure!(
                        config.projects.iter().any(|p| p.id == id),
                        "找不到项目 {id}"
                    );
                }
                print_value("config.export", &config, format)?;
            }
            ConfigCommand::Prepare { input, format } => {
                let candidate = store.read_candidate(&input)?;
                let plan = store.prepare_config_change(candidate)?;
                print_value("config.prepare", &plan, format)?;
            }
            ConfigCommand::Apply {
                change_id,
                approval_code,
                format,
            } => {
                let config = store.apply_config_change(change_id, &approval_code)?;
                print_value("config.apply", &config, format)?;
            }
        },
        Command::Pipeline {
            command:
                PipelineCommand::Validate {
                    project,
                    pipeline,
                    environment,
                    format,
                },
        } => {
            engine.validate_pipeline(&project, &pipeline, &environment)?;
            print_value("pipeline.validate", &json!({"valid": true}), format)?;
        }
        Command::Git {
            command:
                GitCommand::Inspect {
                    project,
                    pipeline,
                    refresh,
                    format,
                },
        } => {
            let inspection = engine
                .inspect_git(
                    &project,
                    &pipeline,
                    refresh,
                    Arc::new(BufferedSink::default()),
                )
                .await?;
            print_value("git.inspect", &inspection, format)?;
        }
        Command::Run { command } => match command {
            RunCommand::Prepare {
                project,
                pipeline,
                environment,
                git_target,
                git_merge,
                git_no_merge,
                format,
            } => {
                let sink = Arc::new(BufferedSink::default());
                let overrides = if git_target.is_some() || !git_merge.is_empty() || git_no_merge {
                    Some(GitRunOverrides {
                        target: git_target,
                        merge_branches: if git_no_merge {
                            Some(Vec::new())
                        } else if git_merge.is_empty() {
                            None
                        } else {
                            Some(git_merge)
                        },
                    })
                } else {
                    None
                };
                let plan = engine
                    .prepare_run_with_git(&project, &pipeline, &environment, overrides, sink)
                    .await?;
                print_value("run.prepare", &plan, format)?;
            }
            RunCommand::Execute {
                plan_id,
                approval_code,
                format,
            } => {
                if format == OutputFormat::Jsonl {
                    let run = engine
                        .execute_run(plan_id, &approval_code, Arc::new(JsonlSink))
                        .await?;
                    ensure_run_status(&run, RunStatus::Success)?;
                } else {
                    let run = engine
                        .execute_run(plan_id, &approval_code, Arc::new(BufferedSink::default()))
                        .await?;
                    print_value("run.execute", &run, format)?;
                    ensure_run_status(&run, RunStatus::Success)?;
                }
            }
            RunCommand::Status { run_id, format } => {
                print_value("run.status", &store.load_run(run_id)?, format)?
            }
        },
        Command::History { command } => match command {
            HistoryCommand::List { project, format } => {
                let mut runs = store.list_runs()?;
                if let Some(project) = project {
                    runs.retain(|run| run.project_id == project);
                }
                print_value("history.list", &runs, format)?;
            }
            HistoryCommand::Show { run_id, format } => {
                print_value("history.show", &store.load_run(run_id)?, format)?
            }
        },
        Command::Rollback { command } => match command {
            RollbackCommand::Prepare { run_id, format } => print_value(
                "rollback.prepare",
                &engine.prepare_rollback(run_id)?,
                format,
            )?,
            RollbackCommand::Execute {
                plan_id,
                approval_code,
                format,
            } => {
                if format == OutputFormat::Jsonl {
                    let run = engine
                        .execute_rollback(plan_id, &approval_code, Arc::new(JsonlSink))
                        .await
                        .map_err(|error| anyhow!("ROLLBACK: {error:#}"))?;
                    ensure_run_status(&run, RunStatus::RolledBack)?;
                } else {
                    let run = engine
                        .execute_rollback(
                            plan_id,
                            &approval_code,
                            Arc::new(BufferedSink::default()),
                        )
                        .await
                        .map_err(|error| anyhow!("ROLLBACK: {error:#}"))?;
                    print_value("rollback.execute", &run, format)?;
                    ensure_run_status(&run, RunStatus::RolledBack)?;
                }
            }
        },
        Command::Credential {
            command:
                CredentialCommand::Status {
                    credential_id,
                    format,
                },
        } => {
            print_value(
                "credential.status",
                &json!({"credential_id": credential_id, "exists": local_deploy::credential::exists(&credential_id)?}),
                format,
            )?;
        }
        Command::Host { command } => {
            let (project_id, environment_id, fingerprint, format, trust) = match command {
                HostCommand::Inspect {
                    project,
                    environment,
                    format,
                } => (project, environment, None, format, false),
                HostCommand::Trust {
                    project,
                    environment,
                    fingerprint,
                    format,
                } => (project, environment, Some(fingerprint), format, true),
            };
            let config = store.load_config()?;
            let project = config
                .projects
                .iter()
                .find(|p| p.id == project_id)
                .ok_or_else(|| anyhow!("找不到项目 {project_id}"))?;
            let environment = project
                .environments
                .iter()
                .find(|e| e.id == environment_id)
                .ok_or_else(|| anyhow!("找不到环境 {environment_id}"))?;
            let actual =
                local_deploy::ssh::inspect_host(&environment.host, environment.port, 10).await?;
            let host_key = local_deploy::ssh::host_key(&environment.host, environment.port);
            let known_hosts = store.load_known_hosts()?;
            let already_trusted = known_hosts
                .get(&host_key)
                .is_some_and(|expected| expected == &actual);
            if let Some(expected) = known_hosts.get(&host_key) {
                anyhow::ensure!(
                    expected == &actual,
                    "SSH 主机指纹发生变化：已保存 {expected}，当前 {actual}"
                );
            }
            if trust {
                let expected = fingerprint.ok_or_else(|| anyhow!("host trust 必须包含指纹"))?;
                anyhow::ensure!(
                    actual == expected,
                    "SSH 主机指纹与确认值不匹配：实际 {actual}"
                );
                store.trust_host(host_key, actual.clone())?;
            }
            print_value(
                if trust { "host.trust" } else { "host.inspect" },
                &json!({"host": environment.host, "port": environment.port, "fingerprint": actual, "trusted": trust || already_trusted}),
                format,
            )?;
        }
    }
    Ok(())
}

fn print_value<T: Serialize>(command: &str, value: &T, format: OutputFormat) -> Result<()> {
    let envelope = ApiEnvelope::success(command, value);
    match format {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&envelope)?),
        OutputFormat::Jsonl => println!("{}", serde_json::to_string(&envelope)?),
    }
    Ok(())
}

fn ensure_run_status(run: &RunRecord, expected: RunStatus) -> Result<()> {
    if run.status == expected {
        return Ok(());
    }
    if run.status == RunStatus::Cancelled {
        return Err(anyhow!("CANCELLED: 运行 {} 已取消", run.id));
    }
    Err(anyhow!(run.error.clone().unwrap_or_else(|| {
        format!("运行 {} 以状态 {:?} 结束", run.id, run.status)
    })))
}

fn error_name(message: &str) -> &'static str {
    if message.contains("CANCELLED:") || message.contains("已取消") {
        "cancelled"
    } else if message.contains("计划") || message.contains("APPROVAL:") {
        "approval_error"
    } else if message.contains("ROLLBACK:") {
        "rollback_error"
    } else if message.contains("LOCAL:") || message.contains("产物") {
        "local_error"
    } else if message.contains("SSH:") || message.contains("指纹") || message.contains("凭据") {
        "ssh_error"
    } else if message.contains("UPLOAD:") {
        "upload_error"
    } else if message.contains("REMOTE:") {
        "remote_error"
    } else if message.contains("HEALTH:") {
        "health_error"
    } else if message.contains("GIT_CONFLICT:") {
        "git_conflict"
    } else if message.contains("GIT_SELECTION_REQUIRED:") {
        "git_selection_required"
    } else if message.contains("GIT:") {
        "git_error"
    } else {
        "validation_error"
    }
}

fn exit_code(message: &str) -> i32 {
    match error_name(message) {
        "approval_error" => 3,
        "local_error" => 4,
        "ssh_error" => 5,
        "upload_error" => 6,
        "remote_error" => 7,
        "health_error" => 8,
        "rollback_error" => 9,
        "cancelled" => 10,
        "git_conflict" | "git_selection_required" | "git_error" => 11,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonl_events_are_versioned() {
        let id = Uuid::nil();
        let event = RunEvent::RunStarted {
            run_id: id,
            plan_id: id,
        };
        let value = serde_json::to_value(VersionedEvent {
            schema_version: SCHEMA_VERSION,
            event: &event,
        })
        .unwrap();
        assert_eq!(value["schema_version"], SCHEMA_VERSION);
        assert_eq!(value["type"], "run_started");

        let progress = RunEvent::UploadProgress {
            step_id: "upload".into(),
            sent_bytes: 5,
            total_bytes: 10,
        };
        let value = serde_json::to_value(VersionedEvent {
            schema_version: SCHEMA_VERSION,
            event: &progress,
        })
        .unwrap();
        assert_eq!(value["type"], "upload_progress");
        assert_eq!(value["sent_bytes"], 5);
    }

    #[test]
    fn exit_codes_keep_failure_classes_stable() {
        assert_eq!(exit_code("APPROVAL: 计划已过期"), 3);
        assert_eq!(exit_code("LOCAL: build failed"), 4);
        assert_eq!(exit_code("SSH: auth failed"), 5);
        assert_eq!(exit_code("UPLOAD: hash mismatch"), 6);
        assert_eq!(exit_code("REMOTE: exit 1"), 7);
        assert_eq!(exit_code("HEALTH: failed"), 8);
        assert_eq!(exit_code("ROLLBACK: failed"), 9);
        assert_eq!(exit_code("CANCELLED: user"), 10);
        assert_eq!(exit_code("GIT: fetch failed"), 11);
        assert_eq!(exit_code("GIT_CONFLICT: app.txt"), 11);
    }

    #[test]
    fn cli_parses_git_prepare_overrides() {
        let cli = Cli::try_parse_from([
            "local-deploy",
            "run",
            "prepare",
            "--project",
            "p",
            "--pipeline",
            "pl",
            "--environment",
            "e",
            "--git-target",
            "local:dev_local",
            "--git-merge",
            "origin:8008",
        ])
        .unwrap();
        let Some(Command::Run {
            command:
                RunCommand::Prepare {
                    git_target,
                    git_merge,
                    ..
                },
        }) = cli.command
        else {
            panic!("run prepare should parse");
        };
        assert_eq!(git_target.unwrap().to_string(), "local:dev_local");
        assert_eq!(git_merge[0].to_string(), "origin:8008");
    }
}
