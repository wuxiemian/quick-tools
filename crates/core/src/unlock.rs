//! Finding and releasing file/folder locks.
//!
//! Windows' Restart Manager (`rstrtmgr.dll`) tracks which applications and
//! services use a file, so it can answer "who is keeping this file open?"
//! without scanning every process handle. Folders are expanded to the files
//! they contain because the Restart Manager only accepts files as resources.
//!
//! "Unlocking" terminates the detected processes directly. That is stronger
//! than sending close messages: applications cannot refuse, but unsaved work
//! in those processes is lost. A small set of critical system processes,
//! service hosts, the current process and Explorer (unless explicitly
//! allowed) are never terminated, and a process's start time is checked
//! before termination so a recycled PID is not killed by mistake.

use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS, FILETIME};
use windows::Win32::System::RestartManager::{
    RmConsole, RmCritical, RmEndSession, RmExplorer, RmGetList, RmMainWindow, RmOtherWindow,
    RmRegisterResources, RmService, RmStartSession, CCH_RM_SESSION_KEY, RM_APP_TYPE,
    RM_PROCESS_INFO, RM_UNIQUE_PROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

const DEFAULT_MAX_FILES: usize = 10_000;
const RESOURCE_CHUNK: usize = 512;

/// The kind of application reported by the Restart Manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppType {
    Unknown,
    MainWindow,
    OtherWindow,
    Service,
    Explorer,
    Console,
    Critical,
}

impl AppType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::MainWindow => "application",
            Self::OtherWindow => "otherWindow",
            Self::Service => "service",
            Self::Explorer => "explorer",
            Self::Console => "console",
            Self::Critical => "critical",
        }
    }
}

/// One process (or service) that holds a registered resource.
#[derive(Clone, Debug)]
pub struct LockedProcess {
    pub pid: u32,
    pub name: String,
    pub service: String,
    pub app_type: AppType,
    pub restartable: bool,
    start_time: FILETIME,
}

impl LockedProcess {
    fn from_rm(info: &RM_PROCESS_INFO) -> Self {
        let pid = info.Process.dwProcessId;
        let service = wide_array_to_string(&info.strServiceShortName);
        let mut name = wide_array_to_string(&info.strAppName).trim().to_string();
        if name.is_empty() {
            name = process_image_name(pid).unwrap_or_default();
        }
        if name.is_empty() {
            name = if service.is_empty() {
                format!("PID {pid}")
            } else {
                service.clone()
            };
        }
        Self {
            pid,
            name,
            service,
            app_type: map_app_type(info.ApplicationType),
            restartable: info.bRestartable.as_bool(),
            start_time: info.Process.ProcessStartTime,
        }
    }
}

/// Locks found for one invocation.
#[derive(Clone, Debug)]
pub struct LockReport {
    pub processes: Vec<LockedProcess>,
    pub files: usize,
    /// Set when the folder contains more files than `max_files`.
    pub truncated: bool,
    /// Files whose lock information could not be queried (for example
    /// `pagefile.sys` or files protected from the current user).
    pub unchecked: usize,
}

/// Options shared by `proc.fileLocks` and `proc.unlock`.
#[derive(Clone, Debug)]
pub struct UnlockOptions {
    /// Allow terminating `explorer.exe`. Off by default because restarting
    /// Explorer closes all folder windows.
    pub include_explorer: bool,
    /// Allow terminating processes reported as services. Off by default to
    /// keep system services out of reach.
    pub include_services: bool,
    /// Extra process or service names that must never be terminated.
    pub protect: Vec<String>,
    /// Maximum number of files registered for one invocation (folders are
    /// scanned recursively until this limit).
    pub max_files: usize,
    /// How long to wait for terminated processes to exit before re-checking
    /// locks. Clamped to 10 seconds.
    pub wait_ms: u64,
}

impl Default for UnlockOptions {
    fn default() -> Self {
        Self {
            include_explorer: false,
            include_services: false,
            protect: Vec::new(),
            max_files: DEFAULT_MAX_FILES,
            wait_ms: 800,
        }
    }
}

/// Result of a force-unlock operation.
#[derive(Clone, Debug)]
pub struct UnlockResult {
    pub report: LockReport,
    pub terminated: Vec<LockedProcess>,
    pub skipped: Vec<(LockedProcess, String)>,
    pub failed: Vec<(LockedProcess, String)>,
    pub remaining: Vec<LockedProcess>,
    pub dry_run: bool,
}

struct Resources {
    paths: Vec<PathBuf>,
    files: usize,
    truncated: bool,
}

