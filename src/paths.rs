use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use directories::BaseDirs;

const APP_DIR_NAME: &str = "local-deploy";
const LEGACY_APP_DIR_NAME: &str = "deploy-tui";

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_root: PathBuf,
    pub state_root: PathBuf,
    pub config_file: PathBuf,
    pub known_hosts_file: PathBuf,
    pub run_plans_dir: PathBuf,
    pub change_plans_dir: PathBuf,
    pub rollback_plans_dir: PathBuf,
    pub runs_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub git_worktrees_dir: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Result<Self> {
        if let Ok(root) = std::env::var("LOCAL_DEPLOY_TEST_ROOT") {
            return Ok(Self::from_roots(
                Path::new(&root).join("config"),
                Path::new(&root).join("state"),
            ));
        }

        let base = BaseDirs::new().ok_or_else(|| anyhow!("无法定位当前用户目录"))?;
        #[cfg(windows)]
        let config_parent = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| base.config_dir().to_path_buf());
        #[cfg(not(windows))]
        let config_parent = base.config_dir().to_path_buf();

        #[cfg(windows)]
        let state_parent = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| base.data_local_dir().to_path_buf());
        #[cfg(not(windows))]
        let state_parent = base.data_local_dir().to_path_buf();

        let config_root = config_parent.join(APP_DIR_NAME);
        let state_root = state_parent.join(APP_DIR_NAME);
        migrate_legacy_root(&config_parent.join(LEGACY_APP_DIR_NAME), &config_root)?;
        migrate_legacy_root(&state_parent.join(LEGACY_APP_DIR_NAME), &state_root)?;

        Ok(Self::from_roots(config_root, state_root))
    }

    pub fn from_roots(config_root: PathBuf, state_root: PathBuf) -> Self {
        Self {
            config_file: config_root.join("config.toml"),
            known_hosts_file: config_root.join("known_hosts.json"),
            run_plans_dir: state_root.join("plans").join("run"),
            change_plans_dir: state_root.join("plans").join("change"),
            rollback_plans_dir: state_root.join("plans").join("rollback"),
            runs_dir: state_root.join("runs"),
            logs_dir: state_root.join("logs"),
            git_worktrees_dir: state_root.join("git-worktrees"),
            config_root,
            state_root,
        }
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.config_root,
            &self.state_root,
            &self.run_plans_dir,
            &self.change_plans_dir,
            &self.rollback_plans_dir,
            &self.runs_dir,
            &self.logs_dir,
            &self.git_worktrees_dir,
        ] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("无法创建目录 {}", dir.display()))?;
        }
        Ok(())
    }
}

fn migrate_legacy_root(legacy_root: &Path, current_root: &Path) -> Result<()> {
    if current_root.exists() || !legacy_root.exists() {
        return Ok(());
    }
    std::fs::rename(legacy_root, current_root).with_context(|| {
        format!(
            "无法将旧版数据目录 {} 迁移到 {}",
            legacy_root.display(),
            current_root.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn migrates_legacy_root_when_current_root_is_absent() {
        let parent = tempdir().unwrap();
        let legacy_root = parent.path().join(LEGACY_APP_DIR_NAME);
        let current_root = parent.path().join(APP_DIR_NAME);
        std::fs::create_dir(&legacy_root).unwrap();
        std::fs::write(legacy_root.join("config.toml"), "revision = 1").unwrap();

        migrate_legacy_root(&legacy_root, &current_root).unwrap();

        assert!(!legacy_root.exists());
        assert_eq!(
            std::fs::read_to_string(current_root.join("config.toml")).unwrap(),
            "revision = 1"
        );
    }

    #[test]
    fn keeps_legacy_root_when_current_root_already_exists() {
        let parent = tempdir().unwrap();
        let legacy_root = parent.path().join(LEGACY_APP_DIR_NAME);
        let current_root = parent.path().join(APP_DIR_NAME);
        std::fs::create_dir(&legacy_root).unwrap();
        std::fs::create_dir(&current_root).unwrap();

        migrate_legacy_root(&legacy_root, &current_root).unwrap();

        assert!(legacy_root.exists());
        assert!(current_root.exists());
    }
}
