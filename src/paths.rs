use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use directories::BaseDirs;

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
        if let Ok(root) = std::env::var("DEPLOY_TUI_TEST_ROOT") {
            return Ok(Self::from_roots(
                Path::new(&root).join("config"),
                Path::new(&root).join("state"),
            ));
        }

        let base = BaseDirs::new().ok_or_else(|| anyhow!("无法定位当前用户目录"))?;
        #[cfg(windows)]
        let config_root = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| base.config_dir().to_path_buf())
            .join("deploy-tui");
        #[cfg(not(windows))]
        let config_root = base.config_dir().join("deploy-tui");

        #[cfg(windows)]
        let state_root = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| base.data_local_dir().to_path_buf())
            .join("deploy-tui");
        #[cfg(not(windows))]
        let state_root = base.data_local_dir().join("deploy-tui");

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
