# local-deploy Agent CLI 契约

## 输出协议

普通命令在 stdout 返回一个 JSON 对象：

```json
{
  "schema_version": 2,
  "ok": true,
  "command": "project.list",
  "data": {},
  "error": null
}
```

失败时 stderr 返回相同封装，`ok=false`，`error` 包含稳定分类、消息和可选 `details`；`git_conflict` 的 `details` 含仓库、目标、合并来源和冲突文件。执行命令使用 JSONL，每行都包含 `schema_version` 和一个事件：

- `run_started`
- `step_started`
- `log`，包含 `stdout`、`stderr` 或 `system`
- `upload_progress`，包含已发送和总字节数
- `step_finished`
- `run_finished`

只以 `run_finished` 的 `status` 判断最终成功、失败、取消或已回滚。

## 固定数据结构

- `Project`：`id`、`name`、`root`、`environments[]`、`pipelines[]`。
- `Environment`：`id`、`name`、`kind`、`host`、`port`、`username`、`credential_id`。`kind` 为 `development`、`staging` 或 `production`。
- `Pipeline`：`id`、`name`、`environment_id`、两个默认超时、`steps[]`、`rollback_steps[]`、可空 `git`；Git 引用来源为 `local` 或 `origin`。
- `ArtifactRecord`：`id`、绝对 `path`、`size`、`sha256`、`modified_at`。
- `UploadRecord`：`step_id`、`artifact_id`、`remote_temp`、`remote_final`、可空 `backup`、`sha256`。
- `RunRecord`：`id`、`plan_id`、项目/流水线标识和名称、`environment`、开始/结束时间、`status`、`artifacts`、`uploads`、`steps`、`rollback_steps`、可空 `git_snapshot`、可空 `error`。
- 运行状态固定为 `running`、`success`、`failed`、`cancelled`、`rolled_back`。

步骤的 `type` 和关键字段：

- `local_command`：`shell`、`command`、`args`、`cwd`、`env`、`timeout_secs`。
- `artifact`：`pattern`、`excludes`。
- `upload`：`artifact_id`、`remote_path`、`mode`、`timeout_secs`；`mode` 为 `temp_only` 或 `atomic_replace`。
- `remote_command`：`command`、`timeout_secs`。
- `remote_log_check`：`path`、`success_marker`、`attempts`、`timeout_secs`、`interval_secs`；仅检查重启前记录的字节偏移之后新增的日志。
- `http_check`：`url`、`expected_status`、`body_contains`、`attempts`、`timeout_secs`、`interval_secs`。

命令响应的 `data`：

- `project list`：`Project[]`。
- `config export`、`config apply`：完整 `AppConfig`。
- `config prepare`：变更计划，包含 `id`、`approval_code`、时间、`base_revision`、完整 `candidate` 和 `diff`。`diff.changes[]` 含 `operation`、`path`、`before`、`after`。
- `pipeline validate`：`{"valid":true}`。
- `credential status`：`credential_id`、`exists`。
- `host inspect|trust`：`host`、`port`、完整 `fingerprint`、`trusted`。
- `git inspect`：`detected`、仓库/项目路径、当前分支、`dirty_files`、可选 `references` 和流水线 `defaults`。
- `run prepare`：发布计划，包含 `id`、`approval_code`、时间、`config_revision`、`project_snapshot_sha256`、完整项目/环境/流水线快照、`prepared_steps`、按 ID 索引的 `artifacts` 和可空 `git_snapshot`。
- `run status`、`history show`：`RunRecord`；`history list`：`RunRecord[]`。
- `rollback prepare`：回滚计划，包含 `id`、`approval_code`、时间、`source_run_id`、环境、回滚步骤和 `targets[]`；每个目标含 `remote_final` 与 `backup`。

JSONL 事件字段：

- `run_started`：`schema_version`、`run_id`、`plan_id`。
- `step_started`：`schema_version`、`step_id`、`name`。
- `log`：`schema_version`、`step_id`、`stream`、`message`；`stream` 为 `stdout`、`stderr`、`system`。
- `upload_progress`：`schema_version`、`step_id`、`sent_bytes`、`total_bytes`；字节数单调递增且最终相等。
- `step_finished`：`schema_version`、`step_id`、`status`、可空 `exit_code`、可空 `message`。
- `run_finished`：`schema_version`、`run_id`、`status`、可空 `error`。

