use crate::config::{env_id_for_dir, strip_win_prefix, EnvConfig};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn data_dir() -> PathBuf {
    if let Some(custom) = env::var_os("HARNESS_LOCAL_DIR") {
        return PathBuf::from(custom);
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("hmck").join("v2").join("local-environments");
    }
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        return PathBuf::from(home).join(".config").join("hmck").join("local-environments");
    }
    PathBuf::from(".harness-local")
}

pub fn stable_bin_path(dir: &Path) -> PathBuf {
    let exe_name = if cfg!(target_os = "windows") {
        "harness-local.exe"
    } else {
        "harness-local"
    };
    dir.join("bin").join(exe_name)
}

/// Copies the active plugin binary into a version-independent stable path so MCP
/// client configs do not get pinned to an old content-addressed plugin directory
/// after Harness Desk updates the plugin.
pub fn sync_stable_binary(dir: &Path) -> PathBuf {
    let Ok(current) = env::current_exe() else {
        return stable_bin_path(dir);
    };
    sync_binary_from_path(dir, &current).unwrap_or(current)
}

fn sync_binary_from_path(dir: &Path, src: &Path) -> Result<PathBuf, String> {
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).map_err(|e| format!("创建 bin 目录失败：{e}"))?;

    // Best-effort cleanup of unlocked stale .old binaries left by prior upgrades.
    if let Ok(entries) = fs::read_dir(&bin_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("harness-local.old.") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    let dest = stable_bin_path(dir);
    let src_bytes = fs::read(src).map_err(|e| format!("读取当前二进制失败：{e}"))?;
    let up_to_date = dest
        .is_file()
        .then(|| fs::read(&dest).ok())
        .flatten()
        .is_some_and(|existing| existing == src_bytes);

    if !up_to_date {
        let tmp = bin_dir.join(format!("harness-local.tmp.{}", now_ms()));
        fs::write(&tmp, &src_bytes).map_err(|e| format!("写入临时二进制失败：{e}"))?;
        if fs::rename(&tmp, &dest).is_err() {
            // On Windows, a running .exe cannot be overwritten, but it can be renamed aside.
            let old = bin_dir.join(format!(
                "harness-local.old.{}{}",
                now_ms(),
                if cfg!(target_os = "windows") { ".exe" } else { "" }
            ));
            if dest.exists() {
                let _ = fs::rename(&dest, &old);
            }
            if let Err(e) = fs::rename(&tmp, &dest) {
                let _ = fs::remove_file(&tmp);
                return Err(format!("替换稳定二进制失败：{e}"));
            }
        }
    }
    let _ = fs::write(bin_dir.join("current-bin.txt"), strip_win_prefix(src));
    Ok(dest)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceLease {
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub url: Option<String>,
    pub health: Option<String>,
    pub started_at: Option<u64>,
    pub log_path: Option<String>,
    #[serde(default)]
    pub desired_running: bool,
    #[serde(default)]
    pub adopted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredEnv {
    pub id: String,
    pub name: String,
    pub repo: String,
    pub worktree: String,
    pub config_path: String,
    pub workspace_dir: String,
    pub registered_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub leases: BTreeMap<String, ServiceLease>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RegistryStore {
    #[serde(default)]
    pub envs: BTreeMap<String, RegisteredEnv>,
    /// Global port ledger mapping `"envId::serviceName"` -> allocated port.
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
}

impl RegistryStore {
    pub fn file(dir: &Path) -> PathBuf {
        dir.join("registry.json")
    }

    pub fn load(dir: &Path) -> Self {
        let file = Self::file(dir);
        let Ok(raw) = fs::read(&file) else {
            return Self::default();
        };
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|e| format!("无法创建状态目录：{e}"))?;
        let file = Self::file(dir);
        let tmp = dir.join("registry.json.tmp");
        let data = serde_json::to_vec_pretty(self).map_err(|e| format!("序列化注册表失败：{e}"))?;
        fs::write(&tmp, data).map_err(|e| format!("写入注册表失败：{e}"))?;
        fs::rename(&tmp, &file).map_err(|e| format!("更新注册表失败：{e}"))?;
        Ok(())
    }

    pub fn upsert_env(
        &mut self,
        config_path: &Path,
        workspace_dir: &Path,
        cfg: &EnvConfig,
    ) -> RegisteredEnv {
        let id = env_id_for_dir(workspace_dir);
        let ws_str = strip_win_prefix(workspace_dir);
        let cfg_str = strip_win_prefix(config_path);
        let folder_name = workspace_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&cfg.name)
            .to_string();
        let repo = cfg
            .repo
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| infer_repo_name(workspace_dir, &cfg.name));
        let worktree = cfg
            .worktree
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(folder_name);
        let now = now_ms();
        let entry = self.envs.entry(id.clone()).or_insert_with(|| RegisteredEnv {
            id: id.clone(),
            name: cfg.name.clone(),
            repo: repo.clone(),
            worktree: worktree.clone(),
            config_path: cfg_str.clone(),
            workspace_dir: ws_str.clone(),
            registered_at: now,
            updated_at: now,
            leases: BTreeMap::new(),
        });
        entry.name = cfg.name.clone();
        entry.repo = repo;
        entry.worktree = worktree;
        entry.config_path = cfg_str;
        entry.workspace_dir = ws_str;
        entry.updated_at = now;
        entry.clone()
    }

    pub fn allocate_port(
        &mut self,
        env_id: &str,
        service_name: &str,
        preferred: Option<u16>,
        auto_port: bool,
    ) -> Option<u16> {
        let base = preferred?;
        let key = format!("{env_id}::{service_name}");
        if !auto_port {
            self.ports.insert(key, base);
            return Some(base);
        }
        let other_leased: HashSet<u16> = self
            .ports
            .iter()
            .filter(|(k, _)| k.as_str() != key)
            .map(|(_, &p)| p)
            .collect();
        if let Some(&existing) = self.ports.get(&key) {
            if !other_leased.contains(&existing) {
                return Some(existing);
            }
        }
        for offset in 0..200u16 {
            let candidate = base.checked_add(offset)?;
            if other_leased.contains(&candidate) {
                continue;
            }
            if is_port_free(candidate) {
                self.ports.insert(key, candidate);
                return Some(candidate);
            }
        }
        self.ports.insert(key, base);
        Some(base)
    }

    /// Allocates a new unoccupied port (or validates an explicitly requested port) without
    /// modifying the workspace hd.yaml file.
    pub fn allocate_alternate_port(
        &mut self,
        env_id: &str,
        service_name: &str,
        preferred: Option<u16>,
        requested_port: Option<u16>,
    ) -> Result<u16, String> {
        let key = format!("{env_id}::{service_name}");
        if let Some(p) = requested_port {
            if p == 0 {
                return Err("端口号必须为 1-65535".into());
            }
            if !is_port_free(p) {
                return Err(format!("端口 :{p} 已被占用，请更换其他端口"));
            }
            self.ports.insert(key, p);
            return Ok(p);
        }
        let other_leased: HashSet<u16> = self
            .ports
            .iter()
            .filter(|(k, _)| k.as_str() != key)
            .map(|(_, &p)| p)
            .collect();
        let start = preferred.unwrap_or(3000).saturating_add(1);
        for offset in 0..200u16 {
            let Some(candidate) = start.checked_add(offset) else {
                break;
            };
            if other_leased.contains(&candidate) {
                continue;
            }
            if is_port_free(candidate) {
                self.ports.insert(key, candidate);
                return Ok(candidate);
            }
        }
        Err(format!("未能为服务 {service_name} 找到空闲端口（起始 :{start}）"))
    }

    pub fn release_env_ports(&mut self, env_id: &str) {
        let prefix = format!("{env_id}::");
        self.ports.retain(|k, _| !k.starts_with(&prefix));
    }
}

