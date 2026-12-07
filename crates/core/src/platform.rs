//! Windows shell integration shared by the extension and the launcher.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::{BOOL, GUID, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, ERROR_SUCCESS, HANDLE, HGLOBAL, HWND, POINT,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, KEY_READ,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    DragQueryFileW, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_LocalAppData, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile,
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Public,
    FOLDERID_RoamingAppData, FOLDERID_StartMenu, FOLDERID_Startup, FOLDERID_Videos, FileOpenDialog,
    IFileOpenDialog, ILFree, IShellItem, IShellItemArray, SHChangeNotify,
    SHCreateItemFromParsingName, SHFileOperationW, SHGetKnownFolderPath,
    SHOpenFolderAndSelectItems, SHParseDisplayName, Shell_NotifyIconW, DROPFILES, FOF_ALLOWUNDO,
    FOF_NOERRORUI, FOF_SILENT, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FO_DELETE, HDROP, KF_FLAG_DEFAULT, NIF_INFO, NIF_TIP,
    NIIF_INFO, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, OFASI_EDIT, SHCNE_UPDATEDIR, SHCNE_UPDATEITEM,
    SHCNF_PATHW, SHFILEOPSTRUCTW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, MessageBoxW, HWND_MESSAGE, IDYES, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
    MB_YESNO, MESSAGEBOX_STYLE, WS_POPUP,
};

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Opens the parent folder of `path` and selects `path`.
///
/// Returns `Ok(false)` because this always opens a shell window instead of
/// reusing the Explorer view that opened the menu.
pub fn open_and_select(path: &Path, edit: bool) -> Result<bool, String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("无法确定 {} 的上级目录", path.display()))?;
    let parent_w = wide_path(parent);
    let path_w = wide_path(path);
    let mut folder: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();
    let mut item: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST = std::ptr::null_mut();

    let result = (|| -> Result<(), String> {
        unsafe { SHParseDisplayName(PCWSTR(parent_w.as_ptr()), None, &mut folder, 0, None) }
            .map_err(|error| format!("解析父目录失败：{error}"))?;
        unsafe { SHParseDisplayName(PCWSTR(path_w.as_ptr()), None, &mut item, 0, None) }
            .map_err(|error| format!("解析目标路径失败：{error}"))?;

        let items = [item as *const _];
        let flags = if edit { OFASI_EDIT } else { 0u32 };
        unsafe { SHOpenFolderAndSelectItems(folder, Some(&items), flags) }
            .map_err(|error| format!("打开文件夹并选中目标失败：{error}"))
    })();

    unsafe {
        ILFree(Some(folder as *const _));
        ILFree(Some(item as *const _));
    }
    result.map(|_| false)
}

/// Writes text to the Windows clipboard. The caller must be on a thread that
/// is allowed to open the clipboard (any normal UI thread works).
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let encoded = wide(text);
    let bytes = encoded.len() * std::mem::size_of::<u16>();
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }
        .map_err(|error| format!("分配剪贴板内存失败：{error}"))?;
    let pointer = unsafe { GlobalLock(memory) };
    if pointer.is_null() {
        unsafe {
            let _ = GlobalFree(Some(memory));
        }
        return Err("锁定剪贴板内存失败".to_string());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(encoded.as_ptr(), pointer.cast::<u16>(), encoded.len());
        let _ = windows::Win32::System::Memory::GlobalUnlock(memory);
    }

    let mut opened = false;
    let result = (|| -> Result<(), String> {
        unsafe { OpenClipboard(Some(HWND::default())) }
            .map_err(|error| format!("打开剪贴板失败：{error}"))?;
        opened = true;
        unsafe { EmptyClipboard() }.map_err(|error| format!("清空剪贴板失败：{error}"))?;
        unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0))) }
            .map_err(|error| format!("写入剪贴板失败：{error}"))?;
        Ok(())
    })();

    if opened {
        unsafe {
            let _ = CloseClipboard();
        }
    }
    if result.is_err() {
        unsafe {
            let _ = GlobalFree(Some(memory));
        }
    }
    result
}

