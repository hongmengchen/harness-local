use crate::{
    config::{load_config, ordered_services, substitute_port, strip_win_prefix, EnvConfig, ServiceSpec},
    registry::{data_dir, is_port_open, now_ms, RegisteredEnv, RegistryStore, ServiceLease},
    win_proc::{
        self, ancestors_of, match_workspace_processes, owners_for_port,
        process_belongs_to_workspace, snapshot_processes_and_ports, ProcInfo,
    },
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Debug, Default)]
pub struct StartOptions {
    pub new_port: bool,
    pub port: Option<u16>,
    pub target: Option<String>,
    pub upstream: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(target_os = "windows")]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let masked = if [
            "authorization:",
            "private-token:",
            "api_key=",
            "api-key:",
            "password=",
            "passwd=",
            "access_token=",
            "secret=",
            "token=",
        ]
        .iter()
        .any(|k| lower.contains(k))
            || lower.contains("bearer ")
            || line.contains("glpat-")
            || line.contains("ghp_")
            || line.contains("github_pat_")
        {
            redact_line(line)
        } else {
            line.to_string()
        };
        out.push_str(&masked);
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    out
}

fn redact_line(line: &str) -> String {
    // Replace values after common key=/key: patterns while preserving context.
    let mut s = line.to_string();
    for prefix in ["Bearer ", "bearer ", "glpat-", "ghp_", "github_pat_"] {
        if let Some(pos) = s.find(prefix) {
            let start = pos + prefix.len();
            let end = s[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')'))
                .map(|i| start + i)
                .unwrap_or(s.len());
            s.replace_range(start..end, "[redacted]");
        }
    }
    for key in [
        "password=",
        "PASSWORD=",
        "passwd=",
        "token=",
        "TOKEN=",
        "access_token=",
        "secret=",
        "SECRET=",
        "api_key=",
        "API_KEY=",
    ] {
        if let Some(pos) = s.find(key) {
            let start = pos + key.len();
            let end = s[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';'))
                .map(|i| start + i)
                .unwrap_or(s.len());
            s.replace_range(start..end, "[redacted]");
        }
    }
    for header in ["Authorization:", "authorization:", "PRIVATE-TOKEN:", "private-token:"] {
        if let Some(pos) = s.find(header) {
            let start = pos + header.len();
            s.replace_range(start.., " [redacted]");
        }
    }
    s
}

pub fn is_pid_alive(pid: u32) -> bool {
    win_proc::is_pid_alive(pid)
}

pub fn stop_pid(pid: u32) -> Result<Value, String> {
    if pid <= 4 || pid == std::process::id() {
        return Err(format!("拒绝停止受保护的系统或自身进程：{pid}"));
    }
    kill_process_tree(pid)?;
    Ok(json!({ "ok": true, "pid": pid }))
}

fn classify_target_url(url: &str) -> Option<&'static str> {
    let rest = url
        .trim()
        .strip_prefix("http://")
        .or_else(|| url.trim().strip_prefix("https://"))?;
    let authority = rest.split(&['/', '?', '#'][..]).next().unwrap_or(rest);
    let host = if let Some(after) = authority.strip_prefix('[') {
        after.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1" | "0.0.0.0") {
        Some("local")
    } else if host.contains("canary") {
        Some("canary")
    } else if host.contains("staging") || host.contains(".pre.") || host.contains("-pre") || host.contains("uat") {
        Some("staging")
    } else if !host.is_empty() {
        Some("remote")
    } else {
        None
    }
}

fn infer_target_and_upstream(
    spec: &ServiceSpec,
    runtime_env: &BTreeMap<String, String>,
    explicit_target: Option<&str>,
    explicit_upstream: Option<&str>,
) -> (Option<String>, Option<String>) {
    let mut upstream = explicit_upstream
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .or_else(|| spec.upstream.clone().filter(|s| !s.trim().is_empty()));
    if upstream.is_none() {
        for map in [runtime_env, &spec.env] {
            for (k, v) in map {
                let ku = k.to_ascii_uppercase();
                let is_upstream_key = ku.ends_with("_API_PROXY")
                    || ku.ends_with("_API_URL")
                    || ku.ends_with("_BACKEND_URL")
                    || ku.ends_with("_UPSTREAM")
                    || ku == "API_URL"
                    || ku == "PROXY_TARGET";
                if is_upstream_key && (v.starts_with("http://") || v.starts_with("https://")) {
                    upstream = Some(v.trim().to_string());
                    break;
                }
            }
            if upstream.is_some() {
                break;
            }
        }
    }
    let target = explicit_target
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_lowercase())
        .or_else(|| spec.target.clone().filter(|s| !s.trim().is_empty()).map(|s| s.to_ascii_lowercase()))
        .or_else(|| upstream.as_deref().and_then(classify_target_url).map(String::from));
    (target, upstream)
}

