## Harness Local 0.1.0 首发

- 统一的本地多工作区开发环境管理工具，支持 HD v2 插件面板、CLI 与本地 MCP Server（`harness-local.exe mcp`）。
- 支持 `hd.yaml` / `hd.yml` / `hd.json`（`schemaVersion: 1`）解析校验、依赖拓扑排序与 `${PORT}` 端口自动分配租约。
- 支持按环境或单个服务（前端 / 后端 / 数据库 / Worker）一键启停、重启、TCP/HTTP 健康探测、按进程树终止与脱敏日志查看。
- MCP 工具集：`env_list`、`env_register`、`env_validate`、`env_up`、`env_down`、`env_restart`、`env_status`、`env_logs`、`env_cleanup_stale`。
