//! Embedded Rhai scripting for configurable context-menu actions.
//!
//! Scripts run in one of two modes:
//!
//! * `inline` — on the Explorer menu thread. UI operations (including
//!   `ui.beginRename`) are available, but the script should finish quickly.
//! * `background` — on a worker thread. Slow process calls are fine, but
//!   `ui.beginRename` is rejected because there is no Explorer view to drive.
//!
//! The script API is split into four objects: `system`, `fs`, `proc` and `ui`.

use crate::config::{ErrorUi, Invocation, ScriptMode, ScriptSpec};
use crate::host::Host;
use crate::launch::quote_arg;
use crate::{log, platform, ExecutionContext};
use md5::Md5;
use rhai::module_resolvers::FileModuleResolver;
use rhai::serde::{from_dynamic, to_dynamic};
use rhai::{Array, Blob, Dynamic, Engine, EvalAltResult, Map, Position, Scope};
use sha2::{Digest, Sha256, Sha512};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows::Win32::Globalization::{
    GetACP, GetOEMCP, MultiByteToWideChar, WideCharToMultiByte, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, WaitForSingleObject, CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, INFINITE,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CAPTURE_LIMIT: usize = 1024 * 1024;
const TEXT_LIMIT: usize = 8 * 1024 * 1024;
const MAX_LIST_ENTRIES: usize = 10_000;
const TIMEOUT_TOKEN: &str = "QuickToolsTimeout";

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

const MAX_OPERATIONS: u64 = 5_000_000;
const MAX_CALL_LEVELS: usize = 64;
const MAX_EXPR_DEPTH: usize = 64;
const MAX_STRING_SIZE: usize = 8 * 1024 * 1024;
const MAX_ARRAY_SIZE: usize = 10_000;
const MAX_MAP_SIZE: usize = 10_000;

// ---------------------------------------------------------------------------
// Detached workers
// ---------------------------------------------------------------------------

/// Worker tasks that outlive the script that started them: tray notifications
/// and threads that write stdin to an asynchronously launched process.
static PENDING_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct WorkerGuard;

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        PENDING_WORKERS.fetch_sub(1, Ordering::AcqRel);
    }
}

fn track_worker() -> WorkerGuard {
    PENDING_WORKERS.fetch_add(1, Ordering::AcqRel);
    WorkerGuard
}