fn substitute_port_override(input: &str, preferred: Option<u16>, active: Option<u16>) -> String {
    if input.contains("${PORT}") {
        return substitute_port(input, active);
    }
    if let (Some(old_p), Some(new_p)) = (preferred, active) {
        if old_p != new_p {
            let needle = format!(":{old_p}");
            let mut out = String::with_capacity(input.len());
            let mut rest = input;
            while let Some(pos) = rest.find(&needle) {
                out.push_str(&rest[..pos]);
                let after = &rest[pos + needle.len()..];
                let boundary = after.is_empty()
                    || matches!(after.as_bytes()[0], b'/' | b'?' | b'#' | b' ' | b'"' | b'\'' | b'&');
                if boundary {
                    out.push(':');
                    out.push_str(&new_p.to_string());
                } else {
                    out.push_str(&needle);
                }
                rest = after;
            }
            out.push_str(rest);
            return out;
        }
    }
    input.to_string()
}

pub fn kill_process_tree(pid: u32) -> Result<(), String> {
    if !is_pid_alive(pid) {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        let out = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("无法执行 taskkill：{e}"))?;
        if !out.status.success() && is_pid_alive(pid) {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("停止进程 {pid} 失败：{msg}"));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        Ok(())
    }
}

fn parse_local_http_targets(url: &str) -> Option<(Vec<SocketAddr>, String, String)> {
    let (scheme, rest) = if let Some(r) = url.strip_prefix("http://") {
        ("http", r)
    } else if let Some(r) = url.strip_prefix("https://") {
        ("https", r)
    } else {
        return None;
    };
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let end = after_bracket.find(']')?;
        let h = &after_bracket[..end];
        let tail = &after_bracket[end + 1..];
        let p = match tail.strip_prefix(':') {
            Some(port_str) => port_str.parse::<u16>().ok()?,
            None if tail.is_empty() => default_port,
            None => return None,
        };
        (h, p)
    } else {
        match host_port.rsplit_once(':') {
            Some((h, port_str)) => (h, port_str.parse::<u16>().ok()?),
            None => (host_port, default_port),
        }
    };
    let addrs = match host {
        "localhost" => vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ],
        other => {
            let ip: IpAddr = other.parse().ok()?;
            vec![SocketAddr::new(ip, port)]
        }
    };
    Some((addrs, host_port.to_string(), path.to_string()))
}

/// Lightweight HTTP probe using raw TcpStream (no TLS/external deps needed for localhost).
fn probe_http_local(url: &str) -> bool {
    let Some((addrs, host_port, path)) = parse_local_http_targets(url) else {
        return false;
    };
    use std::io::Write;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    for addr in addrs {
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(400)));
        if stream.write_all(req.as_bytes()).is_err() {
            continue;
        }
        let mut buf = [0u8; 64];
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            continue;
        }
        let line = String::from_utf8_lossy(&buf[..n]);
        let code = line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        if (200..400).contains(&code) {
            return true;
        }
    }
    false
}

fn log_file_path(env_id: &str, service_name: &str) -> PathBuf {
    data_dir().join("logs").join(env_id).join(format!("{service_name}.log"))
}

pub fn read_log_tail(path: &Path, tail_lines: usize) -> String {
    let limit = tail_lines.clamp(1, 1000);
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let read_from = size.saturating_sub(256 * 1024);
    if file.seek(SeekFrom::Start(read_from)).is_err() {
        return String::new();
    }
    let mut raw = Vec::new();
    if file.read_to_end(&mut raw).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&raw);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(limit);
    redact(&lines[start..].join("\n"))
}