fn open_clipboard() -> Result<(), String> {
    unsafe { OpenClipboard(Some(HWND::default())) }
        .map_err(|error| format!("打开剪贴板失败：{error}"))
}

fn close_clipboard() {
    unsafe {
        let _ = CloseClipboard();
    }
}

/// Reads Unicode text from the clipboard. Returns an empty string when the
/// clipboard does not contain text.
pub fn get_clipboard_text() -> Result<String, String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
        return Ok(String::new());
    }
    open_clipboard()?;
    let result = (|| -> Result<String, String> {
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }
            .map_err(|error| format!("读取剪贴板文本失败：{error}"))?;
        if handle.is_invalid() {
            return Ok(String::new());
        }
        let memory = HGLOBAL(handle.0);
        let pointer = unsafe { GlobalLock(memory) };
        if pointer.is_null() {
            return Err("锁定剪贴板内存失败".to_owned());
        }
        let bytes = unsafe { GlobalSize(memory) };
        if bytes > 8 * 1024 * 1024 {
            unsafe {
                let _ = GlobalUnlock(memory);
            }
            return Err("剪贴板文本超过 8 MiB 限制".to_owned());
        }
        let length = bytes / std::mem::size_of::<u16>();
        let text = if length == 0 {
            String::new()
        } else {
            let units = unsafe { std::slice::from_raw_parts(pointer.cast::<u16>(), length) };
            let end = units.iter().position(|unit| *unit == 0).unwrap_or(length);
            String::from_utf16_lossy(&units[..end])
        };
        unsafe {
            let _ = GlobalUnlock(memory);
        }
        Ok(text)
    })();
    close_clipboard();
    result
}

/// Reads the file list (`CF_HDROP`) from the clipboard. Returns an empty list
/// when the clipboard does not contain files.
pub fn get_clipboard_files() -> Result<Vec<PathBuf>, String> {
    if unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_err() {
        return Ok(Vec::new());
    }
    open_clipboard()?;
    let result = (|| -> Result<Vec<PathBuf>, String> {
        let handle = unsafe { GetClipboardData(CF_HDROP.0 as u32) }
            .map_err(|error| format!("读取剪贴板文件列表失败：{error}"))?;
        if handle.is_invalid() {
            return Ok(Vec::new());
        }
        let drop = HDROP(handle.0);
        let count = unsafe { DragQueryFileW(drop, u32::MAX, None) };
        if count == 0 {
            return Ok(Vec::new());
        }
        if count as usize > 10_000 {
            return Err("剪贴板中的文件超过 10000 个限制".to_owned());
        }
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
            if length == 0 {
                continue;
            }
            let mut buffer = vec![0u16; length + 1];
            let copied = unsafe { DragQueryFileW(drop, index, Some(&mut buffer)) } as usize;
            if copied == 0 {
                continue;
            }
            buffer.truncate(copied);
            paths.push(PathBuf::from(String::from_utf16_lossy(&buffer)));
        }
        Ok(paths)
    })();
    close_clipboard();
    result
}

/// Writes a file list (`CF_HDROP`) to the clipboard so Explorer can paste the
/// files. Paths should be absolute; relative paths are interpreted against the
/// current process directory.
pub fn set_clipboard_files(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("没有可复制的文件".to_owned());
    }
    let data = dropfiles_payload(paths);
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, data.len()) }
        .map_err(|error| format!("分配剪贴板内存失败：{error}"))?;
    let pointer = unsafe { GlobalLock(memory) };
    if pointer.is_null() {
        unsafe {
            let _ = GlobalFree(Some(memory));
        }
        return Err("锁定剪贴板内存失败".to_owned());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), pointer.cast::<u8>(), data.len());
        let _ = GlobalUnlock(memory);
    }

    if let Err(error) = open_clipboard() {
        unsafe {
            let _ = GlobalFree(Some(memory));
        }
        return Err(error);
    }
    let result = (|| -> Result<(), String> {
        unsafe { EmptyClipboard() }.map_err(|error| format!("清空剪贴板失败：{error}"))?;
        unsafe { SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(memory.0))) }
            .map_err(|error| format!("写入剪贴板失败：{error}"))?;
        Ok(())
    })();
    close_clipboard();
    if result.is_err() {
        unsafe {
            let _ = GlobalFree(Some(memory));
        }
    }
    result
}

