# Harness Local

统一的本地多工作区开发环境管理工具，为多 Harness / 多 Agent 会话 / 多 Git worktree 并行开发提供：

- **统一视图（Harness Desk v2 插件）**：在一个界面下按 `仓库 / worktree` 查看本机所有前/后端、数据库、Worker 服务状态，一键开关整个环境或单个服务，点击打开验证 URL、目录或终端，查看已脱敏日志。
- **本地 MCP Server（`harness-local mcp`）**：通过标准 JSON-RPC 2.0（stdio）让 Claude Code、Codex、Antigravity 等 Agent 直接登记、查询、启停与排查环境，避免重复启动浪费 token 与端口冲突。
- **CLI（`harness-local`）**：脚本与人工调试共用同一套核心与状态账本。
- **自动端口租约账本**：多个 worktree 并行运行时自动避让冲突端口，并持久化分配记录到 `%LOCALAPPDATA%\hmck\v2\local-environments\registry.json`。

## `hd.yaml` 配置示例

在项目或 worktree 根目录创建 `hd.yaml`（也支持 `hd.yml` / `hd.json`）：

```yaml
schemaVersion: 1
name: my-app
workspace: .
services:
  - name: db
    kind: db
    cmd: docker compose up db
    port: 5432
    autoPort: false
    health: tcp

  - name: api
    kind: backend
    cmd: go run ./cmd/server
    cwd: backend
    port: 8080
    portEnv: PORT
    health: http://127.0.0.1:${PORT}/health
    dependsOn: [db]

  - name: web
    kind: frontend
    cmd: npm run dev -- --port ${PORT}
    cwd: frontend
    port: 5173
    portEnv: PORT
    url: http://127.0.0.1:${PORT}
    health: http://127.0.0.1:${PORT}
    dependsOn: [api]
```

## MCP 接入配置

```json
{
  "mcpServers": {
    "harness-local": {
      "command": "harness-local.exe",
      "args": ["mcp"]
    }
  }
}
```

### MCP 工具列表

- `env_list`：查看本机全部环境与服务实时状态（启动前应先调用，避免重复启动）
- `env_register`：通过 `hd.yaml` / 目录路径登记或刷新工作区环境
- `env_validate`：校验配置与依赖拓扑
- `env_up` / `env_down` / `env_restart`：按环境或单个服务开关/重启（按进程树终止）
- `env_status`：查看单个环境详细状态、URL、PID 与端口租约
- `env_logs`：读取脱敏日志尾部（默认 200 行，上限 1000 行）
- `env_cleanup_stale`：清理已退出的异常/过期租约

## 构建与测试

```powershell
cargo test --locked
cargo build --release --locked
```

## 许可

MIT License