fn start_service(
    store: &mut RegistryStore,
    env: &RegisteredEnv,
    workspace_dir: &Path,
    spec: &ServiceSpec,
    opts: &StartOptions,
) -> Result<(ServiceLease, Option<String>), String> {
    if let Some(existing) = env.leases.get(&spec.name) {
        if existing.pid.is_some_and(is_pid_alive) {
            return Ok((existing.clone(), None));
        }
    }
    let port = if opts.port.is_some() {
        Some(store.allocate_alternate_port(&env.id, &spec.name, spec.port, opts.port)?)
    } else if opts.new_port {
        Some(store.allocate_alternate_port(&env.id, &spec.name, spec.port, None)?)
    } else {
        store.allocate_port(&env.id, &spec.name, spec.port, spec.auto_port)
    };
    let warning = if port.is_some() && port != spec.port && !spec.cmd.contains("${PORT}") {
        Some(format!(
            "服务 {} 已分配新端口 :{}，但启动命令未包含 ${{PORT}}；若框架忽略 PORT 环境变量，请在 hd.yaml 中添加 --port ${{PORT}}",
            spec.name,
            port.unwrap()
        ))
    } else {
        None
    };
    let cmd_str = substitute_port(&spec.cmd, port);
    let url = spec
        .url
        .as_deref()
        .map(|u| substitute_port_override(u, spec.port, port))
        .or_else(|| {
            (spec.kind == crate::config::ServiceKind::Frontend)
                .then(|| port.map(|p| format!("http://127.0.0.1:{p}")))
                .flatten()
        });
    let health = spec
        .health
        .as_deref()
        .map(|h| substitute_port_override(h, spec.port, port));
    let (target, upstream) = infer_target_and_upstream(
        spec,
        &opts.env,
        opts.target.as_deref(),
        opts.upstream.as_deref(),
    );
    let cwd = match &spec.cwd {
        Some(rel) if !rel.trim().is_empty() => workspace_dir.join(rel),
        _ => workspace_dir.to_path_buf(),
    };
    if !cwd.is_dir() {
        return Err(format!("服务 {} 的工作目录不存在：{}", spec.name, cwd.display()));
    }

    let log_path = log_file_path(&env.id, &spec.name);
    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("无法创建日志目录：{e}"))?;
    }
    let stdout_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("无法打开日志文件：{e}"))?;
    let stderr_file = stdout_file
        .try_clone()
        .map_err(|e| format!("无法复制日志句柄：{e}"))?;

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd.exe");
        // /D skips AutoRun registry scripts; CREATE_NO_WINDOW keeps launch silent.
        c.args(["/D", "/C", &cmd_str]);
        // Do not combine DETACHED_PROCESS with CREATE_NO_WINDOW: cmd.exe drops
        // inherited stdout/stderr handles when both flags are set.
        c.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", &cmd_str]);
        c
    };
    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    if let Some(p) = port {
        let env_key = spec.port_env.as_deref().unwrap_or("PORT");
        cmd.env(env_key, p.to_string());
    }
    for (k, v) in &spec.env {
        cmd.env(k, substitute_port(v, port));
    }
    for (k, v) in &opts.env {
        cmd.env(k, substitute_port(v, port));
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动服务 {} 失败：{e}", spec.name))?;
    Ok((
        ServiceLease {
            pid: Some(child.id()),
            port,
            url,
            health,
            started_at: Some(now_ms()),
            log_path: Some(strip_win_prefix(&log_path)),
            desired_running: true,
            adopted: false,
            target,
            upstream,
        },
        warning,
    ))
}

