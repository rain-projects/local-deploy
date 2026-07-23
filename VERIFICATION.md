# 验证记录

验证环境：Windows 11、Rust stable 1.97.1、`x86_64-pc-windows-msvc`、Java 21、Maven 3.8.8、Docker Desktop Linux 容器。

## 已通过

- `cargo fmt --all -- --check`
- `cargo clippy --locked --all-targets -- -D warnings`
- `cargo test --locked -j 1`：34 项通过
- 启用 `DEPLOY_TUI_RUN_MAVEN_TESTS=1` 后真实构建零依赖 Maven 项目，并验证唯一 JAR 与 SHA-256
- 使用临时 bare remote 和真实 Git 仓库验证：`fetch --prune origin`、本地/远端引用、按序合并、脏工作区不进入产物、主分支与远端不变、冲突文件报告、非冲突合并错误分类，以及 worktree/登记文件清理
- 验证 Git 引用只能使用结构化 `local:<branch>` / `origin:<branch>`，目标引用不能重复加入合并列表
- 验证上传进度从 0 开始、单调递增并精确结束于文件总字节数；JSONL 与 TUI 状态共用同一进度事件
- 验证 v1 配置自动备份并迁移到 schema 2、v1 历史继续可读、过期计划的 worktree 启动清理、删除 `failure_marker`，以及仅本次新增日志中的成功标记可通过，超时则失败
- `tests\e2e\run.ps1`：隔离容器内完成未知主机拒绝、错误指纹拒绝、密码认证、SFTP 上传/进度、远端 SHA-256、旧文件备份、原子替换、远程命令、成功日志检查、HTTP 健康检查及手动回滚
- 官方 `quick_validate.py`：项目内及已安装 Skill 均返回 `Skill is valid!`
- release EXE 的 `--version`、`git inspect --help`、`run prepare --help`、JSON schema 2 输出和 PowerShell 包装脚本调用
- 安装后 EXE 与分发 EXE 哈希一致；Skill 4 个文件逐一哈希一致；现有流水线校验有效

## 发布文件

- 文件：`dist\deploy-tui.exe`
- 版本：`0.2.0`
- 大小：11,685,888 字节
- SHA-256：`D671E8901A5922EE93475FA7D369AA826DF308302FDE61061F34F5E757FA297C`
- 上一版备份：`dist\deploy-tui.previous.exe`（0.1.0，SHA-256 `824A5A52FDF21BC5E774C7A0C441DA6E9060A718851B63F9B500ED9C7B06A773`）

## 安装与迁移

- EXE：`%LOCALAPPDATA%\Programs\deploy-tui\deploy-tui.exe`
- 上一版 EXE：`%LOCALAPPDATA%\Programs\deploy-tui\deploy-tui.previous.exe`
- Skill：`%USERPROFILE%\.codex\skills\deploy-with-deploy-tui`
- 配置已从 schema 1 / revision 5 迁移为 schema 2 / revision 6
- v1 配置备份：`%APPDATA%\deploy-tui\config.toml.v1.bak`
- 迁移后 `failure_marker` 数量为 0，现有流水线的 Git 配置保持为空

本次未操作真实服务器、未 push、未在真实项目执行 fetch/checkout/merge。初次安装前后曾只读核对到 `dev_local` 上相同的 8 个脏文件；最终验收时外部工作区已前进到新的 HEAD，并变为仅 `application-local.yaml` 被修改，deploy-tui 未对这些外部变化作任何处理。
