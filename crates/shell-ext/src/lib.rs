//! Packaged Explorer context-menu extension for QuickTools.
//!
//! A single root command exposes a submenu. All children share the same
//! context (site/current folder) and are generated from the command registry
//! in `quicktools-core`; adding a JSON command therefore does not require a
//! new COM registration or a new manifest verb.

#![allow(non_snake_case)]

mod badge;
mod icons;

use quicktools_core::log;
use quicktools_core::{
    load_config_cached, Action, CommandSpec, ExecutionContext, Host, Invocation, Scope, ScriptMode,
    ShellRequest,
};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{implement, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, CO_E_OBJNOTCONNECTED, E_NOTIMPL,
    E_OUTOFMEMORY, E_POINTER, HANDLE, HMODULE, S_FALSE, S_OK,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IBindCtx, IClassFactory,
    IClassFactory_Impl, IServiceProvider, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl,
    IFolderView, ILFree, IShellBrowser, IShellFolder, IShellItem, IShellItemArray, IShellView,
    IShellView2, SHBindToParent, SHParseDisplayName, SID_STopLevelBrowser, ECF_HASLUASHIELD,
    ECF_HASSUBCOMMANDS, ECS_ENABLED, ECS_HIDDEN, SIGDN_FILESYSPATH, SVSI_DESELECTOTHERS, SVSI_EDIT,
    SVSI_ENSUREVISIBLE, SVSI_POSITIONITEM,
};

/// Root CLSID. Must match `AppxManifest.xml`.
const CLSID_ROOT: GUID = GUID::from_u128(0x05e764c3_0133_4a4c_b7b0_78667853d4bc);

/// CLSID used by the optional classic-menu `ExplorerCommandHandler`
/// registration for files. The Windows 11 classic menu does not surface the
/// packaged `*` registration, so the installer can copy this DLL and register
/// this CLSID as an in-process handler instead. The same command tree is used;
/// only the invocation path differs. Must match `packaging/install.ps1`.
const CLSID_CLASSIC: GUID = GUID::from_u128(0xf528bcbc_aa6b_4d86_87d2_3f9f65a6c70a);

/// Stable identity for the root command (used by Explorer's canonical-name
/// bookkeeping).
const ROOT_CANONICAL_NAME: GUID = GUID::from_u128(0x6f3d9b52_7b1e_4c2a_9e61_3d0a5c8b4f17);

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn co_task_string(value: &str) -> Result<PWSTR> {
    let encoded = wide(value);
    let bytes = encoded.len() * std::mem::size_of::<u16>();
    let pointer = unsafe { CoTaskMemAlloc(bytes) } as *mut u16;
    if pointer.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(encoded.as_ptr(), pointer, encoded.len());
    }
    Ok(PWSTR(pointer))
}

fn module_dir() -> Option<PathBuf> {
    static MODULE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    MODULE_DIR
        .get_or_init(|| {
            let mut module = HMODULE::default();
            let address = module_dir as *const () as *const u16;
            unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    PCWSTR(address),
                    &mut module,
                )
            }
            .ok()?;
            let mut buffer = vec![0u16; 32768];
            let length = unsafe { GetModuleFileNameW(Some(module), &mut buffer) } as usize;
            if length == 0 {
                return None;
            }
            PathBuf::from(String::from_utf16_lossy(&buffer[..length]))
                .parent()
                .map(Path::to_path_buf)
        })
        .clone()
}

pub(crate) fn package_icon_path() -> String {
    module_dir()
        .map(|dir| {
            dir.join("Assets")
                .join("QuickTools.ico")
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_default()
}

pub(crate) fn resolve_icon(icon: &str) -> String {
    let icon = icon.trim();
    if icon.is_empty() {
        return package_icon_path();
    }

    let (file, index) = match icon.rsplit_once(',') {
        Some((file, index)) if index.trim().parse::<i32>().is_ok() => {
            (file.trim(), Some(index.trim().to_string()))
        }
        _ => (icon, None),
    };

    let file = if Path::new(file).is_absolute() {
        file.to_string()
    } else {
        quicktools_core::launch::which(file).unwrap_or_else(|| file.to_string())
    };
    let file = app_exec_alias_target(Path::new(&file))
        .map(|target| target.to_string_lossy().into_owned())
        .unwrap_or(file);

    match index {
        Some(index) => format!("{file},{index}"),
        None => file,
    }
}

/// App execution aliases such as `%LOCALAPPDATA%\Microsoft\WindowsApps\wt.exe`
/// are zero-length reparse points. Extracting an icon from the alias itself
/// yields a generic console placeholder, so follow the reparse data to the
/// real packaged executable before handing the path to Explorer.
fn app_exec_alias_target(path: &Path) -> Option<PathBuf> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        return None;
    }

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let handle = HANDLE(file.as_raw_handle());

    let mut buffer = vec![0u8; 16 * 1024];
    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;

    parse_app_exec_link(&buffer[..returned as usize])
}

