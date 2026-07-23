# local-deploy

`local-deploy` 是一个 Windows 优先、连接 Linux SSH 服务器的本地部署工具。它把常用流程压缩为一次受控操作：

```text
Git 分支快照 → 本地 Maven 构建 → 唯一 JAR 与 SHA-256 → 发布计划确认 → SFTP 上传
→ 远端 SHA-256 → 备份并原子替换 → 重启命令
→ 新增日志成功标记 → HTTP 健康检查
```

工具同时提供 TUI 和 JSON/JSONL CLI。两者共用相同的配置、计划码、SSH、历史和回滚实现。

本次构建与隔离测试结果见 [`VERIFICATION.md`](VERIFICATION.md)。

## 快速开始

1. 运行 `build.ps1`，生成 `dist\local-deploy.exe`。
2. 运行 `dist\local-deploy.exe` 进入 TUI。
3. 按 `n` 打开 Maven 向导，填写项目、服务器、JAR、远端路径和部署命令；可选填写远程日志路径、成功标记和 Git 默认分支。
4. 按 `t` 获取服务器主机指纹，通过可信渠道核对后按 `y` 保存。
5. 按 `r`；Git 项目先选择目标与有序合并分支，再构建并生成发布计划；检查 Git SHA、服务器、产物哈希和命令后按 `y` 执行。
6. 按 `h` 查看历史；失败运行存在备份和回滚步骤时，可按 `b` 生成新的回滚计划。

配置位于 `%APPDATA%\local-deploy\config.toml`，运行状态和日志位于 `%LOCALAPPDATA%\local-deploy`。SSH 密码保存到 Windows Credential Manager，服务名为 `local-deploy`，不会写入配置或日志。首次启动时，如果新目录尚不存在，工具会迁移 `%APPDATA%\deploy-tui` 和 `%LOCALAPPDATA%\deploy-tui`；旧凭据会在首次使用时复制到新服务名下。

## TUI 快捷键

- 项目页：`n` 新建、`e` 编辑、`d` 删除、`t` 主机指纹、`r` 运行、`h` 历史、`q` 退出。
- 向导：`Tab` 或方向键切换字段，最后一项按 `Enter` 保存，`Esc` 取消。
- Git 分支页：方向键选择，`t` 设置目标，空格按顺序选择合并分支，`Enter` 继续。
- 发布/回滚/指纹：`y` 确认，`n` 或 `Esc` 取消。
- 执行中：`c` 请求取消。远端命令已启动时，关闭 SSH 通道不能保证服务器进程一定终止。

## Agent CLI

以下命令只在 stdout 输出 JSON；错误 JSON 输出到 stderr。发布过程使用 JSONL 事件流。

```powershell
local-deploy.exe project list --format json
local-deploy.exe config export --project project-demo --format json
local-deploy.exe config prepare --input candidate.toml --format json
local-deploy.exe config apply --change-id <UUID> --approval-code LD-XXXXXXXX

local-deploy.exe host inspect --project project-demo --environment env-test
local-deploy.exe host trust --project project-demo --environment env-test --fingerprint SHA256:...

local-deploy.exe git inspect --project project-demo --pipeline pipeline-maven --refresh
local-deploy.exe run prepare --project project-demo --pipeline pipeline-maven --environment env-test --git-target origin:main --git-merge origin:integration
local-deploy.exe run execute --plan-id <UUID> --approval-code LD-XXXXXXXX --format jsonl
local-deploy.exe run status --run-id <UUID>

local-deploy.exe history list
local-deploy.exe rollback prepare --run-id <UUID>
local-deploy.exe rollback execute --plan-id <UUID> --approval-code LD-XXXXXXXX --format jsonl
```

`run prepare` 会先执行本地准备步骤，锁定产物及其 SHA-256，再生成 15 分钟有效的一次性确认码。`run execute` 会重新检查配置修订和产物哈希。没有 `--yes` 或跳过确认的参数。

退出码：`0` 成功、`2` 配置/参数、`3` 计划授权、`4` 本地构建/产物、`5` SSH/凭据/指纹、`6` 上传/哈希、`7` 远程命令、`8` 健康检查、`9` 回滚、`10` 用户取消、`11` Git 检查/选择/冲突。

完整 CLI 契约同时放在 `skills\deploy-with-local-deploy\references\cli-contract.md`。

## 上传与回滚

- 所有文件先上传到与正式文件同目录的 `.uploading-<run-id>` 临时路径。
- TUI 显示上传百分比和字节进度；JSONL 输出 `upload_progress` 事件。
- 远端必须提供 `sha256sum`；哈希不一致时不会替换或重启。
- `atomic_replace` 会备份旧文件为 `.bak-<run-id>`，再执行同目录原子移动。
- `temp_only` 只上传临时文件，后续命令可使用 `{{upload.<step-id>.remote_temp}}`。
- 工具从不自动回滚。回滚需要针对已有运行生成新的计划和确认码。