fn dropfiles_payload(paths: &[PathBuf]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let mut units: Vec<u16> = Vec::new();
    for path in paths {
        units.extend(path.as_os_str().encode_wide());
        units.push(0);
    }
    units.push(0);

    let header_size = std::mem::size_of::<DROPFILES>();
    let mut data = vec![0u8; header_size + units.len() * std::mem::size_of::<u16>()];
    unsafe {
        std::ptr::write_unaligned(data.as_mut_ptr().cast::<DROPFILES>(), header);
    }
    let mut offset = header_size;
    for unit in units {
        data[offset..offset + 2].copy_from_slice(&unit.to_ne_bytes());
        offset += 2;
    }
    data
}

fn known_folder_id(name: &str) -> Option<&'static GUID> {
    match name.trim().to_ascii_lowercase().as_str() {
        "desktop" => Some(&FOLDERID_Desktop),
        "downloads" => Some(&FOLDERID_Downloads),
        "documents" => Some(&FOLDERID_Documents),
        "pictures" => Some(&FOLDERID_Pictures),
        "music" => Some(&FOLDERID_Music),
        "videos" => Some(&FOLDERID_Videos),
        "startup" => Some(&FOLDERID_Startup),
        "startmenu" => Some(&FOLDERID_StartMenu),
        "programfiles" => Some(&FOLDERID_ProgramFiles),
        "programfilesx86" => Some(&FOLDERID_ProgramFilesX86),
        "programdata" => Some(&FOLDERID_ProgramData),
        "public" => Some(&FOLDERID_Public),
        "profile" | "home" => Some(&FOLDERID_Profile),
        "localappdata" => Some(&FOLDERID_LocalAppData),
        "roamingappdata" => Some(&FOLDERID_RoamingAppData),
        _ => None,
    }
}

/// Resolves a Windows known folder such as `desktop` or `downloads`, honoring
/// OneDrive and other shell redirections.
pub fn known_folder(name: &str) -> Result<PathBuf, String> {
    let id = known_folder_id(name).ok_or_else(|| {
        format!(
            "未知的系统文件夹 {name:?}；可用值：desktop、downloads、documents、pictures、music、videos、startup、startmenu、programFiles、programFilesX86、programData、public、profile、localAppData、roamingAppData"
        )
    })?;
    let raw = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }
        .map_err(|error| format!("读取系统文件夹 {name} 失败：{error}"))?;
    if raw.is_null() {
        return Err(format!("系统文件夹 {name} 的路径为空"));
    }
    let text = unsafe { raw.to_string() };
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const c_void));
    }
    text.map(PathBuf::from)
        .map_err(|error| format!("系统文件夹 {name} 的路径不是有效 Unicode：{error}"))
}

/// Moves files or directories to the Recycle Bin.
///
/// If the Recycle Bin is unavailable or a file cannot be recycled, Windows may
/// ask whether to permanently delete it. Scripts should confirm destructive
/// operations.
pub fn recycle_paths(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("没有可移入回收站的路径".to_owned());
    }
    let mut from = Vec::<u16>::new();
    for path in paths {
        let absolute = std::path::absolute(path)
            .map_err(|error| format!("解析路径失败 {}：{error}", path.display()))?;
        from.extend(absolute.as_os_str().encode_wide());
        from.push(0);
    }
    // SHFileOperationW requires a double-null-terminated path list.
    from.push(0);

    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_SILENT.0 | FOF_NOERRORUI.0) as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 {
        return Err(format!("移入回收站失败（错误码 {code}）"));
    }
    if operation.fAnyOperationsAborted.as_bool() {
        return Err("移入回收站的操作被取消".to_owned());
    }
    Ok(())
}

