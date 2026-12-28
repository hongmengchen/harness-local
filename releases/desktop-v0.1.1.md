## Harness Local 0.1.1

- 修复 Windows 上同时设置 `DETACHED_PROCESS | CREATE_NO_WINDOW` 导致子进程 stdout/stderr 日志文件为空的问题（`env_logs` 与 GUI 日志面板现已完整捕获并脱敏输出）。
- 修复 PowerShell 5.1 / 记事本生成的带 UTF-8 BOM 的 `hd.yaml` / `hd.json` 无法解析的问题。
- 修复 `env_validate` 返回路径携带 Windows `\\?\` 前缀的问题。
- MCP Server 新增 `env_unregister` 工具（共 10 个工具），支持 Agent 在清理 worktree 后一并移除环境登记与端口租约。