支持的变量：`{{project.root}}`、`{{run.id}}`、`{{environment.name}}`、`{{artifact.<id>.path}}`、`{{artifact.<id>.sha256}}`、`{{artifact.<id>.size}}`、`{{upload.<id>.remote_temp}}`、`{{upload.<id>.remote_final}}`、`{{upload.<id>.backup}}`。

## 远程日志成功标记

Maven 向导中的日志检查是可选项，需要同时填写远程日志绝对路径和成功标记。重启命令执行前，工具通过 SFTP 记录日志文件大小，重启后只轮询本次新增的日志内容，避免上一次启动留下的成功信息造成误判。

- 默认最多检查 `40` 次，每次 SFTP 读取超时 `5` 秒，间隔 `3` 秒，约等待 `120` 秒。
- 命中成功标记后步骤通过；规定次数内未命中成功标记即判定失败。
- 日志被截断或轮转为更小的新文件时，会从新文件开头继续检查。
- SSH 用户必须具有日志文件的读取权限；工具不会为日志读取自动添加 `sudo`。
- 日志检查会同时加入回滚流水线，回滚重启后也必须出现新的成功标记。

配置文件中的步骤类型为 `remote_log_check`：

```toml
[[projects.pipelines.steps]]
type = "remote_log_check"
id = "startup-log"
name = "启动日志检查"
path = "/usr/vnmpro/server/logs/application.log"
success_marker = "Started VnmproApplication"
attempts = 40
timeout_secs = 5
interval_secs = 3
```

## Git 隔离发布

- 检测到 Git 仓库后，TUI 自动执行 `git fetch --prune origin` 并列出 `local:<branch>` 与 `origin:<branch>`。
- CLI 必须使用流水线默认值或通过 `--git-target` 明确目标；重复 `--git-merge` 表示有序合并，`--git-no-merge` 明确清空默认合并列表。
- 工具在 `%LOCALAPPDATA%\local-deploy\git-worktrees` 创建 detached worktree。Maven 构建和产物解析只发生在这里，主工作区未提交修改不会发布。
- 合并仅创建临时、无分支引用的提交，不更新当前分支、不 stash/reset、不 push。冲突时返回冲突文件并清理临时目录。
- 计划锁定目标、合并来源、最终 HEAD/tree 与产物 SHA-256；执行前全部重新校验。

配置契约版本为 `2`。首次加载 v1 配置时会备份为 `config.toml.v1.bak`、删除旧的 `failure_marker` 并增加配置修订号。

## 安全边界

- 不支持关闭主机密钥校验；主机指纹变化会硬失败。
- 不把密码放入命令行、配置或日志，也不允许 Agent 读取或设置密码。
- 远程命令不申请 PTY，不处理交互式提示或 sudo 密码。
- 不自动添加 `sudo`，不生成 `rm -rf`、`killall` 或宽泛 `pkill`。
- HTTP 健康检查从运行 `local-deploy` 的本机发起；仅服务器本机可访问的接口可改用远程命令执行有限时 `curl`。
- 首版一次只运行一个目标，不提供多服务器、调度、Webhook、Web UI 或 MCP。

## 本机安装

`install-user.ps1` 将 EXE 复制到 `%LOCALAPPDATA%\Programs\local-deploy`，并将 Skill 安装到 `%USERPROFILE%\.codex\skills\deploy-with-local-deploy`。脚本不会修改 PATH；首次安装新名称时，会把已安装的旧版 EXE 复制为 `local-deploy.previous.exe` 以便保留备份。

从旧名称升级时，请先退出仍在运行的 `deploy-tui.exe`，再启动 `local-deploy.exe` 完成数据目录和凭据迁移，避免两个进程同时写入新旧目录。

AI Agent 查找 EXE 的顺序为：`LOCAL_DEPLOY_BIN`、固定用户安装路径、PATH、Skill 附近或项目 `dist`。

`build.ps1` 会串行运行 Rust 测试和 release 构建；本机存在 `mvn.cmd` 时还会真实打包 `tests\fixtures\maven-smoke` 并校验唯一 JAR 与 SHA-256。

需要复跑隔离 SSH 端到端测试时，执行：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File tests\e2e\run.ps1
```

该脚本从 `tests\e2e\Dockerfile` 构建仅绑定 `127.0.0.1` 随机端口的临时服务，验证未知/错误主机指纹、密码认证、SFTP、远端哈希、备份原子替换、远程命令、HTTP 检查和确认后的手动回滚；测试容器始终在 `finally` 中按唯一名称删除。
