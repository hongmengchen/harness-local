use crate::{
    config::{load_config, resolve_config_path, strip_win_prefix},
    process::{
        adopt_service, build_env_status, cleanup_stale_leases, list_all, open_folder, open_url,
        read_log_tail, start_env, stop_env, stop_pid, StartOptions,
    },
    registry::{data_dir, sync_stable_binary, RegistryStore},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env,
    io::{self, BufRead, Write},
    path::Path,
};

fn parse_start_opts(obj: &Value) -> StartOptions {
    let mut env_map = BTreeMap::new();
    if let Some(m) = obj.get("env").and_then(Value::as_object) {
        for (k, v) in m {
            if let Some(s) = v.as_str() {
                env_map.insert(k.clone(), s.to_string());
            }
        }
    }
    StartOptions {
        new_port: obj.get("newPort").and_then(Value::as_bool).unwrap_or(false),
        port: obj.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()),
        target: obj.get("target").and_then(Value::as_str).map(String::from),
        upstream: obj.get("upstream").and_then(Value::as_str).map(String::from),
        env: env_map,
    }
}

fn arg_val<'a>(args: &'a [Value], idx: usize) -> Option<&'a Value> {
    args.get(idx)
}

fn handle(dir: &Path, method: &str, args: &[Value]) -> Result<Value, String> {
    match method {
        "list" => Ok(list_all(dir)),
        "register" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let input = obj
                .get("configPath")
                .or_else(|| obj.get("dir"))
                .and_then(Value::as_str)
                .ok_or("缺少 configPath 或目录路径")?;
            let path = resolve_config_path(input)?;
            let (cfg, ws) = load_config(&path)?;
            let mut store = RegistryStore::load(dir);
            let env = store.upsert_env(&path, &ws, &cfg);
            store.save(dir)?;
            Ok(build_env_status(&store, &env))
        }
        "unregister" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let id = obj.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let stop = obj.get("stop").and_then(Value::as_bool).unwrap_or(true);
            if stop {
                let _ = stop_env(dir, id, None);
            }
            let mut store = RegistryStore::load(dir);
            store.envs.remove(id);
            store.release_env_ports(id);
            store.save(dir)?;
            Ok(json!({ "ok": true, "id": id }))
        }
        "validate" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let input = obj
                .get("configPath")
                .and_then(Value::as_str)
                .ok_or("缺少 configPath")?;
            let path = resolve_config_path(input)?;
            let (cfg, ws) = load_config(&path)?;
            Ok(json!({
                "ok": true,
                "name": cfg.name,
                "configPath": strip_win_prefix(&path),
                "workspaceDir": strip_win_prefix(&ws),
                "services": cfg.services,
            }))
        }
        "start" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let id = obj.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let service = obj.get("service").and_then(Value::as_str);
            start_env(dir, id, service, parse_start_opts(obj))
        }
        "stop" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let id = obj.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let service = obj.get("service").and_then(Value::as_str);
            stop_env(dir, id, service)
        }
        "restart" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let id = obj.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let service = obj.get("service").and_then(Value::as_str);
            let opts = parse_start_opts(obj);
            let _ = stop_env(dir, id, service);
            start_env(dir, id, service, opts)
        }
        "adopt" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let id = obj.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let service = obj.get("service").and_then(Value::as_str).ok_or("缺少 service")?;
            let pid = obj.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
            let port = obj.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok());
            let target = obj.get("target").and_then(Value::as_str).map(String::from);
            let upstream = obj.get("upstream").and_then(Value::as_str).map(String::from);
            adopt_service(dir, id, service, pid, port, target, upstream)
        }
        "stopPid" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let pid = obj
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok())
                .ok_or("缺少有效的 pid")?;
            stop_pid(pid)
        }
        "logs" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let id = obj.get("id").and_then(Value::as_str).ok_or("缺少 id")?;
            let service = obj
                .get("service")
                .and_then(Value::as_str)
                .ok_or("缺少 service")?;
            let tail = obj
                .get("tail")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(200);
            let store = RegistryStore::load(dir);
            let env = store
                .envs
                .get(id)
                .ok_or_else(|| format!("未找到环境：{id}"))?;
            let logs = env
                .leases
                .get(service)
                .and_then(|l| l.log_path.as_deref())
                .map(|p| read_log_tail(Path::new(p), tail))
                .unwrap_or_default();
            Ok(json!({ "id": id, "service": service, "logs": logs }))
        }
        "openUrl" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let url = obj.get("url").and_then(Value::as_str).ok_or("缺少 url")?;
            open_url(url)?;
            Ok(json!({ "ok": true }))
        }
        "openFolder" => {
            let obj = arg_val(args, 0).ok_or("缺少参数")?;
            let path = obj.get("path").and_then(Value::as_str).ok_or("缺少 path")?;
            let target = obj.get("target").and_then(Value::as_str).unwrap_or("files");
            open_folder(path, target)?;
            Ok(json!({ "ok": true }))
        }
        "mcpInfo" => {
            let active = env::current_exe()
                .map(|p| strip_win_prefix(&p))
                .unwrap_or_else(|_| "harness-local".into());
            let stable = strip_win_prefix(&sync_stable_binary(dir));
            let snippet = json!({
                "mcpServers": {
                    "harness-local": {
                        "command": stable,
                        "args": ["mcp"]
                    }
                }
            });
            Ok(json!({
                "version": env!("CARGO_PKG_VERSION"),
                "command": stable,
                "activeBinary": active,
                "args": ["mcp"],
                "dataDir": strip_win_prefix(dir),
                "configJson": serde_json::to_string_pretty(&snippet).unwrap_or_default(),
            }))
        }
        "cleanupStale" => cleanup_stale_leases(dir),
        _ => Err(format!("不支持的方法：{method}")),
    }
}

pub fn run_stdio() -> i32 {
    let dir = data_dir();
    let _ = sync_stable_binary(&dir);
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            let _ = writeln!(stdout, "{}", json!({"protocol": 2, "error": "请求 JSON 无效"}));
            let _ = stdout.flush();
            continue;
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        if req.get("protocol").and_then(Value::as_u64) != Some(2) {
            let _ = writeln!(
                stdout,
                "{}",
                json!({"protocol": 2, "id": id, "error": "不支持的协议版本"})
            );
            let _ = stdout.flush();
            continue;
        }
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "$hello" {
            let _ = writeln!(
                stdout,
                "{}",
                json!({"protocol": 2, "id": id, "value": {"protocol": 2, "id": "harness-local"}})
            );
            let _ = stdout.flush();
            continue;
        }
        let args = req
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let resp = match handle(&dir, method, &args) {
            Ok(value) => json!({"protocol": 2, "id": id, "value": value}),
            Err(error) => json!({"protocol": 2, "id": id, "error": error}),
        };
        if let Ok(encoded) = serde_json::to_string(&resp) {
            let _ = writeln!(stdout, "{encoded}");
            let _ = stdout.flush();
        }
    }
    0
}