/// Finds processes that currently use `paths`.
pub fn file_locks(paths: &[PathBuf], options: &UnlockOptions) -> Result<LockReport, String> {
    let resources = collect_resources(paths, options.max_files)?;
    let (processes, unchecked) = query_locks(&resources.paths)?;
    Ok(LockReport {
        processes,
        files: resources.files,
        truncated: resources.truncated,
        unchecked,
    })
}

/// Finds and terminates processes that use `paths`.
///
/// Processes for which [`protected_reason`] returns a reason are skipped.
/// In dry-run mode the report is produced but no process is touched.
pub fn unlock(
    paths: &[PathBuf],
    options: &UnlockOptions,
    dry_run: bool,
) -> Result<UnlockResult, String> {
    let resources = collect_resources(paths, options.max_files)?;
    let (processes, unchecked) = query_locks(&resources.paths)?;
    let report = LockReport {
        processes: processes.clone(),
        files: resources.files,
        truncated: resources.truncated,
        unchecked,
    };

    let mut terminated = Vec::new();
    let mut skipped = Vec::new();
    let mut failed = Vec::new();
    let mut handles = Vec::new();

    for process in &processes {
        if let Some(reason) = protected_reason(process, options) {
            crate::log::info(&format!(
                "跳过占用进程 {}（PID {}）：{reason}",
                process.name, process.pid
            ));
            skipped.push((process.clone(), reason));
            continue;
        }
        if dry_run {
            crate::log::info(&format!(
                "[dry-run] 将结束占用进程 {}（PID {}）",
                process.name, process.pid
            ));
            continue;
        }
        match terminate_process(process) {
            Ok(handle) => {
                crate::log::info(&format!(
                    "已结束占用进程 {}（PID {}）",
                    process.name, process.pid
                ));
                terminated.push(process.clone());
                handles.push(handle);
            }
            Err(error) => {
                crate::log::warn(&format!(
                    "结束占用进程 {}（PID {}）失败：{error}",
                    process.name, process.pid
                ));
                failed.push((process.clone(), error));
            }
        }
    }

    if dry_run {
        return Ok(UnlockResult {
            report,
            terminated,
            skipped,
            failed,
            remaining: processes,
            dry_run: true,
        });
    }

    wait_for_exit(&handles, options.wait_ms);

    let remaining = if terminated.is_empty() && failed.is_empty() {
        processes
    } else {
        match query_locks(&resources.paths) {
            Ok((remaining, _)) => remaining,
            Err(error) => {
                crate::log::warn(&format!("解除占用后重新检查失败：{error}"));
                Vec::new()
            }
        }
    };

    Ok(UnlockResult {
        report,
        terminated,
        skipped,
        failed,
        remaining,
        dry_run: false,
    })
}

/// Returns why `process` must not be terminated, or `None` when it is safe.
pub fn protected_reason(process: &LockedProcess, options: &UnlockOptions) -> Option<String> {
    protected_reason_for(process, options, std::process::id())
}

fn protected_reason_for(
    process: &LockedProcess,
    options: &UnlockOptions,
    current_pid: u32,
) -> Option<String> {
    if process.pid == 0 {
        return Some("无效的进程 ID".to_string());
    }
    if process.pid == current_pid {
        return Some("当前 QuickTools 进程".to_string());
    }
    if process.app_type == AppType::Critical {
        return Some("系统关键进程".to_string());
    }

    let name = normalize_process_name(&process.name);
    let service = normalize_process_name(&process.service);
    for entry in &options.protect {
        let entry = normalize_process_name(entry);
        if !entry.is_empty() && (entry == name || entry == service) {
            return Some("受保护名单中的进程".to_string());
        }
    }
    if is_core_system_process(&name) {
        return Some("系统关键进程".to_string());
    }
    if process.app_type == AppType::Explorer && !options.include_explorer {
        return Some("资源管理器（默认保护；可设置 includeExplorer 允许结束）".to_string());
    }
    if name == "explorer" && !options.include_explorer {
        return Some("资源管理器（默认保护；可设置 includeExplorer 允许结束）".to_string());
    }
    if process.app_type == AppType::Service && !options.include_services {
        return Some("系统服务（默认保护；可设置 includeServices 允许结束）".to_string());
    }
    None
}

