use chrono::{Duration, Utc};
use rand::Rng;

pub const APPROVAL_TTL_MINUTES: i64 = 15;

pub fn new_approval_code() -> String {
    let value: u32 = rand::rng().random();
    format!("LD-{value:08X}")
}

pub fn expires_at() -> chrono::DateTime<Utc> {
    Utc::now() + Duration::minutes(APPROVAL_TTL_MINUTES)
}

pub fn verify(
    code: &str,
    expected: &str,
    expires_at: chrono::DateTime<Utc>,
    used: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(!used, "计划已使用，不能重复执行");
    anyhow::ensure!(Utc::now() <= expires_at, "计划已过期，请重新生成");
    anyhow::ensure!(code == expected, "计划确认码不匹配");
    Ok(())
}