/// Parses the payload of an `IO_REPARSE_TAG_APPEXECLINK` reparse point: a
/// version DWORD followed by null-terminated UTF-16 strings (package family
/// name, AUMID, executable path, app type). The executable path is the only
/// absolute path in that list.
fn parse_app_exec_link(buffer: &[u8]) -> Option<PathBuf> {
    const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;

    if buffer.len() < 8 {
        return None;
    }
    if u32::from_le_bytes(buffer[0..4].try_into().ok()?) != IO_REPARSE_TAG_APPEXECLINK {
        return None;
    }
    let payload_length = u16::from_le_bytes(buffer[4..6].try_into().ok()?) as usize;
    let payload = buffer.get(8..8 + payload_length)?;
    if payload.len() < 4 {
        return None;
    }

    let mut offset = 4;
    let mut units = Vec::new();
    while offset + 2 <= payload.len() {
        let unit = u16::from_le_bytes([payload[offset], payload[offset + 1]]);
        offset += 2;
        if unit != 0 {
            units.push(unit);
            continue;
        }
        if !units.is_empty() {
            let text = String::from_utf16_lossy(&units);
            units.clear();
            let candidate = PathBuf::from(text);
            if candidate.is_absolute() {
                return Some(candidate);
            }
        }
    }
    None
}

fn command_canonical_name(id: &str) -> GUID {
    let mut hash: u128 = 0x6c62272e07bb014262b821756295c58d;
    for byte in id.as_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    let mut bytes = hash.to_le_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    GUID::from_u128(u128::from_le_bytes(bytes))
}

fn display_name(item: &IShellItem) -> Option<PathBuf> {
    let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    if name.is_null() {
        return None;
    }
    let text = unsafe { name.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(name.0 as *const c_void));
    }
    let text = text?;
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

fn item_paths(items: &IShellItemArray) -> Vec<PathBuf> {
    let count = unsafe { items.GetCount() }.unwrap_or(0);
    let mut paths = Vec::new();
    for index in 0..count {
        if let Ok(item) = unsafe { items.GetItemAt(index) } {
            if let Some(path) = display_name(&item) {
                paths.push(path);
            }
        }
    }
    paths
}

struct CommandContext {
    site: Mutex<Option<windows::core::IUnknown>>,
    items: Mutex<Option<IShellItemArray>>,
    invocation: Mutex<Option<(usize, u64, Invocation)>>,
    generation: AtomicU64,
    warnings_logged: AtomicBool,
}

impl CommandContext {
    fn new() -> Self {
        Self {
            site: Mutex::new(None),
            items: Mutex::new(None),
            invocation: Mutex::new(None),
            generation: AtomicU64::new(0),
            warnings_logged: AtomicBool::new(false),
        }
    }