/// Notifies the shell that a file or directory changed, so an open Explorer
/// window refreshes its view.
pub fn notify_path(path: &Path, is_dir: bool) {
    let path_w = wide_path(path);
    let event = if is_dir {
        SHCNE_UPDATEDIR
    } else {
        SHCNE_UPDATEITEM
    };
    unsafe {
        SHChangeNotify(
            event,
            SHCNF_PATHW,
            Some(path_w.as_ptr() as *const c_void),
            None,
        );
    }
}

pub fn notify_new_directory(path: &Path) {
    let path_w = wide_path(path);
    unsafe {
        SHChangeNotify(
            windows::Win32::UI::Shell::SHCNE_MKDIR,
            SHCNF_PATHW,
            Some(path_w.as_ptr() as *const c_void),
            None,
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Info,
    Warning,
    Error,
    Question,
}

impl MessageKind {
    fn icon(self) -> crate::dialog::Icon {
        match self {
            Self::Info => crate::dialog::Icon::Info,
            Self::Warning => crate::dialog::Icon::Warning,
            Self::Error => crate::dialog::Icon::Error,
            Self::Question => crate::dialog::Icon::Question,
        }
    }

    fn native_style(self) -> MESSAGEBOX_STYLE {
        let icon = match self {
            Self::Info => MB_ICONINFORMATION,
            Self::Warning => MB_ICONWARNING,
            Self::Error => MB_ICONERROR,
            Self::Question => MB_ICONQUESTION,
        };
        icon | MB_OK | MB_SETFOREGROUND | MB_TOPMOST
    }
}

/// Shows a blocking message box. Used by scripts; keep text short.
pub fn message_box(text: &str, title: &str, kind: MessageKind) {
    let spec = crate::dialog::DialogSpec {
        title: title.to_string(),
        content: crate::dialog::Content::Message(text.to_string()),
        icon: kind.icon(),
        primary: crate::dialog::ButtonSpec {
            label: "确定".to_string(),
        },
        secondary: None,
    };
    if crate::dialog::run(spec).is_err() {
        native_message_box(text, title, kind);
    }
}

fn native_message_box(text: &str, title: &str, kind: MessageKind) {
    let text_w = wide(text);
    let title_w = wide(title);
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            kind.native_style(),
        );
    }
}

/// Shows a blocking yes/no dialog and returns `true` for “是”.
pub fn confirm_box(text: &str, title: &str) -> bool {
    let spec = crate::dialog::DialogSpec {
        title: title.to_string(),
        content: crate::dialog::Content::Message(text.to_string()),
        icon: crate::dialog::Icon::Question,
        primary: crate::dialog::ButtonSpec {
            label: "是".to_string(),
        },
        secondary: Some(crate::dialog::ButtonSpec {
            label: "否".to_string(),
        }),
    };
    match crate::dialog::run(spec) {
        Ok(result) => result.outcome == crate::dialog::DialogResult::Primary,
        Err(_) => native_confirm_box(text, title),
    }
}

fn native_confirm_box(text: &str, title: &str) -> bool {
    let text_w = wide(text);
    let title_w = wide(title);
    let style = MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST;
    let result = unsafe {
        MessageBoxW(
            None,
            PCWSTR(text_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
        )
    };
    result == IDYES
}

/// Options for a modal text-input dialog.
#[derive(Clone, Debug)]
pub struct InputDialogOptions {
    pub title: String,
    pub prompt: String,
    pub default: String,
    pub multiline: bool,
    pub password: bool,
}

/// Shows a modal input dialog and returns the text, or `None` if the user
/// cancelled.
pub fn input_box(options: &InputDialogOptions) -> Result<Option<String>, String> {
    let spec = crate::dialog::DialogSpec {
        title: options.title.clone(),
        content: crate::dialog::Content::Input {
            prompt: options.prompt.clone(),
            initial: options.default.clone(),
            multiline: options.multiline,
            password: options.password,
        },
        icon: crate::dialog::Icon::None,
        primary: crate::dialog::ButtonSpec {
            label: "确定".to_string(),
        },
        secondary: Some(crate::dialog::ButtonSpec {
            label: "取消".to_string(),
        }),
    };
    let result = crate::dialog::run(spec)?;
    if result.outcome == crate::dialog::DialogResult::Primary {
        Ok(Some(result.value))
    } else {
        Ok(None)
    }
}

/// Options for the native file/folder picker.
#[derive(Clone, Debug, Default)]
pub struct PickerOptions {
    pub title: String,
    pub initial_dir: Option<PathBuf>,
    /// `(display name, pattern)` pairs, e.g. `("文本文件", "*.txt;*.md")`.
    pub filters: Vec<(String, String)>,
    pub multiple: bool,
    pub folder: bool,
}

fn shell_item_path(item: &IShellItem) -> Result<PathBuf, String> {
    let raw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        .map_err(|error| format!("读取所选路径失败：{error}"))?;
    if raw.is_null() {
        return Err("所选路径为空".to_owned());
    }
    let text = unsafe { raw.to_string() }.map_err(|error| format!("所选路径无效：{error}"));
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const c_void));
    }
    text.map(PathBuf::from)
}