fn service_status_json(
    spec: &ServiceSpec,
    lease: Option<&ServiceLease>,
    allocated_port: Option<u16>,
    workspace_dir: &Path,
    procs: &[ProcInfo],
    listening_ports: &HashSet<u16>,
    sibling_port_owners: &BTreeMap<u16, String>,
) -> (Value, Option<u32>) {
    let pid = lease.and_then(|l| l.pid);
    let alive = pid.is_some_and(is_pid_alive);
    let port = lease.and_then(|l| l.port).or(allocated_port).or(spec.port);
    let url = lease
        .and_then(|l| l.url.clone())
        .or_else(|| spec.url.as_deref().map(|u| substitute_port_override(u, spec.port, port)));
    let health = lease
        .and_then(|l| l.health.clone())
        .or_else(|| spec.health.as_deref().map(|h| substitute_port_override(h, spec.port, port)));
    let (inferred_target, inferred_upstream) =
        infer_target_and_upstream(spec, &BTreeMap::new(), None, None);
    let target = lease.and_then(|l| l.target.clone()).or(inferred_target);
    let upstream = lease.and_then(|l| l.upstream.clone()).or(inferred_upstream);
    let port_listening = port.is_some_and(|p| {
        if !listening_ports.is_empty() {
            listening_ports.contains(&p)
        } else {
            is_port_open(p)
        }
    });

    let preliminary_owner = port.and_then(|p| owners_for_port(procs, p).into_iter().next());
    let owner_is_workspace =
        preliminary_owner.is_some_and(|o| process_belongs_to_workspace(o, workspace_dir));
    let occupied_by = if !alive {
        port.and_then(|p| sibling_port_owners.get(&p))
            .filter(|name| name.as_str() != spec.name)
            .cloned()
    } else {
        None
    };

    let state = if alive {
        match health.as_deref() {
            Some("none") => "running",
            Some(h) if h.starts_with("http://") || h.starts_with("https://") => {
                if probe_http_local(h) {
                    "running"
                } else if port_listening {
                    "unhealthy"
                } else {
                    "starting"
                }
            }
            Some("tcp") | None if port.is_some() => {
                if port_listening {
                    "running"
                } else {
                    "starting"
                }
            }
            _ => "running",
        }
    } else if occupied_by.is_some() {
        "stopped"
    } else if lease.is_some_and(|l| l.desired_running) {
        if port_listening {
            if owner_is_workspace {
                "workspace"
            } else {
                "orphaned"
            }
        } else {
            "crashed"
        }
    } else if port_listening {
        if owner_is_workspace {
            "workspace"
        } else {
            "external"
        }
    } else {
        "stopped"
    };

    let owner = if matches!(state, "external" | "orphaned" | "workspace") {
        preliminary_owner
    } else {
        None
    };
    let external_pid = owner.map(|o| o.pid);
    let external_cmd = owner
        .and_then(|o| o.cmdline.as_deref().or(o.exe_path.as_deref()))
        .map(redact);

    let value = json!({
        "name": spec.name,
        "kind": spec.kind.as_str(),
        "cmd": spec.cmd,
        "port": port,
        "preferredPort": spec.port,
        "autoPort": spec.auto_port,
        "url": url,
        "health": health,
        "target": target,
        "upstream": upstream,
        "adopted": alive && lease.is_some_and(|l| l.adopted),
        "occupiedBy": occupied_by,
        "dependsOn": spec.depends_on,
        "pid": if alive { pid } else { None },
        "state": state,
        "startedAt": lease.and_then(|l| l.started_at),
        "hasLogs": lease.and_then(|l| l.log_path.as_deref()).is_some_and(|p| Path::new(p).is_file()),
        "externalPid": external_pid,
        "externalName": owner.map(|o| o.name.as_str()),
        "externalCmd": external_cmd,
        "externalCwd": owner.and_then(|o| o.cwd.as_deref()),
        "externalStartedAt": owner.and_then(|o| o.started_at_ms),
        "ownerIsWorkspace": owner_is_workspace && occupied_by.is_none(),
    });
    (value, external_pid)
}

pub fn build_env_status(store: &RegistryStore, env: &RegisteredEnv) -> Value {
    let (procs, listening_ports) = snapshot_processes_and_ports();
    build_env_status_with_procs(store, env, &procs, &listening_ports)
}

pub fn build_env_status_with_procs(
    store: &RegistryStore,
    env: &RegisteredEnv,
    procs: &[ProcInfo],
    listening_ports: &HashSet<u16>,
) -> Value {
    let cfg_path = Path::new(&env.config_path);
    let (cfg, config_error): (Option<EnvConfig>, Option<String>) = match load_config(cfg_path) {
        Ok((c, _)) => (Some(c), None),
        Err(e) => (None, Some(e)),
    };
    let mut managed_pids = HashSet::new();
    let mut sibling_port_owners: BTreeMap<u16, String> = BTreeMap::new();
    for (svc_name, lease) in &env.leases {
        if let Some(pid) = lease.pid {
            if is_pid_alive(pid) {
                managed_pids.insert(pid);
                if let Some(port) = lease.port {
                    sibling_port_owners.insert(port, svc_name.clone());
                }
            }
        }
    }
    let mut attached_external_pids = HashSet::new();
    let workspace_path = Path::new(&env.workspace_dir);
    let services: Vec<Value> = match cfg {
        Some(ref c) => c
            .services
            .iter()
            .map(|spec| {
                let lease = env.leases.get(&spec.name);
                let allocated = store.ports.get(&format!("{}::{}", env.id, spec.name)).copied();
                let (v, ext_pid) = service_status_json(
                    spec,
                    lease,
                    allocated,
                    workspace_path,
                    procs,
                    listening_ports,
                    &sibling_port_owners,
                );
                if let Some(p) = ext_pid {
                    attached_external_pids.insert(p);
                }
                v
            })
            .collect(),
        None => vec![],
    };

    let mut wrapper_seeds = attached_external_pids.clone();
    wrapper_seeds.extend(&managed_pids);
    let ext_ancestors = ancestors_of(procs, &wrapper_seeds);
    let bg_matches = match_workspace_processes(procs, workspace_path, &managed_pids);
    let background_processes: Vec<Value> = bg_matches
        .into_iter()
        .filter(|p| {
            !attached_external_pids.contains(&p.pid)
                && !(p.ports.is_empty() && ext_ancestors.contains(&p.pid))
        })
        .map(|p| {
            let url = p
                .ports
                .first()
                .map(|port| format!("http://localhost:{port}/"));
            json!({
                "pid": p.pid,
                "name": p.name,
                "ports": p.ports,
                "url": url,
                "cwd": p.cwd,
                "cmd": p.cmdline.as_deref().or(p.exe_path.as_deref()).map(redact),
                "startedAt": p.started_at_ms,
            })
        })
        .collect();

    let running = services.iter().filter(|s| s["state"] == "running").count();
    let workspace_running = services.iter().filter(|s| s["state"] == "workspace").count();
    let starting = services.iter().filter(|s| s["state"] == "starting").count();
    let external = services.iter().filter(|s| s["state"] == "external").count();
    let issue = services
        .iter()
        .filter(|s| matches!(s["state"].as_str(), Some("crashed" | "unhealthy" | "orphaned")))
        .count();
    let overall = if config_error.is_some() {
        "error"
    } else if issue > 0 {
        "issue"
    } else if starting > 0 {
        "starting"
    } else if running > 0 && running == services.len() {
        "running"
    } else if running > 0 {
        "partial"
    } else if workspace_running > 0 {
        "workspace"
    } else if external > 0 {
        "external"
    } else {
        "stopped"
    };

    json!({
        "id": env.id,
        "name": env.name,
        "repo": env.repo,
        "worktree": env.worktree,
        "configPath": env.config_path,
        "workspaceDir": env.workspace_dir,
        "configError": config_error,
        "state": overall,
        "runningCount": running,
        "workspaceCount": workspace_running,
        "externalCount": external,
        "backgroundCount": background_processes.len(),
        "totalCount": services.len(),
        "services": services,
        "backgroundProcesses": background_processes,
    })
}

