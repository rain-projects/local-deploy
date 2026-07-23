use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use local_deploy::approval;
use local_deploy::local;
use local_deploy::model::*;
use local_deploy::paths::AppPaths;
use local_deploy::store::{Store, validate_config};
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[test]
fn approval_code_is_bound_and_one_time() {
    let generated = approval::new_approval_code();
    assert!(generated.starts_with("LD-"));
    assert_eq!(generated.len(), 11);
    let expires = approval::expires_at();
    assert!(approval::verify("LD-OTHER", "LD-12345678", expires, false).is_err());
    assert!(approval::verify("LD-12345678", "LD-12345678", expires, true).is_err());
    assert!(approval::verify("LD-12345678", "LD-12345678", expires, false).is_ok());
    assert!(
        approval::verify(
            "LD-12345678",
            "LD-12345678",
            chrono::Utc::now() - chrono::Duration::seconds(1),
            false,
        )
        .is_err()
    );
}

#[test]
fn upload_must_reference_an_earlier_artifact() {
    let root = std::env::current_dir().unwrap();
    let config = AppConfig {
        schema_version: SCHEMA_VERSION,
        revision: 1,
        projects: vec![Project {
            id: "p".into(),
            name: "p".into(),
            root,
            environments: vec![Environment {
                id: "e".into(),
                name: "e".into(),
                kind: EnvironmentKind::Staging,
                host: "example".into(),
                port: 22,
                username: "u".into(),
                credential_id: "c".into(),
            }],
            pipelines: vec![Pipeline {
                id: "pl".into(),
                name: "pl".into(),
                environment_id: "e".into(),
                default_local_timeout_secs: 10,
                default_remote_timeout_secs: 10,
                steps: vec![Step::Upload {
                    id: "up".into(),
                    name: "up".into(),
                    artifact_id: "missing".into(),
                    remote_path: "/tmp/a".into(),
                    mode: UploadMode::AtomicReplace,
                    timeout_secs: 10,
                }],
                rollback_steps: vec![],
                git: None,
            }],
        }],
    };
    assert!(validate_config(&config).is_err());
}

#[test]
fn local_preparation_cannot_run_after_remote_phase_starts() {
    let mut config: AppConfig =
        toml::from_str(include_str!("../examples/sample-config.toml")).unwrap();
    let steps = &mut config.projects[0].pipelines[0].steps;
    let build = steps.remove(0);
    steps.push(build);
    let error = validate_config(&config).unwrap_err().to_string();
    assert!(error.contains("必须位于所有远程及检查步骤之前"));
}

#[tokio::test]
async fn artifact_matching_requires_exactly_one_file() {
    let root = tempdir().unwrap();
    tokio::fs::write(root.path().join("app.jar"), b"jar")
        .await
        .unwrap();
    tokio::fs::write(root.path().join("app-sources.jar"), b"sources")
        .await
        .unwrap();
    let artifact = local::resolve_artifact(root.path(), "a", "*.jar", &["*-sources.jar".into()])
        .await
        .unwrap();
    assert_eq!(artifact.size, 3);
    assert_eq!(artifact.sha256.len(), 64);
}

#[cfg(windows)]
#[tokio::test]
async fn local_command_streams_output_before_exit() {
    let root = tempdir().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let log: local::LogCallback = Arc::new(move |_, message| {
        let _ = tx.send(message);
    });
    let cancel = CancellationToken::new();
    let root_path = root.path().to_path_buf();
    let task = tokio::spawn(async move {
        local::run_command(
            &root_path,
            LocalShell::PowerShell,
            "Write-Output 'first'; Start-Sleep -Milliseconds 1500; Write-Output 'second'",
            &[],
            None,
            &BTreeMap::new(),
            10,
            &cancel,
            log,
        )
        .await
    });

    let first = tokio::time::timeout(Duration::from_millis(1400), rx.recv())
        .await
        .expect("本地命令应在退出前流式输出")
        .expect("日志通道不应提前关闭");
    assert_eq!(first, "first");
    assert_eq!(task.await.unwrap().unwrap().exit_code, 0);
    assert_eq!(rx.recv().await.unwrap(), "second");
}

