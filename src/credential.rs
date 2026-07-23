use anyhow::{Context, Result};
use zeroize::Zeroizing;

const SERVICE: &str = "local-deploy";
const LEGACY_SERVICE: &str = "deploy-tui";

pub fn set_password(credential_id: &str, password: &str) -> Result<()> {
    anyhow::ensure!(!credential_id.trim().is_empty(), "凭据 ID 不能为空");
    anyhow::ensure!(!password.is_empty(), "SSH 密码不能为空");
    keyring::Entry::new(SERVICE, credential_id)
        .context("无法创建 Windows 凭据项")?
        .set_password(password)
        .context("无法写入 Windows Credential Manager")
}

pub fn get_password(credential_id: &str) -> Result<Zeroizing<String>> {
    let entry = keyring::Entry::new(SERVICE, credential_id).context("无法创建 Windows 凭据项")?;
    let value = match entry.get_password() {
        Ok(value) => value,
        Err(keyring::Error::NoEntry) => {
            let value = keyring::Entry::new(LEGACY_SERVICE, credential_id)
                .context("无法创建旧版 Windows 凭据项")?
                .get_password()
                .with_context(|| {
                    format!("凭据 {credential_id} 不存在或不可读取，请在 TUI 中重新保存")
                })?;
            entry
                .set_password(&value)
                .context("无法将旧版凭据迁移到 local-deploy")?;
            value
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("凭据 {credential_id} 不存在或不可读取，请在 TUI 中重新保存")
            });
        }
    };
    Ok(Zeroizing::new(value))
}

pub fn exists(credential_id: &str) -> Result<bool> {
    match keyring::Entry::new(SERVICE, credential_id)
        .context("无法创建 Windows 凭据项")?
        .get_password()
    {
        Ok(_) => Ok(true),
        Err(keyring::Error::NoEntry) => {
            match keyring::Entry::new(LEGACY_SERVICE, credential_id)
                .context("无法创建旧版 Windows 凭据项")?
                .get_password()
            {
                Ok(_) => Ok(true),
                Err(keyring::Error::NoEntry) => Ok(false),
                Err(error) => Err(error).context("无法读取旧版 Windows Credential Manager"),
            }
        }
        Err(error) => Err(error).context("无法读取 Windows Credential Manager"),
    }
}
