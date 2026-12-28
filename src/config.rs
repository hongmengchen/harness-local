use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ServiceKind {
    Frontend,
    Backend,
    Db,
    Worker,
    Other,
}

impl Default for ServiceKind {
    fn default() -> Self {
        Self::Other
    }
}

impl ServiceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Frontend => "frontend",
            Self::Backend => "backend",
            Self::Db => "db",
            Self::Worker => "worker",
            Self::Other => "other",
        }
    }
}

fn default_schema_version() -> u32 {
    1
}

fn default_workspace() -> String {
    ".".to_string()
}

fn default_auto_port() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSpec {
    pub name: String,
    #[serde(default)]
    pub kind: ServiceKind,
    pub cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default = "default_auto_port")]
    pub auto_port: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    /// Optional target environment label: local, canary, staging, prod, or remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Optional upstream backend/proxy URL this service talks to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub name: String,
    #[serde(default = "default_workspace")]
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default)]
    pub services: Vec<ServiceSpec>,
}

/// Resolves either a config file (`hd.yaml`/`hd.yml`/`hd.json`) or a directory containing one.
pub fn resolve_config_path(input: &str) -> Result<PathBuf, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("请提供配置文件或项目目录路径".into());
    }
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        return Ok(fs::canonicalize(&path).unwrap_or(path));
    }
    if path.is_dir() {
        for candidate in ["hd.yaml", "hd.yml", "hd.json"] {
            let full = path.join(candidate);
            if full.is_file() {
                return Ok(fs::canonicalize(&full).unwrap_or(full));
            }
        }
        return Err(format!("目录下未找到 hd.yaml / hd.yml / hd.json：{trimmed}"));
    }
    Err(format!("路径不存在：{trimmed}"))
}

pub fn load_config(path: &Path) -> Result<(EnvConfig, PathBuf), String> {
    let raw_full = fs::read_to_string(path)
        .map_err(|e| format!("无法读取配置文件 {}：{e}", path.display()))?;
    // Strip UTF-8 BOM emitted by PowerShell 5.1 / Notepad.
    let raw = raw_full.strip_prefix('\u{FEFF}').unwrap_or(&raw_full);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let cfg: EnvConfig = if ext == "json" {
        serde_json::from_str(raw).map_err(|e| format!("JSON 配置解析失败：{e}"))?
    } else {
        serde_yaml::from_str(raw).map_err(|e| format!("YAML 配置解析失败：{e}"))?
    };
    let root = path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let workspace_dir = if cfg.workspace.trim().is_empty() || cfg.workspace == "." {
        root
    } else {
        let ws = PathBuf::from(&cfg.workspace);
        if ws.is_absolute() {
            ws
        } else {
            root.join(ws)
        }
    };
    validate_config(&cfg, &workspace_dir)?;
    Ok((cfg, workspace_dir))
}

pub fn validate_config(cfg: &EnvConfig, workspace_dir: &Path) -> Result<(), String> {
    if cfg.schema_version != 1 {
        return Err(format!("不支持的 schemaVersion：{}（仅支持 1）", cfg.schema_version));
    }
    if cfg.name.trim().is_empty() {
        return Err("配置缺少 name 字段".into());
    }
    if cfg.services.is_empty() {
        return Err("配置至少需要一个 service".into());
    }
    if !workspace_dir.is_dir() {
        return Err(format!("工作目录不存在：{}", workspace_dir.display()));
    }
    let mut seen = std::collections::HashSet::new();
    for svc in &cfg.services {
        let name = svc.name.trim();
        if name.is_empty() {
            return Err("存在空的 service name".into());
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(format!("service 名称仅支持字母、数字、-、_、.：{name}"));
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("存在重复的 service 名称：{name}"));
        }
        if svc.cmd.trim().is_empty() {
            return Err(format!("service {name} 缺少 cmd 启动命令"));
        }
        if let Some(ref cwd) = svc.cwd {
            let p = Path::new(cwd);
            if p.is_absolute() {
                return Err(format!("service {name} 的 cwd 必须为相对路径：{cwd}"));
            }
            let joined = workspace_dir.join(p);
            if joined.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                return Err(format!("service {name} 的 cwd 不允许跳出工作区：{cwd}"));
            }
        }
        if let Some(port) = svc.port {
            if port == 0 {
                return Err(format!("service {name} 的 port 必须为 1-65535"));
            }
        }
    }
    for svc in &cfg.services {
        for dep in &svc.depends_on {
            if dep == &svc.name {
                return Err(format!("service {} 不能依赖自身", svc.name));
            }
            if !seen.contains(dep) {
                return Err(format!("service {} 依赖了不存在的服务：{dep}", svc.name));
            }
        }
    }
    // Check dependency cycles via DFS.
    let _ = ordered_services(&cfg.services)?;
    Ok(())
}

