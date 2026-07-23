use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    pub schema_version: u32,
    pub revision: u64,
    #[serde(default)]
    pub projects: Vec<Project>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            projects: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    #[serde(default)]
    pub environments: Vec<Environment>,
    #[serde(default)]
    pub pipelines: Vec<Pipeline>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Environment {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: EnvironmentKind,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    pub credential_id: String,
}

fn default_ssh_port() -> u16 {
    22
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentKind {
    #[default]
    Development,
    Staging,
    Production,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pipeline {
    pub id: String,
    pub name: String,
    pub environment_id: String,
    #[serde(default = "default_local_timeout")]
    pub default_local_timeout_secs: u64,
    #[serde(default = "default_remote_timeout")]
    pub default_remote_timeout_secs: u64,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub rollback_steps: Vec<Step>,
    #[serde(default)]
    pub git: Option<GitPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitPolicy {
    pub target: GitRefSpec,
    #[serde(default)]
    pub merge_branches: Vec<GitRefSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct GitRefSpec {
    pub source: GitRefSource,
    pub branch: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum GitRefSource {
    Local,
    Origin,
}

impl fmt::Display for GitRefSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = match self.source {
            GitRefSource::Local => "local",
            GitRefSource::Origin => "origin",
        };
        write!(formatter, "{source}:{}", self.branch)
    }
}

impl FromStr for GitRefSpec {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (source, branch) = value
            .split_once(':')
            .ok_or_else(|| "Git 引用必须使用 local:<branch> 或 origin:<branch>".to_string())?;
        if branch.trim().is_empty() || branch != branch.trim() {
            return Err("Git 分支名不能为空或包含首尾空格".into());
        }
        let source = match source {
            "local" => GitRefSource::Local,
            "origin" => GitRefSource::Origin,
            _ => return Err("Git 引用来源只能是 local 或 origin".into()),
        };
        Ok(Self {
            source,
            branch: branch.to_string(),
        })
    }
}

fn default_local_timeout() -> u64 {
    1_800
}

fn default_remote_timeout() -> u64 {
    300
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Step {
    LocalCommand {
        id: String,
        name: String,
        #[serde(default)]
        shell: LocalShell,
        command: String,
        #[serde(default)]
        args: Vec<String>,
        cwd: Option<PathBuf>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    },
    Artifact {
        id: String,
        name: String,
        pattern: String,
        #[serde(default)]
        excludes: Vec<String>,
    },
    Upload {
        id: String,
        name: String,
        artifact_id: String,
        remote_path: String,
        #[serde(default)]
        mode: UploadMode,
        #[serde(default = "default_upload_timeout")]
        timeout_secs: u64,
    },
    RemoteCommand {
        id: String,
        name: String,
        command: String,
        timeout_secs: Option<u64>,
    },
    RemoteLogCheck {
        id: String,
        name: String,
        path: String,
        success_marker: String,
        #[serde(default = "default_log_attempts")]
        attempts: u32,
        #[serde(default = "default_log_timeout")]
        timeout_secs: u64,
        #[serde(default = "default_log_interval")]
        interval_secs: u64,
    },
    HttpCheck {
        id: String,
        name: String,
        url: String,
        #[serde(default = "default_expected_status")]
        expected_status: u16,
        body_contains: Option<String>,
        #[serde(default = "default_http_attempts")]
        attempts: u32,
        #[serde(default = "default_http_timeout")]
        timeout_secs: u64,
        #[serde(default = "default_http_interval")]
        interval_secs: u64,
    },
}

impl Step {
    pub fn id(&self) -> &str {
        match self {
            Step::LocalCommand { id, .. }
            | Step::Artifact { id, .. }
            | Step::Upload { id, .. }
            | Step::RemoteCommand { id, .. }
            | Step::RemoteLogCheck { id, .. }
            | Step::HttpCheck { id, .. } => id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Step::LocalCommand { name, .. }
            | Step::Artifact { name, .. }
            | Step::Upload { name, .. }
            | Step::RemoteCommand { name, .. }
            | Step::RemoteLogCheck { name, .. }
            | Step::HttpCheck { name, .. } => name,
        }
    }

    pub fn is_local_preparation(&self) -> bool {
        matches!(self, Step::LocalCommand { .. } | Step::Artifact { .. })
    }
}

fn default_upload_timeout() -> u64 {
    600
}

fn default_expected_status() -> u16 {
    200
}

fn default_http_attempts() -> u32 {
    20
}

fn default_http_timeout() -> u64 {
    5
}

fn default_http_interval() -> u64 {
    3
}

fn default_log_attempts() -> u32 {
    40
}

fn default_log_timeout() -> u64 {
    5
}

fn default_log_interval() -> u64 {
    3
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LocalShell {
    #[default]
    #[serde(rename = "powershell", alias = "power_shell")]
    PowerShell,
    Cmd,
    Direct,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UploadMode {
    TempOnly,
    #[default]
    AtomicReplace,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArtifactRecord {
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub modified_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UploadRecord {
    pub step_id: String,
    pub artifact_id: String,
    pub remote_temp: String,
    pub remote_final: String,
    pub backup: Option<String>,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitResolvedRef {
    pub reference: GitRefSpec,
    pub full_ref: String,
    pub commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitInspection {
    pub detected: bool,
    pub repository_root: Option<PathBuf>,
    pub project_relative_root: Option<PathBuf>,
    pub current_branch: Option<GitRefSpec>,
    #[serde(default)]
    pub dirty_files: Vec<String>,
    #[serde(default)]
    pub references: Vec<GitResolvedRef>,
    pub defaults: Option<GitPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitSnapshot {
    pub repository_root: PathBuf,
    pub project_relative_root: PathBuf,
    pub worktree_root: PathBuf,
    pub target: GitResolvedRef,
    #[serde(default)]
    pub merges: Vec<GitResolvedRef>,
    pub final_head: String,
    pub final_tree: String,
    #[serde(default)]
    pub dirty_files: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct GitRunOverrides {
    pub target: Option<GitRefSpec>,
    pub merge_branches: Option<Vec<GitRefSpec>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedRunPlan {
    pub schema_version: u32,
    pub id: Uuid,
    pub approval_code: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub used: bool,
    pub config_revision: u64,
    pub project_snapshot_sha256: String,
    pub project: Project,
    pub environment: Environment,
    pub pipeline: Pipeline,
    pub prepared_steps: usize,
    pub artifacts: BTreeMap<String, ArtifactRecord>,
    #[serde(default)]
    pub git_snapshot: Option<GitSnapshot>,
    #[serde(default)]
    pub local_root: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigDiff {
    pub base_revision: u64,
    pub added_projects: Vec<String>,
    pub removed_projects: Vec<String>,
    pub changed_projects: Vec<String>,
    pub changes: Vec<ConfigChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigChange {
    pub operation: ConfigChangeOperation,
    pub path: String,
    pub before: Option<serde_json::Value>,
    pub after: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigChangeOperation {
    Add,
    Remove,
    Replace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedConfigChange {
    pub schema_version: u32,
    pub id: Uuid,
    pub approval_code: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub used: bool,
    pub base_revision: u64,
    pub candidate: AppConfig,
    pub diff: ConfigDiff,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedRollbackPlan {
    pub schema_version: u32,
    pub id: Uuid,
    pub approval_code: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub used: bool,
    pub source_run_id: Uuid,
    pub environment: Environment,
    pub rollback_steps: Vec<Step>,
    pub targets: Vec<RollbackTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackTarget {
    pub remote_final: String,
    pub backup: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Success,
    Failed,
    Cancelled,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRecord {
    pub step_id: String,
    pub name: String,
    pub status: RunStatus,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub exit_code: Option<i32>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub schema_version: u32,
    pub id: Uuid,
    pub plan_id: Uuid,
    pub project_id: String,
    pub project_name: String,
    pub pipeline_id: String,
    pub pipeline_name: String,
    pub environment: Environment,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub status: RunStatus,
    #[serde(default)]
    pub artifacts: BTreeMap<String, ArtifactRecord>,
    #[serde(default)]
    pub uploads: Vec<UploadRecord>,
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    #[serde(default)]
    pub rollback_steps: Vec<Step>,
    #[serde(default)]
    pub git_snapshot: Option<GitSnapshot>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    RunStarted {
        run_id: Uuid,
        plan_id: Uuid,
    },
    StepStarted {
        step_id: String,
        name: String,
    },
    Log {
        step_id: String,
        stream: LogStream,
        message: String,
    },
    UploadProgress {
        step_id: String,
        sent_bytes: u64,
        total_bytes: u64,
    },
    StepFinished {
        step_id: String,
        status: RunStatus,
        exit_code: Option<i32>,
        message: Option<String>,
    },
    RunFinished {
        run_id: Uuid,
        status: RunStatus,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
    System,
}

#[derive(Debug, Serialize)]
pub struct ApiEnvelope<T: Serialize> {
    pub schema_version: u32,
    pub ok: bool,
    pub command: String,
    pub data: Option<T>,
    pub error: Option<ApiError>,
}

#[derive(Debug, Serialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl<T: Serialize> ApiEnvelope<T> {
    pub fn success(command: impl Into<String>, data: T) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            ok: true,
            command: command.into(),
            data: Some(data),
            error: None,
        }
    }
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..12])
}