/// Waits up to `timeout` for workers started by scripts to finish.
///
/// A script process (the launcher) owns these threads. It must not exit while
/// they are still running, otherwise tray notifications disappear early and
/// stdin that is still being written to a child process is truncated.
pub fn wait_for_detached_workers(timeout: Duration) {
    let started = Instant::now();
    while PENDING_WORKERS.load(Ordering::Acquire) > 0 {
        if started.elapsed() >= timeout {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------
// Runtime context
// ---------------------------------------------------------------------------

struct Runtime {
    invocation: Invocation,
    host: Rc<dyn Host>,
    dry_run: bool,
    mode: ScriptMode,
    origin: String,
    timeout: Option<Rc<TimeoutClock>>,
    params: Dynamic,
    command_id: String,
    command_title: String,
    progress: RefCell<Option<crate::dialog::ProgressWindow>>,
}

impl Runtime {
    fn base_dir(&self) -> Option<&Path> {
        self.invocation.base_dir.as_deref()
    }

    fn resolve(&self, path: &Path) -> PathBuf {
        platform::resolve_path(self.base_dir(), path)
    }

    fn log(&self, message: &str) {
        log::info(&format!("[脚本 {}] {message}", self.origin));
    }

    /// Runs a blocking UI call without counting its time against the script
    /// timeout. Message boxes can stay open for as long as the user needs.
    fn paused<T>(&self, action: impl FnOnce() -> T) -> T {
        match &self.timeout {
            Some(clock) => clock.run_paused(action),
            None => action(),
        }
    }

    fn start_progress(&self, label: &str, title: &str, cancelable: bool) -> Result<(), String> {
        if let Some(window) = self.progress.borrow().as_ref() {
            window.set_label(label);
            return Ok(());
        }
        let window = crate::dialog::ProgressWindow::open(title, label, cancelable)?;
        *self.progress.borrow_mut() = Some(window);
        Ok(())
    }

    fn stop_progress(&self) {
        let window = self.progress.borrow_mut().take();
        drop(window);
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.progress.get_mut().take();
    }
}

/// Wall-clock limit for a script. Time spent waiting on user interaction is
/// excluded, so `ui.alert`/`ui.confirm` do not make an inline script fail with
/// a timeout right after the dialog closes.
struct TimeoutClock {
    started: Instant,
    limit: Duration,
    paused: Cell<Duration>,
    pause_started: Cell<Option<Instant>>,
}

impl TimeoutClock {
    fn new(limit: Duration) -> Self {
        Self {
            started: Instant::now(),
            limit,
            paused: Cell::new(Duration::ZERO),
            pause_started: Cell::new(None),
        }
    }

    fn pause(&self) {
        if self.pause_started.get().is_none() {
            self.pause_started.set(Some(Instant::now()));
        }
    }

    fn resume(&self) {
        if let Some(started) = self.pause_started.take() {
            self.paused.set(self.paused.get() + started.elapsed());
        }
    }

    fn elapsed(&self) -> Duration {
        let current_pause = self
            .pause_started
            .get()
            .map(|started| started.elapsed())
            .unwrap_or_default();
        self.started
            .elapsed()
            .saturating_sub(self.paused.get() + current_pause)
    }

    fn expired(&self) -> bool {
        self.elapsed() > self.limit
    }

    fn run_paused<T>(&self, action: impl FnOnce() -> T) -> T {
        self.pause();
        let result = action();
        self.resume();
        result
    }
}

#[derive(Clone, Debug)]
struct PathValue(PathBuf);

impl PathValue {
    fn text(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

fn eval_error(message: impl Into<String>) -> Box<EvalAltResult> {
    Box::new(EvalAltResult::ErrorRuntime(
        Dynamic::from(message.into()),
        Position::NONE,
    ))
}

fn stringify(value: &Dynamic) -> Option<String> {
    if let Some(path) = value.clone().try_cast::<PathValue>() {
        return Some(path.text());
    }
    value.clone().into_string().ok()
}

fn json_stringify(value: &Dynamic, pretty: bool) -> Result<String, String> {
    let value: serde_json::Value =
        from_dynamic(value).map_err(|error| format!("值无法转换为 JSON：{error}"))?;
    if pretty {
        serde_json::to_string_pretty(&value)
    } else {
        serde_json::to_string(&value)
    }
    .map_err(|error| format!("JSON 序列化失败：{error}"))
}

fn dynamic_path(value: &Dynamic) -> Option<PathBuf> {
    if let Some(path) = value.clone().try_cast::<PathValue>() {
        return Some(path.0);
    }
    value.clone().into_string().ok().map(PathBuf::from)
}

fn path_arg(value: &Dynamic) -> Result<PathBuf, String> {
    dynamic_path(value).ok_or_else(|| "路径参数必须是字符串或 Path".to_string())
}

fn paths_from_dynamic(value: &Dynamic) -> Result<Vec<PathBuf>, String> {
    if let Some(array) = value.clone().try_cast::<Array>() {
        if array.is_empty() {
            return Err("路径列表不能为空".to_owned());
        }
        array.iter().map(path_arg).collect()
    } else {
        Ok(vec![path_arg(value)?])
    }
}

fn bool_option(map: &Map, name: &str, default: bool) -> Result<bool, String> {
    match map.get(name) {
        None => Ok(default),
        Some(value) => value
            .clone()
            .try_cast::<bool>()
            .ok_or_else(|| format!("选项 {name} 必须是布尔值")),
    }
}

fn int_option(map: &Map, name: &str, default: i64) -> Result<i64, String> {
    match map.get(name) {
        None => Ok(default),
        Some(value) => value
            .clone()
            .try_cast::<i64>()
            .ok_or_else(|| format!("选项 {name} 必须是整数")),
    }
}

fn path_option(runtime: &Runtime, map: &Map, name: &str) -> Result<Option<PathBuf>, String> {
    match map.get(name) {
        None => Ok(None),
        Some(value) => Ok(Some(runtime.resolve(&path_arg(value)?))),
    }
}

// ---------------------------------------------------------------------------
// Built-in object: system
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SystemApi {
    rt: Rc<Runtime>,
}

impl SystemApi {
    fn env(&self, name: &str) -> String {
        std::env::var(name).unwrap_or_default()
    }

    fn env_or(&self, name: &str, fallback: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| fallback.to_string())
    }

    fn log(&self, message: &str) {
        self.rt.log(message);
    }

    fn selected(&self) -> Array {
        self.rt
            .invocation
            .selected
            .iter()
            .cloned()
            .map(|path| Dynamic::from(PathValue(path)))
            .collect()
    }

    fn folder(&self, name: &str) -> Result<PathValue, String> {
        platform::known_folder(name).map(PathValue)
    }
}

fn register_system(engine: &mut Engine) {
    engine.register_get("baseDir", |api: &mut SystemApi| {
        PathValue(api.rt.base_dir().map(Path::to_path_buf).unwrap_or_default())
    });
    engine.register_get("hasBaseDir", |api: &mut SystemApi| {
        api.rt.base_dir().is_some()
    });
    engine.register_get("selected", |api: &mut SystemApi| api.selected());
    engine.register_get("scope", |api: &mut SystemApi| {
        format!("{:?}", api.rt.invocation.scope).to_ascii_lowercase()
    });
    engine.register_get("mode", |api: &mut SystemApi| {
        api.rt.mode.as_str().to_string()
    });
    engine.register_get("dryRun", |api: &mut SystemApi| api.rt.dry_run);
    engine.register_get("origin", |api: &mut SystemApi| api.rt.origin.clone());
    engine.register_get("version", |_api: &mut SystemApi| {
        env!("CARGO_PKG_VERSION").to_string()
    });
    engine.register_get("configDir", |_api: &mut SystemApi| {
        PathValue(
            crate::config::config_path()
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
        )
    });
    engine.register_get("localAppData", |_api: &mut SystemApi| {
        PathValue(
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_default(),
        )
    });
    engine.register_get("homeDir", |_api: &mut SystemApi| {
        PathValue(
            std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_default(),
        )
    });
    engine.register_get("tempDir", |_api: &mut SystemApi| {
        PathValue(std::env::temp_dir())
    });
    engine.register_get("commandId", |api: &mut SystemApi| api.rt.command_id.clone());
    engine.register_get("commandTitle", |api: &mut SystemApi| {
        api.rt.command_title.clone()
    });
    engine.register_get("params", |api: &mut SystemApi| api.rt.params.clone());

    engine.register_fn("env", |_api: &mut SystemApi, name: &str| -> String {
        _api.env(name)
    });
    engine.register_fn(
        "envOr",
        |_api: &mut SystemApi, name: &str, fallback: &str| -> String {
            _api.env_or(name, fallback)
        },
    );
    engine.register_fn("log", |_api: &mut SystemApi, message: &str| {
        _api.log(message);
    });
    engine.register_fn("uuid", |_api: &mut SystemApi| -> String {
        platform::new_guid()
    });
    engine.register_fn("timestamp", |_api: &mut SystemApi| -> i64 {
        platform::unix_timestamp_ms()
    });
    engine.register_fn("expand", |_api: &mut SystemApi, text: &str| -> String {
        platform::expand_env(text)
    });
    engine.register_fn(
        "jsonParse",
        |_api: &mut SystemApi, text: &str| -> Result<Dynamic, Box<EvalAltResult>> {
            let value: serde_json::Value = serde_json::from_str(text)
                .map_err(|error| eval_error(format!("JSON 解析失败：{error}")))?;
            to_dynamic(value).map_err(|error| eval_error(format!("JSON 转换失败：{error}")))
        },
    );
    engine.register_fn(
        "jsonStringify",
        |_api: &mut SystemApi, value: Dynamic| -> Result<String, Box<EvalAltResult>> {
            json_stringify(&value, false).map_err(eval_error)
        },
    );
    engine.register_fn(
        "jsonStringify",
        |_api: &mut SystemApi,
         value: Dynamic,
         pretty: bool|
         -> Result<String, Box<EvalAltResult>> {
            json_stringify(&value, pretty).map_err(eval_error)
        },
    );
    engine.register_fn(
        "folder",
        |api: &mut SystemApi, name: &str| -> Result<PathValue, Box<EvalAltResult>> {
            api.folder(name).map_err(eval_error)
        },
    );
}

// ---------------------------------------------------------------------------
// Built-in object: fs
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FsApi {
    rt: Rc<Runtime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextEncoding {
    Auto,
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    Ansi,
}

impl TextEncoding {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "utf8" | "utf-8" => Some(Self::Utf8),
            "utf8bom" | "utf8-bom" | "utf8 bom" => Some(Self::Utf8Bom),
            "utf16le" | "utf-16le" | "unicode" => Some(Self::Utf16Le),
            "utf16be" | "utf-16be" => Some(Self::Utf16Be),
            "ansi" | "mbcs" | "system" => Some(Self::Ansi),
            _ => None,
        }
    }

    fn from_options(options: Option<&Map>, default: Self, name: &str) -> Result<Self, String> {
        let Some(options) = options else {
            return Ok(default);
        };
        let Some(value) = options.get("encoding") else {
            return Ok(default);
        };
        let value = stringify(value).ok_or_else(|| String::from("选项 encoding 必须是字符串"))?;
        Self::parse(&value)
            .ok_or_else(|| format!("无法识别的 {name} 编码：{value}（可用：auto、utf8、utf8bom、utf16le、utf16be、ansi）"))
    }

    fn decode(self, bytes: &[u8]) -> Result<String, String> {
        match self {
            Self::Auto => decode_auto(bytes),
            Self::Utf8 => String::from_utf8(bytes.to_vec())
                .map_err(|error| format!("文件不是有效的 UTF-8：{error}")),
            Self::Utf8Bom => {
                let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
                String::from_utf8(bytes.to_vec())
                    .map_err(|error| format!("文件不是有效的 UTF-8：{error}"))
            }
            Self::Utf16Le => decode_utf16(bytes, true),
            Self::Utf16Be => decode_utf16(bytes, false),
            Self::Ansi => decode_ansi(bytes),
        }
    }

    fn encode(self, text: &str) -> Result<Vec<u8>, String> {
        match self {
            Self::Auto | Self::Utf8 => Ok(text.as_bytes().to_vec()),
            Self::Utf8Bom => {
                let mut bytes = Vec::with_capacity(text.len() + 3);
                bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                bytes.extend_from_slice(text.as_bytes());
                Ok(bytes)
            }
            Self::Utf16Le => Ok(encode_utf16(text, true)),
            Self::Utf16Be => Ok(encode_utf16(text, false)),
            Self::Ansi => encode_ansi(text),
        }
    }
}

fn decode_auto(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return TextEncoding::Utf8Bom.decode(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return TextEncoding::Utf16Le.decode(bytes);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return TextEncoding::Utf16Be.decode(bytes);
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => Ok(text),
        Err(_) => decode_ansi(bytes),
    }
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<String, String> {
    let has_bom = (little_endian && bytes.starts_with(&[0xFF, 0xFE]))
        || (!little_endian && bytes.starts_with(&[0xFE, 0xFF]));
    let bytes = if has_bom { &bytes[2..] } else { bytes };
    if bytes.len() % 2 != 0 {
        return Err("UTF-16 文件长度不是偶数".to_owned());
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if little_endian {
                u16::from_le_bytes(*pair)
            } else {
                u16::from_be_bytes(*pair)
            }
        })
        .collect();
    String::from_utf16(&units).map_err(|error| format!("文件不是有效的 UTF-16：{error}"))
}

fn encode_utf16(text: &str, little_endian: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
    if little_endian {
        bytes.extend_from_slice(&[0xFF, 0xFE]);
    } else {
        bytes.extend_from_slice(&[0xFE, 0xFF]);
    }
    for unit in text.encode_utf16() {
        if little_endian {
            bytes.extend_from_slice(&unit.to_le_bytes());
        } else {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
    }
    bytes
}

fn decode_ansi(bytes: &[u8]) -> Result<String, String> {
    let codepage = unsafe { GetACP() };
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let needed = unsafe { MultiByteToWideChar(codepage, flags, bytes, None) };
    if needed <= 0 {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe { MultiByteToWideChar(codepage, flags, bytes, Some(&mut buffer)) };
    if written <= 0 {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    Ok(String::from_utf16_lossy(&buffer[..written as usize]))
}

fn encode_ansi(text: &str) -> Result<Vec<u8>, String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let codepage = unsafe { GetACP() };
    let needed = unsafe {
        WideCharToMultiByte(
            codepage,
            0,
            &units,
            None,
            windows::core::PCSTR::null(),
            None,
        )
    };
    if needed <= 0 {
        return Err("文本无法转换为系统 ANSI 编码（可能包含该代码页不支持的字符）".to_owned());
    }
    let mut buffer = vec![0u8; needed as usize];
    let written = unsafe {
        WideCharToMultiByte(
            codepage,
            0,
            &units,
            Some(&mut buffer),
            windows::core::PCSTR::null(),
            None,
        )
    };
    if written <= 0 {
        return Err("文本无法转换为系统 ANSI 编码".to_owned());
    }
    buffer.truncate(written as usize);
    Ok(buffer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictPolicy {
    Error,
    Overwrite,
    Rename,
}

impl ConflictPolicy {
    fn from_options(options: Option<&Map>) -> Result<Self, String> {
        let Some(options) = options else {
            return Ok(Self::Error);
        };
        let Some(value) = options.get("conflict") else {
            return Ok(Self::Error);
        };
        let value = stringify(value).ok_or_else(|| "选项 conflict 必须是字符串".to_owned())?;
        match value.trim().to_ascii_lowercase().as_str() {
            "error" | "fail" => Ok(Self::Error),
            "overwrite" | "replace" => Ok(Self::Overwrite),
            "rename" | "unique" => Ok(Self::Rename),
            _ => Err(format!(
                "无法识别的 conflict 策略：{value}（可用：error、overwrite、rename）"
            )),
        }
    }
}

/// Normalizes separators, `.` and `..` without touching the filesystem, then
/// lowercases the result so comparisons are case-insensitive on Windows.
fn normalized_path(path: &Path) -> String {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("{}", path.display()).to_lowercase()
}

fn same_path(left: &Path, right: &Path) -> bool {
    normalized_path(left) == normalized_path(right)
}

/// Lexical containment check used to reject copying or moving a directory into
/// itself. Both paths are already resolved to absolute paths by callers.
fn path_is_within(child: &Path, parent: &Path) -> bool {
    let child = normalized_path(child);
    let mut parent = normalized_path(parent);
    if !parent.ends_with('\\') {
        parent.push('\\');
    }
    child.starts_with(&parent)
}

fn unique_target(target: &Path) -> PathBuf {
    let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = target
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("file"));
    let extension = target
        .extension()
        .map(|value| value.to_string_lossy().into_owned());
    for index in 2..10_000u32 {
        let candidate = match &extension {
            Some(extension) => parent.join(format!("{name} ({index}).{extension}")),
            None => parent.join(format!("{name} ({index})")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{name} (copy)"))
}

fn resolve_conflict(from: &Path, to: &Path, policy: ConflictPolicy) -> Result<PathBuf, String> {
    if !to.exists() {
        return Ok(to.to_path_buf());
    }
    match policy {
        ConflictPolicy::Error => Err(format!(
            "目标已存在：{}（可设置 conflict 为 overwrite 或 rename）",
            to.display()
        )),
        ConflictPolicy::Overwrite => {
            if from.is_dir() != to.is_dir() {
                return Err(format!(
                    "源与目标类型不同，无法覆盖：{}（源为{}）",
                    to.display(),
                    if from.is_dir() { "文件夹" } else { "文件" }
                ));
            }
            Ok(to.to_path_buf())
        }
        ConflictPolicy::Rename => Ok(unique_target(to)),
    }
}

fn hash_file<D: Digest>(
    path: &Path,
    mut hasher: D,
    progress: Option<&crate::dialog::ProgressWindow>,
) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("读取文件失败 {}：{error}", path.display()))?;
    let total = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    if let Some(progress) = progress {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        progress.begin_file(&name, total);
    }
    let mut buffer = [0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        if progress.is_some_and(|progress| progress.cancelled()) {
            return Err("已取消".to_string());
        }
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("读取文件失败 {}：{error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        done += read as u64;
        if let Some(progress) = progress {
            progress.report(done, total);
        }
    }
    if let Some(progress) = progress {
        progress.finish_file();
    }
    let digest = hasher.finalize();
    let mut text = String::with_capacity(digest.len() * 2);
    use std::fmt::Write as _;
    for byte in digest.iter() {
        let _ = write!(text, "{byte:02x}");
    }
    Ok(text)
}

impl FsApi {
    fn require_base(&self) -> Result<PathBuf, String> {
        self.rt
            .base_dir()
            .map(Path::to_path_buf)
            .ok_or_else(|| "无法确定当前文件夹".to_string())
    }

    fn new_folder(&self, name: &str, options: Option<Map>) -> Result<PathValue, String> {
        let mut parent = self.require_base()?;
        let mut unique = true;
        if let Some(map) = options {
            if let Some(path) = map.get("parent") {
                parent = self.rt.resolve(&path_arg(path)?);
            }
            unique = bool_option(&map, "unique", true)?;
        }
        let name = name.trim();
        if name.is_empty() {
            return Err("文件夹名称不能为空".to_string());
        }
        let target = parent.join(name);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 新建文件夹：{}", target.display()));
            return Ok(PathValue(target));
        }
        let path = if unique {
            crate::launch::create_new_folder(&parent, name, false)?
        } else {
            std::fs::create_dir(&target)
                .map_err(|error| format!("创建文件夹失败 {}：{error}", target.display()))?;
            platform::notify_new_directory(&target);
            target
        };
        Ok(PathValue(path))
    }

    fn mkdir(&self, path: &Path) -> Result<PathValue, String> {
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 创建目录：{}", path.display()));
            return Ok(PathValue(path));
        }
        std::fs::create_dir_all(&path)
            .map_err(|error| format!("创建目录失败 {}：{error}", path.display()))?;
        platform::notify_new_directory(&path);
        Ok(PathValue(path))
    }

    fn new_file(
        &self,
        name: &str,
        content: &str,
        options: Option<Map>,
    ) -> Result<PathValue, String> {
        let mut parent = self.require_base()?;
        let mut overwrite = false;
        if let Some(map) = options {
            if let Some(path) = map.get("parent") {
                parent = self.rt.resolve(&path_arg(path)?);
            }
            overwrite = bool_option(&map, "overwrite", false)?;
        }
        if content.len() > TEXT_LIMIT {
            return Err(format!(
                "写入内容超过 {} MiB 限制",
                TEXT_LIMIT / 1024 / 1024
            ));
        }
        let target = parent.join(name);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 新建文件：{}", target.display()));
            return Ok(PathValue(target));
        }
        if target.exists() && !overwrite {
            return Err(format!("文件已存在：{}", target.display()));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("创建父目录失败 {}：{error}", parent.display()))?;
        }
        std::fs::write(&target, content)
            .map_err(|error| format!("写入文件失败 {}：{error}", target.display()))?;
        platform::notify_path(&target, false);
        Ok(PathValue(target))
    }

    fn read_text(&self, path: &Path, options: Option<Map>) -> Result<String, String> {
        let path = self.rt.resolve(path);
        let metadata = std::fs::metadata(&path)
            .map_err(|error| format!("读取文件失败 {}：{error}", path.display()))?;
        if metadata.len() > TEXT_LIMIT as u64 {
            return Err(format!(
                "文件超过 {} MiB 读取限制：{}",
                TEXT_LIMIT / 1024 / 1024,
                path.display()
            ));
        }
        let encoding = TextEncoding::from_options(options.as_ref(), TextEncoding::Auto, "读取")?;
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("读取文件失败 {}：{error}", path.display()))?;
        encoding.decode(&bytes)
    }

    fn read_bytes(&self, path: &Path) -> Result<Blob, String> {
        let path = self.rt.resolve(path);
        let metadata = std::fs::metadata(&path)
            .map_err(|error| format!("读取文件失败 {}：{error}", path.display()))?;
        if metadata.len() > TEXT_LIMIT as u64 {
            return Err(format!(
                "文件超过 {} MiB 读取限制：{}",
                TEXT_LIMIT / 1024 / 1024,
                path.display()
            ));
        }
        std::fs::read(&path).map_err(|error| format!("读取文件失败 {}：{error}", path.display()))
    }

    fn write_text(
        &self,
        path: &Path,
        text: &str,
        options: Option<Map>,
    ) -> Result<PathValue, String> {
        if text.len() > TEXT_LIMIT {
            return Err(format!(
                "写入内容超过 {} MiB 限制",
                TEXT_LIMIT / 1024 / 1024
            ));
        }
        let encoding = TextEncoding::from_options(options.as_ref(), TextEncoding::Utf8, "写入")?;
        let bytes = encoding.encode(text)?;
        self.write_bytes_impl(path, &bytes, "写入")
    }

    fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<PathValue, String> {
        if bytes.len() > TEXT_LIMIT {
            return Err(format!(
                "写入内容超过 {} MiB 限制",
                TEXT_LIMIT / 1024 / 1024
            ));
        }
        self.write_bytes_impl(path, bytes, "写入")
    }

    fn write_bytes_impl(
        &self,
        path: &Path,
        bytes: &[u8],
        operation: &str,
    ) -> Result<PathValue, String> {
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] {operation}文件：{}", path.display()));
            return Ok(PathValue(path));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("创建父目录失败 {}：{error}", parent.display()))?;
        }
        std::fs::write(&path, bytes)
            .map_err(|error| format!("{operation}文件失败 {}：{error}", path.display()))?;
        platform::notify_path(&path, false);
        Ok(PathValue(path))
    }

    fn hash(&self, path: &Path, algorithm: &str) -> Result<String, String> {
        let path = self.rt.resolve(path);
        let algorithm = algorithm.trim().to_ascii_lowercase();
        let progress = self.rt.progress.borrow();
        let progress = progress.as_ref();
        match algorithm.as_str() {
            "" | "sha256" | "sha-256" => hash_file(&path, Sha256::new(), progress),
            "sha512" | "sha-512" => hash_file(&path, Sha512::new(), progress),
            "md5" | "md-5" => hash_file(&path, Md5::new(), progress),
            other => Err(format!(
                "不支持的哈希算法：{other}（可用：sha256、sha512、md5）"
            )),
        }
    }

    fn append_text(&self, path: &Path, text: &str) -> Result<PathValue, String> {
        use std::io::Write;
        if text.len() > TEXT_LIMIT {
            return Err(format!(
                "写入内容超过 {} MiB 限制",
                TEXT_LIMIT / 1024 / 1024
            ));
        }
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 追加文件：{}", path.display()));
            return Ok(PathValue(path));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("创建父目录失败 {}：{error}", parent.display()))?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| format!("打开文件失败 {}：{error}", path.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|error| format!("追加文件失败 {}：{error}", path.display()))?;
        platform::notify_path(&path, false);
        Ok(PathValue(path))
    }

    fn list(&self, path: &Path) -> Result<Array, String> {
        let path = self.rt.resolve(path);
        let entries = std::fs::read_dir(&path)
            .map_err(|error| format!("读取目录失败 {}：{error}", path.display()))?;
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| format!("读取目录项失败：{error}"))?;
            paths.push(entry.path());
            if paths.len() > MAX_LIST_ENTRIES {
                return Err(format!("目录项超过 {MAX_LIST_ENTRIES} 条限制"));
            }
        }
        paths.sort_by(|left, right| {
            left.to_string_lossy()
                .to_lowercase()
                .cmp(&right.to_string_lossy().to_lowercase())
        });
        Ok(paths
            .into_iter()
            .map(|path| Dynamic::from(PathValue(path)))
            .collect())
    }

    fn walk(&self, path: &Path, options: Option<Map>) -> Result<Array, String> {
        let paths = self.collect_walk(path, options)?;
        Ok(paths
            .into_iter()
            .map(|path| Dynamic::from(PathValue(path)))
            .collect())
    }

    fn collect_walk(&self, path: &Path, options: Option<Map>) -> Result<Vec<PathBuf>, String> {
        let path = self.rt.resolve(path);
        if !path.is_dir() {
            return Err(format!("路径不是文件夹：{}", path.display()));
        }
        let mut recursive = true;
        let mut max_depth = 32i64;
        let mut include_files = true;
        let mut include_dirs = true;
        let mut follow_links = false;
        if let Some(map) = options.as_ref() {
            recursive = bool_option(map, "recursive", recursive)?;
            max_depth = int_option(map, "maxDepth", max_depth)?.clamp(0, 64);
            include_files = bool_option(map, "includeFiles", include_files)?;
            include_dirs = bool_option(map, "includeDirs", include_dirs)?;
            follow_links = bool_option(map, "followLinks", follow_links)?;
        }

        let mut results = Vec::new();
        let mut pending = vec![(path, 0i64)];
        while let Some((directory, depth)) = pending.pop() {
            let entries = std::fs::read_dir(&directory)
                .map_err(|error| format!("读取目录失败 {}：{error}", directory.display()))?;
            for entry in entries {
                let entry = entry.map_err(|error| format!("读取目录项失败：{error}"))?;
                let entry_path = entry.path();
                let file_type = entry
                    .file_type()
                    .map_err(|error| format!("读取目录项类型失败：{error}"))?;
                let is_symlink = file_type.is_symlink();
                let is_dir = if is_symlink {
                    follow_links && entry_path.is_dir()
                } else {
                    file_type.is_dir()
                };
                if is_dir {
                    if include_dirs {
                        results.push(entry_path.clone());
                        check_walk_limit(results.len())?;
                    }
                    if recursive && depth < max_depth && (follow_links || !is_symlink) {
                        pending.push((entry_path, depth + 1));
                    }
                } else if include_files {
                    results.push(entry_path);
                    check_walk_limit(results.len())?;
                }
            }
        }
        results.sort_by(|left, right| {
            format!("{}", left.display())
                .to_lowercase()
                .cmp(&format!("{}", right.display()).to_lowercase())
        });
        Ok(results)
    }

    fn glob(&self, pattern: &str, options: Option<Map>) -> Result<Array, String> {
        let pattern = pattern.trim().replace('/', "\\");
        if pattern.is_empty() {
            return Err("glob 模式不能为空".to_owned());
        }
        let has_wildcard = pattern.contains('*') || pattern.contains('?');
        let mut root = options
            .as_ref()
            .and_then(|map| map.get("root"))
            .map(path_arg)
            .transpose()?
            .map(|path| self.rt.resolve(&path))
            .or_else(|| self.rt.base_dir().map(Path::to_path_buf))
            .ok_or_else(|| "无法确定 glob 的根目录".to_owned())?;

        let mut relative = pattern.clone();
        if Path::new(&pattern).is_absolute() {
            let components: Vec<_> = Path::new(&pattern).components().collect();
            let split = components
                .iter()
                .position(|component| {
                    let text = format!("{}", Path::new(component.as_os_str()).display());
                    text.contains('*') || text.contains('?')
                })
                .unwrap_or(components.len());
            let mut prefix = PathBuf::new();
            for component in &components[..split] {
                prefix.push(component.as_os_str());
            }
            if !prefix.as_os_str().is_empty() {
                root = prefix;
            }
            relative = components[split..]
                .iter()
                .map(|component| format!("{}", Path::new(component.as_os_str()).display()))
                .collect::<Vec<_>>()
                .join("\\");
        }
        if relative.is_empty() {
            relative = String::from("*");
        }

        if !has_wildcard {
            let candidate = root.join(&relative);
            return Ok(if candidate.exists() {
                vec![Dynamic::from(PathValue(candidate))]
            } else {
                Vec::new()
            });
        }

        let entries = self.collect_walk(
            &root,
            Some({
                let mut map = Map::new();
                map.insert("maxDepth".into(), Dynamic::from(32i64));
                map
            }),
        )?;
        let mut matches = Vec::new();
        for entry in entries {
            let relative_path = match entry.strip_prefix(&root) {
                Ok(path) => format!("{}", path.display()),
                Err(_) => continue,
            };
            if glob_match(&relative, &relative_path) {
                matches.push(Dynamic::from(PathValue(entry)));
            }
        }
        Ok(matches)
    }

    fn copy(&self, from: &Path, to: &Path, options: Option<Map>) -> Result<PathValue, String> {
        let from = self.rt.resolve(from);
        let mut to = self.rt.resolve(to);
        if !from.is_file() {
            return Err(if from.is_dir() {
                "源路径是文件夹，请使用 fs.copyDir".to_owned()
            } else {
                format!("源文件不存在：{}", from.display())
            });
        }
        if same_path(&from, &to) {
            return Err("源和目标相同".to_owned());
        }
        let policy = ConflictPolicy::from_options(options.as_ref())?;
        to = resolve_conflict(&from, &to, policy)?;
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 复制：{} -> {}（conflict={policy:?}）",
                from.display(),
                to.display()
            ));
            return Ok(PathValue(to));
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("创建目标目录失败 {}：{error}", parent.display()))?;
        }
        std::fs::copy(&from, &to)
            .map_err(|error| format!("复制失败 {} -> {}：{error}", from.display(), to.display()))?;
        platform::notify_path(&to, false);
        Ok(PathValue(to))
    }

    fn copy_dir(&self, from: &Path, to: &Path, options: Option<Map>) -> Result<PathValue, String> {
        let from = self.rt.resolve(from);
        let mut to = self.rt.resolve(to);
        if !from.is_dir() {
            return Err(format!("源文件夹不存在：{}", from.display()));
        }
        if same_path(&from, &to) {
            return Err("源和目标相同".to_owned());
        }
        let policy = ConflictPolicy::from_options(options.as_ref())?;
        to = resolve_conflict(&from, &to, policy)?;
        if path_is_within(&to, &from) {
            return Err("不能把文件夹复制到自身内部".to_owned());
        }
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 复制目录：{} -> {}（conflict={policy:?}）",
                from.display(),
                to.display()
            ));
            return Ok(PathValue(to));
        }
        copy_dir_all(&from, &to, policy == ConflictPolicy::Overwrite)?;
        platform::notify_path(&to, true);
        Ok(PathValue(to))
    }

    fn move_path(&self, from: &Path, to: &Path, options: Option<Map>) -> Result<PathValue, String> {
        let from = self.rt.resolve(from);
        let mut to = self.rt.resolve(to);
        if !from.exists() {
            return Err(format!("源路径不存在：{}", from.display()));
        }
        if same_path(&from, &to) {
            return Err("源和目标相同".to_owned());
        }
        let policy = ConflictPolicy::from_options(options.as_ref())?;
        to = resolve_conflict(&from, &to, policy)?;
        if from.is_dir() && path_is_within(&to, &from) {
            return Err("不能把文件夹移动到自身内部".to_owned());
        }
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 移动：{} -> {}（conflict={policy:?}）",
                from.display(),
                to.display()
            ));
            return Ok(PathValue(to));
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("创建目标目录失败 {}：{error}", parent.display()))?;
        }

        let from_is_dir = from.is_dir();
        if to.exists() {
            if from_is_dir && to.is_dir() {
                copy_dir_all(&from, &to, true)?;
                std::fs::remove_dir_all(&from).map_err(|error| {
                    format!("合并完成但删除源目录失败 {}：{error}", from.display())
                })?;
                platform::notify_path(&from, true);
                platform::notify_path(&to, true);
                return Ok(PathValue(to));
            }
            remove_path(&to)?;
        }

        match std::fs::rename(&from, &to) {
            Ok(()) => {}
            Err(_) if from_is_dir => {
                copy_dir_all(&from, &to, false)?;
                std::fs::remove_dir_all(&from).map_err(|error| {
                    format!("复制完成但删除源目录失败 {}：{error}", from.display())
                })?;
            }
            Err(_) => {
                std::fs::copy(&from, &to).map_err(|error| {
                    format!("移动失败 {} -> {}：{error}", from.display(), to.display())
                })?;
                std::fs::remove_file(&from).map_err(|error| {
                    format!("复制完成但删除源文件失败 {}：{error}", from.display())
                })?;
            }
        }
        platform::notify_path(&from, from_is_dir);
        platform::notify_path(&to, from_is_dir);
        Ok(PathValue(to))
    }

    fn remove_file(&self, path: &Path) -> Result<(), String> {
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 删除文件：{}", path.display()));
            return Ok(());
        }
        std::fs::remove_file(&path)
            .map_err(|error| format!("删除文件失败 {}：{error}", path.display()))?;
        platform::notify_path(&path, false);
        Ok(())
    }

    fn remove_dir(&self, path: &Path) -> Result<(), String> {
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 删除目录：{}", path.display()));
            return Ok(());
        }
        std::fs::remove_dir(&path)
            .map_err(|error| format!("删除目录失败 {}：{error}", path.display()))?;
        platform::notify_path(&path, true);
        Ok(())
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), String> {
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt
                .log(&format!("[dry-run] 递归删除目录：{}", path.display()));
            return Ok(());
        }
        std::fs::remove_dir_all(&path)
            .map_err(|error| format!("递归删除目录失败 {}：{error}", path.display()))?;
        platform::notify_path(&path, true);
        Ok(())
    }

    fn stat(&self, path: &Path) -> Result<Map, String> {
        let path = self.rt.resolve(path);
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("读取文件信息失败 {}：{error}", path.display()))?;
        let attributes = metadata.file_attributes();
        let mut map = Map::new();
        map.insert(
            "size".into(),
            Dynamic::from(metadata.len().min(i64::MAX as u64) as i64),
        );
        map.insert(
            "createdMs".into(),
            Dynamic::from(time_ms(metadata.created())),
        );
        map.insert(
            "modifiedMs".into(),
            Dynamic::from(time_ms(metadata.modified())),
        );
        map.insert(
            "accessedMs".into(),
            Dynamic::from(time_ms(metadata.accessed())),
        );
        map.insert("isDir".into(), Dynamic::from(metadata.is_dir()));
        map.insert("isFile".into(), Dynamic::from(metadata.is_file()));
        map.insert(
            "isSymlink".into(),
            Dynamic::from(metadata.file_type().is_symlink()),
        );
        map.insert("readonly".into(), Dynamic::from(attributes & 0x1 != 0));
        map.insert("hidden".into(), Dynamic::from(attributes & 0x2 != 0));
        map.insert("attributes".into(), Dynamic::from(attributes as i64));
        Ok(map)
    }

    fn recycle(&self, paths: &[PathBuf]) -> Result<(), String> {
        if paths.is_empty() {
            return Err("没有可移入回收站的路径".to_owned());
        }
        let resolved: Vec<PathBuf> = paths.iter().map(|path| self.rt.resolve(path)).collect();
        if self.rt.dry_run {
            for path in &resolved {
                self.rt
                    .log(&format!("[dry-run] 移入回收站：{}", path.display()));
            }
            return Ok(());
        }
        for path in &resolved {
            if std::fs::symlink_metadata(path).is_err() {
                return Err(format!("路径不存在：{}", path.display()));
            }
        }
        self.rt.paused(|| platform::recycle_paths(&resolved))?;
        self.rt.log(&format!("已移入回收站：{} 项", resolved.len()));
        Ok(())
    }
}