    fn set_site(&self, site: Option<windows::core::IUnknown>) {
        let mut guard = self.site.lock().unwrap_or_else(|error| error.into_inner());
        *guard = site;
        drop(guard);
        let mut items = self.items.lock().unwrap_or_else(|error| error.into_inner());
        *items = None;
        drop(items);
        let mut invocation = self
            .invocation
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *invocation = None;
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn site_snapshot(&self) -> Option<windows::core::IUnknown> {
        self.site
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn get_site_interface(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> Result<()> {
        if ppvsite.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppvsite = std::ptr::null_mut();
        }
        match self.site_snapshot() {
            Some(site) => unsafe { site.query(riid, ppvsite) }.ok(),
            None => Err(CO_E_OBJNOTCONNECTED.into()),
        }
    }

    fn site_browser(&self) -> Option<IShellBrowser> {
        let site = self.site_snapshot()?;
        site.cast::<IServiceProvider>()
            .ok()
            .and_then(|provider| unsafe { provider.QueryService(&SID_STopLevelBrowser) }.ok())
            .or_else(|| site.cast::<IShellBrowser>().ok())
    }

    fn active_view(&self) -> Option<IShellView> {
        let browser = self.site_browser()?;
        unsafe { browser.QueryActiveShellView() }.ok()
    }

    fn site_folder(&self) -> Option<PathBuf> {
        folder_of_view(&self.active_view()?)
    }
}

fn folder_of_view(view: &IShellView) -> Option<PathBuf> {
    let folder_view: IFolderView = view.cast().ok()?;
    let folder: IShellItem = unsafe { folder_view.GetFolder() }.ok()?;
    display_name(&folder)
}

impl CommandContext {
    /// Resolves the invocation for one menu open. Explorer asks for the state
    /// of every subcommand, so the result is cached per item array and site
    /// generation instead of re-querying the shell for each child.
    fn resolve_invocation(&self, items: Option<&IShellItemArray>) -> Invocation {
        let effective_items = match items {
            Some(array) => {
                let count = unsafe { array.GetCount() }.unwrap_or(0);
                let mut cached = self.items.lock().unwrap_or_else(|error| error.into_inner());
                if count == 0 {
                    *cached = None;
                    None
                } else {
                    *cached = Some(array.clone());
                    Some(array.clone())
                }
            }
            None => self
                .items
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
        };

        let key = effective_items
            .as_ref()
            .map_or(0, |array| array.as_raw() as usize);
        let generation = self.generation.load(Ordering::Relaxed);
        {
            let cached = self
                .invocation
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some((cached_key, cached_generation, invocation)) = cached.as_ref() {
                if *cached_key == key && *cached_generation == generation {
                    return invocation.clone();
                }
            }
        }

        let selected = effective_items.as_ref().map(item_paths).unwrap_or_default();
        let site_dir = self.site_folder();

        let scope = if selected.len() > 1 {
            Scope::Multiple
        } else if let Some(path) = selected.first() {
            if path.is_file() {
                Scope::File
            } else if path.parent().is_none() {
                Scope::Drive
            } else if site_dir
                .as_deref()
                .is_some_and(|site| paths_equal(site, path))
            {
                // The modern Windows 11 menu populates the item array even for
                // a background click (with the folder being displayed). If the
                // item is the view's own folder, this is really a background
                // click.
                Scope::Background
            } else {
                Scope::Directory
            }
        } else {
            Scope::Background
        };

        let mut base_dir = match scope {
            Scope::Background => site_dir.clone().or_else(|| selected.first().cloned()),
            Scope::File => selected
                .first()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
            _ => selected.first().cloned().or(site_dir),
        };

        if let Some(base) = &base_dir {
            if base.is_file() {
                base_dir = base.parent().map(Path::to_path_buf);
            }
        }

        let invocation = Invocation {
            scope,
            base_dir,
            selected,
        };
        *self
            .invocation
            .lock()
            .unwrap_or_else(|error| error.into_inner()) =
            Some((key, generation, invocation.clone()));
        invocation
    }
}

fn spawn_execute(spec: Arc<CommandSpec>, invocation: Invocation) {
    let result = std::thread::Builder::new()
        .name("QuickToolsInvoke".to_string())
        .spawn(move || {
            let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let host: Rc<dyn Host> = Rc::new(BackgroundHost);
            let context = ExecutionContext::new(false, host);
            if let Err(error) = quicktools_core::execute(&spec, &invocation, &context) {
                log::error(&format!("命令 {} 执行失败：{error}", spec.id));
            }
            if initialized {
                unsafe { CoUninitialize() };
            }
        });
    if let Err(error) = result {
        log::error(&format!("无法创建执行线程：{error}"));
    }
}

/// `CREATE_NO_WINDOW`: start the console-subsystem launcher without allocating
/// a console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs a command in an independent `QuickToolsLauncher.exe` process.
///
/// The packaged COM surrogate (`dllhost.exe`) that hosts this DLL is shut down
/// by Windows a few seconds after `Invoke` returns. A detached thread does not
/// keep it alive, so long-running scripts, UAC prompts and progress/result
/// windows are killed mid-flight. The launcher process owns its own lifetime,
/// so the work survives no matter how long it takes.
fn spawn_external(spec: &CommandSpec, invocation: &Invocation) -> bool {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let Some(launcher) = module_dir()
        .map(|dir| dir.join("QuickToolsLauncher.exe"))
        .filter(|path| path.is_file())
    else {
        log::error("找不到 QuickToolsLauncher.exe，无法在独立进程中执行命令");
        return false;
    };

    let request = ShellRequest::new(&spec.id, invocation);
    let payload = match serde_json::to_vec(&request) {
        Ok(payload) => payload,
        Err(error) => {
            log::error(&format!("序列化命令请求失败：{error}"));
            return false;
        }
    };

    let dir = quicktools_core::config_dir().join("requests");
    if let Err(error) = std::fs::create_dir_all(&dir) {
        log::error(&format!("无法创建命令请求目录 {}：{error}", dir.display()));
        return false;
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!(
        "invoke-{}-{stamp}-{sequence}.json",
        std::process::id()
    ));
    if let Err(error) = std::fs::write(&path, payload) {
        log::error(&format!("写入命令请求失败 {}：{error}", path.display()));
        return false;
    }

    match Command::new(&launcher)
        .arg("--shell-invoke")
        .arg(&path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(child) => {
            log::info(&format!(
                "已将命令 {} 交给独立进程执行（pid {}）",
                spec.id,
                child.id()
            ));
            true
        }
        Err(error) => {
            log::error(&format!("启动 QuickToolsLauncher.exe 失败：{error}"));
            let _ = std::fs::remove_file(&path);
            false
        }
    }
}

/// Host used by background scripts. It has no Explorer site, so inline rename
/// is unavailable, but shell selection and the clipboard still work.
struct BackgroundHost;

impl Host for BackgroundHost {
    fn begin_rename(&self, _path: &Path) -> std::result::Result<bool, String> {
        Err(
            "background 模式不能使用 ui.beginRename；请把脚本设为 inline 或改用 ui.select"
                .to_string(),
        )
    }

    fn select(&self, path: &Path) -> std::result::Result<bool, String> {
        quicktools_core::platform::open_and_select(path, false)
    }

    fn copy_text(&self, text: &str) -> std::result::Result<(), String> {
        quicktools_core::platform::set_clipboard_text(text)
    }
}

/// Host backed by the Explorer view that opened the menu.
struct ExplorerHost {
    context: Rc<CommandContext>,
}

impl Host for ExplorerHost {
    fn begin_rename(&self, path: &Path) -> std::result::Result<bool, String> {
        begin_rename(&self.context, path)
    }

    fn select(&self, path: &Path) -> std::result::Result<bool, String> {
        if let Some(view) = self.context.active_view() {
            if let (Some(view_dir), Some(parent)) = (folder_of_view(&view), path.parent()) {
                if paths_equal(&view_dir, parent)
                    && select_in_active_view(&view, path, false).is_ok()
                {
                    return Ok(true);
                }
            }
        }
        quicktools_core::platform::open_and_select(path, false)
    }

    fn copy_text(&self, text: &str) -> std::result::Result<(), String> {
        quicktools_core::platform::set_clipboard_text(text)
    }
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

/// Selects (and optionally starts rename on) a path through the Explorer view
/// that opened the menu. The caller must ensure that the path is a direct
/// child of that view.
fn select_in_active_view(
    view: &IShellView,
    path: &Path,
    edit: bool,
) -> std::result::Result<(), String> {
    let path_w = wide_path(path);
    let mut absolute: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe {
        SHParseDisplayName(
            PCWSTR(path_w.as_ptr()),
            None::<&IBindCtx>,
            &mut absolute,
            0,
            None,
        )
    }
    .map_err(|error| format!("解析目标路径失败：{error}"))?;

    let result = (|| -> std::result::Result<(), String> {
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let parent: IShellFolder = unsafe { SHBindToParent(absolute, Some(&mut child)) }
            .map_err(|error| format!("绑定目标父目录失败：{error}"))?;
        drop(parent);
        if child.is_null() {
            return Err("无法获取目标的 PIDL".to_string());
        }

        let view2: IShellView2 = view
            .cast()
            .map_err(|error| format!("当前视图不支持 IShellView2：{error}"))?;
        unsafe { view2.Refresh() }.map_err(|error| format!("刷新资源管理器视图失败：{error}"))?;

        let mut flags = SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_POSITIONITEM.0;
        if edit {
            flags |= SVSI_EDIT.0;
        }
        unsafe { view2.SelectAndPositionItem(child, flags as u32, std::ptr::null()) }.map_err(
            |error| {
                if edit {
                    format!("启动重命名失败：{error}")
                } else {
                    format!("选中目标失败：{error}")
                }
            },
        )
    })();

    unsafe {
        ILFree(Some(absolute as *const _));
    }
    result
}

fn begin_rename(context: &CommandContext, path: &Path) -> std::result::Result<bool, String> {
    log::info(&format!(
        "尝试进入重命名状态：{}（Explorer 站点：{}）",
        path.display(),
        if context.site_snapshot().is_some() {
            "可用"
        } else {
            "不可用"
        }
    ));

    if let Some(view) = context.active_view() {
        if let Some(view_dir) = folder_of_view(&view) {
            if let Some(parent) = path.parent() {
                if paths_equal(&view_dir, parent) {
                    match select_in_active_view(&view, path, true) {
                        Ok(()) => {
                            log::info(&format!("已进入重命名状态：{}", path.display()));
                            return Ok(true);
                        }
                        Err(error) => log::warn(&format!(
                            "通过当前视图启动重命名失败：{error}；改用打开文件夹并选中的方式"
                        )),
                    }
                } else {
                    log::info(&format!(
                        "当前视图目录 {} 与新文件夹父目录 {} 不同，改用 Shell 选中",
                        view_dir.display(),
                        parent.display()
                    ));
                }
            }
        }
    }

    quicktools_core::platform::open_and_select(path, true)?;
    log::info(&format!("已打开文件夹并进入重命名状态：{}", path.display()));
    Ok(false)
}

fn build_menu_commands(
    context: &Rc<CommandContext>,
    specs: Vec<Arc<CommandSpec>>,
    classic: bool,
) -> Vec<IExplorerCommand> {
    // Windows 11 的现代右键菜单只支持「根命令 + 一层子命令」：子命令再实现
    // EnumSubCommands 也不会被渲染。因此这里保持一层平铺命令，不提供分组或
    // 嵌套子菜单。
    specs
        .into_iter()
        .map(|spec| {
            SubCommand {
                context: context.clone(),
                spec,
                classic,
            }
            .into()
        })
        .collect()
}

/// Runs a command that has already been checked against the invocation.
fn invoke_command(
    context: &Rc<CommandContext>,
    spec: &Arc<CommandSpec>,
    invocation: &Invocation,
    classic: bool,
) {
    // The classic handler is loaded in-process by explorer.exe. Always hand the
    // action to QuickToolsLauncher.exe there, even for inline scripts, so a
    // long-running script or dialog cannot block the shell UI thread. The file
    // classic menu does not rely on ui.beginRename (the only API that needs the
    // in-process Explorer host); if a user script calls it, the launcher opens
    // the containing folder and starts rename in that window instead.
    if classic {
        invoke_external(spec, invocation);
        return;
    }

    match &spec.action {
        Action::Run { .. } => invoke_external(spec, invocation),
        Action::Script(script) => match script.mode {
            // Inline scripts block `Invoke`, which keeps the surrogate alive
            // until the script finishes; they can use the Explorer host (inline
            // rename, current view selection).
            ScriptMode::Inline => {
                let host: Rc<dyn Host> = Rc::new(ExplorerHost {
                    context: context.clone(),
                });
                let execution = ExecutionContext::new(false, host);
                if let Err(error) = quicktools_core::execute(spec, invocation, &execution) {
                    log::error(&format!("命令 {} 执行失败：{error}", spec.id));
                }
            }
            // Background scripts must outlive `Invoke`, so they run outside the
            // short-lived surrogate. `run` actions do the same because UAC and
            // error dialogs may keep them busy for a while.
            ScriptMode::Background => invoke_external(spec, invocation),
        },
    }
}

fn invoke_external(spec: &Arc<CommandSpec>, invocation: &Invocation) {
    if !spawn_external(spec, invocation) {
        // Fall back to a detached thread when the launcher is missing. Long
        // commands may still be cut off, but a short-lived run is better than
        // silently doing nothing.
        spawn_execute(spec.clone(), invocation.clone());
    }
}

#[implement(IExplorerCommand, IObjectWithSite, Agile = false)]
struct RootCommand {
    context: Rc<CommandContext>,
    classic: bool,
}

impl RootCommand {
    fn new(classic: bool) -> Self {
        Self {
            context: Rc::new(CommandContext::new()),
            classic,
        }
    }
}

impl IExplorerCommand_Impl for RootCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        co_task_string(&load_config_cached().menu_title)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        co_task_string(&package_icon_path())
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        co_task_string("")
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(ROOT_CANONICAL_NAME)
    }

    fn GetState(&self, items: Ref<IShellItemArray>, _slow: BOOL) -> Result<u32> {
        let invocation = self.context.resolve_invocation(items.as_ref());
        let config = load_config_cached();
        if config
            .commands
            .iter()
            .any(|command| command.matches(&invocation))
        {
            Ok(ECS_ENABLED.0 as u32)
        } else {
            Ok(ECS_HIDDEN.0 as u32)
        }
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _bind: Ref<IBindCtx>) -> Result<()> {
        let invocation = self.context.resolve_invocation(items.as_ref());
        log::info(&format!(
            "根菜单被调用（scope={:?}），忽略",
            invocation.scope
        ));
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        let config = load_config_cached();
        if !self.context.warnings_logged.swap(true, Ordering::Relaxed) {
            log::info(&format!("加载命令配置：{}", config.path.display()));
            for warning in &config.warnings {
                log::warn(warning);
            }
        }

        let specs: Vec<Arc<CommandSpec>> = config.commands.into_iter().map(Arc::new).collect();
        icons::cleanup_periodically(&specs);

        let commands = build_menu_commands(&self.context, specs, self.classic);
        let enumerator: IEnumExplorerCommand = CommandEnumerator {
            commands,
            index: Mutex::new(0),
        }
        .into();
        Ok(enumerator)
    }
}

impl IObjectWithSite_Impl for RootCommand_Impl {
    fn SetSite(&self, site: Ref<windows::core::IUnknown>) -> Result<()> {
        self.context.set_site(site.as_ref().cloned());
        Ok(())
    }