pub fn list_all(dir: &Path) -> Value {
    let store = RegistryStore::load(dir);
    let (procs, listening_ports) = snapshot_processes_and_ports();
    let envs: Vec<Value> = store
        .envs
        .values()
        .map(|env| build_env_status_with_procs(&store, env, &procs, &listening_ports))
        .collect();
    let running_services: usize = envs
        .iter()
        .map(|e| e["runningCount"].as_u64().unwrap_or(0) as usize)
        .sum();
    let workspace_services: usize = envs
        .iter()
        .map(|e| e["workspaceCount"].as_u64().unwrap_or(0) as usize)
        .sum();
    let external_services: usize = envs
        .iter()
        .map(|e| e["externalCount"].as_u64().unwrap_or(0) as usize)
        .sum();
    let background_processes: usize = envs
        .iter()
        .map(|e| e["backgroundCount"].as_u64().unwrap_or(0) as usize)
        .sum();
    let total_services: usize = envs
        .iter()
        .map(|e| e["totalCount"].as_u64().unwrap_or(0) as usize)
        .sum();
    json!({
        "envs": envs,
        "summary": {
            "envCount": envs.len(),
            "runningServices": running_services,
            "workspaceServices": workspace_services,
            "externalServices": external_services,
            "backgroundProcesses": background_processes,
            "totalServices": total_services,
        },
        "dataDir": strip_win_prefix(dir),
    })
}

pub fn start_env(
    dir: &Path,
    id: &str,
    only_service: Option<&str>,
    opts: StartOptions,
) -> Result<Value, String> {
    let mut store = RegistryStore::load(dir);
    let env = store
        .envs
        .get(id)
        .cloned()
        .ok_or_else(|| format!("未找到环境：{id}"))?;
    let (cfg, workspace_dir) = load_config(Path::new(&env.config_path))?;
    let order = ordered_services(&cfg.services)?;
    let mut updated = env.clone();
    let mut warnings: Vec<String> = Vec::new();
    for idx in order {
        let spec = &cfg.services[idx];
        if let Some(target) = only_service {
            if spec.name != target {
                continue;
            }
        }
        let svc_opts = if only_service.is_some() {
            opts.clone()
        } else if opts.new_port && spec.port.is_some_and(is_port_open) {
            StartOptions {
                new_port: true,
                port: None,
                target: opts.target.clone(),
                upstream: opts.upstream.clone(),
                env: opts.env.clone(),
            }
        } else {
            StartOptions {
                target: opts.target.clone(),
                upstream: opts.upstream.clone(),
                env: opts.env.clone(),
                ..StartOptions::default()
            }
        };
        let (lease, warn) = start_service(&mut store, &updated, &workspace_dir, spec, &svc_opts)?;
        if let Some(w) = warn {
            warnings.push(w);
        }
        updated.leases.insert(spec.name.clone(), lease);
    }
    if let Some(target) = only_service {
        if !cfg.services.iter().any(|s| s.name == target) {
            return Err(format!("环境 {} 中不存在服务：{target}", env.name));
        }
    }
    updated.updated_at = now_ms();
    store.envs.insert(id.to_string(), updated.clone());
    store.save(dir)?;
    let mut status = build_env_status(&store, &updated);
    if !warnings.is_empty() {
        status["warnings"] = json!(warnings);
    }
    Ok(status)
}

