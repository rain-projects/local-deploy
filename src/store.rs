use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::approval;
use crate::model::*;
use crate::paths::AppPaths;

#[derive(Debug, Clone)]
pub struct Store {
    pub paths: AppPaths,
}

impl Store {
    pub fn new(paths: AppPaths) -> Result<Self> {
        paths.ensure()?;
        let _ = crate::git::cleanup_stale_worktrees(&paths);
        Ok(Self { paths })
    }

    pub fn discover() -> Result<Self> {
        Self::new(AppPaths::discover()?)
    }

    pub fn load_config(&self) -> Result<AppConfig> {
        if !self.paths.config_file.exists() {
            return Ok(AppConfig::default());
        }
        let text = fs::read_to_string(&self.paths.config_file)
            .with_context(|| format!("无法读取配置 {}", self.paths.config_file.display()))?;
        let mut config: AppConfig = toml::from_str(&text).context("config.toml 格式无效")?;
        if config.schema_version == 1 {
            let backup = self.paths.config_root.join("config.toml.v1.bak");
            if !backup.exists() {
                fs::copy(&self.paths.config_file, &backup)
                    .with_context(|| format!("无法备份 v1 配置到 {}", backup.display()))?;
            }
            config.schema_version = SCHEMA_VERSION;
            config.revision = config.revision.saturating_add(1);
            validate_config(&config)?;
            let migrated = toml::to_string_pretty(&config).context("无法序列化迁移配置")?;
            atomic_write(&self.paths.config_file, migrated.as_bytes())?;
        }
        validate_config(&config)?;
        Ok(config)
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        validate_config(config)?;
        let text = toml::to_string_pretty(config).context("无法序列化配置")?;
        atomic_write(&self.paths.config_file, text.as_bytes())
    }