    fn GetSite(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> Result<()> {
        self.context.get_site_interface(riid, ppvsite)
    }
}

#[implement(IExplorerCommand, Agile = false)]
struct SubCommand {
    context: Rc<CommandContext>,
    spec: Arc<CommandSpec>,
    classic: bool,
}

impl IExplorerCommand_Impl for SubCommand_Impl {
    fn GetTitle(&self, items: Ref<IShellItemArray>) -> Result<PWSTR> {
        let title = match items.as_ref() {
            Some(items) => {
                let invocation = self.context.resolve_invocation(Some(items));
                self.spec.title_for(&invocation)
            }
            None => self.spec.title.clone(),
        };
        co_task_string(&title)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        let icon = icons::cached_icon(&self.spec.icon);
        let icon = if self.spec.is_elevated() {
            badge::icon_with_shield(&icon).unwrap_or(icon)
        } else {
            icon
        };
        co_task_string(&icon)
    }

    fn GetToolTip(&self, items: Ref<IShellItemArray>) -> Result<PWSTR> {
        if self.spec.description.is_empty() {
            return co_task_string("");
        }
        let tooltip = match items.as_ref() {
            Some(items) => {
                let invocation = self.context.resolve_invocation(Some(items));
                self.spec.description_for(&invocation)
            }
            None => self.spec.description.clone(),
        };
        co_task_string(&tooltip)
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(command_canonical_name(&self.spec.id))
    }

