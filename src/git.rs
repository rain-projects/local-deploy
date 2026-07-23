use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::local::LogCallback;
use crate::model::{
    GitInspection, GitPolicy, GitRefSource, GitRefSpec, GitResolvedRef, GitSnapshot, LogStream,
};
use crate::paths::AppPaths;

const GIT_TIMEOUT_SECS: u64 = 120;
const WORKTREE_MARKER_SUFFIX: &str = ".json";

#[derive(Debug, thiserror::Error)]
#[error(
    "GIT_CONFLICT: 合并 {merge_ref} 时发生冲突；临时 worktree 已清理，请在正常仓库解决并提交后重试"
)]
pub struct GitConflictError {
    pub repository_root: PathBuf,
    pub target_ref: String,
    pub merge_ref: String,
    pub conflicted_paths: Vec<String>,
}

impl GitConflictError {
    pub fn details(&self) -> serde_json::Value {
        serde_json::json!({
            "repository_root": self.repository_root,
            "target": self.target_ref,
            "merge": self.merge_ref,
            "conflicted_paths": self.conflicted_paths,
            "worktree_cleaned": true,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorktreeMarker {
    repository_root: PathBuf,
    created_at: DateTime<Utc>,
}

#[derive(Debug)]
struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

pub struct ManagedGitWorkspace {
    pub snapshot: GitSnapshot,
    pub local_root: PathBuf,
    paths: AppPaths,
    cleanup_on_drop: bool,
}

impl ManagedGitWorkspace {
    pub fn keep_for_plan(&mut self) {
        self.cleanup_on_drop = false;
    }
}

impl Drop for ManagedGitWorkspace {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = cleanup_snapshot_sync(&self.paths, &self.snapshot);
        }
    }
}

pub async fn inspect(
    project_root: &Path,
    defaults: Option<GitPolicy>,
    refresh: bool,
    cancel: &CancellationToken,
    log: LogCallback,
) -> Result<GitInspection> {
    let root_output = run_git(
        project_root,
        &["rev-parse", "--show-toplevel"],
        10,
        cancel,
        Arc::new(|_, _| {}),
    )
    .await?;
    if !root_output.success {
        return Ok(GitInspection {
            detected: false,
            repository_root: None,
            project_relative_root: None,
            current_branch: None,
            dirty_files: Vec::new(),
            references: Vec::new(),
            defaults,
        });
    }

    let repository_root =
        canonical_path(root_output.stdout.trim()).context("GIT: 无法解析仓库根目录")?;
    let canonical_project = canonical_path(project_root).context("GIT: 无法解析项目目录")?;
    let project_relative_root = canonical_project
        .strip_prefix(&repository_root)
        .map(Path::to_path_buf)
        .map_err(|_| anyhow!("GIT: 项目目录不在检测到的仓库中"))?;

    if refresh {
        let output = run_git(
            &repository_root,
            &["fetch", "--prune", "origin"],
            GIT_TIMEOUT_SECS,
            cancel,
            log.clone(),
        )
        .await?;
        ensure_success(&output, "GIT: git fetch --prune origin 失败")?;
    }

    let current = run_git(
        &repository_root,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        10,
        cancel,
        Arc::new(|_, _| {}),
    )
    .await?;
    let current_branch = current.success.then(|| GitRefSpec {
        source: GitRefSource::Local,
        branch: current.stdout.trim().to_string(),
    });

    let status = run_git(
        &repository_root,
        &["status", "--porcelain=v1"],
        30,
        cancel,
        Arc::new(|_, _| {}),
    )
    .await?;
    ensure_success(&status, "GIT: 无法读取工作区状态")?;
    let dirty_files = parse_porcelain(&status.stdout);

    let refs = run_git(
        &repository_root,
        &[
            "for-each-ref",
            "--format=%(refname)%09%(objectname)",
            "refs/heads",
            "refs/remotes/origin",
        ],
        30,
        cancel,
        Arc::new(|_, _| {}),
    )
    .await?;
    ensure_success(&refs, "GIT: 无法枚举分支")?;
    let mut references = parse_refs(&refs.stdout);
    references.sort_by(|left, right| left.reference.cmp(&right.reference));

    Ok(GitInspection {
        detected: true,
        repository_root: Some(repository_root),
        project_relative_root: Some(project_relative_root),
        current_branch,
        dirty_files,
        references,
        defaults,
    })
}

pub async fn prepare_workspace(
    paths: &AppPaths,
    project_root: &Path,
    selection: &GitPolicy,
    plan_id: Uuid,
    cancel: &CancellationToken,
    log: LogCallback,
) -> Result<ManagedGitWorkspace> {
    validate_selection(selection)?;
    let inspection = inspect(project_root, None, true, cancel, log.clone()).await?;
    anyhow::ensure!(inspection.detected, "GIT: 项目目录不是 Git 仓库");
    let repository_root = inspection
        .repository_root
        .clone()
        .ok_or_else(|| anyhow!("GIT: 缺少仓库根目录"))?;
    let project_relative_root = inspection
        .project_relative_root
        .clone()
        .ok_or_else(|| anyhow!("GIT: 缺少项目相对目录"))?;
    let target = find_resolved(&inspection, &selection.target)?;
    let merges = selection
        .merge_branches
        .iter()
        .map(|reference| find_resolved(&inspection, reference))
        .collect::<Result<Vec<_>>>()?;

    let worktree_root = paths.git_worktrees_dir.join(plan_id.to_string());
    anyhow::ensure!(
        !worktree_root.exists(),
        "GIT: 临时 worktree 已存在：{}",
        worktree_root.display()
    );
    let marker = WorktreeMarker {
        repository_root: repository_root.clone(),
        created_at: Utc::now(),
    };
    let marker_path = worktree_marker_path(paths, &worktree_root);
    fs::write(&marker_path, serde_json::to_vec_pretty(&marker)?)
        .context("GIT: 无法登记临时 worktree")?;
    let worktree_text = worktree_root.to_string_lossy().to_string();
    let add = match run_git(
        &repository_root,
        &[
            "worktree",
            "add",
            "--detach",
            "--force",
            &worktree_text,
            &target.commit,
        ],
        GIT_TIMEOUT_SECS,
        cancel,
        log.clone(),
    )
    .await
    {
        Ok(output) => output,
        Err(error) => {
            let _ = cleanup_worktree_root(paths, &repository_root, &worktree_root);
            return Err(error);
        }
    };
    if let Err(error) = ensure_success(&add, "GIT: 创建临时 worktree 失败") {
        let _ = cleanup_worktree_root(paths, &repository_root, &worktree_root);
        return Err(error);
    }

    let placeholder = GitSnapshot {
        repository_root: repository_root.clone(),
        project_relative_root: project_relative_root.clone(),
        worktree_root: worktree_root.clone(),
        target: target.clone(),
        merges: merges.clone(),
        final_head: target.commit.clone(),
        final_tree: String::new(),
        dirty_files: inspection.dirty_files.clone(),
    };
    let mut managed = ManagedGitWorkspace {
        local_root: worktree_root.join(&project_relative_root),
        snapshot: placeholder,
        paths: paths.clone(),
        cleanup_on_drop: true,
    };

    for merge in &merges {
        log(
            LogStream::System,
            format!("合并 {} ({})", merge.reference, merge.commit),
        );
        let output = run_git(
            &worktree_root,
            &[
                "-c",
                "user.name=local-deploy",
                "-c",
                "user.email=local-deploy@localhost",
                "-c",
                "commit.gpgsign=false",
                "merge",
                "--no-edit",
                "--no-ff",
                "--no-verify",
                &merge.commit,
            ],
            GIT_TIMEOUT_SECS,
            cancel,
            log.clone(),
        )
        .await?;
        if !output.success {
            let conflicts = run_git(
                &worktree_root,
                &["diff", "--name-only", "--diff-filter=U"],
                30,
                cancel,
                Arc::new(|_, _| {}),
            )
            .await
            .map(|value| {
                value
                    .stdout
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
            if conflicts.is_empty() {
                return Err(anyhow!(
                    "GIT: 合并 {} ({}) 失败：{}",
                    merge.reference,
                    merge.commit,
                    output.stderr.trim()
                ));
            }
            return Err(GitConflictError {
                repository_root,
                target_ref: target.reference.to_string(),
                merge_ref: merge.reference.to_string(),
                conflicted_paths: conflicts,
            }
            .into());
        }
    }

    let final_head = git_value(&worktree_root, &["rev-parse", "HEAD"], cancel).await?;
    let final_tree = git_value(&worktree_root, &["rev-parse", "HEAD^{tree}"], cancel).await?;
    anyhow::ensure!(
        managed.local_root.is_dir(),
        "GIT: 临时 worktree 中不存在项目目录 {}",
        managed.local_root.display()
    );
    managed.snapshot.final_head = final_head;
    managed.snapshot.final_tree = final_tree;
    Ok(managed)
}

pub async fn verify_workspace(snapshot: &GitSnapshot, cancel: &CancellationToken) -> Result<()> {
    anyhow::ensure!(
        snapshot.worktree_root.is_dir(),
        "GIT: 临时 worktree 已不存在"
    );
    let head = git_value(&snapshot.worktree_root, &["rev-parse", "HEAD"], cancel).await?;
    anyhow::ensure!(
        head == snapshot.final_head,
        "GIT: 临时 worktree HEAD 已变化，请重新生成发布计划"
    );
    let tree = git_value(
        &snapshot.worktree_root,
        &["rev-parse", "HEAD^{tree}"],
        cancel,
    )
    .await?;
    anyhow::ensure!(
        tree == snapshot.final_tree,
        "GIT: 临时 worktree 源码树已变化，请重新生成发布计划"
    );
    let status = run_git(
        &snapshot.worktree_root,
        &["status", "--porcelain=v1", "--untracked-files=no"],
        30,
        cancel,
        Arc::new(|_, _| {}),
    )
    .await?;
    ensure_success(&status, "GIT: 无法校验临时 worktree")?;
    anyhow::ensure!(
        status.stdout.trim().is_empty(),
        "GIT: 构建修改了已跟踪源码，请重新生成发布计划"
    );
    Ok(())
}

pub fn cleanup_snapshot(paths: &AppPaths, snapshot: &GitSnapshot) -> Result<()> {
    cleanup_snapshot_sync(paths, snapshot)
}

pub fn cleanup_stale_worktrees(paths: &AppPaths) -> Result<()> {
    if !paths.git_worktrees_dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&paths.git_worktrees_dir)? {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let marker = match fs::read(worktree_marker_path(paths, &path))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<WorktreeMarker>(&bytes).ok())
        {
            Some(marker) => marker,
            None => continue,
        };
        let plan_path = paths.run_plans_dir.join(format!(
            "{}.json",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        let should_remove = match fs::read(&plan_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        {
            Some(plan) => {
                let used = plan
                    .get("used")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let expired = plan
                    .get("expires_at")
                    .and_then(|value| value.as_str())
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                    .is_none_or(|expires| expires.with_timezone(&Utc) <= Utc::now());
                (!used && expired) || (used && older_than(&path, Duration::from_secs(86_400)))
            }
            None => older_than(&path, Duration::from_secs(86_400)),
        };
        if should_remove {
            let snapshot = GitSnapshot {
                repository_root: marker.repository_root,
                project_relative_root: PathBuf::new(),
                worktree_root: path,
                target: GitResolvedRef {
                    reference: GitRefSpec {
                        source: GitRefSource::Local,
                        branch: "cleanup".into(),
                    },
                    full_ref: String::new(),
                    commit: String::new(),
                },
                merges: Vec::new(),
                final_head: String::new(),
                final_tree: String::new(),
                dirty_files: Vec::new(),
            };
            let _ = cleanup_snapshot_sync(paths, &snapshot);
        }
    }
    Ok(())
}

fn cleanup_snapshot_sync(paths: &AppPaths, snapshot: &GitSnapshot) -> Result<()> {
    cleanup_worktree_root(paths, &snapshot.repository_root, &snapshot.worktree_root)
}

fn cleanup_worktree_root(
    paths: &AppPaths,
    repository_root: &Path,
    worktree_path: &Path,
) -> Result<()> {
    if worktree_path.exists() {
        let managed_root = fs::canonicalize(&paths.git_worktrees_dir)
            .context("GIT: 无法解析受管 worktree 目录")?;
        let worktree_root =
            fs::canonicalize(worktree_path).context("GIT: 无法解析待清理 worktree")?;
        anyhow::ensure!(
            worktree_root.parent() == Some(managed_root.as_path()),
            "GIT: 拒绝清理 local-deploy 管理目录之外的路径"
        );
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repository_root)
            .args(["worktree", "remove", "--force"])
            .arg(&worktree_root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .context("GIT: 无法清理临时 worktree")?;
        if !output.status.success() && worktree_root.exists() {
            fs::remove_dir_all(&worktree_root).with_context(|| {
                format!("GIT: 无法删除临时 worktree {}", worktree_path.display())
            })?;
        }
    }
    let _ = std::process::Command::new("git")
        .arg("-C")
        .arg(repository_root)
        .args(["worktree", "prune"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();
    let marker = worktree_marker_path(paths, worktree_path);
    if marker.exists() {
        let _ = fs::remove_file(marker);
    }
    Ok(())
}

fn worktree_marker_path(paths: &AppPaths, worktree_root: &Path) -> PathBuf {
    paths.git_worktrees_dir.join(format!(
        "{}{}",
        worktree_root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
        WORKTREE_MARKER_SUFFIX
    ))
}

fn validate_selection(selection: &GitPolicy) -> Result<()> {
    anyhow::ensure!(
        !selection.target.branch.trim().is_empty(),
        "GIT: 目标分支不能为空"
    );
    let mut seen = std::collections::BTreeSet::new();
    for merge in &selection.merge_branches {
        anyhow::ensure!(
            merge != &selection.target,
            "GIT: 目标分支不能同时作为合并分支"
        );
        anyhow::ensure!(seen.insert(merge.clone()), "GIT: 合并分支不能重复：{merge}");
    }
    Ok(())
}

fn find_resolved(inspection: &GitInspection, requested: &GitRefSpec) -> Result<GitResolvedRef> {
    inspection
        .references
        .iter()
        .find(|value| &value.reference == requested)
        .cloned()
        .ok_or_else(|| anyhow!("GIT: 找不到分支引用 {requested}"))
}

fn parse_refs(stdout: &str) -> Vec<GitResolvedRef> {
    stdout
        .lines()
        .filter_map(|line| {
            let (full_ref, commit) = line.trim().split_once('\t')?;
            let reference = if let Some(branch) = full_ref.strip_prefix("refs/heads/") {
                GitRefSpec {
                    source: GitRefSource::Local,
                    branch: branch.to_string(),
                }
            } else {
                let branch = full_ref.strip_prefix("refs/remotes/origin/")?;
                if branch == "HEAD" {
                    return None;
                }
                GitRefSpec {
                    source: GitRefSource::Origin,
                    branch: branch.to_string(),
                }
            };
            Some(GitResolvedRef {
                reference,
                full_ref: full_ref.to_string(),
                commit: commit.to_string(),
            })
        })
        .collect()
}

fn parse_porcelain(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim_end)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

fn canonical_path(path: impl AsRef<Path>) -> Result<PathBuf> {
    fs::canonicalize(path.as_ref()).map_err(Into::into)
}

async fn git_value(root: &Path, args: &[&str], cancel: &CancellationToken) -> Result<String> {
    let output = run_git(root, args, 30, cancel, Arc::new(|_, _| {})).await?;
    ensure_success(&output, "GIT: Git 命令失败")?;
    Ok(output.stdout.trim().to_string())
}

async fn run_git(
    root: &Path,
    args: &[&str],
    timeout_secs: u64,
    cancel: &CancellationToken,
    log: LogCallback,
) -> Result<GitOutput> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .with_context(|| format!("GIT: 无法启动 git，目录 {}", root.display()))?;
    let output = tokio::select! {
        result = child.wait_with_output() => result.context("GIT: 等待 git 命令失败")?,
        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => {
            return Err(anyhow!("GIT: Git 命令执行超时（{timeout_secs} 秒）"));
        }
        _ = cancel.cancelled() => return Err(anyhow!("CANCELLED: Git 操作已取消")),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    for line in stdout.lines().filter(|line| !line.trim().is_empty()) {
        log(LogStream::Stdout, line.to_string());
    }
    for line in stderr.lines().filter(|line| !line.trim().is_empty()) {
        log(LogStream::Stderr, line.to_string());
    }
    Ok(GitOutput {
        success: output.status.success(),
        stdout,
        stderr,
    })
}

fn ensure_success(output: &GitOutput, message: &str) -> Result<()> {
    if output.success {
        return Ok(());
    }
    let detail = output.stderr.trim();
    if detail.is_empty() {
        Err(anyhow!(message.to_string()))
    } else {
        Err(anyhow!("{message}: {detail}"))
    }
}

fn older_than(path: &Path, duration: Duration) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_public_reference_syntax() {
        assert_eq!(
            "local:feature/a".parse::<GitRefSpec>().unwrap(),
            GitRefSpec {
                source: GitRefSource::Local,
                branch: "feature/a".into(),
            }
        );
        assert!("other:main".parse::<GitRefSpec>().is_err());
    }

    #[test]
    fn rejects_duplicate_or_target_merge() {
        let target: GitRefSpec = "local:main".parse().unwrap();
        let selection = GitPolicy {
            target: target.clone(),
            merge_branches: vec![target],
        };
        assert!(validate_selection(&selection).is_err());
    }
}
