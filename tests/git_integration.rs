use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use local_deploy::git::{self, GitConflictError};
use local_deploy::{AppPaths, GitPolicy, GitRefSpec, LogStream};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write(path: &Path, value: &str) {
    std::fs::write(path, value).unwrap();
}

fn commit_all(repo: &Path, message: &str) {
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", message]);
}

fn setup_repository(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let remote = root.join("remote.git");
    let repo = root.join("repo");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git(&remote, &["init", "--bare"]);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["config", "user.name", "local-deploy-test"]);
    git(
        &repo,
        &["config", "user.email", "local-deploy@test.invalid"],
    );
    write(&repo.join("app.txt"), "base\n");
    commit_all(&repo, "base");
    let remote_text = remote.to_string_lossy().to_string();
    git(&repo, &["remote", "add", "origin", &remote_text]);
    git(&repo, &["push", "-u", "origin", "main"]);
    (repo, remote)
}

#[tokio::test]
async fn isolated_merge_keeps_main_worktree_and_remote_unchanged() {
    let root = tempdir().unwrap();
    let (repo, remote) = setup_repository(root.path());
    git(&repo, &["checkout", "-b", "integration"]);
    write(&repo.join("merged.txt"), "from integration\n");
    commit_all(&repo, "integration");
    git(&repo, &["push", "origin", "integration"]);
    git(&repo, &["checkout", "main"]);
    write(&repo.join("app.txt"), "dirty and must not deploy\n");

    let paths = AppPaths::from_roots(root.path().join("config"), root.path().join("state"));
    paths.ensure().unwrap();
    let cancel = CancellationToken::new();
    let inspection = git::inspect(
        &repo,
        None,
        true,
        &cancel,
        Arc::new(|_: LogStream, _: String| {}),
    )
    .await
    .unwrap();
    assert!(inspection.detected);
    assert!(!inspection.dirty_files.is_empty());
    assert!(
        inspection
            .references
            .iter()
            .any(|value| value.reference.to_string() == "origin:integration")
    );

    let remote_main_before = git(&remote, &["rev-parse", "refs/heads/main"]);
    let plan_id = Uuid::new_v4();
    let workspace = git::prepare_workspace(
        &paths,
        &repo,
        &GitPolicy {
            target: "local:main".parse::<GitRefSpec>().unwrap(),
            merge_branches: vec!["origin:integration".parse::<GitRefSpec>().unwrap()],
        },
        plan_id,
        &cancel,
        Arc::new(|_: LogStream, _: String| {}),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.local_root.join("app.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.local_root.join("merged.txt")).unwrap(),
        "from integration\n"
    );
    git::verify_workspace(&workspace.snapshot, &cancel)
        .await
        .unwrap();
    let worktree_root = workspace.snapshot.worktree_root.clone();
    let marker_path = paths.git_worktrees_dir.join(format!("{plan_id}.json"));
    assert!(!worktree_root.join(".local-deploy-worktree.json").exists());
    assert!(marker_path.exists());
    drop(workspace);

    assert!(!worktree_root.exists());
    assert!(!marker_path.exists());
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
    assert_eq!(
        std::fs::read_to_string(repo.join("app.txt")).unwrap(),
        "dirty and must not deploy\n"
    );
    assert_eq!(
        git(&remote, &["rev-parse", "refs/heads/main"]),
        remote_main_before
    );
}

#[tokio::test]
async fn merge_conflict_reports_paths_and_cleans_worktree() {
    let root = tempdir().unwrap();
    let (repo, _) = setup_repository(root.path());
    git(&repo, &["checkout", "-b", "conflict"]);
    write(&repo.join("app.txt"), "from conflict branch\n");
    commit_all(&repo, "conflict side");
    git(&repo, &["push", "origin", "conflict"]);
    git(&repo, &["checkout", "main"]);
    write(&repo.join("app.txt"), "from main branch\n");
    commit_all(&repo, "main side");

    let paths = AppPaths::from_roots(root.path().join("config"), root.path().join("state"));
    paths.ensure().unwrap();
    let plan_id = Uuid::new_v4();
    let error = match git::prepare_workspace(
        &paths,
        &repo,
        &GitPolicy {
            target: "local:main".parse().unwrap(),
            merge_branches: vec!["origin:conflict".parse().unwrap()],
        },
        plan_id,
        &CancellationToken::new(),
        Arc::new(|_: LogStream, _: String| {}),
    )
    .await
    {
        Ok(_) => panic!("conflicting branches must fail"),
        Err(error) => error,
    };
    let conflict = error.downcast_ref::<GitConflictError>().unwrap();
    assert!(
        conflict
            .conflicted_paths
            .iter()
            .any(|path| path == "app.txt")
    );
    assert!(!paths.git_worktrees_dir.join(plan_id.to_string()).exists());
    assert!(
        !paths
            .git_worktrees_dir
            .join(format!("{plan_id}.json"))
            .exists()
    );
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
}

#[tokio::test]
async fn non_conflict_merge_failure_is_git_error_and_cleans_worktree() {
    let root = tempdir().unwrap();
    let (repo, _) = setup_repository(root.path());
    git(&repo, &["checkout", "--orphan", "unrelated"]);
    git(&repo, &["rm", "-rf", "."]);
    write(&repo.join("unrelated.txt"), "unrelated history\n");
    commit_all(&repo, "unrelated root");
    git(&repo, &["push", "origin", "unrelated"]);
    git(&repo, &["checkout", "main"]);

    let paths = AppPaths::from_roots(root.path().join("config"), root.path().join("state"));
    paths.ensure().unwrap();
    let plan_id = Uuid::new_v4();
    let error = match git::prepare_workspace(
        &paths,
        &repo,
        &GitPolicy {
            target: "local:main".parse().unwrap(),
            merge_branches: vec!["origin:unrelated".parse().unwrap()],
        },
        plan_id,
        &CancellationToken::new(),
        Arc::new(|_: LogStream, _: String| {}),
    )
    .await
    {
        Ok(_) => panic!("unrelated histories must fail"),
        Err(error) => error,
    };
    assert!(error.downcast_ref::<GitConflictError>().is_none());
    assert!(error.to_string().contains("GIT: 合并 origin:unrelated"));
    assert!(!paths.git_worktrees_dir.join(plan_id.to_string()).exists());
    assert!(
        !paths
            .git_worktrees_dir
            .join(format!("{plan_id}.json"))
            .exists()
    );
    assert_eq!(git(&repo, &["branch", "--show-current"]), "main");
}

#[tokio::test]
async fn startup_cleanup_removes_expired_managed_worktree() {
    let root = tempdir().unwrap();
    let (repo, _) = setup_repository(root.path());
    let paths = AppPaths::from_roots(root.path().join("config"), root.path().join("state"));
    paths.ensure().unwrap();
    let plan_id = Uuid::new_v4();
    let mut workspace = git::prepare_workspace(
        &paths,
        &repo,
        &GitPolicy {
            target: "local:main".parse().unwrap(),
            merge_branches: Vec::new(),
        },
        plan_id,
        &CancellationToken::new(),
        Arc::new(|_: LogStream, _: String| {}),
    )
    .await
    .unwrap();
    let worktree_root = workspace.snapshot.worktree_root.clone();
    workspace.keep_for_plan();
    drop(workspace);
    std::fs::write(
        paths.run_plans_dir.join(format!("{plan_id}.json")),
        serde_json::to_vec_pretty(&serde_json::json!({
            "used": false,
            "expires_at": chrono::Utc::now() - chrono::Duration::minutes(1)
        }))
        .unwrap(),
    )
    .unwrap();

    git::cleanup_stale_worktrees(&paths).unwrap();
    assert!(!worktree_root.exists());
    assert!(
        !paths
            .git_worktrees_dir
            .join(format!("{plan_id}.json"))
            .exists()
    );
}