/// Processes that are never safe to terminate. This list is intentionally
/// conservative; users can only add names, not remove these.
const CORE_SYSTEM_PROCESSES: &[&str] = &[
    "system",
    "system idle process",
    "idle",
    "registry",
    "memory compression",
    "memcompression",
    "smss",
    "csrss",
    "wininit",
    "winlogon",
    "logonui",
    "services",
    "lsass",
    "lsaiso",
    "fontdrvhost",
    "dwm",
    "sihost",
    "svchost",
    "wudfhost",
    "msmpeng",
    "nissrv",
    "securityhealthservice",
    "securityhealthsystray",
    "quicktoolslauncher",
    "quicktoolsshell",
];

fn is_core_system_process(name: &str) -> bool {
    CORE_SYSTEM_PROCESSES.contains(&name)
}

fn normalize_process_name(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    value
        .strip_suffix(".exe")
        .unwrap_or(&value)
        .trim()
        .to_string()
}

fn map_app_type(value: RM_APP_TYPE) -> AppType {
    if value == RmMainWindow {
        AppType::MainWindow
    } else if value == RmOtherWindow {
        AppType::OtherWindow
    } else if value == RmService {
        AppType::Service
    } else if value == RmExplorer {
        AppType::Explorer
    } else if value == RmConsole {
        AppType::Console
    } else if value == RmCritical {
        AppType::Critical
    } else {
        AppType::Unknown
    }
}

fn wide_array_to_string(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

fn process_image_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = vec![0u16; 1024];
    let mut size = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.ok()?;
    buffer.truncate(size as usize);
    Path::new(&String::from_utf16_lossy(&buffer))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn terminate_process(
    process: &LockedProcess,
) -> Result<windows::Win32::Foundation::HANDLE, String> {
    if process.pid == 0 {
        return Err("PID 无效".to_string());
    }
    let handle = unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            process.pid,
        )
    }
    .map_err(|error| format!("打开进程失败：{error}"))?;

    let result = (|| -> Result<(), String> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
            .map_err(|error| format!("读取进程启动时间失败：{error}"))?;
        if creation.dwLowDateTime != process.start_time.dwLowDateTime
            || creation.dwHighDateTime != process.start_time.dwHighDateTime
        {
            return Err("进程已退出或 PID 已被复用".to_string());
        }
        unsafe { TerminateProcess(handle, 1) }.map_err(|error| format!("终止进程失败：{error}"))
    })();

    match result {
        Ok(()) => Ok(handle),
        Err(error) => {
            unsafe {
                let _ = CloseHandle(handle);
            }
            Err(error)
        }
    }
}

fn wait_for_exit(handles: &[windows::Win32::Foundation::HANDLE], wait_ms: u64) {
    if handles.is_empty() {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(wait_ms.min(10_000));
    for handle in handles {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = remaining.as_millis().min(u128::from(u32::MAX)) as u32;
        unsafe {
            let _ = WaitForSingleObject(*handle, timeout);
            let _ = CloseHandle(*handle);
        }
    }
}

// ---------------------------------------------------------------------------
// Resource collection
// ---------------------------------------------------------------------------

fn absolute_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Expands files and folders into a deduplicated list of files. Directories
/// are not registered with the Restart Manager: it accepts directory paths
/// but then refuses to return a process list, so folders are represented by
/// every file they contain.
fn collect_resources(paths: &[PathBuf], max_files: usize) -> Result<Resources, String> {
    let max_files = max_files.max(1);
    let mut resources = Vec::new();
    let mut seen = HashSet::new();
    let mut files = 0usize;
    let mut truncated = false;

    'inputs: for input in paths {
        let path = absolute_path(input);
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("无法读取路径 {}：{error}", path.display()))?;
        if metadata.is_file() || (metadata.file_type().is_symlink() && path.is_file()) {
            if resources.len() >= max_files {
                truncated = true;
                break;
            }
            if push_resource(&mut resources, &mut seen, &path) {
                files += 1;
            }
            continue;
        }
        if !metadata.is_dir() && !path.is_dir() {
            return Err(format!("不支持的路径类型：{}", path.display()));
        }

        let mut pending = vec![path];
        while let Some(directory) = pending.pop() {
            let entries = match std::fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) => {
                    crate::log::warn(&format!(
                        "跳过无法读取的目录 {}：{error}",
                        directory.display()
                    ));
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => continue,
                };
                let file_type = match entry.file_type() {
                    Ok(file_type) => file_type,
                    Err(_) => continue,
                };
                // Do not follow junctions/symlinks: a link cycle would make
                // the scan unbounded.
                if file_type.is_symlink() {
                    continue;
                }
                if file_type.is_dir() {
                    pending.push(entry.path());
                } else if file_type.is_file() {
                    if resources.len() >= max_files {
                        truncated = true;
                        break 'inputs;
                    }
                    if push_resource(&mut resources, &mut seen, &entry.path()) {
                        files += 1;
                    }
                }
            }
        }
    }

    Ok(Resources {
        paths: resources,
        files,
        truncated,
    })
}