fn time_ms(value: std::io::Result<std::time::SystemTime>) -> i64 {
    value
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn copy_dir_all(from: &Path, to: &Path, overwrite: bool) -> Result<(), String> {
    std::fs::create_dir_all(to)
        .map_err(|error| format!("创建目录失败 {}：{error}", to.display()))?;
    for entry in std::fs::read_dir(from)
        .map_err(|error| format!("读取目录失败 {}：{error}", from.display()))?
    {
        let entry = entry.map_err(|error| format!("读取目录项失败：{error}"))?;
        let target = to.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取目录项类型失败：{error}"))?;
        if file_type.is_dir() {
            if target.exists() && !target.is_dir() {
                if !overwrite {
                    return Err(format!("目标已存在且不是文件夹：{}", target.display()));
                }
                remove_path(&target)?;
            }
            copy_dir_all(&entry.path(), &target, overwrite)?;
        } else {
            if target.exists() {
                if !overwrite {
                    return Err(format!(
                        "目标已存在：{}（可设置 conflict 为 overwrite 或 rename）",
                        target.display()
                    ));
                }
                remove_path(&target)?;
            }
            std::fs::copy(entry.path(), &target).map_err(|error| {
                format!(
                    "复制文件失败 {} -> {}：{error}",
                    entry.path().display(),
                    target.display()
                )
            })?;
        }
    }
    Ok(())
}

fn check_walk_limit(count: usize) -> Result<(), String> {
    if count > MAX_LIST_ENTRIES {
        return Err(format!("遍历结果超过 {MAX_LIST_ENTRIES} 条限制"));
    }
    Ok(())
}

/// Simple glob matcher: `*` and `?` do not cross a path separator, `**`
/// crosses directories, and matching is case-insensitive on Windows.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let text: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut memo = vec![vec![None; text.len() + 1]; pattern.len() + 1];
    glob_match_inner(&pattern, &text, 0, 0, &mut memo)
}

fn glob_match_inner(
    pattern: &[char],
    text: &[char],
    pattern_index: usize,
    text_index: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(result) = memo[pattern_index][text_index] {
        return result;
    }
    let result = if pattern_index == pattern.len() {
        text_index == text.len()
    } else {
        let current = pattern[pattern_index];
        let double_star = current == '*' && pattern.get(pattern_index + 1) == Some(&'*');
        if double_star {
            glob_match_inner(pattern, text, pattern_index + 2, text_index, memo)
                || (pattern.get(pattern_index + 2) == Some(&'\\')
                    && glob_match_inner(pattern, text, pattern_index + 3, text_index, memo))
                || (text_index < text.len()
                    && glob_match_inner(pattern, text, pattern_index, text_index + 1, memo))
        } else {
            match current {
                '*' => {
                    glob_match_inner(pattern, text, pattern_index + 1, text_index, memo)
                        || (text_index < text.len()
                            && text[text_index] != '\\'
                            && glob_match_inner(pattern, text, pattern_index, text_index + 1, memo))
                }
                '?' => {
                    text_index < text.len()
                        && text[text_index] != '\\'
                        && glob_match_inner(pattern, text, pattern_index + 1, text_index + 1, memo)
                }
                other => {
                    text_index < text.len()
                        && text[text_index] == other
                        && glob_match_inner(pattern, text, pattern_index + 1, text_index + 1, memo)
                }
            }
        }
    };
    memo[pattern_index][text_index] = Some(result);
    result
}

fn remove_path(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("读取路径信息失败 {}：{error}", path.display()))?;
    if metadata.file_type().is_symlink() || metadata.is_file() {
        std::fs::remove_file(path)
            .map_err(|error| format!("删除文件失败 {}：{error}", path.display()))
    } else {
        std::fs::remove_dir_all(path)
            .map_err(|error| format!("删除目录失败 {}：{error}", path.display()))
    }
}