/// Adopts an already-running process into a registered service lease so it is tracked
/// as managed (running) without restarting it.
pub fn adopt_service(
    dir: &Path,
    id: &str,
    service: &str,
    pid: Option<u32>,
    port: Option<u16>,
    target: Option<String>,
    upstream: Option<String>,
) -> Result<Value, String> {
    let mut store = RegistryStore::load(dir);
    let mut env = store
        .envs
        .get(id)
        .cloned()
        .ok_or_else(|| format!("未找到环境：{id}"))?;
    let (cfg, workspace_dir) = load_config(Path::new(&env.config_path))?;
    let spec = cfg
        .services
        .iter()
        .find(|s| s.name == service)
        .ok_or_else(|| format!("环境 {} 中不存在服务：{service}", env.name))?;
    let (procs, _) = snapshot_processes_and_ports();
    let active_port = port.or(spec.port);
    let resolved_pid = match pid {
        Some(p) => {
            if !is_pid_alive(p) {
                return Err(format!("指定进程不存在或已退出：PID {p}"));
            }
            p
        }
        None => {
            let p = active_port.ok_or("缺少 pid 或可用端口以定位待纳管进程")?;
            let owners = owners_for_port(&procs, p);
            let chosen = owners
                .iter()
                .find(|o| process_belongs_to_workspace(o, &workspace_dir))
                .or_else(|| owners.first())
                .ok_or_else(|| format!("未找到监听端口 :{p} 的进程"))?;
            chosen.pid
        }
    };
    let url = spec
        .url
        .as_deref()
        .map(|u| substitute_port_override(u, spec.port, active_port))
        .or_else(|| active_port.map(|p| format!("http://localhost:{p}/")));
    let health = spec
        .health
        .as_deref()
        .map(|h| substitute_port_override(h, spec.port, active_port));
    let (resolved_target, resolved_upstream) = infer_target_and_upstream(
        spec,
        &BTreeMap::new(),
        target.as_deref(),
        upstream.as_deref(),
    );
    if let Some(p) = active_port {
        store.ports.insert(format!("{id}::{service}"), p);
    }
    let started_at = procs
        .iter()
        .find(|o| o.pid == resolved_pid)
        .and_then(|o| o.started_at_ms)
        .unwrap_or_else(now_ms);
    env.leases.insert(
        service.to_string(),
        ServiceLease {
            pid: Some(resolved_pid),
            port: active_port,
            url,
            health,
            started_at: Some(started_at),
            log_path: None,
            desired_running: true,
            adopted: true,
            target: resolved_target,
            upstream: resolved_upstream,
        },
    );
    env.updated_at = now_ms();
    store.envs.insert(id.to_string(), env.clone());
    store.save(dir)?;
    Ok(build_env_status(&store, &env))
}

pub fn stop_env(dir: &Path, id: &str, only_service: Option<&str>) -> Result<Value, String> {
    let mut store = RegistryStore::load(dir);
    let mut env = store
        .envs
        .get(id)
        .cloned()
        .ok_or_else(|| format!("未找到环境：{id}"))?;
    let mut found = false;
    for (name, lease) in env.leases.iter_mut() {
        if let Some(target) = only_service {
            if name != target {
                continue;
            }
        }
        found = true;
        if let Some(pid) = lease.pid {
            let _ = kill_process_tree(pid);
        }
        lease.pid = None;
        lease.desired_running = false;
        lease.adopted = false;
    }
    if let Some(target) = only_service {
        if !found {
            let (cfg, _) = load_config(Path::new(&env.config_path))?;
            if !cfg.services.iter().any(|s| s.name == target) {
                return Err(format!("环境 {} 中不存在服务：{target}", env.name));
            }
        }
    }
    env.updated_at = now_ms();
    store.envs.insert(id.to_string(), env.clone());
    store.save(dir)?;
    Ok(build_env_status(&store, &env))
}

pub fn cleanup_stale_leases(dir: &Path) -> Result<Value, String> {
    let mut store = RegistryStore::load(dir);
    let mut cleaned = 0usize;
    for env in store.envs.values_mut() {
        for lease in env.leases.values_mut() {
            if lease.desired_running && !lease.pid.is_some_and(is_pid_alive) {
                lease.pid = None;
                lease.desired_running = false;
                lease.adopted = false;
                cleaned += 1;
            }
        }
    }
    store.save(dir)?;
    Ok(json!({ "cleaned": cleaned }))
}

