# 验证记录

验证环境：Windows 11、Rust stable 1.97.1、`x86_64-pc-windows-msvc`、Java 21、Maven 3.8.8、Docker Desktop Linux 容器。

## 已通过

- `cargo fmt --all -- --check`
- `cargo clippy --locked --all-targets -- -D warnings`
- `cargo test --locked -j 1`：36 项通过
- 启用 `LOCAL_DEPLOY_RUN_MAVEN_TESTS=1` 后真实构建零依赖 Maven 项目，并验证唯一 JAR 与 SHA-256
- 使用临时 bare remote 和真实 Git 仓库验证：`fetch --prune origin`、本地/远端引用、按序合并、脏工作区不进入产物、主分支与远端不变、冲突文件报告、非冲突合并错误分类，以及 worktree/登记文件清理
- 验证 Git 引用只能使用结构化 `local:<branch>` / `origin:<branch>`，目标引用不能重复加入合并列表
- 验证上传进度从 0 开始、单调递增并精确结束于文件总字节数；JSONL 与 TUI 状态共用同一进度事件
- 验证 v1 配置自动备份并迁移到 schema 2、v1 历史继续可读、过期计划的 worktree 启动清理、删除 `failure_marker`，以及仅本次新增日志中的成功标记可通过，超时则失败
- `tests\e2e\run.ps1`：隔离容器内完成未知主机拒绝、错误指纹拒绝、密码认证、SFTP 上传/进度、远端 SHA-256、旧文件备份、原子替换、远程命令、成功日志检查、HTTP 健康检查及手动回滚
- 官方 `quick_validate.py`：项目内 `deploy-with-local-deploy` Skill 返回 `Skill is valid!`
- release EXE 的 `--version`、`git inspect --help`、`run prepare --help`、JSON schema 2 输出和 PowerShell 包装脚本调用
- `build.ps1` 完整通过并生成锁定依赖的 release EXE；本次未执行用户目录安装

## 发布文件

- 文件：`dist\local-deploy.exe`
- 版本：`0.2.0`
- 大小：11,692,544 字节
- SHA-256：`56130456538A320910482E10B6062471D7710C3B6B2F79FB19908F67F68D69B4`
- 上一版备份：`dist\local-deploy.previous.exe`（更名前的 `deploy-tui 0.2.0`，SHA-256 `D671E8901A5922EE93475FA7D369AA826DF308302FDE61061F34F5E757FA297C`）

## 安装目标与兼容迁移

- EXE：`%LOCALAPPDATA%\Programs\local-deploy\local-deploy.exe`
- 上一版 EXE：`%LOCALAPPDATA%\Programs\local-deploy\local-deploy.previous.exe`
- Skill：`%USERPROFILE%\.codex\skills\deploy-with-local-deploy`
- 新目录不存在时，首次启动自动将 `%APPDATA%\deploy-tui` 和 `%LOCALAPPDATA%\deploy-tui` 分别迁移到 `local-deploy` 目录
- 旧版 Windows Credential Manager 凭据在首次读取时复制到 `local-deploy` 服务名；不删除旧凭据
- v1 配置仍会迁移为 schema 2，并备份为 `%APPDATA%\local-deploy\config.toml.v1.bak`

本次未操作真实服务器、未 push、未在真实项目执行 fetch/checkout/merge，也未写入用户安装目录。SSH/SFTP/回滚验证只在临时 Docker 容器内执行，容器由测试脚本清理。