    fn GetState(&self, items: Ref<IShellItemArray>, _slow: BOOL) -> Result<u32> {
        let invocation = self.context.resolve_invocation(items.as_ref());
        if self.spec.matches(&invocation) {
            Ok(ECS_ENABLED.0 as u32)
        } else {
            Ok(ECS_HIDDEN.0 as u32)
        }
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _bind: Ref<IBindCtx>) -> Result<()> {
        let invocation = self.context.resolve_invocation(items.as_ref());
        if !self.spec.matches(&invocation) {
            log::warn(&format!(
                "命令 {} 在不适用路径/作用域被调用：{:?}",
                self.spec.id, invocation.scope
            ));
            return Ok(());
        }
        invoke_command(&self.context, &self.spec, &invocation, self.classic);
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        let mut flags = 0u32;
        if self.spec.is_elevated() {
            flags |= ECF_HASLUASHIELD.0 as u32;
        }
        Ok(flags)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IEnumExplorerCommand, Agile = false)]
struct CommandEnumerator {
    commands: Vec<IExplorerCommand>,
    index: Mutex<usize>,
}

impl IEnumExplorerCommand_Impl for CommandEnumerator_Impl {
    fn Next(
        &self,
        celt: u32,
        command: *mut Option<IExplorerCommand>,
        fetched: *mut u32,
    ) -> HRESULT {
        if celt > 0 && command.is_null() {
            return E_POINTER;
        }
        let mut index = self.index.lock().unwrap_or_else(|error| error.into_inner());
        let mut copied = 0u32;
        while copied < celt && *index < self.commands.len() {
            let item = self.commands[*index].clone();
            unsafe {
                *command.add(copied as usize) = Some(item);
            }
            *index += 1;
            copied += 1;
        }
        if !fetched.is_null() {
            unsafe {
                *fetched = copied;
            }
        }
        if copied == celt {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, celt: u32) -> Result<()> {
        let mut index = self.index.lock().unwrap_or_else(|error| error.into_inner());
        let remaining = self.commands.len().saturating_sub(*index);
        let skipped = (celt as usize).min(remaining);
        *index += skipped;
        if skipped == celt as usize {
            Ok(())
        } else {
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> Result<()> {
        *self.index.lock().unwrap_or_else(|error| error.into_inner()) = 0;
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        let index = *self.index.lock().unwrap_or_else(|error| error.into_inner());
        let cloned: IEnumExplorerCommand = CommandEnumerator {
            commands: self.commands.clone(),
            index: Mutex::new(index),
        }
        .into();
        Ok(cloned)
    }
}

#[implement(IClassFactory)]
struct Factory {
    classic: bool,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<windows::core::IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        if riid.is_null() || ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppvobject = std::ptr::null_mut();
        }
        let object: windows::core::IUnknown = RootCommand::new(self.classic).into();
        let hr = unsafe { object.query(riid, ppvobject) };
        hr.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
///
/// `rclsid`, `riid` and `ppv` follow the usual COM `DllGetClassObject`
/// contract; Explorer/COM supplies valid pointers and an output slot.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ppv = std::ptr::null_mut();
    }
    let classic = if unsafe { *rclsid } == CLSID_ROOT {
        false
    } else if unsafe { *rclsid } == CLSID_CLASSIC {
        true
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = Factory { classic }.into();
    unsafe { factory.query(riid, ppv) }
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[cfg(test)]
fn test_config_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("QuickToolsShellTest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test config dir");
        let config = r#"{
  "configVersion": 2,
  "menuTitle": "快捷工具",
  "commands": [
    { "id": "first", "title": "First", "scopes": ["background"], "order": 0, "action": { "type": "run", "executable": "cmd.exe" } },
    { "id": "second", "title": "Second", "scopes": ["background"], "order": 10, "action": { "type": "run", "executable": "cmd.exe" } },
    { "id": "third", "title": "Third", "scopes": ["background"], "order": 11, "action": { "type": "run", "executable": "cmd.exe" } },
    { "id": "last", "title": "Last", "scopes": ["background"], "order": 20, "action": { "type": "run", "executable": "cmd.exe" } }
  ]
}"#;
        std::fs::write(dir.join("commands.json"), config).expect("write test config");
        std::env::set_var("QUICKTOOLS_CONFIG_DIR", &dir);
        dir
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    fn take_string(value: PWSTR) -> String {
        assert!(!value.is_null());
        let text = unsafe { value.to_string().expect("valid UTF-16") };
        unsafe {
            CoTaskMemFree(Some(value.0 as *const c_void));
        }
        text
    }

    fn create_command(clsid: GUID) -> IExplorerCommand {
        unsafe {
            let mut pointer = std::ptr::null_mut();
            let hr = DllGetClassObject(&clsid, &IClassFactory::IID, &mut pointer);
            assert!(hr.is_ok(), "DllGetClassObject failed: {hr:?}");
            assert!(!pointer.is_null());

            let factory: IClassFactory = IClassFactory::from_raw(pointer);
            factory
                .CreateInstance(None::<&windows::core::IUnknown>)
                .expect("CreateInstance")
        }
    }

    #[test]
    fn class_factory_creates_a_working_submenu() {
        unsafe {
            test_config_dir();
            let command = create_command(CLSID_ROOT);

            let title = take_string(
                command
                    .GetTitle(None::<&IShellItemArray>)
                    .expect("root title"),
            );
            assert_eq!(title, "快捷工具");

            let flags = command.GetFlags().expect("root flags");
            assert_eq!(
                flags & ECF_HASSUBCOMMANDS.0 as u32,
                ECF_HASSUBCOMMANDS.0 as u32
            );

            let state = command
                .GetState(None::<&IShellItemArray>, false)
                .expect("root state");
            assert_eq!(state, ECS_ENABLED.0 as u32);

            let config = quicktools_core::load_config_cached();
            // Every command is exposed as one flat child; groups are not
            // supported by the modern Explorer menu.
            let expected = config.commands.len();
            assert!(expected > 1);

            let enumerator = command.EnumSubCommands().expect("subcommands");
            let mut children = vec![None; expected];
            let mut fetched = 0u32;
            let hr = enumerator.Next(&mut children, Some(&mut fetched));
            assert!(hr.is_ok(), "Next failed: {hr:?}");
            assert_eq!(fetched as usize, expected);

            let background = Invocation {
                scope: Scope::Background,
                base_dir: None,
                selected: Vec::new(),
            };
            let mut titles = Vec::new();
            let mut flags_by_child = Vec::new();
            let mut canonical = Vec::new();
            for child in children.into_iter().take(fetched as usize).flatten() {
                let title = take_string(
                    child
                        .GetTitle(None::<&IShellItemArray>)
                        .expect("child title"),
                );
                let spec = config
                    .commands
                    .iter()
                    .find(|command| command.title == title)
                    .expect("command for title");
                let expected_state = if spec.matches(&background) {
                    ECS_ENABLED.0 as u32
                } else {
                    ECS_HIDDEN.0 as u32
                };
                let child_state = child
                    .GetState(None::<&IShellItemArray>, false)
                    .expect("child state");
                assert_eq!(child_state, expected_state);
                titles.push(title);
                flags_by_child.push(child.GetFlags().expect("child flags"));
                canonical.push(child.GetCanonicalName().expect("canonical name"));
            }

            assert_eq!(titles, vec!["First", "Second", "Third", "Last"]);
            assert!(
                flags_by_child
                    .iter()
                    .all(|flags| flags & ECF_HASSUBCOMMANDS.0 as u32 == 0),
                "child commands must not advertise nested subcommands"
            );
            assert_eq!(canonical.len(), expected);
            canonical.sort_by_key(|guid| guid.to_u128());
            canonical.dedup();
            assert_eq!(canonical.len(), expected, "canonical names must be unique");
        }
    }

    #[test]
    fn classic_clsid_is_accepted() {
        unsafe {
            test_config_dir();
            let command = create_command(CLSID_CLASSIC);
            let title = take_string(
                command
                    .GetTitle(None::<&IShellItemArray>)
                    .expect("classic root title"),
            );
            assert_eq!(title, "快捷工具");
            let flags = command.GetFlags().expect("classic root flags");
            assert_ne!(
                flags & ECF_HASSUBCOMMANDS.0 as u32,
                0,
                "classic root must still expose a submenu"
            );
            assert!(command.EnumSubCommands().is_ok());
        }
    }

    #[test]
    fn parses_app_exec_link_payload() {
        let mut payload = 3u32.to_le_bytes().to_vec();
        for text in [
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe",
            "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
            "C:\\Program Files\\WindowsApps\\Microsoft.WindowsTerminal_1.25.3131.0_x64__8wekyb3d8bbwe\\wt.exe",
            "0",
        ] {
            payload.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            payload.extend_from_slice(&0u16.to_le_bytes());
        }

        let mut buffer = 0x8000_001Bu32.to_le_bytes().to_vec();
        buffer.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        buffer.extend_from_slice(&0u16.to_le_bytes());
        buffer.extend_from_slice(&payload);

        assert_eq!(
            parse_app_exec_link(&buffer),
            Some(PathBuf::from(
                "C:\\Program Files\\WindowsApps\\Microsoft.WindowsTerminal_1.25.3131.0_x64__8wekyb3d8bbwe\\wt.exe"
            ))
        );
    }

    #[test]
    fn ignores_other_reparse_tags() {
        let mut buffer = 0x8000_000Du32.to_le_bytes().to_vec();
        buffer.extend_from_slice(&0u16.to_le_bytes());
        buffer.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(parse_app_exec_link(&buffer), None);
    }

    #[test]
    fn unknown_clsid_is_rejected() {
        unsafe {
            let mut pointer = std::ptr::null_mut();
            let hr = DllGetClassObject(
                &GUID::from_u128(0xdeadbeef_dead_beef_dead_beefdeadbeef),
                &IClassFactory::IID,
                &mut pointer,
            );
            assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
            assert!(pointer.is_null());
        }
    }
}
