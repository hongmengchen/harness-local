---
name: harness-local-use
description: 使用 harness-local MCP 或 CLI 统一登记、查询、启停与排查本机多工作区开发环境（前/后端、数据库、Worker）。启动本地服务前优先查询避免重复启动和端口冲突。
---

# harness-local 使用指引

1. **先查后启**：启动任何本地服务前，先调用 MCP `env_list`（或 `harness-local --json list`）确认当前工作区是否已登记或已在运行，避免重复启动和端口冲突。
2. **登记工作区**：若工作区尚未登记，编写/确认根目录 `hd.yaml`（可声明 `target`: `local`/`canary`/`staging`/`prod`/`remote` 与 `upstream` 上游地址），调用 `env_register({ configPath })` 登记到本机环境账本。
3. **优先“自启 + 登记纳管”，保留 Agent 自身后台任务管理能力**：
   - 开发/验证期间，Agent **继续用自己的终端或后台任务机制**启动和重启前后端服务（不要强行改由 `harness-local` 代启而丢失后台任务管理能力）。
   - 服务就绪后，调用 `env_adopt({ id, service, pid, port, target, upstream })` 将该进程登记纳管到对应服务（如标注前端连接 `local` 还是 `canary`/`prod` 线上后端），Harness Desk「本地环境」会立即显示为「运行中」+ 环境徽标。
4. **用户自用 / 按需开关**：当用户想不唤醒 Agent 直接开启/关闭/重启某工作区环境时，可在 Harness Desk 界面点击「启动 / 换端口启动 / 停止 / 重启 / 终端」，或由 Agent 在无后台任务依赖时按需调用 `env_up` / `env_down` / `env_restart`。
5. **排查问题**：优先调用 `env_status` 与 `env_logs` 查看健康状态、端口、上游环境与脱敏日志，而不是盲目重启进程。
6. **交还用户验证**：环境就绪并纳管后，告诉用户访问 URL、连接的上游环境（本地/灰度/线上）与服务列表。
