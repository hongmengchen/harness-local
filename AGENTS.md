# AGENTS.md

## 隐私与脱敏要求

- 本仓库为公开开源项目。**禁止**在源码、UI 占位符、默认配置、注释、测试样例、文档或提交信息中写入任何真实公司域名、内部地址、账号 ID、真实用户名、Token 或本机路径。
- 占位符统一使用通用示例：`https://example.com`、`C:\projects\my-app`、`your-username`。
- 提交前运行脱敏扫描与预检：

  ```powershell
  node ..\harness-core\v2\privacy-scan.cjs .
  ```

## 插件契约（HD v2）

- 前端 `window.desk.invoke('x')` 调用的每个方法，必须同时出现在 `v2/plugin.json` 的 `methods`，并在 `src/hd_service.rs` 有真实实现。
- 插件 GUI 运行在 `sandbox="allow-scripts allow-same-origin"` 的 iframe 中（无 `allow-forms`）：**禁止** `<form>` / `type="submit"`，统一用 `type="button"` + `onClick`（输入框配合 `Enter`）。
- 修改 `Cargo.toml` 后必须提交同步的 `Cargo.lock`。

## 安全边界

- 所有 `openUrl` 仅允许 `http://` / `https://` 且拒绝控制字符。
- 所有 `env_logs` 输出必须经过敏感凭据脱敏并限制行数上限。
- 服务停止必须按进程树终止，避免残留占用端口的子进程。