/// Returns service indices in topological startup order, detecting cycles.
pub fn ordered_services(services: &[ServiceSpec]) -> Result<Vec<usize>, String> {
    let idx_by_name: BTreeMap<&str, usize> = services
        .iter()
        .enumerate()
        .map(|(i, s)| (s.name.as_str(), i))
        .collect();
    // 0 = unvisited, 1 = visiting, 2 = done
    let mut state = vec![0u8; services.len()];
    let mut order = Vec::with_capacity(services.len());

    fn visit(
        i: usize,
        services: &[ServiceSpec],
        idx_by_name: &BTreeMap<&str, usize>,
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> Result<(), String> {
        match state[i] {
            2 => return Ok(()),
            1 => return Err(format!("检测到循环依赖：{}", services[i].name)),
            _ => {}
        }
        state[i] = 1;
        for dep in &services[i].depends_on {
            if let Some(&d) = idx_by_name.get(dep.as_str()) {
                visit(d, services, idx_by_name, state, order)?;
            }
        }
        state[i] = 2;
        order.push(i);
        Ok(())
    }

    for i in 0..services.len() {
        visit(i, services, &idx_by_name, &mut state, order_mut(&mut order))?;
    }
    Ok(order)
}

fn order_mut(v: &mut Vec<usize>) -> &mut Vec<usize> {
    v
}

/// Substitutes `${PORT}` in command, url, health, and env strings.
pub fn substitute_port(input: &str, port: Option<u16>) -> String {
    match port {
        Some(p) => input.replace("${PORT}", &p.to_string()),
        None => input.to_string(),
    }
}

pub fn strip_win_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}

pub fn env_id_for_dir(dir: &Path) -> String {
    let norm = strip_win_prefix(dir)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    // FNV-1a 64-bit hash: deterministic, collision-resistant across worktrees.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in norm.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("env-{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_and_orders_dependencies() {
        let yaml = r#"
schemaVersion: 1
name: demo
services:
  - name: web
    kind: frontend
    cmd: "echo web ${PORT}"
    port: 5173
    dependsOn: [api]
  - name: api
    kind: backend
    cmd: "echo api ${PORT}"
    port: 8080
    dependsOn: [db]
  - name: db
    kind: db
    cmd: "echo db"
    port: 5432
    autoPort: false
"#;
        let cfg: EnvConfig = serde_yaml::from_str(yaml).unwrap();
        let dir = std::env::temp_dir();
        validate_config(&cfg, &dir).unwrap();
        let order: Vec<&str> = ordered_services(&cfg.services)
            .unwrap()
            .into_iter()
            .map(|i| cfg.services[i].name.as_str())
            .collect();
        assert_eq!(order, vec!["db", "api", "web"]);
        assert_eq!(substitute_port("http://127.0.0.1:${PORT}", Some(5174)), "http://127.0.0.1:5174");
    }

    #[test]
    fn rejects_dependency_cycles_and_parent_traversal() {
        let dir = std::env::temp_dir();
        let cyclic = EnvConfig {
            schema_version: 1,
            name: "cycle".into(),
            workspace: ".".into(),
            repo: None,
            worktree: None,
            services: vec![
                ServiceSpec {
                    name: "a".into(),
                    kind: ServiceKind::Backend,
                    cmd: "echo a".into(),
                    cwd: None,
                    port: None,
                    auto_port: true,
                    port_env: None,
                    url: None,
                    health: None,
                    target: None,
                    upstream: None,
                    env: BTreeMap::new(),
                    depends_on: vec!["b".into()],
                },
                ServiceSpec {
                    name: "b".into(),
                    kind: ServiceKind::Backend,
                    cmd: "echo b".into(),
                    cwd: None,
                    port: None,
                    auto_port: true,
                    port_env: None,
                    url: None,
                    health: None,
                    target: None,
                    upstream: None,
                    env: BTreeMap::new(),
                    depends_on: vec!["a".into()],
                },
            ],
        };
        assert!(validate_config(&cyclic, &dir).unwrap_err().contains("循环依赖"));

        let escape = EnvConfig {
            schema_version: 1,
            name: "escape".into(),
            workspace: ".".into(),
            repo: None,
            worktree: None,
            services: vec![ServiceSpec {
                name: "web".into(),
                kind: ServiceKind::Frontend,
                cmd: "echo x".into(),
                cwd: Some("../outside".into()),
                port: None,
                auto_port: true,
                port_env: None,
                url: None,
                health: None,
                target: None,
                upstream: None,
                env: BTreeMap::new(),
                depends_on: vec![],
            }],
        };
        assert!(validate_config(&escape, &dir).unwrap_err().contains("不允许跳出工作区"));
    }
}
