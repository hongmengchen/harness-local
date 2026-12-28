mod config;
mod hd_service;
mod mcp;
mod process;
mod registry;
mod win_proc;

use config::{load_config, resolve_config_path, strip_win_prefix};
use process::{
    adopt_service, build_env_status, cleanup_stale_leases, list_all, read_log_tail, start_env,
    stop_env, stop_pid, StartOptions,
};
use registry::{data_dir, RegistryStore};
use serde_json::{json, Value};
use std::{env, path::Path};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("{}", usage());
        std::process::exit(1);
    }
    let json_flag = args.iter().any(|a| a == "--json");
    let args: Vec<String> = args.into_iter().filter(|a| a != "--json").collect();
    match args.first().map(String::as_str) {
        Some("--version") | Some("-V") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
        }
        Some("--help") | Some("-h") | Some("help") => {
            println!("{}", usage());
        }
        Some("hd-service") => std::process::exit(hd_service::run_stdio()),
        Some("mcp") => std::process::exit(mcp::run_stdio()),
        Some(cmd) => match run_cli(cmd, &args[1..]) {
            Ok(value) => {
                if json_flag {
                    println!("{}", serde_json::to_string(&value).unwrap_or_else(|_| "{}".into()));
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into())
                    );
                }
            }
            Err(err) => {
                if json_flag {
                    eprintln!("{}", json!({ "error": err }));
                } else {
                    eprintln!("{err}");
                }
                std::process::exit(1);
            }
        },
        None => {
            eprintln!("{}", usage());
            std::process::exit(1);
        }
    }
}

fn run_cli(cmd: &str, args: &[String]) -> Result<Value, String> {
    let dir = data_dir();
    match cmd {
        "list" => Ok(list_all(&dir)),
        "register" => {
            let input = args.first().ok_or("用法：harness-local register <hd.yaml|dir>")?;
            let path = resolve_config_path(input)?;
            let (cfg, ws) = load_config(&path)?;
            let mut store = RegistryStore::load(&dir);
            let env = store.upsert_env(&path, &ws, &cfg);
            store.save(&dir)?;
            Ok(build_env_status(&store, &env))
        }
        "validate" => {
            let input = args.first().ok_or("用法：harness-local validate <hd.yaml|dir>")?;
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
        "up" => {
            let id = args.first().ok_or("用法：harness-local up <envId> [service] [--new-port|--port <p>]")?;
            let (svc, opts) = parse_start_args(&args[1..])?;
            start_env(&dir, id, svc, opts)
        }
        "down" => {
            let id = args.first().ok_or("用法：harness-local down <envId> [service]")?;
            let svc = args.get(1).map(String::as_str);
            stop_env(&dir, id, svc)
        }
        "restart" => {
            let id = args.first().ok_or("用法：harness-local restart <envId> [service] [--new-port|--port <p>]")?;
            let (svc, opts) = parse_start_args(&args[1..])?;
            let _ = stop_env(&dir, id, svc);
            start_env(&dir, id, svc, opts)
        }
        "adopt" => {
            let id = args.first().ok_or("用法：harness-local adopt <envId> <service> [--pid <pid>] [--port <p>] [--target <t>] [--upstream <url>]")?;
            let svc = args.get(1).ok_or("缺少 service 名称")?;
            let (pid, port, target, upstream) = parse_adopt_args(&args[2..])?;
            adopt_service(&dir, id, svc, pid, port, target, upstream)
        }
        "stop-pid" => {
            let pid = args
                .first()
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or("用法：harness-local stop-pid <pid>")?;
            stop_pid(pid)
        }
        "status" => {
            let id = args.first().ok_or("用法：harness-local status <envId>")?;
            let store = RegistryStore::load(&dir);
            let env = store
                .envs
                .get(id)
                .ok_or_else(|| format!("未找到环境：{id}"))?;
            Ok(build_env_status(&store, env))
        }
        "logs" => {
            let id = args.first().ok_or("用法：harness-local logs <envId> <service> [tail]")?;
            let svc = args.get(1).ok_or("用法：harness-local logs <envId> <service> [tail]")?;
            let tail = args
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(200);
            let store = RegistryStore::load(&dir);
            let env = store
                .envs
                .get(id)
                .ok_or_else(|| format!("未找到环境：{id}"))?;
            let logs = env
                .leases
                .get(svc)
                .and_then(|l| l.log_path.as_deref())
                .map(|p| read_log_tail(Path::new(p), tail))
                .unwrap_or_default();
            Ok(json!({ "id": id, "service": svc, "logs": logs }))
        }
        "cleanup-stale" => cleanup_stale_leases(&dir),
        _ => Err(usage()),
    }
}

fn parse_start_args(args: &[String]) -> Result<(Option<&str>, StartOptions), String> {
    let mut svc: Option<&str> = None;
    let mut opts = StartOptions::default();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--new-port" => opts.new_port = true,
            "--port" => {
                let p = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .ok_or("--port 需要 1-65535 的整数")?;
                opts.port = Some(p);
                i += 1;
            }
            "--target" => {
                let t = args.get(i + 1).ok_or("--target 需要参数")?;
                opts.target = Some(t.clone());
                i += 1;
            }
            "--upstream" => {
                let u = args.get(i + 1).ok_or("--upstream 需要 URL")?;
                opts.upstream = Some(u.clone());
                i += 1;
            }
            "--env" => {
                let pair = args.get(i + 1).ok_or("--env 需要 KEY=VALUE")?;
                let (k, v) = pair
                    .split_once('=')
                    .ok_or("--env 参数格式应为 KEY=VALUE")?;
                opts.env.insert(k.to_string(), v.to_string());
                i += 1;
            }
            other if svc.is_none() && !other.starts_with('-') => svc = Some(other),
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }
    Ok((svc, opts))
}

