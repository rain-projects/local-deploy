use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::model::{ArtifactRecord, UploadRecord};

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn sha256_serialized<T: Serialize>(value: &T) -> Result<String> {
    Ok(sha256_bytes(&serde_json::to_vec(value)?))
}

pub fn render(
    source: &str,
    project_root: &str,
    run_id: &str,
    environment_name: &str,
    artifacts: &BTreeMap<String, ArtifactRecord>,
    uploads: &BTreeMap<String, UploadRecord>,
) -> Result<String> {
    let mut out = source
        .replace("{{project.root}}", project_root)
        .replace("{{run.id}}", run_id)
        .replace("{{environment.name}}", environment_name);

    for (id, artifact) in artifacts {
        out = out
            .replace(
                &format!("{{{{artifact.{id}.path}}}}"),
                &artifact.path.to_string_lossy(),
            )
            .replace(&format!("{{{{artifact.{id}.sha256}}}}"), &artifact.sha256)
            .replace(
                &format!("{{{{artifact.{id}.size}}}}"),
                &artifact.size.to_string(),
            );
    }
    for (id, upload) in uploads {
        out = out
            .replace(
                &format!("{{{{upload.{id}.remote_temp}}}}"),
                &upload.remote_temp,
            )
            .replace(
                &format!("{{{{upload.{id}.remote_final}}}}"),
                &upload.remote_final,
            )
            .replace(
                &format!("{{{{upload.{id}.backup}}}}"),
                upload.backup.as_deref().unwrap_or(""),
            );
    }

    if out.contains("{{") || out.contains("}}") {
        return Err(anyhow!("存在未知或尚未生成的模板变量: {out}"));
    }
    Ok(out)
}

pub fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_posix_values() {
        assert_eq!(posix_quote("/tmp/a'b.jar"), "'/tmp/a'\"'\"'b.jar'");
    }

    #[test]
    fn rejects_unknown_template() {
        assert!(
            render(
                "{{missing}}",
                "x",
                "y",
                "z",
                &BTreeMap::new(),
                &BTreeMap::new()
            )
            .is_err()
        );
    }
}