pub fn open_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("仅支持打开 http/https URL".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("URL 包含非法字符".into());
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("无法打开浏览器：{e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let bin = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        Command::new(bin)
            .arg(trimmed)
            .spawn()
            .map_err(|e| format!("无法打开浏览器：{e}"))?;
        Ok(())
    }
}

pub fn open_folder(path: &str, target: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if !Path::new(trimmed).is_dir() {
        return Err(format!("目录不存在：{trimmed}"));
    }
    #[cfg(target_os = "windows")]
    {
        match target {
            "files" => {
                Command::new("explorer.exe")
                    .arg(trimmed)
                    .spawn()
                    .map_err(|e| format!("无法打开文件管理器：{e}"))?;
            }
            "terminal" => {
                let wt = Command::new("wt.exe").args(["-d", trimmed]).spawn();
                if wt.is_err() {
                    Command::new("cmd.exe")
                        .args(["/c", "start", "", "/d", trimmed, "cmd.exe"])
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn()
                        .map_err(|e| format!("无法打开终端：{e}"))?;
                }
            }
            "vscode" => {
                Command::new("cmd.exe")
                    .args(["/c", "code", trimmed])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| format!("无法打开 VS Code：{e}"))?;
            }
            _ => return Err(format!("不支持的打开方式：{target}")),
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = target;
        Err("当前平台暂不支持".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_and_passwords() {
        assert_eq!(
            redact("Authorization: Bearer secret-123"),
            "Authorization: [redacted]"
        );
        assert_eq!(
            redact("token=abc123&ok=1"),
            "token=[redacted]&ok=1"
        );
        assert_eq!(
            redact("using glpat-xyz987654 for api"),
            "using glpat-[redacted] for api"
        );
    }

    #[test]
    fn captures_and_redacts_service_logs() {
        let dir = std::env::temp_dir().join(format!("hl-log-test-{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();
        let cfg_file = dir.join("hd.yaml");
        fs::write(
            &cfg_file,
            "\u{FEFF}schemaVersion: 1\nname: log-test\nservices:\n  - name: echoer\n    kind: worker\n    cmd: \"echo hello && echo Authorization: Bearer test-secret\"\n    health: none\n",
        )
        .unwrap();
        let (cfg, ws) = load_config(&cfg_file).unwrap();
        let mut store = RegistryStore::default();
        let env = store.upsert_env(&cfg_file, &ws, &cfg);
        store.save(&dir).unwrap();
        let started = start_env(&dir, &env.id, Some("echoer"), StartOptions::default()).unwrap();
        assert_eq!(started["services"][0]["name"], "echoer");
        std::thread::sleep(Duration::from_millis(700));
        let store2 = RegistryStore::load(&dir);
        let log_path = store2.envs[&env.id].leases["echoer"]
            .log_path
            .as_deref()
            .unwrap();
        let logs = read_log_tail(Path::new(log_path), 50);
        assert!(logs.contains("hello"), "expected captured stdout, got: {logs:?}");
        assert!(logs.contains("[redacted]"), "expected redacted secret, got: {logs:?}");
        assert!(!logs.contains("test-secret"), "secret leaked in logs: {logs:?}");
        let _ = stop_env(&dir, &env.id, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn probes_http_over_ipv6_loopback() {
        use std::io::Write;
        let listener = match std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => return,
            Err(e) => panic!("failed to bind IPv6 loopback: {e}"),
        };
        let port = listener.local_addr().unwrap().port();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let until = std::time::Instant::now() + Duration::from_secs(4);
            let mut hosts = Vec::new();
            while hosts.len() < 2 && std::time::Instant::now() < until {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("accept: {e}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_millis(100)))
                    .unwrap();
                let mut request = [0u8; 256];
                let mut len = 0;
                while len < request.len() && !request[..len].ends_with(b"\r\n\r\n") {
                    match stream.read(&mut request[len..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => len += n,
                    }
                }
                // Concurrent port discovery can connect and immediately close.
                // Only complete probe requests consume either of our two replies.
                let request = String::from_utf8_lossy(&request[..len]);
                if !request.starts_with("GET /healthz HTTP/1.1\r\n")
                    || !request.ends_with("\r\n\r\n")
                {
                    continue;
                }
                let host = request
                    .lines()
                    .find_map(|line| line.strip_prefix("Host: "))
                    .unwrap();
                hosts.push(host.to_owned());
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
            hosts
        });
        // Reproduce the empty port check even when the suite runs serially.
        drop(TcpStream::connect(address).unwrap());
        assert!(probe_http_local(&format!(
            "http://localhost:{port}/healthz"
        )));
        assert!(probe_http_local(&format!("http://[::1]:{port}/healthz")));
        assert_eq!(
            handle.join().unwrap(),
            [format!("localhost:{port}"), format!("[::1]:{port}")]
        );
    }

    #[test]
    fn env_status_reports_external_when_only_external_listener_exists() {
        let listener = match std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => return,
            Err(e) => panic!("failed to bind IPv6 loopback: {e}"),
        };
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("hl-ext-test-{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();
        let cfg_file = dir.join("hd.yaml");
        fs::write(
            &cfg_file,
            format!(
                "schemaVersion: 1\nname: ext-test\nservices:\n  - name: web\n    kind: frontend\n    cmd: \"echo web\"\n    port: {port}\n    autoPort: false\n"
            ),
        )
        .unwrap();
        let (cfg, ws) = load_config(&cfg_file).unwrap();
        let mut store = RegistryStore::default();
        let env = store.upsert_env(&cfg_file, &ws, &cfg);
        let status = build_env_status(&store, &env);
        assert_eq!(status["services"][0]["state"], "external");
        assert_eq!(status["state"], "external");
        assert_eq!(status["externalCount"], 1);
        drop(listener);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrites_hardcoded_port_in_url_on_override() {
        assert_eq!(
            substitute_port_override("http://localhost:4810/", Some(4810), Some(4811)),
            "http://localhost:4811/"
        );
        assert_eq!(
            substitute_port_override("http://localhost:48100/", Some(4810), Some(4811)),
            "http://localhost:48100/"
        );
        assert_eq!(
            substitute_port_override("http://localhost:${PORT}/", Some(4810), Some(4811)),
            "http://localhost:4811/"
        );
    }

    #[test]
    fn infers_local_canary_staging_and_remote_targets() {
        assert_eq!(classify_target_url("http://localhost:5839"), Some("local"));
        assert_eq!(classify_target_url("http://[::1]:5839/api"), Some("local"));
        assert_eq!(classify_target_url("https://canary.example.com"), Some("canary"));
        assert_eq!(classify_target_url("https://staging.example.com"), Some("staging"));
        assert_eq!(classify_target_url("https://api.example.com"), Some("remote"));
    }

    #[test]
    fn distinguishes_workspace_process_from_external_process() {
        let ws = Path::new(r"C:\projects\demo");
        let spec = ServiceSpec {
            name: "web".into(),
            kind: crate::config::ServiceKind::Frontend,
            cmd: "vite --port ${PORT}".into(),
            cwd: Some("packages/app".into()),
            port: Some(4810),
            auto_port: false,
            port_env: None,
            url: Some("http://localhost:4810/".into()),
            health: None,
            target: None,
            upstream: None,
            env: BTreeMap::new(),
            depends_on: vec![],
        };
        let mut ports = HashSet::new();
        ports.insert(4810);

        let same_ws = vec![ProcInfo {
            pid: 500,
            ppid: 1,
            name: "node.exe".into(),
            cwd: Some(r"C:\projects\demo\packages\app".into()),
            cmdline: Some("node vite.js".into()),
            exe_path: None,
            ports: vec![4810],
            started_at_ms: Some(1),
        }];
        let (val_ws, _) =
            service_status_json(&spec, None, None, ws, &same_ws, &ports, &BTreeMap::new());
        assert_eq!(val_ws["state"], "workspace");
        assert_eq!(val_ws["ownerIsWorkspace"], true);

        let mut sibling = BTreeMap::new();
        sibling.insert(4810, "app-canary".to_string());
        let (val_sibling, _) =
            service_status_json(&spec, None, None, ws, &same_ws, &ports, &sibling);
        assert_eq!(val_sibling["state"], "stopped");
        assert_eq!(val_sibling["occupiedBy"], "app-canary");
        assert_eq!(val_sibling["externalPid"], Value::Null);

        let other_ws = vec![ProcInfo {
            pid: 600,
            ppid: 1,
            name: "node.exe".into(),
            cwd: Some(r"C:\projects\other".into()),
            cmdline: Some("node other.js".into()),
            exe_path: None,
            ports: vec![4810],
            started_at_ms: Some(1),
        }];
        let (val_ext, _) =
            service_status_json(&spec, None, None, ws, &other_ws, &ports, &BTreeMap::new());
        assert_eq!(val_ext["state"], "external");
        assert_eq!(val_ext["ownerIsWorkspace"], false);
    }
}