fn register_fs(engine: &mut Engine) {
    engine.register_fn(
        "newFolder",
        |api: &mut FsApi, name: &str| -> Result<PathValue, Box<EvalAltResult>> {
            api.new_folder(name, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "newFolder",
        |api: &mut FsApi, name: &str, options: Map| -> Result<PathValue, Box<EvalAltResult>> {
            api.new_folder(name, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "mkdir",
        |api: &mut FsApi, path: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.mkdir(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "newFile",
        |api: &mut FsApi, name: &str| -> Result<PathValue, Box<EvalAltResult>> {
            api.new_file(name, "", None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "newFile",
        |api: &mut FsApi, name: &str, content: &str| -> Result<PathValue, Box<EvalAltResult>> {
            api.new_file(name, content, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "newFile",
        |api: &mut FsApi,
         name: &str,
         content: &str,
         options: Map|
         -> Result<PathValue, Box<EvalAltResult>> {
            api.new_file(name, content, Some(options))
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "newFile",
        |api: &mut FsApi, name: &str, options: Map| -> Result<PathValue, Box<EvalAltResult>> {
            api.new_file(name, "", Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "readText",
        |api: &mut FsApi, path: Dynamic| -> Result<String, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.read_text(&path, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "readText",
        |api: &mut FsApi, path: Dynamic, options: Map| -> Result<String, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.read_text(&path, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "writeText",
        |api: &mut FsApi, path: Dynamic, text: &str| -> Result<PathValue, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.write_text(&path, text, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "writeText",
        |api: &mut FsApi,
         path: Dynamic,
         text: &str,
         options: Map|
         -> Result<PathValue, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.write_text(&path, text, Some(options))
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "readBytes",
        |api: &mut FsApi, path: Dynamic| -> Result<Blob, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.read_bytes(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "writeBytes",
        |api: &mut FsApi, path: Dynamic, bytes: Blob| -> Result<PathValue, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.write_bytes(&path, &bytes).map_err(eval_error)
        },
    );
    engine.register_fn(
        "hash",
        |api: &mut FsApi, path: Dynamic| -> Result<String, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.hash(&path, "sha256").map_err(eval_error)
        },
    );
    engine.register_fn(
        "hash",
        |api: &mut FsApi, path: Dynamic, algorithm: &str| -> Result<String, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.hash(&path, algorithm).map_err(eval_error)
        },
    );
    engine.register_fn(
        "appendText",
        |api: &mut FsApi, path: Dynamic, text: &str| -> Result<PathValue, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.append_text(&path, text).map_err(eval_error)
        },
    );
    engine.register_fn(
        "exists",
        |api: &mut FsApi, path: Dynamic| -> Result<bool, Box<EvalAltResult>> {
            let path = api.rt.resolve(&path_arg(&path).map_err(eval_error)?);
            Ok(path.exists())
        },
    );
    engine.register_fn(
        "isFile",
        |api: &mut FsApi, path: Dynamic| -> Result<bool, Box<EvalAltResult>> {
            let path = api.rt.resolve(&path_arg(&path).map_err(eval_error)?);
            Ok(path.is_file())
        },
    );
    engine.register_fn(
        "isDir",
        |api: &mut FsApi, path: Dynamic| -> Result<bool, Box<EvalAltResult>> {
            let path = api.rt.resolve(&path_arg(&path).map_err(eval_error)?);
            Ok(path.is_dir())
        },
    );
    engine.register_fn(
        "list",
        |api: &mut FsApi, path: Dynamic| -> Result<Array, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.list(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "walk",
        |api: &mut FsApi, path: Dynamic| -> Result<Array, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.walk(&path, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "walk",
        |api: &mut FsApi, path: Dynamic, options: Map| -> Result<Array, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.walk(&path, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "glob",
        |api: &mut FsApi, pattern: &str| -> Result<Array, Box<EvalAltResult>> {
            api.glob(pattern, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "glob",
        |api: &mut FsApi, pattern: &str, options: Map| -> Result<Array, Box<EvalAltResult>> {
            api.glob(pattern, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "copy",
        |api: &mut FsApi, from: Dynamic, to: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let from = path_arg(&from).map_err(eval_error)?;
            let to = path_arg(&to).map_err(eval_error)?;
            api.copy(&from, &to, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "copy",
        |api: &mut FsApi,
         from: Dynamic,
         to: Dynamic,
         options: Map|
         -> Result<PathValue, Box<EvalAltResult>> {
            let from = path_arg(&from).map_err(eval_error)?;
            let to = path_arg(&to).map_err(eval_error)?;
            api.copy(&from, &to, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "copyDir",
        |api: &mut FsApi, from: Dynamic, to: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let from = path_arg(&from).map_err(eval_error)?;
            let to = path_arg(&to).map_err(eval_error)?;
            api.copy_dir(&from, &to, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "copyDir",
        |api: &mut FsApi,
         from: Dynamic,
         to: Dynamic,
         options: Map|
         -> Result<PathValue, Box<EvalAltResult>> {
            let from = path_arg(&from).map_err(eval_error)?;
            let to = path_arg(&to).map_err(eval_error)?;
            api.copy_dir(&from, &to, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "move",
        |api: &mut FsApi, from: Dynamic, to: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let from = path_arg(&from).map_err(eval_error)?;
            let to = path_arg(&to).map_err(eval_error)?;
            api.move_path(&from, &to, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "move",
        |api: &mut FsApi,
         from: Dynamic,
         to: Dynamic,
         options: Map|
         -> Result<PathValue, Box<EvalAltResult>> {
            let from = path_arg(&from).map_err(eval_error)?;
            let to = path_arg(&to).map_err(eval_error)?;
            api.move_path(&from, &to, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "removeFile",
        |api: &mut FsApi, path: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.remove_file(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "removeDir",
        |api: &mut FsApi, path: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.remove_dir(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "removeDirAll",
        |api: &mut FsApi, path: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.remove_dir_all(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "stat",
        |api: &mut FsApi, path: Dynamic| -> Result<Map, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.stat(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "recycle",
        |api: &mut FsApi, paths: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let paths = paths_from_dynamic(&paths).map_err(eval_error)?;
            api.recycle(&paths).map_err(eval_error)
        },
    );
    engine.register_fn(
        "size",
        |api: &mut FsApi, path: Dynamic| -> Result<i64, Box<EvalAltResult>> {
            let path = api.rt.resolve(&path_arg(&path).map_err(eval_error)?);
            let size = std::fs::metadata(&path)
                .map_err(|error| {
                    eval_error(format!("读取文件信息失败 {}：{error}", path.display()))
                })?
                .len();
            Ok(size as i64)
        },
    );
    engine.register_fn(
        "fileName",
        |api: &mut FsApi, path: Dynamic| -> Result<String, Box<EvalAltResult>> {
            let path = api.rt.resolve(&path_arg(&path).map_err(eval_error)?);
            Ok(path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default())
        },
    );
    engine.register_fn(
        "parent",
        |api: &mut FsApi, path: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let path = api.rt.resolve(&path_arg(&path).map_err(eval_error)?);
            Ok(PathValue(
                path.parent().map(Path::to_path_buf).unwrap_or_default(),
            ))
        },
    );
    engine.register_fn(
        "absolute",
        |api: &mut FsApi, path: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            Ok(PathValue(api.rt.resolve(&path)))
        },
    );
}

// ---------------------------------------------------------------------------
// Built-in object: proc
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ProcApi {
    rt: Rc<Runtime>,
}

#[derive(Clone, Debug)]
struct RunOptions {
    cwd: Option<PathBuf>,
    hidden: bool,
    new_console: bool,
    env: BTreeMap<String, String>,
    input: Option<String>,
}

impl RunOptions {
    fn parse(runtime: &Runtime, options: Option<Map>) -> Result<Self, String> {
        let mut parsed = Self {
            cwd: runtime.base_dir().map(Path::to_path_buf),
            hidden: true,
            new_console: false,
            env: BTreeMap::new(),
            input: None,
        };
        if let Some(map) = options {
            if let Some(cwd) = path_option(runtime, &map, "cwd")? {
                parsed.cwd = Some(cwd);
            }
            parsed.hidden = bool_option(&map, "hidden", parsed.hidden)?;
            parsed.new_console = bool_option(&map, "newConsole", false)?;
            if let Some(value) = map.get("input") {
                parsed.input =
                    Some(stringify(value).ok_or_else(|| "选项 input 必须是字符串".to_owned())?);
            }
            if let Some(value) = map.get("env") {
                let env = value
                    .clone()
                    .try_cast::<Map>()
                    .ok_or_else(|| "选项 env 必须是对象（map）".to_string())?;
                for (key, value) in env {
                    let value = stringify(&value)
                        .ok_or_else(|| format!("环境变量 {key} 的值必须是字符串"))?;
                    parsed.env.insert(key.to_string(), value);
                }
            }
        }
        if parsed.new_console {
            parsed.hidden = false;
        }
        Ok(parsed)
    }
}

impl ProcApi {
    fn has_program(&self, program: &str) -> bool {
        crate::launch::which(program).is_some()
    }

    fn spawn(
        &self,
        program: &str,
        args: &[String],
        options: &RunOptions,
    ) -> Result<ProcessValue, String> {
        let program = program.trim();
        if program.is_empty() {
            return Err("程序名不能为空".to_string());
        }
        let description = command_line(program, args);
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 启动进程：{description}（工作目录 {:?}）",
                options.cwd
            ));
            return Ok(ProcessValue::dry_run(description));
        }
        let resolved = crate::launch::resolve_executable(program);
        let mut command = Command::new(&resolved);
        command.args(args);
        if let Some(cwd) = &options.cwd {
            if !cwd.is_dir() {
                return Err(format!("工作目录不存在：{}", cwd.display()));
            }
            command.current_dir(cwd);
        }
        if !options.env.is_empty() {
            command.envs(&options.env);
        }
        let stdin = if options.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        command
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let flags = if options.new_console {
            CREATE_NEW_CONSOLE.0
        } else if options.hidden {
            CREATE_NO_WINDOW.0
        } else {
            0
        };
        if flags != 0 {
            command.creation_flags(flags);
        }

        let mut child = command
            .spawn()
            .map_err(|error| format!("启动进程失败 {resolved}：{error}"))?;
        if let Some(input) = options.input.clone() {
            if let Some(mut stdin) = child.stdin.take() {
                let guard = track_worker();
                std::thread::spawn(move || {
                    let _guard = guard;
                    use std::io::Write;
                    let _ = stdin.write_all(input.as_bytes());
                });
            }
        }
        let pid = child.id();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法捕获进程标准输出".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "无法捕获进程标准错误".to_string())?;
        let stdout_buffer = Arc::new(Mutex::new(Vec::new()));
        let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
        let stdout_thread = spawn_reader(stdout, stdout_buffer.clone());
        let stderr_thread = spawn_reader(stderr, stderr_buffer.clone());

        self.rt.log(&format!("启动进程 pid={pid}：{description}"));

        Ok(ProcessValue {
            shared: Arc::new(ProcessState {
                child: Mutex::new(Some(child)),
                stdout: stdout_buffer,
                stderr: stderr_buffer,
                stdout_thread: Mutex::new(Some(stdout_thread)),
                stderr_thread: Mutex::new(Some(stderr_thread)),
                pid,
                dry_run: false,
                description,
            }),
        })
    }

    fn run(
        &self,
        program: &str,
        args: &[String],
        options: &RunOptions,
    ) -> Result<ProcessValue, String> {
        self.spawn(program, args, options)
    }

    fn run_sync(
        &self,
        program: &str,
        args: &[String],
        options: &RunOptions,
        timeout: Option<Duration>,
        kill_on_timeout: bool,
    ) -> Result<Map, String> {
        let process = self.spawn(program, args, options)?;
        let (mut exited, code) = process.wait_impl(timeout)?;
        if !exited && kill_on_timeout {
            let _ = process.kill();
            let (killed, _) = process.wait_impl(Some(Duration::from_secs(2)))?;
            exited = killed;
        }
        Ok(process.result_map(exited, code, !exited))
    }

    fn run_elevated(
        &self,
        program: &str,
        args: &[String],
        options: &RunOptions,
        wait: bool,
        timeout: Option<Duration>,
    ) -> Result<Map, String> {
        let program = crate::launch::resolve_executable(program.trim());
        if program.trim().is_empty() {
            return Err("程序名不能为空".to_string());
        }
        let parameters = args
            .iter()
            .map(|argument| quote_arg(argument))
            .collect::<Vec<_>>()
            .join(" ");
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 以管理员身份启动：{program} {parameters}（等待={wait}）"
            ));
            let mut map = Map::new();
            map.insert("started".into(), Dynamic::from(true));
            map.insert("dryRun".into(), Dynamic::from(true));
            return Ok(map);
        }

        let verb_w = wide("runas");
        let file_w = wide(&program);
        let parameters_w = wide(&parameters);
        let directory_w = options.cwd.as_ref().map(|path| {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<_>>()
        });
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            hwnd: windows::Win32::Foundation::HWND::default(),
            lpVerb: PCWSTR(verb_w.as_ptr()),
            lpFile: PCWSTR(file_w.as_ptr()),
            lpParameters: PCWSTR(parameters_w.as_ptr()),
            lpDirectory: directory_w
                .as_ref()
                .map(|path| PCWSTR(path.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
            format!("以管理员身份启动 {program} 失败（可能取消了 UAC）：{error}")
        })?;

        let handle: HANDLE = info.hProcess;
        let mut map = Map::new();
        map.insert("started".into(), Dynamic::from(true));
        if wait && !handle.is_invalid() {
            let wait_ms = match timeout {
                None => INFINITE,
                Some(limit) => limit.as_millis().min(u128::from(u32::MAX)) as u32,
            };
            let result = unsafe { WaitForSingleObject(handle, wait_ms) };
            let timed_out = result == WAIT_TIMEOUT;
            map.insert("timedOut".into(), Dynamic::from(timed_out));
            if !timed_out {
                let mut code = 0u32;
                if unsafe { GetExitCodeProcess(handle, &mut code) }.is_ok() {
                    map.insert("code".into(), Dynamic::from(code as i64));
                }
            }
        }
        platform::close_handle(handle);
        Ok(map)
    }

    fn open(&self, path: &Path) -> Result<(), String> {
        let path = self.rt.resolve(path);
        let base = self
            .rt
            .base_dir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        crate::launch::run_program(
            &path.to_string_lossy(),
            &[],
            false,
            &base,
            &[],
            self.rt.dry_run,
        )
    }

    /// Invokes a shell verb registered for a file or folder, such as a
    /// third-party context-menu action (`WeTypeFileTransfer`).
    fn shell_verb(&self, verb: &str, path: &Path) -> Result<(), String> {
        let verb = verb.trim();
        if verb.is_empty() {
            return Err("Shell 动作名称不能为空".to_string());
        }
        let path = self.rt.resolve(path);
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 调用 Shell 动作 {verb}：{}",
                path.display()
            ));
            return Ok(());
        }

        let verb_w = wide(verb);
        let path_w = wide_path(&path);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            hwnd: windows::Win32::Foundation::HWND::default(),
            lpVerb: PCWSTR(verb_w.as_ptr()),
            lpFile: PCWSTR(path_w.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
            format!("调用 Shell 动作 {verb} 失败（{}）：{error}", path.display())
        })?;
        self.rt
            .log(&format!("已调用 Shell 动作 {verb}：{}", path.display()));
        Ok(())
    }

    fn resolve_inputs(&self, value: Dynamic) -> Result<Vec<PathBuf>, String> {
        let paths = paths_from_dynamic(&value)?;
        Ok(paths.iter().map(|path| self.rt.resolve(path)).collect())
    }

    fn file_locks(&self, paths: Dynamic, options: Option<Map>) -> Result<Map, String> {
        let paths = self.resolve_inputs(paths)?;
        let options = unlock_options(options)?;
        let report = crate::unlock::file_locks(&paths, &options)?;
        let mut map = Map::new();
        lock_report_into(&mut map, &report);
        Ok(map)
    }

    fn unlock(&self, paths: Dynamic, options: Option<Map>) -> Result<Map, String> {
        let paths = self.resolve_inputs(paths)?;
        let options = unlock_options(options)?;
        let result = crate::unlock::unlock(&paths, &options, self.rt.dry_run)?;
        Ok(unlock_result_map(&result))
    }
}

fn unlock_options(options: Option<Map>) -> Result<crate::unlock::UnlockOptions, String> {
    let mut parsed = crate::unlock::UnlockOptions::default();
    let Some(map) = options else {
        return Ok(parsed);
    };
    parsed.include_explorer = bool_option(&map, "includeExplorer", parsed.include_explorer)?;
    parsed.include_services = bool_option(&map, "includeServices", parsed.include_services)?;

    let max_files = int_option(&map, "maxFiles", parsed.max_files as i64)?;
    if max_files <= 0 {
        return Err("选项 maxFiles 必须大于 0".to_string());
    }
    parsed.max_files = max_files as usize;

    let wait_ms = int_option(&map, "waitMs", parsed.wait_ms as i64)?;
    if wait_ms < 0 {
        return Err("选项 waitMs 不能是负数".to_string());
    }
    parsed.wait_ms = (wait_ms as u64).min(10_000);

    if let Some(value) = map.get("protect") {
        if let Some(array) = value.clone().try_cast::<Array>() {
            for entry in array {
                let entry = stringify(&entry)
                    .ok_or_else(|| "选项 protect 的每一项必须是字符串".to_string())?;
                parsed.protect.push(entry);
            }
        } else {
            let entry = stringify(value)
                .ok_or_else(|| "选项 protect 必须是字符串或字符串数组".to_string())?;
            parsed.protect.push(entry);
        }
    }
    Ok(parsed)
}

fn locked_process_map(process: &crate::unlock::LockedProcess) -> Map {
    let mut map = Map::new();
    map.insert("pid".into(), Dynamic::from(process.pid as i64));
    map.insert("name".into(), Dynamic::from(process.name.clone()));
    map.insert("service".into(), Dynamic::from(process.service.clone()));
    map.insert(
        "appType".into(),
        Dynamic::from(process.app_type.as_str().to_string()),
    );
    map.insert("restartable".into(), Dynamic::from(process.restartable));
    map
}

fn locked_process_maps(processes: &[crate::unlock::LockedProcess]) -> Array {
    processes
        .iter()
        .map(|process| Dynamic::from(locked_process_map(process)))
        .collect()
}

fn process_note_maps(notes: &[(crate::unlock::LockedProcess, String)], key: &str) -> Array {
    notes
        .iter()
        .map(|(process, note)| {
            let mut map = locked_process_map(process);
            map.insert(key.into(), Dynamic::from(note.clone()));
            Dynamic::from(map)
        })
        .collect()
}

fn lock_report_into(map: &mut Map, report: &crate::unlock::LockReport) {
    map.insert(
        "processes".into(),
        Dynamic::from(locked_process_maps(&report.processes)),
    );
    map.insert("files".into(), Dynamic::from(report.files as i64));
    map.insert("truncated".into(), Dynamic::from(report.truncated));
    map.insert("unchecked".into(), Dynamic::from(report.unchecked as i64));
}

fn unlock_result_map(result: &crate::unlock::UnlockResult) -> Map {
    let mut map = Map::new();
    lock_report_into(&mut map, &result.report);
    map.insert("dryRun".into(), Dynamic::from(result.dry_run));
    map.insert(
        "terminated".into(),
        Dynamic::from(locked_process_maps(&result.terminated)),
    );
    map.insert(
        "skipped".into(),
        Dynamic::from(process_note_maps(&result.skipped, "reason")),
    );
    map.insert(
        "failed".into(),
        Dynamic::from(process_note_maps(&result.failed, "error")),
    );
    map.insert(
        "remaining".into(),
        Dynamic::from(locked_process_maps(&result.remaining)),
    );
    map.insert(
        "ok".into(),
        Dynamic::from(result.remaining.is_empty() && result.failed.is_empty()),
    );
    map
}

fn command_line(program: &str, args: &[String]) -> String {
    let mut text = quote_arg(program);
    for argument in args {
        text.push(' ');
        text.push_str(&quote_arg(argument));
    }
    text
}

fn args_from_dynamic(value: Dynamic) -> Result<Vec<String>, String> {
    let array = value
        .try_cast::<Array>()
        .ok_or_else(|| "参数必须是数组".to_string())?;
    array
        .into_iter()
        .map(|value| stringify(&value).ok_or_else(|| "参数必须是字符串".to_string()))
        .collect()
}

fn timeout_option(map: &Map, default_ms: i64) -> Result<Option<Duration>, String> {
    let ms = int_option(map, "timeoutMs", default_ms)?;
    if ms < 0 {
        return Err("timeoutMs 不能是负数".to_string());
    }
    if ms == 0 {
        Ok(None)
    } else {
        Ok(Some(Duration::from_millis((ms as u64).min(600_000))))
    }
}

fn register_process_type(engine: &mut Engine) {
    engine.register_type_with_name::<ProcessValue>("Process");
    engine.register_get("id", |process: &mut ProcessValue| process.shared.pid as i64);
    engine.register_get("stdout", |process: &mut ProcessValue| process.stdout_text());
    engine.register_get("stderr", |process: &mut ProcessValue| process.stderr_text());
    engine.register_get("exitCode", |process: &mut ProcessValue| process.exit_code());
    engine.register_get("isRunning", |process: &mut ProcessValue| {
        process.is_running()
    });
    engine.register_fn("to_string", |process: &mut ProcessValue| {
        format!(
            "Process(pid={}, cmd={})",
            process.shared.pid, process.shared.description
        )
    });
    engine.register_fn(
        "wait",
        |process: &mut ProcessValue| -> Result<Map, Box<EvalAltResult>> {
            process.wait_map(None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "wait",
        |process: &mut ProcessValue, timeout_ms: i64| -> Result<Map, Box<EvalAltResult>> {
            let timeout = if timeout_ms <= 0 {
                None
            } else {
                Some(Duration::from_millis(timeout_ms as u64))
            };
            process.wait_map(timeout).map_err(eval_error)
        },
    );
    engine.register_fn(
        "waitFor",
        |process: &mut ProcessValue, timeout_ms: i64| -> Result<bool, Box<EvalAltResult>> {
            let timeout = if timeout_ms <= 0 {
                None
            } else {
                Some(Duration::from_millis(timeout_ms as u64))
            };
            process
                .wait_impl(timeout)
                .map(|(exited, _)| exited)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "kill",
        |process: &mut ProcessValue| -> Result<(), Box<EvalAltResult>> {
            process.kill().map_err(eval_error)
        },
    );
}

fn register_proc(engine: &mut Engine) {
    engine.register_fn("hasProgram", |api: &mut ProcApi, program: &str| -> bool {
        api.has_program(program)
    });
    engine.register_fn("which", |api: &mut ProcApi, program: &str| -> String {
        let _ = api;
        crate::launch::which(program).unwrap_or_default()
    });

    engine.register_fn(
        "run",
        |api: &mut ProcApi, program: &str| -> Result<ProcessValue, Box<EvalAltResult>> {
            let options = RunOptions::parse(&api.rt, None).map_err(eval_error)?;
            api.run(program, &[], &options).map_err(eval_error)
        },
    );
    engine.register_fn(
        "run",
        |api: &mut ProcApi,
         program: &str,
         args: Array|
         -> Result<ProcessValue, Box<EvalAltResult>> {
            let args = args_from_dynamic(Dynamic::from(args)).map_err(eval_error)?;
            let options = RunOptions::parse(&api.rt, None).map_err(eval_error)?;
            api.run(program, &args, &options).map_err(eval_error)
        },
    );
    engine.register_fn(
        "run",
        |api: &mut ProcApi,
         program: &str,
         options: Map|
         -> Result<ProcessValue, Box<EvalAltResult>> {
            let options = RunOptions::parse(&api.rt, Some(options)).map_err(eval_error)?;
            api.run(program, &[], &options).map_err(eval_error)
        },
    );
    engine.register_fn(
        "run",
        |api: &mut ProcApi,
         program: &str,
         args: Array,
         options: Map|
         -> Result<ProcessValue, Box<EvalAltResult>> {
            let args = args_from_dynamic(Dynamic::from(args)).map_err(eval_error)?;
            let options = RunOptions::parse(&api.rt, Some(options)).map_err(eval_error)?;
            api.run(program, &args, &options).map_err(eval_error)
        },
    );

    engine.register_fn(
        "runSync",
        |api: &mut ProcApi, program: &str| -> Result<Map, Box<EvalAltResult>> {
            let options = RunOptions::parse(&api.rt, None).map_err(eval_error)?;
            api.run_sync(program, &[], &options, Some(Duration::from_secs(30)), true)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "runSync",
        |api: &mut ProcApi, program: &str, args: Array| -> Result<Map, Box<EvalAltResult>> {
            let args = args_from_dynamic(Dynamic::from(args)).map_err(eval_error)?;
            let options = RunOptions::parse(&api.rt, None).map_err(eval_error)?;
            api.run_sync(
                program,
                &args,
                &options,
                Some(Duration::from_secs(30)),
                true,
            )
            .map_err(eval_error)
        },
    );
    engine.register_fn(
        "runSync",
        |api: &mut ProcApi, program: &str, options: Map| -> Result<Map, Box<EvalAltResult>> {
            let timeout = timeout_option(&options, 30_000).map_err(eval_error)?;
            let kill = bool_option(&options, "killOnTimeout", true).map_err(eval_error)?;
            let options = RunOptions::parse(&api.rt, Some(options)).map_err(eval_error)?;
            api.run_sync(program, &[], &options, timeout, kill)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "runSync",
        |api: &mut ProcApi,
         program: &str,
         args: Array,
         options: Map|
         -> Result<Map, Box<EvalAltResult>> {
            let args = args_from_dynamic(Dynamic::from(args)).map_err(eval_error)?;
            let timeout = timeout_option(&options, 30_000).map_err(eval_error)?;
            let kill = bool_option(&options, "killOnTimeout", true).map_err(eval_error)?;
            let options = RunOptions::parse(&api.rt, Some(options)).map_err(eval_error)?;
            api.run_sync(program, &args, &options, timeout, kill)
                .map_err(eval_error)
        },
    );

    engine.register_fn(
        "runElevated",
        |api: &mut ProcApi, program: &str| -> Result<Map, Box<EvalAltResult>> {
            let options = RunOptions::parse(&api.rt, None).map_err(eval_error)?;
            api.run_elevated(program, &[], &options, false, None)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "runElevated",
        |api: &mut ProcApi, program: &str, args: Array| -> Result<Map, Box<EvalAltResult>> {
            let args = args_from_dynamic(Dynamic::from(args)).map_err(eval_error)?;
            let options = RunOptions::parse(&api.rt, None).map_err(eval_error)?;
            api.run_elevated(program, &args, &options, false, None)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "runElevated",
        |api: &mut ProcApi, program: &str, options: Map| -> Result<Map, Box<EvalAltResult>> {
            let wait = bool_option(&options, "wait", false).map_err(eval_error)?;
            let timeout = timeout_option(&options, 60_000).map_err(eval_error)?;
            let parsed = RunOptions::parse(&api.rt, Some(options)).map_err(eval_error)?;
            api.run_elevated(program, &[], &parsed, wait, timeout)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "runElevated",
        |api: &mut ProcApi,
         program: &str,
         args: Array,
         options: Map|
         -> Result<Map, Box<EvalAltResult>> {
            let args = args_from_dynamic(Dynamic::from(args)).map_err(eval_error)?;
            let wait = bool_option(&options, "wait", false).map_err(eval_error)?;
            let timeout = timeout_option(&options, 60_000).map_err(eval_error)?;
            let parsed = RunOptions::parse(&api.rt, Some(options)).map_err(eval_error)?;
            api.run_elevated(program, &args, &parsed, wait, timeout)
                .map_err(eval_error)
        },
    );
    engine.register_fn(
        "open",
        |api: &mut ProcApi, path: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.open(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "shellVerb",
        |api: &mut ProcApi, verb: &str, path: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let path = path_arg(&path).map_err(eval_error)?;
            api.shell_verb(verb, &path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "fileLocks",
        |api: &mut ProcApi, paths: Dynamic| -> Result<Map, Box<EvalAltResult>> {
            api.file_locks(paths, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "fileLocks",
        |api: &mut ProcApi, paths: Dynamic, options: Map| -> Result<Map, Box<EvalAltResult>> {
            api.file_locks(paths, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "unlock",
        |api: &mut ProcApi, paths: Dynamic| -> Result<Map, Box<EvalAltResult>> {
            api.unlock(paths, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "unlock",
        |api: &mut ProcApi, paths: Dynamic, options: Map| -> Result<Map, Box<EvalAltResult>> {
            api.unlock(paths, Some(options)).map_err(eval_error)
        },
    );
}

// ---------------------------------------------------------------------------
// Process handles
// ---------------------------------------------------------------------------

struct ProcessState {
    child: Mutex<Option<Child>>,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stdout_thread: Mutex<Option<(JoinHandle<()>, Receiver<()>)>>,
    stderr_thread: Mutex<Option<(JoinHandle<()>, Receiver<()>)>>,
    pid: u32,
    dry_run: bool,
    description: String,
}

#[derive(Clone)]
struct ProcessValue {
    shared: Arc<ProcessState>,
}

impl ProcessValue {
    fn dry_run(description: String) -> Self {
        let mut stdout = Vec::new();
        stdout.extend_from_slice(format!("[dry-run] 未启动：{description}\n").as_bytes());
        Self {
            shared: Arc::new(ProcessState {
                child: Mutex::new(None),
                stdout: Arc::new(Mutex::new(stdout)),
                stderr: Arc::new(Mutex::new(Vec::new())),
                stdout_thread: Mutex::new(None),
                stderr_thread: Mutex::new(None),
                pid: 0,
                dry_run: true,
                description,
            }),
        }
    }

    fn join_readers(&self) {
        for slot in [&self.shared.stdout_thread, &self.shared.stderr_thread] {
            let reader = slot
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            let Some((thread, done)) = reader else {
                continue;
            };
            // A child may spawn a grandchild that inherits stdout/stderr and
            // keeps the pipe open. Do not let that hang the script forever.
            if done.recv_timeout(Duration::from_millis(500)).is_ok() {
                let _ = thread.join();
            }
        }
    }

    fn wait_impl(&self, timeout: Option<Duration>) -> Result<(bool, Option<i32>), String> {
        if self.shared.dry_run {
            self.join_readers();
            return Ok((true, Some(0)));
        }
        let started = Instant::now();
        loop {
            let status = {
                let mut child = self
                    .shared
                    .child
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                match child.as_mut() {
                    Some(child) => child
                        .try_wait()
                        .map_err(|error| format!("等待进程失败：{error}"))?,
                    None => return Ok((true, Some(0))),
                }
            };
            if let Some(status) = status {
                self.join_readers();
                return Ok((true, status.code()));
            }
            if let Some(limit) = timeout {
                if started.elapsed() >= limit {
                    return Ok((false, None));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_map(&self, timeout: Option<Duration>) -> Result<Map, String> {
        let (exited, code) = self.wait_impl(timeout)?;
        Ok(self.result_map(exited, code, !exited))
    }

    fn result_map(&self, exited: bool, code: Option<i32>, timed_out: bool) -> Map {
        let mut map = Map::new();
        map.insert("exited".into(), Dynamic::from(exited));
        map.insert(
            "code".into(),
            Dynamic::from(code.map(i64::from).unwrap_or(-1)),
        );
        map.insert("timedOut".into(), Dynamic::from(timed_out));
        map.insert("stdout".into(), Dynamic::from(self.stdout_text()));
        map.insert("stderr".into(), Dynamic::from(self.stderr_text()));
        map
    }

    fn stdout_text(&self) -> String {
        let bytes = self
            .shared
            .stdout
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        decode_output(&bytes)
    }

    fn stderr_text(&self) -> String {
        let bytes = self
            .shared
            .stderr
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        decode_output(&bytes)
    }

    fn exit_code(&self) -> i64 {
        if self.shared.dry_run {
            return 0;
        }
        let mut child = self
            .shared
            .child
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match child
            .as_mut()
            .and_then(|child| child.try_wait().ok().flatten())
        {
            Some(status) => i64::from(status.code().unwrap_or(-1)),
            None => -1,
        }
    }

    fn is_running(&self) -> bool {
        if self.shared.dry_run {
            return false;
        }
        let mut child = self
            .shared
            .child
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match child.as_mut() {
            Some(child) => !matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            None => false,
        }
    }

    fn kill(&self) -> Result<(), String> {
        if self.shared.dry_run {
            return Ok(());
        }
        let mut child = self
            .shared
            .child
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match child.as_mut() {
            Some(child) => child
                .kill()
                .map_err(|error| format!("终止进程失败：{error}")),
            None => Ok(()),
        }
    }
}

/// Decodes process output. Most tools emit UTF-8; `cmd.exe` and some legacy
/// programs emit the OEM code page (for example GBK on Chinese Windows).
fn decode_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let codepage = unsafe { GetOEMCP() };
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let needed = unsafe { MultiByteToWideChar(codepage, flags, bytes, None) };
    if needed <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe { MultiByteToWideChar(codepage, flags, bytes, Some(&mut buffer)) };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&buffer[..written as usize])
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    target: Arc<Mutex<Vec<u8>>>,
) -> (JoinHandle<()>, Receiver<()>) {
    let (done, receiver) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let mut target = target.lock().unwrap_or_else(|error| error.into_inner());
                    if target.len() < CAPTURE_LIMIT {
                        let room = CAPTURE_LIMIT - target.len();
                        target.extend_from_slice(&buffer[..count.min(room)]);
                    }
                }
                Err(_) => break,
            }
        }
        let _ = done.send(());
    });
    (handle, receiver)
}

// ---------------------------------------------------------------------------
// Built-in object: ui
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct UiApi {
    rt: Rc<Runtime>,
}

impl UiApi {
    fn require_inline(&self, operation: &str) -> Result<(), String> {
        if self.rt.mode == ScriptMode::Background {
            return Err(format!(
                "background 模式不能调用 ui.{operation}；请把脚本设为 inline 或改用 ui.select"
            ));
        }
        Ok(())
    }

    fn start_progress(
        &self,
        text: &str,
        options: Option<Map>,
        cancelable: bool,
    ) -> Result<(), String> {
        let mut title = "QuickTools".to_string();
        if let Some(map) = options {
            if let Some(value) = map.get("title") {
                title = stringify(value).ok_or_else(|| "选项 title 必须是字符串".to_string())?;
            }
        }
        self.rt.log(&format!("进度窗口：{text}"));
        if self.rt.dry_run {
            return Ok(());
        }
        self.rt.start_progress(text, &title, cancelable)
    }

    fn finish_progress(&self) {
        if !self.rt.dry_run {
            self.rt.stop_progress();
        }
    }

    fn path(&self, value: &Dynamic) -> Result<PathBuf, String> {
        let path = path_arg(value)?;
        Ok(self.rt.resolve(&path))
    }

    fn input_text(&self, prompt: &str, options: &InputOptions) -> Result<Option<String>, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("输入框提示文字不能为空".to_string());
        }
        if self.rt.dry_run {
            let shown = if options.password {
                "<隐藏>".to_string()
            } else {
                format!("{:?}", options.default)
            };
            self.rt.log(&format!(
                "[dry-run] 输入框：{prompt}（默认值：{shown}，多行={}，密码={}）",
                options.multiline, options.password
            ));
            return Ok(Some(options.default.clone()));
        }
        let dialog = platform::InputDialogOptions {
            title: options.title.clone(),
            prompt: prompt.to_string(),
            default: options.default.clone(),
            multiline: options.multiline,
            password: options.password,
        };
        self.rt.paused(|| platform::input_box(&dialog))
    }

    fn input_result(&self, prompt: &str, options: &InputOptions) -> Result<Map, String> {
        let value = self.input_text(prompt, options)?;
        let mut map = Map::new();
        map.insert("ok".into(), Dynamic::from(value.is_some()));
        map.insert("value".into(), Dynamic::from(value.unwrap_or_default()));
        map.insert("dryRun".into(), Dynamic::from(self.rt.dry_run));
        Ok(map)
    }

    fn clipboard_paths(&self, value: &Dynamic) -> Result<Vec<PathBuf>, String> {
        let paths = paths_from_dynamic(value)?;
        let mut resolved = Vec::with_capacity(paths.len());
        for path in paths {
            let path = self.rt.resolve(&path);
            let absolute = std::path::absolute(&path)
                .map_err(|error| format!("解析路径失败 {}：{error}", path.display()))?;
            resolved.push(absolute);
        }
        Ok(resolved)
    }

    fn pick_result(&self, options: Option<Map>, folder: bool) -> Result<Map, String> {
        let mut picker = platform::PickerOptions {
            folder,
            ..Default::default()
        };
        if let Some(map) = options {
            if let Some(value) = map.get("title") {
                picker.title =
                    stringify(value).ok_or_else(|| "选项 title 必须是字符串".to_owned())?;
            }
            if let Some(value) = map.get("initialDir") {
                let path = path_arg(value)?;
                picker.initial_dir = Some(self.rt.resolve(&path));
            }
            picker.multiple = bool_option(&map, "multiple", false)?;
            if let Some(value) = map.get("filters") {
                let array = value
                    .clone()
                    .try_cast::<Array>()
                    .ok_or_else(|| "选项 filters 必须是数组".to_owned())?;
                for item in array {
                    if let Some(pattern) = stringify(&item) {
                        picker.filters.push((pattern.clone(), pattern));
                        continue;
                    }
                    let map = item
                        .try_cast::<Map>()
                        .ok_or_else(|| "filters 项必须是字符串或对象".to_owned())?;
                    let pattern = map
                        .get("pattern")
                        .and_then(stringify)
                        .ok_or_else(|| "filters 项缺少 pattern".to_owned())?;
                    let name = map
                        .get("name")
                        .and_then(stringify)
                        .unwrap_or_else(|| pattern.clone());
                    picker.filters.push((name, pattern));
                }
            }
        }

        let mut result = Map::new();
        result.insert("dryRun".into(), Dynamic::from(self.rt.dry_run));
        if self.rt.dry_run {
            self.rt.log(&format!(
                "[dry-run] 打开{}选择器（标题：{}）",
                if folder { "文件夹" } else { "文件" },
                picker.title
            ));
            result.insert("ok".into(), Dynamic::from(false));
            result.insert("path".into(), Dynamic::from(PathValue(PathBuf::new())));
            result.insert("paths".into(), Dynamic::from(Array::new()));
            return Ok(result);
        }

        let paths = self.rt.paused(|| platform::pick_paths(&picker))?;
        result.insert("ok".into(), Dynamic::from(!paths.is_empty()));
        result.insert(
            "path".into(),
            Dynamic::from(PathValue(paths.first().cloned().unwrap_or_default())),
        );
        result.insert(
            "paths".into(),
            Dynamic::from(
                paths
                    .into_iter()
                    .map(|path| Dynamic::from(PathValue(path)))
                    .collect::<Array>(),
            ),
        );
        Ok(result)
    }

    fn toast(&self, text: &str, options: Option<Map>) -> Result<(), String> {
        let mut title = String::from("QuickTools");
        let mut duration_ms = 5_000i64;
        if let Some(map) = options {
            if let Some(value) = map.get("title") {
                title = stringify(value).ok_or_else(|| "选项 title 必须是字符串".to_owned())?;
            }
            duration_ms = int_option(&map, "durationMs", duration_ms)?.clamp(1_000, 30_000);
        }
        self.rt.log(&format!("通知：{text}"));
        if self.rt.dry_run {
            return Ok(());
        }
        let text = text.to_owned();
        let guard = track_worker();
        std::thread::spawn(move || {
            let _guard = guard;
            if let Err(error) = platform::toast(&text, &title, duration_ms as u64) {
                log::warn(&format!("显示通知失败：{error}"));
            }
        });
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct InputOptions {
    title: String,
    default: String,
    multiline: bool,
    password: bool,
}

impl InputOptions {
    fn parse(map: Option<Map>) -> Result<Self, String> {
        let mut parsed = Self {
            title: "QuickTools".to_string(),
            default: String::new(),
            multiline: false,
            password: false,
        };
        if let Some(map) = map {
            if let Some(value) = map.get("title") {
                parsed.title =
                    stringify(value).ok_or_else(|| "选项 title 必须是字符串".to_string())?;
            }
            if let Some(value) = map.get("initial") {
                parsed.default =
                    stringify(value).ok_or_else(|| "选项 initial 必须是字符串".to_string())?;
            }
            parsed.multiline = bool_option(&map, "multiline", false)?;
            parsed.password = bool_option(&map, "password", false)?;
        }
        if parsed.multiline && parsed.password {
            return Err("选项 multiline 与 password 不能同时为 true".to_string());
        }
        Ok(parsed)
    }

    fn with_default(mut self, default: &str) -> Self {
        self.default = default.to_string();
        self
    }
}

fn register_ui(engine: &mut Engine) {
    engine.register_fn(
        "beginRename",
        |api: &mut UiApi, path: Dynamic| -> Result<bool, Box<EvalAltResult>> {
            api.require_inline("beginRename").map_err(eval_error)?;
            let path = api.path(&path).map_err(eval_error)?;
            if api.rt.dry_run {
                api.rt
                    .log(&format!("[dry-run] 进入重命名：{}", path.display()));
                return Ok(true);
            }
            api.rt.host.begin_rename(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "select",
        |api: &mut UiApi, path: Dynamic| -> Result<bool, Box<EvalAltResult>> {
            let path = api.path(&path).map_err(eval_error)?;
            if api.rt.dry_run {
                api.rt.log(&format!("[dry-run] 选中：{}", path.display()));
                return Ok(true);
            }
            api.rt.host.select(&path).map_err(eval_error)
        },
    );
    engine.register_fn(
        "copy",
        |api: &mut UiApi, text: &str| -> Result<(), Box<EvalAltResult>> {
            if api.rt.dry_run {
                api.rt.log(&format!("[dry-run] 复制到剪贴板：{text}"));
                return Ok(());
            }
            api.rt.host.copy_text(text).map_err(eval_error)
        },
    );
    engine.register_fn(
        "copyFiles",
        |api: &mut UiApi, paths: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let paths = api.clipboard_paths(&paths).map_err(eval_error)?;
            if api.rt.dry_run {
                api.rt
                    .log(&format!("[dry-run] 复制 {} 个文件到剪贴板", paths.len()));
                return Ok(());
            }
            platform::set_clipboard_files(&paths).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pasteText",
        |api: &mut UiApi| -> Result<String, Box<EvalAltResult>> {
            if api.rt.dry_run {
                api.rt.log("[dry-run] 读取剪贴板文本");
                return Ok(String::new());
            }
            platform::get_clipboard_text().map_err(eval_error)
        },
    );
    engine.register_fn(
        "pasteFiles",
        |api: &mut UiApi| -> Result<Array, Box<EvalAltResult>> {
            if api.rt.dry_run {
                api.rt.log("[dry-run] 读取剪贴板文件列表");
                return Ok(Array::new());
            }
            let paths = platform::get_clipboard_files().map_err(eval_error)?;
            Ok(paths
                .into_iter()
                .map(|path| Dynamic::from(PathValue(path)))
                .collect())
        },
    );
    engine.register_fn("notify", |api: &mut UiApi, text: &str| {
        api.rt.log(&format!("通知：{text}"));
        if !api.rt.dry_run {
            api.rt.paused(|| {
                platform::message_box(text, "QuickTools", platform::MessageKind::Info);
            });
        }
    });
    engine.register_fn("alert", |api: &mut UiApi, text: &str| {
        api.rt.log(&format!("提示：{text}"));
        if !api.rt.dry_run {
            api.rt.paused(|| {
                platform::message_box(text, "QuickTools", platform::MessageKind::Warning);
            });
        }
    });
    engine.register_fn("error", |api: &mut UiApi, text: &str| {
        api.rt.log(&format!("错误：{text}"));
        if !api.rt.dry_run {
            api.rt.paused(|| {
                platform::message_box(text, "QuickTools", platform::MessageKind::Error);
            });
        }
    });
    engine.register_fn("confirm", |api: &mut UiApi, text: &str| -> bool {
        api.rt.log(&format!("询问：{text}"));
        if api.rt.dry_run {
            return false;
        }
        api.rt.paused(|| platform::confirm_box(text, "QuickTools"))
    });
    engine.register_fn(
        "progress",
        |api: &mut UiApi, text: &str| -> Result<(), Box<EvalAltResult>> {
            api.start_progress(text, None, true).map_err(eval_error)
        },
    );
    engine.register_fn(
        "progress",
        |api: &mut UiApi, text: &str, options: Map| -> Result<(), Box<EvalAltResult>> {
            api.start_progress(text, Some(options), true)
                .map_err(eval_error)
        },
    );
    engine.register_fn("progressDone", |api: &mut UiApi| {
        api.finish_progress();
    });
    engine.register_fn(
        "loading",
        |api: &mut UiApi, text: &str| -> Result<(), Box<EvalAltResult>> {
            api.start_progress(text, None, false).map_err(eval_error)
        },
    );
    engine.register_fn(
        "loading",
        |api: &mut UiApi, text: &str, options: Map| -> Result<(), Box<EvalAltResult>> {
            api.start_progress(text, Some(options), false)
                .map_err(eval_error)
        },
    );
    engine.register_fn("loadingDone", |api: &mut UiApi| {
        api.finish_progress();
    });
    engine.register_fn(
        "input",
        |api: &mut UiApi, prompt: &str| -> Result<String, Box<EvalAltResult>> {
            let options = InputOptions::parse(None).map_err(eval_error)?;
            api.input_text(prompt, &options)
                .map_err(eval_error)
                .map(|value| value.unwrap_or_default())
        },
    );
    engine.register_fn(
        "input",
        |api: &mut UiApi, prompt: &str, default: &str| -> Result<String, Box<EvalAltResult>> {
            let options = InputOptions::parse(None)
                .map_err(eval_error)?
                .with_default(default);
            api.input_text(prompt, &options)
                .map_err(eval_error)
                .map(|value| value.unwrap_or_default())
        },
    );
    engine.register_fn(
        "input",
        |api: &mut UiApi, prompt: &str, options: Map| -> Result<String, Box<EvalAltResult>> {
            let options = InputOptions::parse(Some(options)).map_err(eval_error)?;
            api.input_text(prompt, &options)
                .map_err(eval_error)
                .map(|value| value.unwrap_or_default())
        },
    );
    engine.register_fn(
        "inputResult",
        |api: &mut UiApi, prompt: &str| -> Result<Map, Box<EvalAltResult>> {
            let options = InputOptions::parse(None).map_err(eval_error)?;
            api.input_result(prompt, &options).map_err(eval_error)
        },
    );
    engine.register_fn(
        "inputResult",
        |api: &mut UiApi, prompt: &str, default: &str| -> Result<Map, Box<EvalAltResult>> {
            let options = InputOptions::parse(None)
                .map_err(eval_error)?
                .with_default(default);
            api.input_result(prompt, &options).map_err(eval_error)
        },
    );
    engine.register_fn(
        "inputResult",
        |api: &mut UiApi, prompt: &str, options: Map| -> Result<Map, Box<EvalAltResult>> {
            let options = InputOptions::parse(Some(options)).map_err(eval_error)?;
            api.input_result(prompt, &options).map_err(eval_error)
        },
    );
    engine.register_fn(
        "toast",
        |api: &mut UiApi, text: &str| -> Result<(), Box<EvalAltResult>> {
            api.toast(text, None).map_err(eval_error)
        },
    );
    engine.register_fn(
        "toast",
        |api: &mut UiApi, text: &str, options: Map| -> Result<(), Box<EvalAltResult>> {
            api.toast(text, Some(options)).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pickFile",
        |api: &mut UiApi| -> Result<Map, Box<EvalAltResult>> {
            api.pick_result(None, false).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pickFile",
        |api: &mut UiApi, options: Map| -> Result<Map, Box<EvalAltResult>> {
            api.pick_result(Some(options), false).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pickFiles",
        |api: &mut UiApi| -> Result<Map, Box<EvalAltResult>> {
            let mut options = Map::new();
            options.insert("multiple".into(), Dynamic::from(true));
            api.pick_result(Some(options), false).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pickFiles",
        |api: &mut UiApi, options: Map| -> Result<Map, Box<EvalAltResult>> {
            let mut options = options;
            options.insert("multiple".into(), Dynamic::from(true));
            api.pick_result(Some(options), false).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pickFolder",
        |api: &mut UiApi| -> Result<Map, Box<EvalAltResult>> {
            api.pick_result(None, true).map_err(eval_error)
        },
    );
    engine.register_fn(
        "pickFolder",
        |api: &mut UiApi, options: Map| -> Result<Map, Box<EvalAltResult>> {
            api.pick_result(Some(options), true).map_err(eval_error)
        },
    );
    engine.register_fn(
        "refresh",
        |api: &mut UiApi, path: Dynamic| -> Result<(), Box<EvalAltResult>> {
            let path = api.path(&path).map_err(eval_error)?;
            if api.rt.dry_run {
                api.rt.log(&format!("[dry-run] 刷新：{}", path.display()));
                return Ok(());
            }
            let is_dir = path.is_dir();
            platform::notify_path(&path, is_dir);
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// Engine and entry point
// ---------------------------------------------------------------------------

fn register_path_type(engine: &mut Engine) {
    engine.register_type_with_name::<PathValue>("Path");
    engine.register_fn("to_string", |path: &mut PathValue| path.text());
    engine.register_get("path", |path: &mut PathValue| path.text());
    engine.register_get("slash", |path: &mut PathValue| {
        path.text().replace('\\', "/")
    });
    engine.register_get("name", |path: &mut PathValue| {
        path.0
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    engine.register_get("stem", |path: &mut PathValue| {
        path.0
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    engine.register_get("parent", |path: &mut PathValue| {
        PathValue(path.0.parent().map(Path::to_path_buf).unwrap_or_default())
    });
    engine.register_get("exists", |path: &mut PathValue| path.0.exists());
    engine.register_get("isFile", |path: &mut PathValue| path.0.is_file());
    engine.register_get("isDir", |path: &mut PathValue| path.0.is_dir());
    engine.register_get("isAbsolute", |path: &mut PathValue| path.0.is_absolute());
    engine.register_fn(
        "join",
        |path: &mut PathValue, segment: Dynamic| -> Result<PathValue, Box<EvalAltResult>> {
            let segment = path_arg(&segment).map_err(eval_error)?;
            Ok(PathValue(path.0.join(segment)))
        },
    );
    engine.register_fn(
        "withExtension",
        |path: &mut PathValue, extension: &str| -> PathValue {
            let mut path = path.0.clone();
            path.set_extension(extension.trim_start_matches('.'));
            PathValue(path)
        },
    );
}

fn build_engine(runtime: Rc<Runtime>, import_dir: Option<&Path>) -> Engine {
    let mut engine = Engine::new();
    if let Some(import_dir) = import_dir.filter(|path| path.is_dir()) {
        engine.set_module_resolver(FileModuleResolver::new_with_path(import_dir));
    }
    engine.set_max_operations(MAX_OPERATIONS);
    engine.set_max_call_levels(MAX_CALL_LEVELS);
    engine.set_max_expr_depths(MAX_EXPR_DEPTH, MAX_EXPR_DEPTH);
    engine.set_max_string_size(MAX_STRING_SIZE);
    engine.set_max_array_size(MAX_ARRAY_SIZE);
    engine.set_max_map_size(MAX_MAP_SIZE);
    engine.set_max_variables(256);
    engine.set_max_functions(256);
    engine.disable_symbol("eval");

    let origin = runtime.origin.clone();
    engine.on_print(move |message| {
        log::info(&format!("[脚本 {origin}] {message}"));
    });
    let origin = runtime.origin.clone();
    engine.on_debug(move |message, source, position| {
        let location = source
            .map(|source| format!("{source}:{}", position.line().unwrap_or(0)))
            .unwrap_or_else(|| format!("第 {} 行", position.line().unwrap_or(0)));
        log::info(&format!("[脚本 {origin}] 调试 {location}: {message}"));
    });

    if let Some(clock) = runtime.timeout.clone() {
        engine.on_progress(move |_| {
            if clock.expired() {
                Some(Dynamic::from(TIMEOUT_TOKEN))
            } else {
                None
            }
        });
    }

    register_path_type(&mut engine);
    register_system(&mut engine);
    register_fs(&mut engine);
    register_process_type(&mut engine);
    register_proc(&mut engine);
    register_ui(&mut engine);
    engine
}

fn format_script_error(error: &EvalAltResult) -> String {
    match error {
        EvalAltResult::ErrorTerminated(token, position) => {
            let token = stringify(token).unwrap_or_default();
            if token == TIMEOUT_TOKEN {
                format!("脚本执行超时（第 {} 行）", position.line().unwrap_or(0))
            } else {
                format!(
                    "脚本被终止：{token}（第 {} 行）",
                    position.line().unwrap_or(0)
                )
            }
        }
        EvalAltResult::ErrorRuntime(value, position) => {
            let message = stringify(value).unwrap_or_else(|| "脚本运行时错误".to_string());
            let line = position.line().unwrap_or(0);
            if line > 0 {
                format!("第 {line} 行：{message}")
            } else {
                message
            }
        }
        other => other.to_string(),
    }
}

/// Validates script syntax without executing it. Used by `--check-config`.
pub fn validate_script(spec: &ScriptSpec) -> Result<(), String> {
    let mut engine = Engine::new();
    engine.disable_symbol("eval");
    if let Some(import_dir) = spec.import_dir.as_deref().filter(|path| path.is_dir()) {
        engine.set_module_resolver(FileModuleResolver::new_with_path(import_dir));
    }
    engine
        .compile(&spec.source)
        .map(|_| ())
        .map_err(|error| format!("{}：{error}", spec.origin))
}

/// Runs a script command. Errors are logged and optionally shown in a dialog.
pub fn run(
    spec: &ScriptSpec,
    invocation: &Invocation,
    context: &ExecutionContext,
) -> Result<(), String> {
    let timeout = (spec.timeout_ms > 0).then(|| Duration::from_millis(spec.timeout_ms));
    let mut params = spec.params.clone();
    params.extend(context.params.clone());
    let params = to_dynamic(params).unwrap_or_else(|_| Dynamic::from(Map::new()));
    let runtime = Rc::new(Runtime {
        invocation: invocation.clone(),
        host: context.host.clone(),
        dry_run: context.dry_run,
        mode: spec.mode,
        origin: spec.origin.clone(),
        timeout: timeout.map(|limit| Rc::new(TimeoutClock::new(limit))),
        params,
        command_id: spec.command_id.clone(),
        command_title: spec.command_title.clone(),
        progress: RefCell::new(None),
    });

    log::info(&format!(
        "执行脚本 {}（mode={}，timeout={}ms，dry_run={}）",
        spec.origin,
        spec.mode.as_str(),
        spec.timeout_ms,
        context.dry_run
    ));

    let engine = build_engine(runtime.clone(), spec.import_dir.as_deref());
    let mut scope = Scope::new();
    scope.push_dynamic(
        "system",
        Dynamic::from(SystemApi {
            rt: runtime.clone(),
        }),
    );
    scope.push_dynamic(
        "fs",
        Dynamic::from(FsApi {
            rt: runtime.clone(),
        }),
    );
    scope.push_dynamic(
        "proc",
        Dynamic::from(ProcApi {
            rt: runtime.clone(),
        }),
    );
    scope.push_dynamic(
        "ui",
        Dynamic::from(UiApi {
            rt: runtime.clone(),
        }),
    );

    let result = engine.eval_with_scope::<Dynamic>(&mut scope, &spec.source);
    match result {
        Ok(_) => Ok(()),
        Err(error) => {
            let error = format_script_error(&error);
            log::error(&format!("脚本 {} 执行失败：{error}", spec.origin));
            // Do not leave the progress window behind the error dialog.
            runtime.stop_progress();
            if spec.error_ui == ErrorUi::Dialog && !context.dry_run {
                platform::message_box(
                    &format!("{}\n\n{error}", spec.origin),
                    "QuickTools 脚本错误",
                    platform::MessageKind::Error,
                );
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Scope;
    use crate::host::Host;
    use std::cell::RefCell;

    struct MockHost {
        renames: RefCell<Vec<PathBuf>>,
        copied: RefCell<Vec<String>>,
    }

    impl Host for MockHost {
        fn begin_rename(&self, path: &Path) -> Result<bool, String> {
            self.renames.borrow_mut().push(path.to_path_buf());
            Ok(true)
        }

        fn select(&self, _path: &Path) -> Result<bool, String> {
            Ok(true)
        }

        fn copy_text(&self, text: &str) -> Result<(), String> {
            self.copied.borrow_mut().push(text.to_string());
            Ok(())
        }
    }

    fn test_base(name: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("QuickToolsScript-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test base");
        base
    }

    fn spec(source: &str, mode: ScriptMode, timeout_ms: u64) -> ScriptSpec {
        ScriptSpec {
            source: source.to_string(),
            origin: "test".to_string(),
            mode,
            timeout_ms,
            error_ui: ErrorUi::Log,
            source_path: None,
            import_dir: None,
            params: BTreeMap::new(),
            command_id: String::from("test"),
            command_title: String::from("test"),
        }
    }

    fn run_script(
        source: &str,
        mode: ScriptMode,
        base: &Path,
        host: Rc<MockHost>,
    ) -> Result<(), String> {
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.to_path_buf()),
            selected: vec![base.to_path_buf()],
        };
        let context = ExecutionContext::new(false, host);
        run(&spec(source, mode, 3_000), &invocation, &context).map(|_| ())
    }

    #[test]
    fn path_comparisons_normalize_separators() {
        assert!(same_path(
            Path::new(r"D:\x\a.txt"),
            Path::new(r"d:\X\A.TXT")
        ));
        assert!(path_is_within(
            Path::new(r"D:\x\tree/inner"),
            Path::new(r"D:\x\tree")
        ));
        assert!(path_is_within(
            Path::new(r"D:\x\tree\sub\..\inner"),
            Path::new(r"D:\x\tree")
        ));
        assert!(!path_is_within(
            Path::new(r"D:\x\tree-copy"),
            Path::new(r"D:\x\tree")
        ));
        assert!(!path_is_within(
            Path::new(r"D:\x\a.txt"),
            Path::new(r"D:\x\a.txt")
        ));
    }

    #[test]
    fn timeout_clock_ignores_paused_time() {
        let clock = TimeoutClock::new(Duration::from_millis(50));
        clock.pause();
        std::thread::sleep(Duration::from_millis(120));
        assert!(!clock.expired(), "paused time must not count");
        clock.resume();
        std::thread::sleep(Duration::from_millis(80));
        assert!(clock.expired(), "running time must count");
    }

    #[test]
    fn progress_and_loading_windows_are_skipped_in_dry_run() {
        let base = test_base("progress");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: vec![base.clone()],
        };
        let source = concat!(
            "ui.progress(\"测试\"); ui.progressDone(); ",
            "ui.loading(\"测试\"); ui.loadingDone();"
        );
        for mode in [ScriptMode::Inline, ScriptMode::Background] {
            let dry = run(
                &spec(source, mode, 3_000),
                &invocation,
                &ExecutionContext::new(true, host.clone()),
            );
            assert!(
                dry.is_ok(),
                "dry-run must not open a real progress window (mode={})",
                mode.as_str()
            );
        }
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn creates_folders_and_files() {
        let base = test_base("files");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let dir = fs.newFolder("Demo");
            fs.writeText(dir.join("hello.txt"), "hello");
            let text = fs.readText(dir.join("hello.txt"));
            if text != "hello" { throw "read/write mismatch"; }
            if !dir.isDir { throw "folder missing"; }
            fs.newFile("extra.txt", "x");
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        assert!(base.join("Demo").join("hello.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(base.join("Demo").join("hello.txt")).unwrap(),
            "hello"
        );
        assert!(base.join("extra.txt").is_file());
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn inline_script_can_begin_rename() {
        let base = test_base("rename");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let dir = fs.newFolder("Renamed");
            ui.beginRename(dir);
        "#;
        run_script(source, ScriptMode::Inline, &base, host.clone()).expect("script succeeds");
        let renames = host.renames.borrow();
        assert_eq!(renames.len(), 1);
        assert_eq!(renames[0].file_name().unwrap(), "Renamed");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn background_script_cannot_begin_rename() {
        let base = test_base("background-rename");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let dir = fs.newFolder("Renamed");
            ui.beginRename(dir);
        "#;
        let error = run_script(source, ScriptMode::Background, &base, host.clone())
            .expect_err("should reject rename");
        assert!(error.contains("beginRename"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn exposes_system_context_and_paths() {
        let base = test_base("context");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            if !system.hasBaseDir { throw "missing base dir"; }
            if system.selected.len() != 1 { throw "missing selection"; }
            if system.scope != "background" { throw "scope: " + system.scope; }
            if system.mode != "inline" && system.mode != "background" { throw "mode"; }
            if system.dryRun { throw "unexpected dry run"; }
            let p = fs.absolute("a/b.txt");
            if p.name != "b.txt" { throw "name: " + p.name; }
            if p.stem != "b" { throw "stem"; }
            if p.parent.name != "a" { throw "parent"; }
            if p.isAbsolute != true { throw "absolute"; }
            let q = p.withExtension(".md");
            if q.name != "b.md" { throw "extension"; }
            let r = system.baseDir.join("child");
            if r.path == "" { throw "join"; }
            if p.slash.contains("\\") { throw "slash contains backslash"; }
            if !p.slash.contains("/") { throw "slash missing forward slash"; }
            if system.version == "" { throw "version"; }
            system.log("context ok");
        "#;
        run_script(source, ScriptMode::Inline, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn system_folder_resolves_known_folders() {
        let base = test_base("known-folder");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let desktop = system.folder("desktop");
            if desktop.path == "" { throw "desktop path"; }
            if !desktop.isAbsolute { throw "desktop absolute"; }
            let profile = system.folder("profile");
            if profile.path == "" { throw "profile path"; }
            if !profile.isDir { throw "profile dir"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn fs_stat_reports_metadata() {
        let base = test_base("stat");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            fs.writeText("info.txt", "abc");
            let info = fs.stat("info.txt");
            if info.size != 3 { throw "size: " + info.size; }
            if !info.isFile { throw "not a file"; }
            if info.isDir { throw "unexpected dir"; }
            if info.isSymlink { throw "unexpected symlink"; }
            if info.modifiedMs <= 0 { throw "modified time"; }
            let dir = fs.stat(".");
            if !dir.isDir { throw "not a dir"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dry_run_clipboard_and_recycle_do_not_touch_system_state() {
        let base = test_base("clipboard-dry");
        let keep = base.join("keep.txt");
        std::fs::write(&keep, "keep").expect("create keep file");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: vec![keep.clone()],
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"
            let text = ui.pasteText();
            if text != "" { throw "unexpected clipboard text"; }
            let files = ui.pasteFiles();
            if files.len() != 0 { throw "unexpected clipboard files"; }
            ui.copyFiles([system.baseDir.join("keep.txt")]);
            ui.copyFiles(system.baseDir.join("keep.txt"));
            fs.recycle([system.baseDir.join("keep.txt")]);
        "#;
        run(
            &spec(source, ScriptMode::Background, 3_000),
            &invocation,
            &context,
        )
        .expect("dry run succeeds");
        assert!(keep.is_file(), "dry-run must not recycle the file");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn fs_copy_and_remove_work() {
        let base = test_base("copy");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            fs.writeText("one.txt", "data");
            fs.copy("one.txt", "two.txt");
            if fs.readText("two.txt") != "data" { throw "copy"; }
            let entries = fs.list(".");
            if entries.len() < 2 { throw "list"; }
            fs.removeFile("one.txt");
            if fs.exists("one.txt") { throw "remove"; }
            fs.appendText("two.txt", "-more");
            if fs.readText("two.txt") != "data-more" { throw "append"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn process_handle_can_be_waited_on() {
        let base = test_base("process-handle");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let process = proc.run("cmd.exe", ["/C", "echo", "handle"]);
            if process.id <= 0 { throw "pid"; }
            let result = process.wait(10000);
            if !result.exited { throw "not exited"; }
            if result.code != 0 { throw "code: " + result.code; }
            if result.stdout == "" { throw "stdout"; }
            if process.isRunning { throw "still running"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn runs_processes_and_captures_output() {
        let base = test_base("process");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let result = proc.runSync("cmd.exe", ["/C", "echo", "hello"], #{ timeoutMs: 10000 });
            if result.code != 0 { throw "exit code " + result.code; }
            if result.stdout == "" { throw "empty stdout"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn proc_file_locks_and_unlock_return_maps() {
        let base = test_base("file-locks");
        std::fs::write(base.join("a.txt"), "x").expect("create file");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: vec![base.clone()],
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"
            let report = proc.fileLocks([system.baseDir]);
            if report.files != 1 { throw "files: " + report.files; }
            if report.truncated { throw "unexpected truncation"; }
            if report.unchecked != 0 { throw "unchecked: " + report.unchecked; }
            if report.processes.len() != 0 { throw "unexpected locks"; }

            let result = proc.unlock([system.baseDir], #{ includeExplorer: true, maxFiles: 16 });
            if !result.dryRun { throw "expected dry run"; }
            if !result.ok { throw "expected ok"; }
            if result.terminated.len() != 0 { throw "dry run terminated"; }
            if result.failed.len() != 0 { throw "dry run failed"; }
            if result.remaining.len() != 0 { throw "dry run remaining"; }
        "#;
        run(
            &spec(source, ScriptMode::Background, 10_000),
            &invocation,
            &context,
        )
        .expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn unlock_rejects_invalid_options() {
        let base = test_base("file-locks-options");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let error = run_script(
            "proc.fileLocks(system.baseDir, #{ maxFiles: 0 });",
            ScriptMode::Background,
            &base,
            host,
        )
        .expect_err("maxFiles must be positive");
        assert!(error.contains("maxFiles"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn builtin_unlock_script_runs() {
        let base = test_base("builtin-unlock");
        std::fs::write(base.join("a.txt"), "x").expect("create file");
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../../packaging/default-commands.json"))
                .expect("built-in default config is valid JSON");
        let source = config["commands"]
            .as_array()
            .expect("commands array")
            .iter()
            .find(|command| command["id"] == "unlock")
            .expect("unlock command")["action"]["source"]
            .as_array()
            .expect("source array")
            .iter()
            .map(|line| line.as_str().expect("source line"))
            .collect::<Vec<_>>()
            .join("\n");

        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: vec![base.clone()],
        };
        let context = ExecutionContext::new(true, host);
        run(
            &spec(&source, ScriptMode::Background, 10_000),
            &invocation,
            &context,
        )
        .expect("built-in unlock script should run");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn stops_runaway_scripts() {
        let base = test_base("timeout");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let context = ExecutionContext::new(false, host);
        let error = run(
            &spec("loop {}", ScriptMode::Background, 200),
            &invocation,
            &context,
        )
        .expect_err("should time out");
        assert!(error.contains("超时"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dry_run_does_not_create_files() {
        let base = test_base("dry");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"
            let dir = fs.newFolder("Dry");
            fs.newFile("dry.txt", "x");
            ui.beginRename(dir);
        "#;
        run(
            &spec(source, ScriptMode::Inline, 3_000),
            &invocation,
            &context,
        )
        .expect("dry run succeeds");
        assert!(!base.join("Dry").exists());
        assert!(!base.join("dry.txt").exists());
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dry_run_shell_verb_does_not_invoke() {
        let base = test_base("shell-verb-dry");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::File,
            base_dir: Some(base.clone()),
            selected: vec![base.join("demo.txt")],
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"proc.shellVerb("WeTypeFileTransfer", "demo.txt");"#;
        run(
            &spec(source, ScriptMode::Inline, 3_000),
            &invocation,
            &context,
        )
        .expect("dry run succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dry_run_input_returns_default_without_dialog() {
        let base = test_base("input-dry");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"
            let value = ui.input("项目名称", #{ initial: "demo", title: "新建项目" });
            if value != "demo" { throw "default: " + value; }
            let second = ui.input("后缀", "txt");
            if second != "txt" { throw "second: " + second; }
            let result = ui.inputResult("密码", #{ password: true, initial: "secret" });
            if !result.ok { throw "ok"; }
            if result.value != "secret" { throw "value: " + result.value; }
            if !result.dryRun { throw "dryRun"; }
            let plain = ui.inputResult("名称");
            if !plain.ok || plain.value != "" { throw "plain"; }
        "#;
        run(
            &spec(source, ScriptMode::Inline, 3_000),
            &invocation,
            &context,
        )
        .expect("dry run succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn input_options_reject_conflicting_flags() {
        let base = test_base("input-options");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"ui.input("内容", #{ multiline: true, password: true });"#;
        let error = run(
            &spec(source, ScriptMode::Inline, 3_000),
            &invocation,
            &context,
        )
        .expect_err("should reject conflicting flags");
        assert!(error.contains("password"), "{error}");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn text_encodings_and_bytes_round_trip() {
        let base = test_base("encoding");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            fs.writeText("bom.txt", "hi", #{ encoding: "utf8bom" });
            if fs.readText("bom.txt") != "hi" { throw "auto utf8 bom"; }
            if fs.readText("bom.txt", #{ encoding: "utf8bom" }) != "hi" { throw "utf8bom"; }
            let bytes = fs.readBytes("bom.txt");
            if bytes.len != 5 { throw "bom length: " + bytes.len; }

            fs.writeText("le.txt", "abc", #{ encoding: "utf16le" });
            if fs.readText("le.txt") != "abc" { throw "auto utf16le"; }
            let le_bytes = fs.readBytes("le.txt");
            if le_bytes.len != 8 { throw "utf16le length"; }

            fs.writeText("be.txt", "abc", #{ encoding: "utf16be" });
            if fs.readText("be.txt", #{ encoding: "utf16be" }) != "abc" { throw "utf16be"; }

            fs.writeText("ansi.txt", "abc", #{ encoding: "ansi" });
            if fs.readText("ansi.txt", #{ encoding: "ansi" }) != "abc" { throw "ansi"; }

            fs.writeBytes("copy.bin", bytes);
            let copied_bytes = fs.readBytes("copy.bin");
            if copied_bytes.len != 5 { throw "bytes copy"; }

            let failed = false;
            try { fs.writeText("bad.txt", "x", #{ encoding: "nope" }); } catch (err) { failed = true; }
            if !failed { throw "unknown encoding must fail"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn hashes_match_known_digests() {
        let base = test_base("hash");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            fs.writeText("abc.txt", "abc");
            let sha256 = fs.hash("abc.txt");
            if sha256 != "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" {
                throw "sha256: " + sha256;
            }
            if fs.hash("abc.txt", "SHA-256") != sha256 { throw "sha256 alias"; }
            let sha512 = fs.hash("abc.txt", "sha512");
            if sha512.len != 128 { throw "sha512 length: " + sha512.len; }
            let md5 = fs.hash("abc.txt", "md5");
            if md5 != "900150983cd24fb0d6963f7d28e17f72" {
                throw "md5: " + md5;
            }
            if fs.hash("abc.txt", "MD5") != md5 { throw "md5 alias"; }
            if fs.hash("abc.txt", "md-5") != md5 { throw "md5 hyphen alias"; }
            let failed = false;
            try { fs.hash("abc.txt", "sha1"); } catch (err) { failed = true; }
            if !failed { throw "unsupported algorithm must fail"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn walk_and_glob_filter_entries() {
        let base = test_base("walk");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            fs.mkdir("logs/deep");
            fs.writeText("root.txt", "r");
            fs.writeText("logs/a.log", "a");
            fs.writeText("logs/deep/b.log", "b");

            let files = fs.walk(".", #{ includeDirs: false });
            if files.len != 3 { throw "walk files: " + files.len; }
            let dirs = fs.walk(".", #{ includeFiles: false });
            if dirs.len != 2 { throw "walk dirs: " + dirs.len; }
            let shallow = fs.walk(".", #{ maxDepth: 0, includeFiles: false });
            if shallow.len != 1 { throw "shallow dirs: " + shallow.len; }

            let logs = fs.glob("**/*.log");
            if logs.len != 2 { throw "glob logs: " + logs.len; }
            let top = fs.glob("*.txt");
            if top.len != 1 { throw "glob top: " + top.len; }
            let none = fs.glob("*.md");
            if none.len != 0 { throw "glob none: " + none.len; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn copy_conflicts_and_recursive_guards() {
        let base = test_base("conflict");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            fs.writeText("src.txt", "src");
            fs.writeText("dst.txt", "dst");
            let failed = false;
            try { fs.copy("src.txt", "dst.txt"); } catch (err) { failed = true; }
            if !failed { throw "default conflict policy must fail"; }
            if fs.readText("dst.txt") != "dst" { throw "failed copy changed target"; }
            fs.copy("src.txt", "dst.txt", #{ conflict: "overwrite" });
            if fs.readText("dst.txt") != "src" { throw "overwrite"; }
            let renamed = fs.copy("src.txt", "dst.txt", #{ conflict: "rename" });
            if renamed.name == "dst.txt" { throw "rename kept original name"; }
            if fs.readText(renamed) != "src" { throw "rename content"; }
            let same = false;
            try { fs.copy("src.txt", "src.txt", #{ conflict: "overwrite" }); } catch (err) { same = true; }
            if !same { throw "same-path copy must fail"; }
            if fs.readText("src.txt") != "src" { throw "same-path copy damaged source"; }
            fs.mkdir("tree/inner");
            fs.writeText("tree/file.txt", "f");
            let recursive = false;
            try { fs.copyDir("tree", "tree/inner", #{ conflict: "overwrite" }); } catch (err) { recursive = true; }
            if !recursive { throw "copying a folder into itself must fail"; }
            let moving = false;
            try { fs.move("tree", "tree/inner", #{ conflict: "overwrite" }); } catch (err) { moving = true; }
            if !moving { throw "moving a folder into itself must fail"; }
            fs.copyDir("tree", "tree-copy");
            if !fs.exists("tree-copy/file.txt") { throw "copyDir"; }
            fs.move("tree-copy/file.txt", "moved.txt");
            if !fs.exists("moved.txt") { throw "move"; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn json_params_and_command_context_are_exposed() {
        let base = test_base("params");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let mut spec = spec(
            r#"
                if system.params.a != "ctx" { throw "param a: " + system.params.a; }
                if system.params.onlySpec != 1 { throw "onlySpec"; }
                if system.params.b != 2 { throw "param b: " + system.params.b; }
                if system.commandId != "cmd-id" { throw "commandId"; }
                if system.commandTitle != "命令标题" { throw "commandTitle"; }

                let data = system.jsonParse("{\"name\":\"demo\",\"count\":2}");
                if data.name != "demo" { throw "json name"; }
                if data.count != 2 { throw "json count"; }
                let encoded = system.jsonStringify(#{ a: 1, b: "x" });
                let back = system.jsonParse(encoded);
                if back.a != 1 || back.b != "x" { throw "json round trip"; }
                let pretty = system.jsonStringify(#{ a: 1 }, true);
                if !pretty.contains("\n") { throw "pretty"; }
            "#,
            ScriptMode::Background,
            3_000,
        );
        spec.params
            .insert("a".into(), serde_json::Value::String("spec".to_owned()));
        spec.params
            .insert("onlySpec".into(), serde_json::Value::from(1));
        spec.command_id = "cmd-id".to_owned();
        spec.command_title = "命令标题".to_owned();

        let mut overrides = BTreeMap::new();
        overrides.insert("a".into(), serde_json::Value::String("ctx".to_owned()));
        overrides.insert("b".into(), serde_json::Value::from(2));
        let context = ExecutionContext::new(false, host).with_params(overrides);
        run(&spec, &invocation, &context).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn dry_run_pickers_and_toast_do_not_open_ui() {
        let base = test_base("picker-dry");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let context = ExecutionContext::new(true, host);
        let source = r#"
            let file = ui.pickFile(#{ title: "选择文件", filters: ["*.txt", #{ name: "日志", pattern: "*.log" }] });
            if file.ok { throw "pickFile ok"; }
            if !file.dryRun { throw "pickFile dryRun"; }
            if file.paths.len != 0 { throw "pickFile paths"; }
            let folder = ui.pickFolder();
            if folder.ok { throw "pickFolder ok"; }
            let many = ui.pickFiles(#{ multiple: true });
            if many.ok { throw "pickFiles ok"; }
            ui.toast("测试通知", #{ title: "标题", durationMs: 1000 });
            let bad = false;
            try { ui.pickFile(#{ filters: [42] }); } catch (err) { bad = true; }
            if !bad { throw "invalid filter must fail"; }
        "#;
        run(
            &spec(source, ScriptMode::Background, 3_000),
            &invocation,
            &context,
        )
        .expect("dry run succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn scripts_can_import_modules() {
        let base = test_base("import");
        std::fs::write(
            base.join("helper.rhai"),
            r#"fn shout(text) { text + "!" }
fn twice(value) { value * 2 }
"#,
        )
        .expect("create module");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let invocation = Invocation {
            scope: Scope::Background,
            base_dir: Some(base.clone()),
            selected: Vec::new(),
        };
        let context = ExecutionContext::new(false, host);
        let mut spec = spec(
            r#"
                import "helper" as h;
                if h::shout("hi") != "hi!" { throw "shout: " + h::shout("hi"); }
                if h::twice(3) != 6 { throw "twice"; }
            "#,
            ScriptMode::Background,
            3_000,
        );
        spec.import_dir = Some(base.clone());
        run(&spec, &invocation, &context).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn process_input_is_written_to_stdin() {
        let base = test_base("process-input");
        let host = Rc::new(MockHost {
            renames: RefCell::new(Vec::new()),
            copied: RefCell::new(Vec::new()),
        });
        let source = r#"
            let result = proc.runSync(
                "cmd.exe",
                ["/C", "findstr", "."],
                #{ input: "hello-stdin", timeoutMs: 10000 }
            );
            if result.code != 0 { throw "exit code " + result.code; }
            if !result.stdout.contains("hello-stdin") { throw "stdin: " + result.stdout; }
        "#;
        run_script(source, ScriptMode::Background, &base, host).expect("script succeeds");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }
}
