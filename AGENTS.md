# Repository Guidelines

## Project Structure & Module Organization

`src/main.rs` defines the CLI entry point, while `src/lib.rs` exposes the reusable deployment engine. Keep domain logic in the focused modules under `src/`, such as `ssh.rs`, `git.rs`, `store.rs`, and `approval.rs`; TUI-only behavior belongs in `tui.rs`. Integration and contract tests live in `tests/*.rs`. Docker SSH coverage is under `tests/e2e/`, and the Maven smoke project is in `tests/fixtures/maven-smoke/`. Use `examples/sample-config.toml` for documented configuration examples. `skills/deploy-with-local-deploy/` is the distributable Codex skill. Treat `target/` and built executables in `dist/` as generated artifacts.

## Build, Test, and Development Commands

- `cargo run --locked` starts the TUI from source.
- `cargo test --locked -j 1` runs unit, integration, CLI-contract, and eligible fixture tests serially.
- `cargo fmt --all -- --check` verifies formatting without changing files.
- `cargo clippy --locked --all-targets -- -D warnings` rejects all Clippy warnings.
- `.\build.ps1` runs tests, creates a locked release build, and copies `local-deploy.exe` to `dist/`.
- `powershell.exe -NoProfile -ExecutionPolicy Bypass -File tests\e2e\run.ps1` runs isolated SSH deployment and rollback tests; Docker must be available.

## Coding Style & Naming Conventions

Follow standard `rustfmt` output (four-space indentation). Use `snake_case` for modules, functions, variables, and test names; `PascalCase` for types and traits; and `SCREAMING_SNAKE_CASE` for constants. Keep CLI JSON/JSONL schemas and exit codes stable. Prefer small, domain-focused changes and propagate errors with `Result` instead of panics outside tests.

## Testing Guidelines

Add regression coverage beside the affected module or in the closest integration suite. Name tests after observable behavior, for example `approval_code_is_bound_and_one_time`. Use `#[tokio::test]` for async paths and `tempfile` for isolated filesystem state. Run format, Clippy, and the serial test suite before submitting. Run Docker E2E tests when changing SSH, SFTP, remote commands, health checks, or rollback behavior.

## Commit & Pull Request Guidelines

This checkout does not include Git history, so no repository-specific commit pattern can be verified. Use concise, imperative subjects with an optional scope, such as `ssh: reject changed host fingerprints`. Keep commits narrowly focused. Pull requests should explain the user-visible effect, list verification commands, link relevant issues, and include screenshots for TUI changes or sample JSON for CLI-contract changes.

## Security & Configuration Tips

Never commit credentials, local app data, host secrets, or populated production configs. Do not weaken host-key verification, bypass approval codes, add implicit `sudo`, or introduce automatic rollback. Preserve redaction for logs and JSON errors, and update `README.md` plus the skill CLI contract when public commands or configuration schemas change.