fn push_resource(resources: &mut Vec<PathBuf>, seen: &mut HashSet<String>, path: &Path) -> bool {
    let key = path.to_string_lossy().to_ascii_lowercase();
    if !seen.insert(key) {
        return false;
    }
    resources.push(path.to_path_buf());
    true
}

// ---------------------------------------------------------------------------
// Restart Manager session
// ---------------------------------------------------------------------------

struct RmSession {
    handle: u32,
}

impl RmSession {
    fn start() -> Result<Self, u32> {
        let mut handle = 0u32;
        let mut key = vec![0u16; CCH_RM_SESSION_KEY as usize + 1];
        let status = unsafe { RmStartSession(&mut handle, None, PWSTR(key.as_mut_ptr())) };
        if status != ERROR_SUCCESS {
            return Err(status.0);
        }
        Ok(Self { handle })
    }
}

impl Drop for RmSession {
    fn drop(&mut self) {
        unsafe {
            let _ = RmEndSession(self.handle);
        }
    }
}

enum QueryError {
    Start(u32),
    Register(u32),
    List(u32),
}

impl QueryError {
    fn message(&self) -> String {
        match self {
            Self::Start(code) => format!("启动 Restart Manager 会话失败（错误码 {code}）"),
            Self::Register(code) => format!("注册文件到 Restart Manager 失败（错误码 {code}）"),
            Self::List(code) => format!("读取占用进程列表失败（错误码 {code}）"),
        }
    }
}