/// Shows the native open dialog. Returns an empty list when the user cancels.
pub fn pick_paths(options: &PickerOptions) -> Result<Vec<PathBuf>, String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|error| format!("创建文件选择对话框失败：{error}"))?;

        let mut flags = FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        if options.folder {
            flags |= FOS_PICKFOLDERS;
        } else {
            flags |= FOS_FILEMUSTEXIST;
        }
        if options.multiple {
            flags |= FOS_ALLOWMULTISELECT;
        }
        dialog
            .SetOptions(flags)
            .map_err(|error| format!("设置文件选择对话框选项失败：{error}"))?;

        let title = if options.title.trim().is_empty() {
            if options.folder {
                "选择文件夹"
            } else {
                "选择文件"
            }
        } else {
            options.title.trim()
        };
        let title_w = wide(title);
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));

        if let Some(dir) = &options.initial_dir {
            let dir_w = wide_path(dir);
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir_w.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
        }

        let filter_names: Vec<Vec<u16>> =
            options.filters.iter().map(|(name, _)| wide(name)).collect();
        let filter_specs: Vec<Vec<u16>> =
            options.filters.iter().map(|(_, spec)| wide(spec)).collect();
        let specs: Vec<COMDLG_FILTERSPEC> = filter_names
            .iter()
            .zip(&filter_specs)
            .map(|(name, spec)| COMDLG_FILTERSPEC {
                pszName: PCWSTR(name.as_ptr()),
                pszSpec: PCWSTR(spec.as_ptr()),
            })
            .collect();
        if !specs.is_empty() {
            dialog
                .SetFileTypes(&specs)
                .map_err(|error| format!("设置文件类型筛选失败：{error}"))?;
        }

        if let Err(error) = dialog.Show(None) {
            // ERROR_CANCELLED: the user closed the dialog.
            if error.code().0 == 0x8007_04C7u32 as i32 {
                return Ok(Vec::new());
            }
            return Err(format!("打开文件选择对话框失败：{error}"));
        }

        let results: IShellItemArray = dialog
            .GetResults()
            .map_err(|error| format!("读取选择结果失败：{error}"))?;
        let count = results
            .GetCount()
            .map_err(|error| format!("读取选择结果失败：{error}"))?;
        let mut paths = Vec::new();
        for index in 0..count {
            let item = results
                .GetItemAt(index)
                .map_err(|error| format!("读取选择结果失败：{error}"))?;
            paths.push(shell_item_path(&item)?);
        }
        Ok(paths)
    }
}

fn write_wide(dest: &mut [u16], text: &str) {
    let units: Vec<u16> = text
        .encode_utf16()
        .take(dest.len().saturating_sub(1))
        .collect();
    dest[..units.len()].copy_from_slice(&units);
    dest[units.len()] = 0;
}

