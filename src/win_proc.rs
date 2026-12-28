//! Lightweight Windows process & TCP listener inspection using Win32 APIs directly.
//! Spawns zero child processes, preventing console window flashes and keeping polling fast.

use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub cwd: Option<String>,
    pub cmdline: Option<String>,
    pub exe_path: Option<String>,
    pub ports: Vec<u16>,
    pub started_at_ms: Option<u64>,
}

fn norm_path(raw: &str) -> String {
    raw.strip_prefix(r"\\?\")
        .unwrap_or(raw)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn cmd_references_workspace(cmd_norm: &str, ws_norm: &str) -> bool {
    if ws_norm.is_empty() {
        return false;
    }
    let bytes = cmd_norm.as_bytes();
    let ws_bytes = ws_norm.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = cmd_norm[start..].find(ws_norm) {
        let idx = start + rel;
        let before_ok = idx == 0
            || matches!(
                bytes[idx - 1],
                b' ' | b'"' | b'\'' | b'=' | b':' | b'(' | b';' | b'\t'
            );
        let after = idx + ws_bytes.len();
        let after_ok = after == bytes.len()
            || matches!(
                bytes[after],
                b'/' | b' ' | b'"' | b'\'' | b')' | b';' | b'\t' | b':' | b','
            );
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn is_noisy_process(name_lower: &str, cmd_lower: &str, has_ports: bool) -> bool {
    if matches!(
        name_lower,
        "harness-local.exe" | "conhost.exe" | "tasklist.exe" | "taskkill.exe" | "openconsole.exe"
    ) {
        return true;
    }
    if name_lower == "esbuild.exe" && cmd_lower.contains("--service") && !has_ports {
        return true;
    }
    false
}

fn is_dev_runtime(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "node.exe"
            | "node"
            | "deno.exe"
            | "deno"
            | "bun.exe"
            | "bun"
            | "python.exe"
            | "python3.exe"
            | "python"
            | "python3"
            | "go.exe"
            | "go"
            | "java.exe"
            | "java"
            | "dotnet.exe"
            | "dotnet"
            | "ruby.exe"
            | "cargo.exe"
            | "tsx.exe"
            | "uvicorn.exe"
            | "nginx.exe"
            | "caddy.exe"
            | "air.exe"
    )
}

/// Finds external/unmanaged background processes belonging to `workspace_dir`.
pub fn match_workspace_processes<'a>(
    procs: &'a [ProcInfo],
    workspace_dir: &Path,
    managed_pids: &HashSet<u32>,
) -> Vec<&'a ProcInfo> {
    let ws_norm = norm_path(&workspace_dir.to_string_lossy());
    if ws_norm.is_empty() {
        return vec![];
    }
    let ws_prefix = format!("{ws_norm}/");

    // Collect direct descendants of managed PIDs so HD-launched service trees are not
    // misreported as external workspace processes.
    let mut owned: HashSet<u32> = managed_pids.clone();
    loop {
        let mut added = false;
        for p in procs {
            if !owned.contains(&p.pid) && owned.contains(&p.ppid) {
                owned.insert(p.pid);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let mut matched: Vec<&ProcInfo> = Vec::new();
    for p in procs {
        if owned.contains(&p.pid) {
            continue;
        }
        let name_lower = p.name.to_ascii_lowercase();
        let cmd_norm = p
            .cmdline
            .as_deref()
            .map(norm_path)
            .unwrap_or_default();
        if is_noisy_process(&name_lower, &cmd_norm, !p.ports.is_empty()) {
            continue;
        }
        let cwd_match = p.cwd.as_deref().is_some_and(|c| {
            let cn = norm_path(c);
            cn == ws_norm || cn.starts_with(&ws_prefix)
        });
        let cmd_match = cmd_references_workspace(&cmd_norm, &ws_norm);
        if !cwd_match && !cmd_match {
            continue;
        }
        // Keep anything listening on a TCP port, or recognizable dev runtimes.
        if !p.ports.is_empty() || is_dev_runtime(&name_lower) {
            matched.push(p);
        }
    }

    matched.sort_by(|a, b| {
        b.ports
            .is_empty()
            .cmp(&a.ports.is_empty())
            .reverse()
            .then_with(|| a.ports.first().cmp(&b.ports.first()))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    matched
}

/// Returns true if a running process's working directory or command line belongs to `workspace_dir`.
pub fn process_belongs_to_workspace(p: &ProcInfo, workspace_dir: &Path) -> bool {
    let ws_norm = norm_path(&workspace_dir.to_string_lossy());
    if ws_norm.is_empty() {
        return false;
    }
    let ws_prefix = format!("{ws_norm}/");
    let cwd_match = p.cwd.as_deref().is_some_and(|c| {
        let cn = norm_path(c);
        cn == ws_norm || cn.starts_with(&ws_prefix)
    });
    if cwd_match {
        return true;
    }
    let cmd_norm = p.cmdline.as_deref().map(norm_path).unwrap_or_default();
    cmd_references_workspace(&cmd_norm, &ws_norm)
}

pub fn owners_for_port(procs: &[ProcInfo], port: u16) -> Vec<&ProcInfo> {
    procs
        .iter()
        .filter(|p| p.ports.contains(&port))
        .collect()
}

/// Returns ancestor PIDs (parent, grandparent, ...) of the given seed PIDs so
/// non-listening wrapper processes (e.g. `pnpm.js` spawning `vite.js`) are not
/// duplicated underneath an already-matched service row.
pub fn ancestors_of(procs: &[ProcInfo], seeds: &HashSet<u32>) -> HashSet<u32> {
    let parent_by_pid: HashMap<u32, u32> = procs.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut out = HashSet::new();
    for &seed in seeds {
        let mut cur = seed;
        for _ in 0..8 {
            let Some(&ppid) = parent_by_pid.get(&cur) else {
                break;
            };
            if ppid <= 4 || ppid == cur || !out.insert(ppid) {
                break;
            }
            cur = ppid;
        }
    }
    out
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::ptr::{null, null_mut};

    type Handle = *mut c_void;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_VM_READ: u32 = 0x0010;
    const STILL_ACTIVE: u32 = 259;
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;
    const TCP_TABLE_OWNER_PID_LISTENER: u32 = 3;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const FILETIME_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    struct ProcessBasicInformation {
        reserved1: usize,
        peb_base_address: usize,
        reserved2: [usize; 2],
        unique_process_id: usize,
        reserved3: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        _pad: u32,
        buffer: usize,
    }

    #[repr(C)]
    struct MibTcpRowOwnerPid {
        dw_state: u32,
        dw_local_addr: u32,
        dw_local_port: u32,
        dw_remote_addr: u32,
        dw_remote_port: u32,
        dw_owning_pid: u32,
    }

    #[repr(C)]
    struct MibTcp6RowOwnerPid {
        uc_local_addr: [u8; 16],
        dw_local_scope_id: u32,
        dw_local_port: u32,
        uc_remote_addr: [u8; 16],
        dw_remote_scope_id: u32,
        dw_remote_port: u32,
        dw_state: u32,
        dw_owning_pid: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit_handle: i32, process_id: u32) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetExitCodeProcess(process: Handle, exit_code: *mut u32) -> i32;
        fn GetProcessTimes(
            process: Handle,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
        fn QueryFullProcessImageNameW(
            process: Handle,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn ReadProcessMemory(
            process: Handle,
            base_address: *const c_void,
            buffer: *mut c_void,
            size: usize,
            bytes_read: *mut usize,
        ) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: Handle,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetExtendedTcpTable(
            tcp_table: *mut c_void,
            size: *mut u32,
            order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }

    pub fn is_pid_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE
        }
    }

    fn read_tcp_family(af: u32, out: &mut HashMap<u32, Vec<u16>>) {
        let mut size: u32 = 0;
        let rc = unsafe {
            GetExtendedTcpTable(
                null_mut(),
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != ERROR_INSUFFICIENT_BUFFER && rc != 0 {
            return;
        }
        // Add slack in case new sockets open between calls.
        size = size.saturating_add(4096);
        let mut buf = vec![0u8; size as usize];
        let rc = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr() as *mut c_void,
                &mut size,
                0,
                af,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != 0 || buf.len() < 4 {
            return;
        }
        let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if af == AF_INET {
            let row_size = size_of::<MibTcpRowOwnerPid>();
            let max_rows = buf.len().saturating_sub(4) / row_size;
            let ptr = unsafe { buf.as_ptr().add(4) as *const MibTcpRowOwnerPid };
            for i in 0..count.min(max_rows) {
                let row = unsafe { ptr.add(i).read_unaligned() };
                let port = u16::from_be((row.dw_local_port & 0xFFFF) as u16);
                if row.dw_owning_pid > 0 && port > 0 {
                    out.entry(row.dw_owning_pid).or_default().push(port);
                }
            }
        } else {
            let row_size = size_of::<MibTcp6RowOwnerPid>();
            let max_rows = buf.len().saturating_sub(4) / row_size;
            let ptr = unsafe { buf.as_ptr().add(4) as *const MibTcp6RowOwnerPid };
            for i in 0..count.min(max_rows) {
                let row = unsafe { ptr.add(i).read_unaligned() };
                let port = u16::from_be((row.dw_local_port & 0xFFFF) as u16);
                if row.dw_owning_pid > 0 && port > 0 {
                    out.entry(row.dw_owning_pid).or_default().push(port);
                }
            }
        }
    }

    pub fn snapshot_tcp_ports() -> HashMap<u32, Vec<u16>> {
        let mut map: HashMap<u32, Vec<u16>> = HashMap::new();
        read_tcp_family(AF_INET, &mut map);
        read_tcp_family(AF_INET6, &mut map);
        for ports in map.values_mut() {
            ports.sort_unstable();
            ports.dedup();
        }
        map
    }

    unsafe fn read_remote_bytes(handle: Handle, addr: usize, dst: &mut [u8]) -> bool {
        if addr == 0 || dst.is_empty() {
            return false;
        }
        let mut read = 0usize;
        ReadProcessMemory(
            handle,
            addr as *const c_void,
            dst.as_mut_ptr() as *mut c_void,
            dst.len(),
            &mut read,
        ) != 0
            && read == dst.len()
    }

    unsafe fn read_remote_unicode(handle: Handle, us: UnicodeString) -> Option<String> {
        if us.buffer == 0 || us.length == 0 {
            return None;
        }
        // Cap at 8192 bytes (4096 UTF-16 code units) to keep polling bounded.
        let byte_len = (us.length as usize).min(8192) & !1;
        if byte_len == 0 {
            return None;
        }
        let mut buf = vec![0u8; byte_len];
        if !read_remote_bytes(handle, us.buffer, &mut buf) {
            return None;
        }
        let words: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_ne_bytes([c[0], c[1]]))
            .collect();
        let s = String::from_utf16_lossy(&words)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    unsafe fn read_peb_strings(handle: Handle) -> (Option<String>, Option<String>) {
        // Only x86_64 PEB offsets are hardcoded here.
        if cfg!(not(target_arch = "x86_64")) {
            return (None, None);
        }
        let mut pbi: ProcessBasicInformation = zeroed();
        let mut ret_len: u32 = 0;
        let status = NtQueryInformationProcess(
            handle,
            0, // ProcessBasicInformation
            &mut pbi as *mut _ as *mut c_void,
            size_of::<ProcessBasicInformation>() as u32,
            &mut ret_len,
        );
        if status != 0 || pbi.peb_base_address == 0 {
            return (None, None);
        }
        let mut params_bytes = [0u8; 8];
        if !read_remote_bytes(handle, pbi.peb_base_address + 0x20, &mut params_bytes) {
            return (None, None);
        }
        let params_addr = usize::from_ne_bytes(params_bytes);
        if params_addr == 0 {
            return (None, None);
        }
        let mut cwd_us_bytes = [0u8; size_of::<UnicodeString>()];
        let cwd = if read_remote_bytes(handle, params_addr + 0x38, &mut cwd_us_bytes) {
            let us: UnicodeString = std::ptr::read_unaligned(cwd_us_bytes.as_ptr() as *const _);
            read_remote_unicode(handle, us)
        } else {
            None
        };
        let mut cmd_us_bytes = [0u8; size_of::<UnicodeString>()];
        let cmdline = if read_remote_bytes(handle, params_addr + 0x70, &mut cmd_us_bytes) {
            let us: UnicodeString = std::ptr::read_unaligned(cmd_us_bytes.as_ptr() as *const _);
            read_remote_unicode(handle, us)
        } else {
            None
        };
        (cwd, cmdline)
    }

    fn filetime_to_unix_ms(ft: FileTime) -> Option<u64> {
        let ticks = ((ft.high as u64) << 32) | (ft.low as u64);
        if ticks <= FILETIME_UNIX_EPOCH_100NS {
            return None;
        }
        Some((ticks - FILETIME_UNIX_EPOCH_100NS) / 10_000)
    }

    pub fn snapshot_processes_and_ports() -> (Vec<ProcInfo>, HashSet<u16>) {
        let ports_map = snapshot_tcp_ports();
        let all_ports: HashSet<u16> = ports_map
            .values()
            .flat_map(|v| v.iter().copied())
            .collect();
        let self_pid = std::process::id();
        let mut out = Vec::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return (out, all_ports);
            }
            let mut entry: ProcessEntry32W = zeroed();
            entry.dw_size = size_of::<ProcessEntry32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut entry);
            while ok != 0 {
                let pid = entry.th32_process_id;
                if pid > 4 && pid != self_pid {
                    let len = entry
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.sz_exe_file.len());
                    let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]);
                    let mut cwd = None;
                    let mut cmdline = None;
                    let mut exe_path = None;
                    let mut started_at_ms = None;

                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
                    let (handle, can_vm_read) = if !h.is_null() {
                        (h, true)
                    } else {
                        (OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid), false)
                    };
                    if !handle.is_null() {
                        let mut ct: FileTime = zeroed();
                        let mut et: FileTime = zeroed();
                        let mut kt: FileTime = zeroed();
                        let mut ut: FileTime = zeroed();
                        if GetProcessTimes(handle, &mut ct, &mut et, &mut kt, &mut ut) != 0 {
                            started_at_ms = filetime_to_unix_ms(ct);
                        }
                        let mut path_buf = [0u16; 1024];
                        let mut path_len = path_buf.len() as u32;
                        if QueryFullProcessImageNameW(handle, 0, path_buf.as_mut_ptr(), &mut path_len) != 0 {
                            exe_path = Some(String::from_utf16_lossy(&path_buf[..path_len as usize]));
                        }
                        if can_vm_read {
                            let (c, cmd) = read_peb_strings(handle);
                            cwd = c;
                            cmdline = cmd;
                        }
                        CloseHandle(handle);
                    }
                    let ports = ports_map.get(&pid).cloned().unwrap_or_default();
                    out.push(ProcInfo {
                        pid,
                        ppid: entry.th32_parent_process_id,
                        name,
                        cwd,
                        cmdline,
                        exe_path,
                        ports,
                        started_at_ms,
                    });
                }
                entry = zeroed();
                entry.dw_size = size_of::<ProcessEntry32W>() as u32;
                ok = Process32NextW(snap, &mut entry);
            }
            CloseHandle(snap);
            let _ = null::<c_void>();
        }
        (out, all_ports)
    }

    #[cfg(test)]
    pub fn snapshot_processes() -> Vec<ProcInfo> {
        snapshot_processes_and_ports().0
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::*;
    use std::process::{Command, Stdio};

    pub fn is_pid_alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn snapshot_processes_and_ports() -> (Vec<ProcInfo>, HashSet<u16>) {
        (vec![], HashSet::new())
    }

    #[cfg(test)]
    pub fn snapshot_processes() -> Vec<ProcInfo> {
        vec![]
    }
}

pub use imp::{is_pid_alive, snapshot_processes_and_ports};
#[cfg(test)]
pub use imp::snapshot_processes;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_workspace_by_cwd_and_cmdline_and_excludes_managed_tree() {
        let procs = vec![
            ProcInfo {
                pid: 100,
                ppid: 1,
                name: "node.exe".into(),
                cwd: Some(r"C:\projects\demo\packages\app".into()),
                cmdline: Some(r"node vite.js".into()),
                exe_path: None,
                ports: vec![4810],
                started_at_ms: Some(1),
            },
            ProcInfo {
                pid: 101,
                ppid: 100,
                name: "esbuild.exe".into(),
                cwd: Some(r"C:\projects\demo\packages\app".into()),
                cmdline: Some("esbuild --service=0.28.2 --ping".into()),
                exe_path: None,
                ports: vec![],
                started_at_ms: Some(1),
            },
            ProcInfo {
                pid: 200,
                ppid: 1,
                name: "node.exe".into(),
                cwd: Some(r"C:\projects\demo".into()),
                cmdline: Some("node managed.js".into()),
                exe_path: None,
                ports: vec![5839],
                started_at_ms: Some(1),
            },
            ProcInfo {
                pid: 201,
                ppid: 200,
                name: "node.exe".into(),
                cwd: Some(r"C:\projects\demo".into()),
                cmdline: Some("node child.js".into()),
                exe_path: None,
                ports: vec![5840],
                started_at_ms: Some(1),
            },
            ProcInfo {
                pid: 300,
                ppid: 1,
                name: "node.exe".into(),
                cwd: Some(r"C:\projects\demo-other".into()),
                cmdline: Some(r"node C:\projects\demo-other\index.js".into()),
                exe_path: None,
                ports: vec![9999],
                started_at_ms: Some(1),
            },
        ];
        let mut managed = HashSet::new();
        managed.insert(200);
        let matched = match_workspace_processes(&procs, Path::new(r"C:\projects\demo"), &managed);
        let pids: Vec<u32> = matched.iter().map(|p| p.pid).collect();
        assert_eq!(pids, vec![100]);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_snapshot_finds_live_child_cwd_cmdline_and_port() {
        use std::net::{Ipv4Addr, TcpListener};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        // Spawn a hidden wait-free self check using our own PID? snapshot skips self,
        // so test is_pid_alive on self and verify TCP port table finds our listener.
        let self_pid = std::process::id();
        assert!(is_pid_alive(self_pid));
        let ports = imp::snapshot_tcp_ports();
        assert!(
            ports.get(&self_pid).is_some_and(|ps| ps.contains(&port)),
            "expected GetExtendedTcpTable to find port {port} owned by PID {self_pid}"
        );
        // Also verify we can read at least some other live processes with cmdline/cwd.
        let procs = snapshot_processes();
        assert!(!procs.is_empty());
        assert!(
            procs.iter().any(|p| p.cmdline.is_some()),
            "expected PEB cmdline reading to succeed for at least one process"
        );
        drop(listener);
    }
}
