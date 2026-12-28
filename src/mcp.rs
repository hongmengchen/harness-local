use crate::{
    config::{load_config, resolve_config_path, strip_win_prefix},
    process::{
        adopt_service, build_env_status, cleanup_stale_leases, list_all, read_log_tail, start_env,
        stop_env, stop_pid, StartOptions,
    },
    registry::{data_dir, RegistryStore},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::Path;

fn parse_start_opts(args: &Value) -> StartOptions {
    let mut env_map = BTreeMap::new();
    if let Some(m) = args.get("env").and_then(Value::as_object) {
        for (k, v) in m {
            if let Some(s) = v.as_str() {
                env_map.insert(k.clone(), s.to_string());
            }
        }
    }
    StartOptions {
        new_port: args.get("newPort").and_then(Value::as_bool).unwrap_or(false),
        port: args.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()),
        target: args.get("target").and_then(Value::as_str).map(String::from),
        upstream: args.get("upstream").and_then(Value::as_str).map(String::from),
        env: env_map,
    }
}

const PROTOCOL_VERSION: &str = "2024-11-05";

fn tool_definitions() -> Value {
    json!([
        {
            "name": "env_list",
            "description": "List all registered local development environments across repos and worktrees with live service states, ports, and URLs. Always call this before starting an environment to avoid duplicate launches.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "env_register",
            "description": "Register or refresh a local environment from an hd.yaml / hd.json path or a project/worktree directory containing one.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "configPath": { "type": "string", "description": "Path to hd.yaml, hd.json, or project directory" }
                },
                "required": ["configPath"]
            }
        },
        {
            "name": "env_validate",
            "description": "Validate an hd.yaml / hd.json configuration file and report errors or dependency order.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "configPath": { "type": "string", "description": "Path to hd.yaml, hd.json, or project directory" }
                },
                "required": ["configPath"]
            }
        },
        {
            "name": "env_up",
            "description": "Start a registered local environment (all services in dependsOn order) or a single service. Supports newPort/port, target (local/canary/staging/prod/remote), upstream URL, and runtime env overrides.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Environment ID from env_list or env_register" },
                    "service": { "type": "string", "description": "Optional single service name" },
                    "newPort": { "type": "boolean", "description": "Allocate a fresh unoccupied port (IPv4+IPv6 checked) when launching" },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "Explicit port override for this service" },
                    "target": { "type": "string", "description": "Environment target label: local, canary, staging, prod, or remote" },
                    "upstream": { "type": "string", "description": "Upstream backend/proxy URL this service talks to" },
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Runtime environment variable overrides (not persisted in registry)" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "env_down",
            "description": "Stop a running environment or a single service (kills full process tree).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "service": { "type": "string" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "env_restart",
            "description": "Restart a running environment or a single service.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "service": { "type": "string" },
                    "newPort": { "type": "boolean" },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "target": { "type": "string" },
                    "upstream": { "type": "string" },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } }
                },
                "required": ["id"]
            }
        },
        {
            "name": "env_adopt",
            "description": "Adopt an already-running workspace process into a registered service lease without restarting it, optionally recording target (local/canary/staging/prod/remote) and upstream URL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "service": { "type": "string" },
                    "pid": { "type": "integer", "minimum": 5 },
                    "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "target": { "type": "string" },
                    "upstream": { "type": "string" }
                },
                "required": ["id", "service"]
            }
        },
        {
            "name": "env_stop_pid",
            "description": "Stop a discovered external/background process tree by PID (from env_list externalPid or backgroundProcesses).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pid": { "type": "integer", "minimum": 5 }
                },
                "required": ["pid"]
            }
        },
        {
            "name": "env_status",
            "description": "Get live status, health probe result, URL, PID, and leased port for one environment.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"]
            }
        },
        {
            "name": "env_logs",
            "description": "Read bounded, redacted tail logs for a service inside an environment.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "service": { "type": "string" },
                    "tail": { "type": "integer", "minimum": 1, "maximum": 1000, "default": 200 }
                },
                "required": ["id", "service"]
            }
        },
        {
            "name": "env_cleanup_stale",
            "description": "Clear stale/crashed leases whose processes have already exited.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "env_unregister",
            "description": "Stop (by default) and remove a registered environment and its leased ports from the local registry.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Environment ID to remove" },
                    "stop": { "type": "boolean", "default": true }
                },
                "required": ["id"]
            }
        }
    ])
}

