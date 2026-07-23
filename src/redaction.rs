use std::sync::OnceLock;

use regex::{Captures, Regex};

fn bearer_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)\b(authorization\s*:\s*(?:bearer|basic)\s+)\S+")
            .expect("固定脱敏正则必须有效")
    })
}

fn flag_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)(--?(?:password|passwd|token|secret|api[_-]?key)(?:\s+|=))\S+")
            .expect("固定脱敏正则必须有效")
    })
}

fn assignment_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(password|passwd|pwd|token|secret|api[_-]?key|authorization)\b(\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;]+)"#,
        )
        .expect("固定脱敏正则必须有效")
    })
}

fn url_password_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN
        .get_or_init(|| Regex::new(r"(?i)(://[^:/@\s]+:)[^@\s]+@").expect("固定脱敏正则必须有效"))
}

pub fn redact(input: &str) -> String {
    let clean = input.replace('\0', "");
    let clean = bearer_pattern().replace_all(&clean, "$1[REDACTED]");
    let clean = flag_pattern().replace_all(&clean, "$1[REDACTED]");
    let clean = assignment_pattern().replace_all(&clean, |captures: &Captures<'_>| {
        format!("{}{}[REDACTED]", &captures[1], &captures[2])
    });
    url_password_pattern()
        .replace_all(&clean, "$1[REDACTED]@")
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_common_secret_shapes() {
        let input = "password=hunter2 token: abc Authorization: Bearer xyz --api-key key https://u:p@example.test";
        let output = redact(input);
        assert!(!output.contains("hunter2"));
        assert!(!output.contains("abc"));
        assert!(!output.contains("xyz"));
        assert!(!output.contains(" key"));
        assert!(!output.contains(":p@"));
        assert!(output.contains("[REDACTED]"));
    }
}
