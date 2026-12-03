//! Composites a UAC shield badge onto the icon of an elevated command.
//!
//! Windows 11's modern context menu ignores `ECF_HASLUASHIELD` for
//! third-party `IExplorerCommand` subcommands, so the shield is drawn into the
//! icon itself. The composited icon is cached under
//! `%LOCALAPPDATA%\QuickTools\icon-cache`; the cache key includes the icon
//! path and the source file's modification time.

use super::icons::{
    cache_dir, ensure_gdiplus, extract_icon, render, split_icon, valid_icon_file, write_ico,
};
use std::path::Path;
use std::sync::Mutex;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

/// The system UAC shield icon (`imageres.dll`, index 73).
fn shield_spec() -> String {
    match std::env::var_os("SystemRoot") {
        Some(root) => format!(
            "{},73",
            Path::new(&root)
                .join("System32")
                .join("imageres.dll")
                .display()
        ),
        None => String::from("imageres.dll,73"),
    }
}

static CACHE_LOCK: Mutex<()> = Mutex::new(());

/// Returns a cached icon file that is `icon` with a UAC shield badge, or
/// `None` when the base icon cannot be extracted (callers then fall back to
/// the plain icon).
pub(crate) fn icon_with_shield(icon: &str) -> Option<String> {
    let (file, index) = split_icon(icon)?;
    let cache_dir = cache_dir()?;
    let hash = cache_key(icon, &file);
    let target = cache_dir.join(format!("elevated-{hash:016x}.ico"));
    if valid_icon_file(&target) {
        return Some(format!("{}", target.display()));
    }

    // Serialize generation inside this COM host; the rename below makes
    // concurrent writers from other hosts harmless.
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if valid_icon_file(&target) {
        return Some(format!("{}", target.display()));
    }
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    if !ensure_gdiplus() {
        quicktools_core::log::warn("UAC 盾牌图标：GDI+ 初始化失败");
        return None;
    }
    if let Err(error) = std::fs::create_dir_all(&cache_dir) {
        quicktools_core::log::warn(&format!("UAC 盾牌图标：无法创建缓存目录：{error}"));
        return None;
    }

    let Some(base) = extract_icon(&file, index) else {
        quicktools_core::log::warn(&format!("UAC 盾牌图标：无法从 {file} 提取图标"));
        return None;
    };
    let Some(shield) = extract_icon_by_spec(&shield_spec()) else {
        quicktools_core::log::warn("UAC 盾牌图标：无法提取系统盾牌图标");
        unsafe {
            let _ = DestroyIcon(base);
        }
        return None;
    };
    let png_path = cache_dir.join(format!("elevated-{hash:016x}-{}.png", std::process::id()));
    let _ = std::fs::remove_file(&png_path);
    let rendered = render(base, Some(shield), &png_path);
    unsafe {
        let _ = DestroyIcon(base);
        let _ = DestroyIcon(shield);
    }
    if rendered.is_none() {
        quicktools_core::log::warn("UAC 盾牌图标：绘制或保存 PNG 失败");
        return None;
    }

    let png = std::fs::read(&png_path).ok();
    let _ = std::fs::remove_file(&png_path);
    let Some(png) = png else {
        quicktools_core::log::warn("UAC 盾牌图标：读取临时 PNG 失败");
        return None;
    };

    let temp_ico = cache_dir.join(format!(
        "elevated-{hash:016x}-{}.ico.tmp",
        std::process::id()
    ));
    if let Err(error) = write_ico(&png, &temp_ico) {
        quicktools_core::log::warn(&format!("UAC 盾牌图标：写入 ICO 失败：{error}"));
        return None;
    }
    if std::fs::rename(&temp_ico, &target).is_err() {
        let _ = std::fs::remove_file(&temp_ico);
        if !valid_icon_file(&target) {
            quicktools_core::log::warn("UAC 盾牌图标：无法写入缓存文件");
            return None;
        }
    }
    Some(format!("{}", target.display()))
}

fn cache_key(icon: &str, file: &str) -> u64 {
    let modified = std::fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);

    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in icon
        .bytes()
        .chain(std::iter::once(0))
        .chain(modified.to_le_bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn extract_icon_by_spec(spec: &str) -> Option<HICON> {
    let (file, index) = split_icon(spec)?;
    extract_icon(&file, index)
}