fn infer_repo_name(workspace_dir: &Path, fallback: &str) -> String {
    // If path contains `.worktrees/<name>`, group under the parent repository name.
    let norm = strip_win_prefix(workspace_dir).replace('\\', "/");
    if let Some(pos) = norm.find("/.worktrees/") {
        let repo_part = &norm[..pos];
        if let Some(name) = repo_part.rsplit('/').next().filter(|s| !s.is_empty()) {
            return name.to_string();
        }
    }
    workspace_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn is_port_open_addr(addr: SocketAddr) -> bool {
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

pub fn is_port_free(port: u16) -> bool {
    if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
        return false;
    }
    match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
        Ok(_) => true,
        Err(_) => !is_port_open_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)),
    }
}

pub fn is_port_open(port: u16) -> bool {
    is_port_open_addr(SocketAddr::from(([127, 0, 0, 1], port)))
        || is_port_open_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_non_overlapping_ports_across_worktrees() {
        let mut store = RegistryStore::default();
        let p1 = store.allocate_port("env-a", "web", Some(5173), true).unwrap();
        let p2 = store.allocate_port("env-b", "web", Some(5173), true).unwrap();
        assert_ne!(p1, p2);
        // Re-allocating for same env keeps the existing lease.
        assert_eq!(store.allocate_port("env-a", "web", Some(5173), true).unwrap(), p1);
        store.release_env_ports("env-a");
        assert!(!store.ports.contains_key("env-a::web"));
    }

    #[test]
    fn infers_repo_name_for_worktree_paths() {
        assert_eq!(
            infer_repo_name(Path::new(r"C:\projects\demo\.worktrees\feat-a"), "fallback"),
            "demo"
        );
        assert_eq!(
            infer_repo_name(Path::new(r"C:\projects\demo"), "fallback"),
            "demo"
        );
    }

    #[test]
    fn detects_ipv6_loopback_listener_and_busy_port() {
        let listener = match TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => return,
            Err(e) => panic!("failed to bind IPv6 loopback: {e}"),
        };
        let port = listener.local_addr().unwrap().port();
        assert!(is_port_open(port), "expected IPv6 listener on ::1:{port} to be detected");
        assert!(!is_port_free(port), "expected occupied ::1:{port} to not be free");
        let mut store = RegistryStore::default();
        let alt = store
            .allocate_alternate_port("env-x", "web", Some(port), None)
            .unwrap();
        assert_ne!(alt, port);
        assert!(store
            .allocate_alternate_port("env-x", "web", Some(port), Some(port))
            .is_err());
        drop(listener);
    }

    #[test]
    fn syncs_stable_binary_and_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("hl-bin-test-{}", now_ms()));
        fs::create_dir_all(&dir).unwrap();
        let src1 = dir.join("v1.exe");
        let src2 = dir.join("v2.exe");
        fs::write(&src1, b"binary-v1").unwrap();
        fs::write(&src2, b"binary-v2-longer").unwrap();

        let dest = sync_binary_from_path(&dir, &src1).unwrap();
        assert_eq!(dest, stable_bin_path(&dir));
        assert_eq!(fs::read(&dest).unwrap(), b"binary-v1");

        let dest2 = sync_binary_from_path(&dir, &src2).unwrap();
        assert_eq!(dest2, dest);
        assert_eq!(fs::read(&dest2).unwrap(), b"binary-v2-longer");
        let ptr = fs::read_to_string(dir.join("bin").join("current-bin.txt")).unwrap();
        assert!(ptr.ends_with("v2.exe"));
        let _ = fs::remove_dir_all(&dir);
    }
}