    pub fn read_candidate(&self, path: &Path) -> Result<AppConfig> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("无法读取候选配置 {}", path.display()))?;
        let config = if path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        {
            serde_json::from_str(&text).context("候选 JSON 配置无效")?
        } else {
            toml::from_str(&text).context("候选 TOML 配置无效")?
        };
        validate_config(&config)?;
        Ok(config)
    }

    pub fn prepare_config_change(&self, mut candidate: AppConfig) -> Result<PreparedConfigChange> {
        let current = self.load_config()?;
        candidate.schema_version = SCHEMA_VERSION;
        candidate.revision = current.revision + 1;
        validate_config(&candidate)?;
        let plan = PreparedConfigChange {
            schema_version: SCHEMA_VERSION,
            id: Uuid::new_v4(),
            approval_code: approval::new_approval_code(),
            created_at: Utc::now(),
            expires_at: approval::expires_at(),
            used: false,
            base_revision: current.revision,
            diff: config_diff(&current, &candidate),
            candidate,
        };
        self.save_json(&self.change_plan_path(plan.id), &plan)?;
        Ok(plan)
    }

    pub fn apply_config_change(&self, id: Uuid, code: &str) -> Result<AppConfig> {
        let path = self.change_plan_path(id);
        let mut plan: PreparedConfigChange = self.load_json(&path)?;
        approval::verify(code, &plan.approval_code, plan.expires_at, plan.used)?;
        let current = self.load_config()?;
        anyhow::ensure!(
            current.revision == plan.base_revision,
            "配置已变化，请重新生成差异计划"
        );
        plan.used = true;
        self.save_json(&path, &plan)?;
        self.save_config(&plan.candidate)?;
        Ok(plan.candidate)
    }

    pub fn save_run_plan(&self, plan: &PreparedRunPlan) -> Result<()> {
        self.save_json(&self.run_plan_path(plan.id), plan)
    }

    pub fn load_run_plan(&self, id: Uuid) -> Result<PreparedRunPlan> {
        self.load_json(&self.run_plan_path(id))
    }

    pub fn mark_run_plan_used(&self, plan: &mut PreparedRunPlan) -> Result<()> {
        plan.used = true;
        self.save_run_plan(plan)
    }

    pub fn delete_run_plan(&self, id: Uuid) -> Result<()> {
        let path = self.run_plan_path(id);
        if path.exists() {
            fs::remove_file(&path)
                .with_context(|| format!("无法删除发布计划 {}", path.display()))?;
        }
        Ok(())
    }

    pub fn save_rollback_plan(&self, plan: &PreparedRollbackPlan) -> Result<()> {
        self.save_json(&self.rollback_plan_path(plan.id), plan)
    }

    pub fn load_rollback_plan(&self, id: Uuid) -> Result<PreparedRollbackPlan> {
        self.load_json(&self.rollback_plan_path(id))
    }

    pub fn mark_rollback_plan_used(&self, plan: &mut PreparedRollbackPlan) -> Result<()> {
        plan.used = true;
        self.save_rollback_plan(plan)
    }

    pub fn save_run(&self, run: &RunRecord) -> Result<()> {
        self.save_json(&self.run_path(run.id), run)?;
        self.prune_runs(&run.project_id, 100)
    }

    pub fn load_run(&self, id: Uuid) -> Result<RunRecord> {
        self.load_json(&self.run_path(id))
    }

    pub fn list_runs(&self) -> Result<Vec<RunRecord>> {
        let mut runs = Vec::new();
        for entry in fs::read_dir(&self.paths.runs_dir).context("无法读取运行历史目录")? {
            let path = entry?.path();
            if path.extension().and_then(|x| x.to_str()) == Some("json")
                && let Ok(run) = self.load_json::<RunRecord>(&path)
            {
                runs.push(run);
            }
        }
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at));
        Ok(runs)
    }

    pub fn append_log(&self, run_id: Uuid, line: &str) -> Result<()> {
        use std::io::Write;
        let path = self.paths.logs_dir.join(format!("{run_id}.log"));
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        writeln!(file, "{} {}", Utc::now().to_rfc3339(), line)?;
        Ok(())
    }

    pub fn load_known_hosts(&self) -> Result<BTreeMap<String, String>> {
        if !self.paths.known_hosts_file.exists() {
            return Ok(BTreeMap::new());
        }
        self.load_json(&self.paths.known_hosts_file)
    }

    pub fn trust_host(&self, key: String, fingerprint: String) -> Result<()> {
        let mut hosts = self.load_known_hosts()?;
        if let Some(existing) = hosts.get(&key) {
            anyhow::ensure!(
                existing == &fingerprint,
                "SSH 主机指纹发生变化：已保存 {existing}，当前 {fingerprint}"
            );
            return Ok(());
        }
        hosts.insert(key, fingerprint);
        self.save_json(&self.paths.known_hosts_file, &hosts)
    }

    fn prune_runs(&self, project_id: &str, limit: usize) -> Result<()> {
        let mut runs: Vec<_> = self
            .list_runs()?
            .into_iter()
            .filter(|run| run.project_id == project_id)
            .collect();
        if runs.len() <= limit {
            return Ok(());
        }
        for run in runs.drain(limit..) {
            let _ = fs::remove_file(self.run_path(run.id));
            let _ = fs::remove_file(self.paths.logs_dir.join(format!("{}.log", run.id)));
        }
        Ok(())
    }

    fn save_json<T: Serialize>(&self, path: &Path, value: &T) -> Result<()> {
        atomic_write(path, &serde_json::to_vec_pretty(value)?)
    }

    fn load_json<T: DeserializeOwned>(&self, path: &Path) -> Result<T> {
        let bytes = fs::read(path).with_context(|| format!("无法读取 {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("{} 内容无效", path.display()))
    }

    fn run_plan_path(&self, id: Uuid) -> PathBuf {
        self.paths.run_plans_dir.join(format!("{id}.json"))
    }
    fn change_plan_path(&self, id: Uuid) -> PathBuf {
        self.paths.change_plans_dir.join(format!("{id}.json"))
    }
    fn rollback_plan_path(&self, id: Uuid) -> PathBuf {
        self.paths.rollback_plans_dir.join(format!("{id}.json"))
    }
    fn run_path(&self, id: Uuid) -> PathBuf {
        self.paths.runs_dir.join(format!("{id}.json"))
    }
}

pub fn validate_config(config: &AppConfig) -> Result<()> {
    anyhow::ensure!(
        config.schema_version == SCHEMA_VERSION,
        "不支持的配置版本 {}",
        config.schema_version
    );
    let mut project_ids = BTreeSet::new();
    for project in &config.projects {
        anyhow::ensure!(
            !project.id.trim().is_empty() && project_ids.insert(&project.id),
            "项目 ID 为空或重复: {}",
            project.id
        );
        anyhow::ensure!(!project.name.trim().is_empty(), "项目名称不能为空");
        anyhow::ensure!(
            project.root.is_absolute(),
            "项目 {} 的 root 必须是绝对路径",
            project.name
        );

        let mut env_ids = BTreeSet::new();
        for env in &project.environments {
            anyhow::ensure!(
                !env.id.trim().is_empty() && env_ids.insert(&env.id),
                "环境 ID 为空或重复: {}",
                env.id
            );
            anyhow::ensure!(!env.name.trim().is_empty(), "环境名称不能为空");
            anyhow::ensure!(
                !env.host.trim().is_empty(),
                "环境 {} 的主机不能为空",
                env.name
            );
            anyhow::ensure!(
                !env.username.trim().is_empty(),
                "环境 {} 的用户名不能为空",
                env.name
            );
            anyhow::ensure!(
                !env.credential_id.trim().is_empty(),
                "环境 {} 的凭据 ID 不能为空",
                env.name
            );
            anyhow::ensure!(env.port > 0, "环境 {} 的 SSH 端口必须大于 0", env.name);
        }

        let mut pipeline_ids = BTreeSet::new();
        for pipeline in &project.pipelines {
            anyhow::ensure!(
                !pipeline.id.trim().is_empty() && pipeline_ids.insert(&pipeline.id),
                "流水线 ID 为空或重复: {}",
                pipeline.id
            );
            anyhow::ensure!(!pipeline.name.trim().is_empty(), "流水线名称不能为空");
            anyhow::ensure!(
                env_ids.contains(&pipeline.environment_id),
                "流水线 {} 引用了不存在的环境",
                pipeline.name
            );
            anyhow::ensure!(
                pipeline.default_local_timeout_secs > 0 && pipeline.default_remote_timeout_secs > 0,
                "流水线 {} 的默认超时必须大于 0",
                pipeline.name
            );
            anyhow::ensure!(
                !pipeline.steps.is_empty(),
                "流水线 {} 没有步骤",
                pipeline.name
            );
            validate_steps(&pipeline.steps, false)?;
            validate_steps(&pipeline.rollback_steps, true)?;
            if let Some(git) = &pipeline.git {
                anyhow::ensure!(
                    !git.target.branch.trim().is_empty(),
                    "流水线 {} 的 Git 目标分支不能为空",
                    pipeline.name
                );
                let mut merges = BTreeSet::new();
                for merge in &git.merge_branches {
                    anyhow::ensure!(
                        merge != &git.target,
                        "流水线 {} 的 Git 目标分支不能同时作为合并分支",
                        pipeline.name
                    );
                    anyhow::ensure!(
                        merges.insert(merge),
                        "流水线 {} 的 Git 合并分支不能重复",
                        pipeline.name
                    );
                }
            }
        }
    }
    Ok(())
}

fn validate_steps(steps: &[Step], rollback: bool) -> Result<()> {
    let mut ids = BTreeSet::new();
    let mut artifacts = BTreeSet::new();
    let mut remote_command_seen = false;
    let mut preparation_finished = false;
    for step in steps {
        anyhow::ensure!(
            !step.id().trim().is_empty() && ids.insert(step.id()),
            "步骤 ID 为空或重复: {}",
            step.id()
        );
        anyhow::ensure!(
            !step.name().trim().is_empty(),
            "步骤 {} 名称为空",
            step.id()
        );
        if step.is_local_preparation() {
            anyhow::ensure!(
                !preparation_finished,
                "本地命令和产物步骤必须位于所有远程及检查步骤之前"
            );
        } else {
            preparation_finished = true;
        }
        match step {
            Step::Artifact { id, pattern, .. } => {
                anyhow::ensure!(!rollback, "回滚步骤不能包含产物解析");
                anyhow::ensure!(!pattern.trim().is_empty(), "产物匹配规则不能为空");
                artifacts.insert(id.clone());
            }
            Step::Upload {
                artifact_id,
                remote_path,
                timeout_secs,
                ..
            } => {
                anyhow::ensure!(!rollback, "回滚步骤不能包含上传");
                anyhow::ensure!(
                    artifacts.contains(artifact_id),
                    "上传步骤引用了尚未声明的产物 {artifact_id}"
                );
                anyhow::ensure!(
                    remote_path.starts_with('/'),
                    "远端路径必须是 Linux 绝对路径: {remote_path}"
                );
                anyhow::ensure!(*timeout_secs > 0, "上传步骤超时必须大于 0");
            }
            Step::LocalCommand {
                command,
                timeout_secs,
                ..
            } => {
                anyhow::ensure!(!rollback, "回滚步骤不能包含本地命令");
                anyhow::ensure!(!command.trim().is_empty(), "本地命令不能为空");
                anyhow::ensure!(
                    timeout_secs.is_none_or(|value| value > 0),
                    "本地命令超时必须大于 0"
                );
            }
            Step::RemoteCommand {
                command,
                timeout_secs,
                ..
            } => {
                anyhow::ensure!(!command.trim().is_empty(), "远程命令不能为空");
                anyhow::ensure!(
                    timeout_secs.is_none_or(|value| value > 0),
                    "远程命令超时必须大于 0"
                );
                remote_command_seen = true;
            }
            Step::RemoteLogCheck {
                path,
                success_marker,
                attempts,
                timeout_secs,
                interval_secs,
                ..
            } => {
                anyhow::ensure!(remote_command_seen, "远程日志检查必须位于远程部署命令之后");
                anyhow::ensure!(
                    path.starts_with('/'),
                    "远程日志路径必须是 Linux 绝对路径: {path}"
                );
                anyhow::ensure!(!success_marker.is_empty(), "日志成功标记不能为空");
                anyhow::ensure!(
                    *attempts > 0 && *timeout_secs > 0 && *interval_secs > 0,
                    "日志检查次数、超时和间隔必须大于 0"
                );
            }
            Step::HttpCheck {
                url,
                expected_status,
                attempts,
                timeout_secs,
                ..
            } => {
                anyhow::ensure!(
                    url.starts_with("http://") || url.starts_with("https://"),
                    "HTTP 检查 URL 必须以 http:// 或 https:// 开头"
                );
                anyhow::ensure!((100..=599).contains(expected_status), "HTTP 期望状态码无效");
                anyhow::ensure!(
                    *attempts > 0 && *timeout_secs > 0,
                    "HTTP 检查次数和超时必须大于 0"
                );
            }
        }
    }
    Ok(())
}

fn config_diff(old: &AppConfig, new: &AppConfig) -> ConfigDiff {
    let old_map: BTreeMap<_, _> = old.projects.iter().map(|p| (p.id.clone(), p)).collect();
    let new_map: BTreeMap<_, _> = new.projects.iter().map(|p| (p.id.clone(), p)).collect();
    let added_projects: Vec<_> = new_map
        .keys()
        .filter(|id| !old_map.contains_key(*id))
        .cloned()
        .collect();
    let removed_projects: Vec<_> = old_map
        .keys()
        .filter(|id| !new_map.contains_key(*id))
        .cloned()
        .collect();
    let changed_projects: Vec<_> = new_map
        .iter()
        .filter(|(id, project)| {
            old_map
                .get(*id)
                .copied()
                .is_some_and(|old_project| old_project != **project)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let mut changes = Vec::new();
    for id in &added_projects {
        changes.push(ConfigChange {
            operation: ConfigChangeOperation::Add,
            path: format!("projects.{id}"),
            before: None,
            after: new_map
                .get(id)
                .and_then(|value| serde_json::to_value(value).ok()),
        });
    }
    for id in &removed_projects {
        changes.push(ConfigChange {
            operation: ConfigChangeOperation::Remove,
            path: format!("projects.{id}"),
            before: old_map
                .get(id)
                .and_then(|value| serde_json::to_value(value).ok()),
            after: None,
        });
    }
    for id in &changed_projects {
        changes.push(ConfigChange {
            operation: ConfigChangeOperation::Replace,
            path: format!("projects.{id}"),
            before: old_map
                .get(id)
                .and_then(|value| serde_json::to_value(value).ok()),
            after: new_map
                .get(id)
                .and_then(|value| serde_json::to_value(value).ok()),
        });
    }
    ConfigDiff {
        base_revision: old.revision,
        added_projects,
        removed_projects,
        changed_projects,
        changes,
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| anyhow!("目标路径没有父目录"))?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        Uuid::new_v4()
    ));
    fs::write(&temp, bytes).with_context(|| format!("无法写入临时文件 {}", temp.display()))?;

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let src: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                src.as_ptr(),
                dst.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            let error = std::io::Error::last_os_error();
            let _ = fs::remove_file(&temp);
            return Err(error).with_context(|| format!("无法原子替换 {}", path.display()));
        }
    }
    #[cfg(not(windows))]
    fs::rename(&temp, path).with_context(|| format!("无法原子替换 {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_change_is_two_phase_and_one_time() {
        let root = tempdir().unwrap();
        let store = Store::new(AppPaths::from_roots(
            root.path().join("c"),
            root.path().join("s"),
        ))
        .unwrap();
        let mut candidate = AppConfig::default();
        candidate.projects.push(Project {
            id: "p1".into(),
            name: "demo".into(),
            root: root.path().to_path_buf(),
            environments: vec![],
            pipelines: vec![],
        });
        let plan = store.prepare_config_change(candidate).unwrap();
        assert_eq!(plan.diff.changes.len(), 1);
        assert_eq!(plan.diff.changes[0].path, "projects.p1");
        assert!(store.apply_config_change(plan.id, "DT-00000000").is_err());
        let applied = store
            .apply_config_change(plan.id, &plan.approval_code)
            .unwrap();
        assert_eq!(applied.revision, 1);
        assert!(
            store
                .apply_config_change(plan.id, &plan.approval_code)
                .is_err()
        );
    }

    #[test]
    fn trusted_host_fingerprint_cannot_be_overwritten() {
        let root = tempdir().unwrap();
        let store = Store::new(AppPaths::from_roots(
            root.path().join("c"),
            root.path().join("s"),
        ))
        .unwrap();
        store
            .trust_host("server:22".into(), "SHA256:first".into())
            .unwrap();
        assert!(
            store
                .trust_host("server:22".into(), "SHA256:changed".into())
                .is_err()
        );
        assert_eq!(
            store.load_known_hosts().unwrap()["server:22"],
            "SHA256:first"
        );
    }
}
