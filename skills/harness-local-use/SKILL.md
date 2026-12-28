---
name: harness-local-use
description: 使用 harness-local MCP 或 CLI 统一登记、查询、启停与排查本机多工作区开发环境（前/后端、数据库、Worker）。启动本地服务前优先查询避免重复启动和端口冲突。
---

# harness-local 使用指引

1. **先查后启**：启动任何本地服务前，先调用 MCP `env_list`（或 `harness-local --json list`）确认当前工作区是否已登记或已在运行。
2. **首次登记**：若工作区尚未登记，编写/确认根目录 `hd.yaml`，调用 `env_register({ configPath })` 登记到本机环境账本。
3. **按需开关**：使用 `env_up` / `env_down` / `env_restart` 管理整个环境或单个服务（如仅重启 `api`）。
4. **排查问题**：优先调用 `env_status` 与 `env_logs` 查看健康状态、分配端口与脱敏日志，而不是盲目重启进程。
5. **交还用户验证**：环境就绪后直接告诉用户访问 URL 与服务列表，让用户可在 Harness Desk「本地环境」视图中一键打开或开关。