执行失败时，stdout 仍以 `run_finished` 结束；stderr 另有 `ok=false` 错误封装，进程返回对应非零退出码。

## 命令

以下示例中的 `scripts\invoke-local-deploy.ps1` 在 Windows PowerShell 执行策略受限时，使用 `powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\invoke-local-deploy.ps1` 调用。

```powershell
scripts\invoke-local-deploy.ps1 project list --format json
scripts\invoke-local-deploy.ps1 config export --project <project-id> --format json
scripts\invoke-local-deploy.ps1 config prepare --input <candidate.toml> --format json
scripts\invoke-local-deploy.ps1 config apply --change-id <uuid> --approval-code LD-XXXXXXXX

scripts\invoke-local-deploy.ps1 pipeline validate --project <id> --pipeline <id> --environment <id>
scripts\invoke-local-deploy.ps1 credential status --credential-id <id>
scripts\invoke-local-deploy.ps1 host inspect --project <id> --environment <id>
scripts\invoke-local-deploy.ps1 host trust --project <id> --environment <id> --fingerprint SHA256:...

scripts\invoke-local-deploy.ps1 git inspect --project <id> --pipeline <id> --refresh
scripts\invoke-local-deploy.ps1 run prepare --project <id> --pipeline <id> --environment <id> --git-target origin:main --git-merge origin:integration
scripts\invoke-local-deploy.ps1 run prepare --project <id> --pipeline <id> --environment <id> --git-target local:dev_local --git-no-merge
scripts\invoke-local-deploy.ps1 run execute --plan-id <uuid> --approval-code LD-XXXXXXXX --format jsonl
scripts\invoke-local-deploy.ps1 run status --run-id <uuid>
scripts\invoke-local-deploy.ps1 history list --project <id>
scripts\invoke-local-deploy.ps1 history show --run-id <uuid>

scripts\invoke-local-deploy.ps1 rollback prepare --run-id <uuid>
scripts\invoke-local-deploy.ps1 rollback execute --plan-id <uuid> --approval-code LD-XXXXXXXX --format jsonl
```

`config export --project` 校验项目 ID，但输出完整配置，避免候选配置意外删除其他项目。

## 二阶段授权

`config prepare`、`run prepare` 和 `rollback prepare` 返回 UUID、`LD-XXXXXXXX` 确认码及 15 分钟过期时间。确认码只绑定对应快照、只能使用一次。执行前工具重新检查配置修订号和产物 SHA-256。

Agent 必须先把具体计划完整展示给用户，再取得针对该 ID 和确认码的明确授权。禁止从工具输出中读取确认码后自行决定执行。

## 退出码

| 代码 | 含义 |
|---:|---|
| 0 | 成功 |
| 2 | 参数、配置或校验错误 |
| 3 | 确认码、计划过期、计划已使用或快照变化 |
| 4 | 本地构建或产物解析失败 |
| 5 | 凭据、SSH、认证或主机指纹失败 |
| 6 | SFTP、远端哈希或原子替换失败 |
| 7 | 远程命令失败 |
| 8 | HTTP 健康检查失败 |
| 9 | 回滚准备或执行失败 |
| 10 | 用户取消 |
| 11 | Git 检查、分支选择、fetch、临时合并或冲突 |

## 凭据规则

CLI 仅提供 `credential status`。不得把密码写进候选配置、命令参数、环境变量、日志或聊天。凭据缺失时让用户本人打开 TUI 保存。

## 典型故障处理

- `approval_error`：重新生成计划并再次确认。
- `local_error`：报告命令退出码和构建日志；不要跳过测试或修改构建命令，除非用户授权。
- `ssh_error`：区分缺少凭据、认证失败、未知主机和指纹变化；指纹变化必须停止。
- `upload_error`：正式文件在激活前保持不变；报告临时路径和哈希结果。
- `git_selection_required`：展示 `git inspect` 结果并让用户明确选择目标和合并分支。
- `git_conflict`：报告 `details.conflicted_paths`；临时 worktree 已清理，不自动解决或 push。
- `remote_error` 或 `health_error`：报告已激活文件与备份路径、日志成功标记证据，不自动回滚。
- `rollback_error`：如实报告当前产物和失败阶段，不宣称恢复成功。