fn parse_adopt_args(
    args: &[String],
) -> Result<(Option<u32>, Option<u16>, Option<String>, Option<String>), String> {
    let mut pid = None;
    let mut port = None;
    let mut target = None;
    let mut upstream = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--pid" => {
                pid = Some(
                    args.get(i + 1)
                        .and_then(|s| s.parse::<u32>().ok())
                        .ok_or("--pid 需要正整数")?,
                );
                i += 1;
            }
            "--port" => {
                port = Some(
                    args.get(i + 1)
                        .and_then(|s| s.parse::<u16>().ok())
                        .ok_or("--port 需要 1-65535 的整数")?,
                );
                i += 1;
            }
            "--target" => {
                target = Some(args.get(i + 1).ok_or("--target 需要参数")?.clone());
                i += 1;
            }
            "--upstream" => {
                upstream = Some(args.get(i + 1).ok_or("--upstream 需要 URL")?.clone());
                i += 1;
            }
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }
    Ok((pid, port, target, upstream))
}

fn usage() -> String {
    "harness-local — 本地多工作区开发环境管理工具（GUI / CLI / MCP）\n\
     用法：\n\
       harness-local mcp                                启动本地 MCP Server（stdio JSON-RPC 2.0）\n\
       harness-local hd-service                         启动 Harness Desk v2 服务\n\
       harness-local [--json] list                      查看本机所有已登记环境与服务状态\n\
       harness-local [--json] register <hd.yaml|dir>    登记或刷新工作区环境\n\
       harness-local [--json] validate <hd.yaml|dir>    校验环境配置\n\
       harness-local [--json] up <envId> [service] [--new-port|--port <p>] [--target <t>] [--upstream <url>] [--env K=V]\n\
       harness-local [--json] down <envId> [service]    停止整个环境或单个服务\n\
       harness-local [--json] restart <envId> [service] [--new-port|--port <p>] [--target <t>] [--upstream <url>] [--env K=V]\n\
       harness-local [--json] adopt <envId> <service> [--pid <pid>] [--port <p>] [--target <t>] [--upstream <url>]\n\
       harness-local [--json] stop-pid <pid>            停止指定外部/后台进程树\n\
       harness-local [--json] status <envId>            查看单个环境实时状态\n\
       harness-local [--json] logs <envId> <service> [n] 查看脱敏日志尾部\n\
       harness-local [--json] cleanup-stale             清理已退出的异常租约"
        .into()
}
