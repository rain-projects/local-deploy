use std::process::{Command, Output};

use serde_json::Value;
use tempfile::tempdir;

fn invoke(root: &std::path::Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_local-deploy"))
        .args(arguments)
        .env("LOCAL_DEPLOY_TEST_ROOT", root)
        .output()
        .unwrap()
}

#[test]
fn config_cli_is_two_phase_and_has_stable_json() {
    let root = tempdir().unwrap();
    let sample = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("sample-config.toml");
    let prepared = invoke(
        root.path(),
        &[
            "config",
            "prepare",
            "--input",
            sample.to_str().unwrap(),
            "--format",
            "json",
        ],
    );
    assert!(
        prepared.status.success(),
        "{}",
        String::from_utf8_lossy(&prepared.stderr)
    );
    let prepared_json: Value = serde_json::from_slice(&prepared.stdout).unwrap();
    assert_eq!(prepared_json["schema_version"], 2);
    assert_eq!(prepared_json["ok"], true);
    assert_eq!(prepared_json["command"], "config.prepare");
    assert_eq!(
        prepared_json["data"]["diff"]["changes"][0]["operation"],
        "add"
    );

    let change_id = prepared_json["data"]["id"].as_str().unwrap();
    let approval_code = prepared_json["data"]["approval_code"].as_str().unwrap();
    let wrong = invoke(
        root.path(),
        &[
            "config",
            "apply",
            "--change-id",
            change_id,
            "--approval-code",
            "LD-00000000",
        ],
    );
    assert_eq!(wrong.status.code(), Some(3));
    let wrong_json: Value = serde_json::from_slice(&wrong.stderr).unwrap();
    assert_eq!(wrong_json["ok"], false);
    assert_eq!(wrong_json["error"]["code"], "approval_error");

    let applied = invoke(
        root.path(),
        &[
            "config",
            "apply",
            "--change-id",
            change_id,
            "--approval-code",
            approval_code,
        ],
    );
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );

    let projects = invoke(root.path(), &["project", "list", "--format", "json"]);
    let projects_json: Value = serde_json::from_slice(&projects.stdout).unwrap();
    assert_eq!(projects_json["data"][0]["id"], "project-demo");

    let validated = invoke(
        root.path(),
        &[
            "pipeline",
            "validate",
            "--project",
            "project-demo",
            "--pipeline",
            "pipeline-maven",
            "--environment",
            "env-test",
        ],
    );
    assert!(validated.status.success());
    let validated_json: Value = serde_json::from_slice(&validated.stdout).unwrap();
    assert_eq!(validated_json["data"]["valid"], true);
}

#[test]
fn cli_does_not_accept_yes_bypass() {
    let root = tempdir().unwrap();
    let output = invoke(root.path(), &["run", "execute", "--yes"]);
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["ok"], false);
    assert_eq!(error["error"]["code"], "validation_error");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--yes")
    );
}
