#![cfg(windows)]

use std::sync::{Arc, Mutex};

use local_deploy::model::*;
use local_deploy::paths::AppPaths;
use local_deploy::{DeployEngine, Store, credential, ssh};
use tempfile::tempdir;
use uuid::Uuid;

struct CredentialGuard(String);

impl Drop for CredentialGuard {
    fn drop(&mut self) {
        if let Ok(entry) = keyring::Entry::new("local-deploy", &self.0) {
            let _ = entry.delete_credential();
        }
    }
}

#[tokio::test]
async fn docker_password_ssh_sftp_deploy_and_rollback() {
    if std::env::var_os("LOCAL_DEPLOY_E2E").is_none() {
        return;
    }
    let ssh_port: u16 = std::env::var("LOCAL_DEPLOY_E2E_SSH_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let http_port: u16 = std::env::var("LOCAL_DEPLOY_E2E_HTTP_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let root = tempdir().unwrap();
    let project_root = root.path().join("project");
    let target = project_root.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("app.jar"), b"new-artifact").unwrap();

    let credential_id = format!("local-deploy-e2e-{}", Uuid::new_v4());
    credential::set_password(&credential_id, "deploy-e2e-password").unwrap();
    let _credential_guard = CredentialGuard(credential_id.clone());

    let environment = Environment {
        id: "e2e".into(),
        name: "isolated".into(),
        kind: EnvironmentKind::Staging,
        host: "127.0.0.1".into(),
        port: ssh_port,
        username: "deploy".into(),
        credential_id,
    };
    let pipeline = Pipeline {
        id: "deploy".into(),
        name: "isolated e2e".into(),
        environment_id: environment.id.clone(),
        default_local_timeout_secs: 30,
        default_remote_timeout_secs: 30,
        steps: vec![
            Step::Artifact {
                id: "jar".into(),
                name: "artifact".into(),
                pattern: "target/*.jar".into(),
                excludes: vec![],
            },
            Step::Upload {
                id: "upload".into(),
                name: "upload".into(),
                artifact_id: "jar".into(),
                remote_path: "/home/deploy/app/app.jar".into(),
                mode: UploadMode::AtomicReplace,
                timeout_secs: 30,
            },
            Step::RemoteCommand {
                id: "verify-new".into(),
                name: "verify deployed bytes".into(),
                command: "test \"$(cat /home/deploy/app/app.jar)\" = \"new-artifact\" && printf 'new run: LOCAL_DEPLOY_APP_STARTED\\n' >> /home/deploy/app/application.log".into(),
                timeout_secs: Some(30),
            },
            Step::RemoteLogCheck {
                id: "startup-log".into(),
                name: "startup log".into(),
                path: "/home/deploy/app/application.log".into(),
                success_marker: "LOCAL_DEPLOY_APP_STARTED".into(),
                attempts: 5,
                timeout_secs: 2,
                interval_secs: 1,
            },
            Step::HttpCheck {
                id: "health".into(),
                name: "health".into(),
                url: format!("http://127.0.0.1:{http_port}/health"),
                expected_status: 200,
                body_contains: Some("UP".into()),
                attempts: 5,
                timeout_secs: 2,
                interval_secs: 1,
            },
        ],
        rollback_steps: vec![
            Step::RemoteCommand {
                id: "verify-old".into(),
                name: "verify restored bytes".into(),
                command: "test \"$(cat /home/deploy/app/app.jar)\" = \"old-artifact\" && printf 'rollback run: LOCAL_DEPLOY_APP_STARTED\\n' >> /home/deploy/app/application.log".into(),
                timeout_secs: Some(30),
            },
            Step::RemoteLogCheck {
                id: "rollback-log".into(),
                name: "rollback log".into(),
                path: "/home/deploy/app/application.log".into(),
                success_marker: "LOCAL_DEPLOY_APP_STARTED".into(),
                attempts: 5,
                timeout_secs: 2,
                interval_secs: 1,
            },
            Step::HttpCheck {
                id: "rollback-health".into(),
                name: "rollback health".into(),
                url: format!("http://127.0.0.1:{http_port}/health"),
                expected_status: 200,
                body_contains: Some("UP".into()),
                attempts: 5,
                timeout_secs: 2,
                interval_secs: 1,
            },
        ],
        git: None,
    };
    let config = AppConfig {
        schema_version: SCHEMA_VERSION,
        revision: 1,
        projects: vec![Project {
            id: "e2e".into(),
            name: "isolated e2e".into(),
            root: project_root,
            environments: vec![environment.clone()],
            pipelines: vec![pipeline],
        }],
    };
    let store = Store::new(AppPaths::from_roots(
        root.path().join("config"),
        root.path().join("state"),
    ))
    .unwrap();
    store.save_config(&config).unwrap();
    let engine = DeployEngine::new(store.clone());
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    let sink: Arc<dyn local_deploy::EventSink> = Arc::new(move |event: RunEvent| {
        captured.lock().unwrap().push(event);
    });
    let unknown_host = engine
        .prepare_run("e2e", "deploy", "e2e", sink.clone())
        .await
        .unwrap_err();
    assert!(unknown_host.to_string().contains("尚未信任"));

    let fingerprint = ssh::inspect_host("127.0.0.1", ssh_port, 10).await.unwrap();
    let changed_key = ssh::RemoteSession::connect(
        "127.0.0.1",
        ssh_port,
        "deploy",
        "deploy-e2e-password",
        "SHA256:intentionally-wrong".into(),
        10,
    )
    .await;
    let changed_key_error = match changed_key {
        Ok(session) => {
            let _ = session.close().await;
            panic!("错误指纹不得建立 SSH 会话");
        }
        Err(error) => error,
    };
    assert!(format!("{changed_key_error:#}").contains("指纹发生变化"));
    store
        .trust_host(ssh::host_key("127.0.0.1", ssh_port), fingerprint)
        .unwrap();

    let plan = engine
        .prepare_run("e2e", "deploy", "e2e", sink.clone())
        .await
        .unwrap();
    assert_eq!(plan.artifacts.len(), 1);
    let run = engine
        .execute_run(plan.id, &plan.approval_code, sink.clone())
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Success, "{:?}", run.error);
    assert_eq!(run.uploads.len(), 1);
    assert!(run.uploads[0].backup.is_some());
    let progress = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            RunEvent::UploadProgress {
                sent_bytes,
                total_bytes,
                ..
            } => Some((*sent_bytes, *total_bytes)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!progress.is_empty());
    assert_eq!(progress[0].0, 0);
    assert_eq!(progress.last().unwrap().0, progress.last().unwrap().1);
    assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));

    let rollback = engine.prepare_rollback(run.id).unwrap();
    let rolled_back = engine
        .execute_rollback(rollback.id, &rollback.approval_code, sink)
        .await
        .unwrap();
    assert_eq!(rolled_back.status, RunStatus::RolledBack);

    let sessions = store.list_runs().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].status, RunStatus::RolledBack);
    assert_eq!(sessions[0].artifacts.len(), 1);
    assert_eq!(sessions[0].uploads.len(), 1);
}