#[cfg(windows)]
#[tokio::test]
async fn local_command_can_be_cancelled() {
    let root = tempdir().unwrap();
    let cancel = CancellationToken::new();
    let cancel_for_task = cancel.clone();
    let root_path = root.path().to_path_buf();
    let task = tokio::spawn(async move {
        local::run_command(
            &root_path,
            LocalShell::PowerShell,
            "Start-Sleep -Seconds 30",
            &[],
            None,
            &BTreeMap::new(),
            60,
            &cancel_for_task,
            Arc::new(|_, _| {}),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    cancel.cancel();
    let error = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("取消后命令应及时结束")
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("已取消"));
}

#[cfg(windows)]
#[tokio::test]
async fn maven_fixture_builds_when_enabled() {
    if std::env::var_os("LOCAL_DEPLOY_RUN_MAVEN_TESTS").is_none() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("maven-smoke");
    let outcome = local::run_command(
        &root,
        LocalShell::Direct,
        "mvn.cmd",
        &["-q".into(), "clean".into(), "package".into()],
        None,
        &BTreeMap::new(),
        300,
        &CancellationToken::new(),
        Arc::new(|_, _| {}),
    )
    .await
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    let artifact = local::resolve_artifact(&root, "jar", "target/*.jar", &[])
        .await
        .unwrap();
    assert!(artifact.path.ends_with("maven-smoke-1.0.0.jar"));
    assert_eq!(artifact.sha256.len(), 64);
}

#[test]
fn store_round_trips_toml() {
    let root = tempdir().unwrap();
    let store = Store::new(AppPaths::from_roots(
        root.path().join("config"),
        root.path().join("state"),
    ))
    .unwrap();
    let config = AppConfig {
        schema_version: SCHEMA_VERSION,
        revision: 1,
        projects: Vec::new(),
    };
    store.save_config(&config).unwrap();
    assert_eq!(store.load_config().unwrap(), config);
}

#[test]
fn sample_config_parses_and_validates() {
    let config: AppConfig = toml::from_str(include_str!("../examples/sample-config.toml")).unwrap();
    validate_config(&config).unwrap();
}

#[test]
fn store_migrates_v1_and_drops_failure_marker() {
    let root = tempdir().unwrap();
    let store = Store::new(AppPaths::from_roots(
        root.path().join("config"),
        root.path().join("state"),
    ))
    .unwrap();
    let legacy = include_str!("../examples/sample-config.toml")
        .replace("schema_version = 2", "schema_version = 1")
        .replace(
            "success_marker = \"Started DemoApplication\"",
            "success_marker = \"Started DemoApplication\"\nfailure_marker = \"APPLICATION FAILED TO START\"",
        );
    std::fs::write(&store.paths.config_file, legacy).unwrap();

    let migrated = store.load_config().unwrap();
    assert_eq!(migrated.schema_version, SCHEMA_VERSION);
    assert_eq!(migrated.revision, 2);
    assert!(store.paths.config_root.join("config.toml.v1.bak").exists());
    let saved = std::fs::read_to_string(&store.paths.config_file).unwrap();
    assert!(!saved.contains("failure_marker"));
}

#[test]
fn store_reads_v1_history_without_git_snapshot() {
    let root = tempdir().unwrap();
    let store = Store::new(AppPaths::from_roots(
        root.path().join("config"),
        root.path().join("state"),
    ))
    .unwrap();
    let run_id = Uuid::new_v4();
    let record = serde_json::json!({
        "schema_version": 1,
        "id": run_id,
        "plan_id": run_id,
        "project_id": "p",
        "project_name": "legacy",
        "pipeline_id": "pl",
        "pipeline_name": "legacy pipeline",
        "environment": {
            "id": "e",
            "name": "test",
            "kind": "staging",
            "host": "example.invalid",
            "port": 22,
            "username": "user",
            "credential_id": "credential"
        },
        "started_at": chrono::Utc::now(),
        "finished_at": chrono::Utc::now(),
        "status": "success",
        "artifacts": {},
        "uploads": [],
        "steps": [],
        "rollback_steps": [],
        "error": null
    });
    std::fs::write(
        store.paths.runs_dir.join(format!("{run_id}.json")),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .unwrap();

    let runs = store.list_runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].schema_version, 1);
    assert!(runs[0].git_snapshot.is_none());
}

#[test]
fn api_envelope_never_needs_a_secret_field() {
    let envelope = ApiEnvelope::success("credential.status", BTreeMap::from([("exists", true)]));
    let json = serde_json::to_string(&envelope).unwrap();
    assert!(!json.contains("password"));
}