fn query_chunk(resources: &[PathBuf]) -> Result<Vec<LockedProcess>, QueryError> {
    let session = RmSession::start().map_err(QueryError::Start)?;

    let wide: Vec<Vec<u16>> = resources
        .iter()
        .map(|path| {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        })
        .collect();
    let pointers: Vec<PCWSTR> = wide.iter().map(|value| PCWSTR(value.as_ptr())).collect();

    let status = unsafe {
        RmRegisterResources(
            session.handle,
            Some(&pointers),
            None::<&[RM_UNIQUE_PROCESS]>,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(QueryError::Register(status.0));
    }

    let mut needed = 0u32;
    let mut reasons = 0u32;
    for _ in 0..4 {
        // Ask how many entries are needed. A lock can appear or disappear
        // between the two calls, so retry a few times when the list grows.
        let mut count = 0u32;
        let status =
            unsafe { RmGetList(session.handle, &mut needed, &mut count, None, &mut reasons) };
        if status == ERROR_SUCCESS {
            return Ok(Vec::new());
        }
        if status != ERROR_MORE_DATA || needed == 0 {
            return Err(QueryError::List(status.0));
        }

        let mut infos = vec![RM_PROCESS_INFO::default(); needed as usize];
        let mut needed_again = needed;
        let mut count = needed;
        let status = unsafe {
            RmGetList(
                session.handle,
                &mut needed_again,
                &mut count,
                Some(infos.as_mut_ptr()),
                &mut reasons,
            )
        };
        if status == ERROR_SUCCESS {
            infos.truncate((count as usize).min(infos.len()));
            return Ok(infos.iter().map(LockedProcess::from_rm).collect());
        }
        if status != ERROR_MORE_DATA {
            return Err(QueryError::List(status.0));
        }
        needed = needed_again;
    }
    Err(QueryError::List(ERROR_MORE_DATA.0))
}

/// Queries locks in chunks. A batch that contains an inaccessible file (for
/// example `System32\config\SAM`) makes `RmGetList` return an error for the
/// whole batch, so failed batches are split until the offending paths are
/// isolated and can be skipped individually.
fn query_locks(resources: &[PathBuf]) -> Result<(Vec<LockedProcess>, usize), String> {
    if resources.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let mut unchecked = 0usize;
    let mut last_error: Option<String> = None;

    for chunk in resources.chunks(RESOURCE_CHUNK) {
        query_slice(
            chunk,
            &mut merged,
            &mut seen,
            &mut unchecked,
            &mut last_error,
        )?;
    }

    if merged.is_empty() && unchecked >= resources.len() {
        return Err(format!(
            "无法读取占用信息：{}",
            last_error.unwrap_or_else(|| "未知错误".to_string())
        ));
    }
    Ok((merged, unchecked))
}

fn query_slice(
    resources: &[PathBuf],
    merged: &mut Vec<LockedProcess>,
    seen: &mut HashSet<(u32, u32, u32)>,
    unchecked: &mut usize,
    last_error: &mut Option<String>,
) -> Result<(), String> {
    match query_chunk(resources) {
        Ok(processes) => {
            for process in processes {
                let key = (
                    process.pid,
                    process.start_time.dwLowDateTime,
                    process.start_time.dwHighDateTime,
                );
                if seen.insert(key) {
                    merged.push(process);
                }
            }
            Ok(())
        }
        Err(QueryError::Start(code)) => {
            Err(format!("启动 Restart Manager 会话失败（错误码 {code}）"))
        }
        Err(error) if resources.len() == 1 => {
            crate::log::warn(&format!(
                "跳过无法读取占用信息的路径 {}：{}",
                resources[0].display(),
                error.message()
            ));
            *unchecked += 1;
            *last_error = Some(error.message());
            Ok(())
        }
        Err(_) => {
            let mid = resources.len() / 2;
            query_slice(&resources[..mid], merged, seen, unchecked, last_error)?;
            query_slice(&resources[mid..], merged, seen, unchecked, last_error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_base(name: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("QuickToolsUnlock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test base");
        base
    }

    #[test]
    fn expands_folders_and_deduplicates() {
        let base = test_base("expand");
        std::fs::write(base.join("a.txt"), "a").unwrap();
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("sub").join("b.txt"), "b").unwrap();

        let resources = collect_resources(&[base.clone(), base.join("a.txt")], 100).unwrap();
        assert_eq!(resources.files, 2);
        assert!(!resources.truncated);
        assert_eq!(resources.paths.len(), 2);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn stops_at_max_files() {
        let base = test_base("limit");
        for index in 0..5 {
            std::fs::write(base.join(format!("{index}.txt")), "x").unwrap();
        }
        let resources = collect_resources(std::slice::from_ref(&base), 3).unwrap();
        assert_eq!(resources.files, 3);
        assert_eq!(resources.paths.len(), 3);
        assert!(resources.truncated);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reports_no_locks_for_idle_file() {
        let base = test_base("idle");
        let file = base.join("idle.txt");
        std::fs::write(&file, "x").unwrap();
        let report = file_locks(&[file], &UnlockOptions::default()).unwrap();
        assert!(report.processes.is_empty());
        assert_eq!(report.files, 1);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn core_processes_and_user_protections_are_skipped() {
        let process = LockedProcess {
            pid: 4242,
            name: "example.exe".to_string(),
            service: String::new(),
            app_type: AppType::MainWindow,
            restartable: true,
            start_time: FILETIME::default(),
        };
        let options = UnlockOptions {
            protect: vec!["Example".to_string()],
            ..Default::default()
        };
        assert!(protected_reason_for(&process, &options, 1).is_some());

        let explorer = LockedProcess {
            app_type: AppType::Explorer,
            name: "explorer.exe".to_string(),
            ..process.clone()
        };
        assert!(protected_reason_for(&explorer, &options, 1).is_some());
        let allow_explorer = UnlockOptions {
            include_explorer: true,
            ..Default::default()
        };
        assert!(protected_reason_for(&explorer, &allow_explorer, 1).is_none());

        let critical = LockedProcess {
            app_type: AppType::Critical,
            name: "System".to_string(),
            ..process
        };
        assert!(protected_reason_for(&critical, &allow_explorer, 1).is_some());
    }

    #[test]
    fn detects_a_lock_held_by_a_child_process() {
        let base = test_base("lock");
        let file = base.join("locked.txt");
        std::fs::write(&file, "x").unwrap();

        // `ping` keeps the redirected file open for the lifetime of the child.
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/C", "ping -n 20 127.0.0.1 >"])
            .arg(&file)
            .spawn()
            .expect("spawn lock holder");

        let mut found = None;
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            let report = file_locks(std::slice::from_ref(&file), &UnlockOptions::default())
                .expect("query locks");
            if report
                .processes
                .iter()
                .any(|process| process.pid == child.id())
            {
                found = Some(report);
                break;
            }
        }

        let report = found.expect("child process should hold the file lock");
        assert!(report
            .processes
            .iter()
            .any(|process| process.pid == child.id()));

        let result = unlock(
            std::slice::from_ref(&file),
            &UnlockOptions::default(),
            false,
        )
        .expect("unlock file");
        assert!(
            result
                .terminated
                .iter()
                .any(|process| process.pid == child.id()),
            "child should be terminated: {:?}",
            result.failed
        );
        assert!(!result
            .remaining
            .iter()
            .any(|process| process.pid == child.id()));

        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&base);
    }
}