/// Shows a non-blocking-style balloon notification. The caller runs this on a
/// worker thread, so the script is not blocked while the toast is visible.
pub fn toast(text: &str, title: &str, duration_ms: u64) -> Result<(), String> {
    let class = wide("STATIC");
    let window_name = wide("QuickToolsToast");
    let hwnd = unsafe {
        CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(window_name.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .map_err(|error| format!("创建通知窗口失败：{error}"))?;

    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_INFO | NIF_TIP,
        dwInfoFlags: NIIF_INFO,
        ..Default::default()
    };
    write_wide(&mut data.szInfo, text);
    write_wide(&mut data.szInfoTitle, title);
    write_wide(&mut data.szTip, text);

    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
    if !added {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err("系统拒绝显示通知".to_owned());
    }
    std::thread::sleep(std::time::Duration::from_millis(
        duration_ms.clamp(1_000, 30_000),
    ));
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

/// Formats a fresh GUID as `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`.
pub fn new_guid() -> String {
    let guid: GUID =
        unsafe { windows::Win32::System::Com::CoCreateGuid() }.unwrap_or(GUID::from_u128(0));
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7],
    )
}

pub fn unix_timestamp_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Expands `%VAR%` references using the current process environment.
pub fn expand_env(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            output.push('%');
            output.push_str(after);
            return output;
        };
        let name = &after[..end];
        if name.is_empty() {
            output.push('%');
        } else if let Some(value) = std::env::var_os(name) {
            output.push_str(&value.to_string_lossy());
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

/// Resolves a possibly relative path against `base`.
pub fn resolve_path(base: Option<&Path>, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = base {
        base.join(path)
    } else {
        path.to_path_buf()
    }
}

/// Returns whether `verb` is registered as an Explorer shell verb for files,
/// filesystem objects, folders, folder backgrounds or drives.
///
/// `HKEY_CLASSES_ROOT` is the merged per-user and machine view, so verbs that
/// an application registered under `HKCU\Software\Classes` are found without
/// elevation. This checks the common `shell\<verb>` locations only; it does not
/// resolve associations for one specific file type.
pub fn shell_verb_registered(verb: &str) -> bool {
    const ROOTS: [&str; 5] = [
        "*",
        "AllFilesystemObjects",
        "Directory",
        "Directory\\Background",
        "Drive",
    ];
    if verb.is_empty() {
        return false;
    }
    ROOTS.iter().any(|root| {
        let subkey = format!(r"{root}\shell\{verb}");
        let subkey_w = wide(&subkey);
        let mut key = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CLASSES_ROOT,
                PCWSTR(subkey_w.as_ptr()),
                None,
                KEY_READ,
                &mut key,
            )
        };
        if status == ERROR_SUCCESS {
            unsafe {
                let _ = RegCloseKey(key);
            }
            true
        } else {
            false
        }
    })
}

/// Closes a process handle when callers used `ShellExecuteEx`.
pub fn close_handle(handle: HANDLE) {
    if !handle.is_invalid() {
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_payload_encodes_wide_path_list() {
        let paths = vec![
            PathBuf::from(r"C:\Temp\a.txt"),
            PathBuf::from(r"D:\b c.txt"),
        ];
        let data = dropfiles_payload(&paths);
        let header_size = std::mem::size_of::<DROPFILES>();
        let header = unsafe { std::ptr::read_unaligned(data.as_ptr().cast::<DROPFILES>()) };
        assert_eq!(header.pFiles as usize, header_size);
        assert!(header.fWide.as_bool());
        assert!(!header.fNC.as_bool());

        let units = unsafe {
            std::slice::from_raw_parts(
                data.as_ptr().add(header_size).cast::<u16>(),
                (data.len() - header_size) / 2,
            )
        };
        let mut offset = 0;
        for path in &paths {
            let expected: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            assert_eq!(&units[offset..offset + expected.len()], &expected[..]);
            offset += expected.len();
        }
        assert_eq!(units[offset], 0);
    }

    #[test]
    fn detects_registered_shell_verbs() {
        // `find` is a built-in Windows verb for directories.
        assert!(shell_verb_registered("find"));
        assert!(!shell_verb_registered("QuickToolsMissingVerbForTest"));
        assert!(!shell_verb_registered(""));
    }
}