fn call_tool(dir: &Path, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "env_list" => Ok(list_all(dir)),
        "env_register" => {
            let input = args
                .get("configPath")
                .and_then(Value::as_str)
                .ok_or("缺少 configPath")?;
            let path = resolve_config_path(input)?;
            let (cfg, ws) = load_config(&path)?;
            let mut store = RegistryStore::load(dir);
            let env = store.upsert_env(&path, &ws, &cfg);
            store.save(dir)?;
            Ok(build_env_status(&store, &env))
        }
        "env_validate" => {
            let input = args
                .get("configPath")
                .and_then(Value::as_str)
                .ok_or("缺少 configPath")?;
            let path = resolve_config_path(input)?;
            let (cfg, ws) = load_config(&path)?;
            Ok(json!({
                "ok": true,
                "configPath": strip_win_prefix(&path),
                "workspaceDir": strip_win_prefix(&ws),
                "name": cfg.name,
                "services": cfg.services,
            }))
        }
        "env_up" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let svc = args.get("service").and_then(Value::as_str);
            start_env(dir, id, svc, parse_start_opts(args))
        }
        "env_down" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let svc = args.get("service").and_then(Value::as_str);
            stop_env(dir, id, svc)
        }
        "env_restart" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let svc = args.get("service").and_then(Value::as_str);
            let opts = parse_start_opts(args);
            let _ = stop_env(dir, id, svc);
            start_env(dir, id, svc, opts)
        }
        "env_adopt" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let svc = args.get("service").and_then(Value::as_str).ok_or("缺少 service")?;
            let pid = args.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
            let port = args.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
            let target = args.get("target").and_then(Value::as_str).map(String::from);
            let upstream = args.get("upstream").and_then(Value::as_str).map(String::from);
            adopt_service(dir, id, svc, pid, port, target, upstream)
        }
        "env_stop_pid" => {
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok())
                .ok_or("缺少有效的 pid")?;
            stop_pid(pid)
        }
        "env_status" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let store = RegistryStore::load(dir);
            let env = store
                .envs
                .get(id)
                .ok_or_else(|| format!("未找到环境：{id}"))?;
            Ok(build_env_status(&store, env))
        }
        "env_logs" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let svc = args
                .get("service")
                .and_then(Value::as_str)
                .ok_or("缺少 service")?;
            let tail = args
                .get("tail")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(200);
            let store = RegistryStore::load(dir);
            let env = store
                .envs
                .get(id)
                .ok_or_else(|| format!("未找到环境：{id}"))?;
            let log = env
                .leases
                .get(svc)
                .and_then(|l| l.log_path.as_deref())
                .map(|p| read_log_tail(Path::new(p), tail))
                .unwrap_or_default();
            Ok(json!({ "id": id, "service": svc, "logs": log }))
        }
        "env_cleanup_stale" => cleanup_stale_leases(dir),
        "env_unregister" => {
            let id = args.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let stop = args.get("stop").and_then(Value::as_bool).unwrap_or(true);
            if stop {
                let _ = stop_env(dir, id, None);
            }
            let mut store = RegistryStore::load(dir);
            store.envs.remove(id);
            store.release_env_ports(id);
            store.save(dir)?;
            Ok(json!({ "ok": true, "id": id }))
        }
        _ => Err(format!("未知工具：{name}")),
    }
}

pub fn run_stdio() -> i32 {
    let dir = data_dir();
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications have no id and expect no response.
        if id.is_none() || method.starts_with("notifications/") {
            continue;
        }

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "harness-local",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match call_tool(&dir, name, &arguments) {
                    Ok(value) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&value).unwrap_or_default()
                            }],
                            "isError": false
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": err }],
                            "isError": true
                        }
                    }),
                }
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        if let Ok(encoded) = serde_json::to_string(&response) {
            let _ = writeln!(stdout, "{encoded}");
            let _ = stdout.flush();
        }
    }
    0
}
