//! Icon extraction and on-disk caching for context-menu commands.
//!
//! The first successful extraction is stored as a PNG-compressed ICO under
//! `%LOCALAPPDATA%\QuickTools\icon-cache`. Later calls return that file without
//! touching the original icon source, so moving or deleting the source does
//! not make the menu icon disappear.
//!
//! The cache key is the raw `icon` config value, including its optional index.
//! Editing the `icon` field therefore selects a new cache file. Orphan cleanup
//! is rate-limited to once per day and runs during submenu enumeration, never
//! from `GetIcon`.

use quicktools_core::{log, CommandSpec};
use std::collections::HashSet;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use windows::core::{BOOL, GUID, PCWSTR};
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromHICON, GdipCreateBitmapFromScan0, GdipDeleteGraphics, GdipDisposeImage,
    GdipDrawImageRectI, GdipGetImageGraphicsContext, GdipSaveImageToFile, GdipSetInterpolationMode,
    GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpGraphics, GpImage,
    InterpolationModeHighQualityBicubic, SmoothingModeAntiAlias, Status,
};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

/// Rendered size of cached icons and composites.
pub(crate) const ICON_SIZE: i32 = 256;
/// Size of the shield badge in the bottom-right corner.
const SHIELD_SIZE: i32 = 128;
/// `PixelFormat32bppARGB` from `gdipluspixelformats.h`.
const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
/// CLSID of the GDI+ PNG encoder.
const PNG_ENCODER: GUID = GUID::from_u128(0x557c_f406_1a04_11d3_9a73_0000_f81e_f32e);
/// Format version mixed into cache keys. Bump when extraction changes.
const CACHE_VERSION: &[u8] = b"quicktools-icon-v1";
const CACHE_STATE_FILE: &str = ".cleanup";
const CLEANUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const ORPHAN_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const TEMP_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const ELEVATED_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

static CACHE_LOCK: Mutex<()> = Mutex::new(());
static GDIPLUS: OnceLock<bool> = OnceLock::new();
static LAST_CLEANUP: Mutex<Option<SystemTime>> = Mutex::new(None);
static EXTRACTION_WARNINGS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Returns a local cached `.ico` for `icon`. On a cache miss this extracts the
/// icon once and writes the cache atomically. If no cache can be produced and
/// the resolved source is unavailable, the QuickTools package icon is returned
/// instead of a path that would render as a blank icon.
pub(crate) fn cached_icon(icon: &str) -> String {
    let raw = icon.trim();
    if raw.is_empty() {
        return crate::package_icon_path();
    }

    let Some(cache_dir) = cache_dir() else {
        return fallback_icon(&crate::resolve_icon(raw));
    };
    let target = cache_dir.join(cache_file_name(raw));
    if valid_icon_file(&target) {
        return format!("{}", target.display());
    }

    // Serialize generation inside this COM host. Other hosts may still race,
    // but the final rename below makes concurrent writers harmless.
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if valid_icon_file(&target) {
        return format!("{}", target.display());
    }
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }

    let resolved = crate::resolve_icon(raw);
    let Some((file, index)) = split_icon(&resolved) else {
        return crate::package_icon_path();
    };

    if !ensure_gdiplus() {
        log::warn(&format!("图标缓存：GDI+ 初始化失败，无法缓存 {raw}"));
        return fallback_icon(&resolved);
    }
    if let Err(error) = std::fs::create_dir_all(&cache_dir) {
        log::warn(&format!("图标缓存：无法创建缓存目录：{error}"));
        return fallback_icon(&resolved);
    }

    let Some(base) = extract_icon(&file, index) else {
        warn_extraction_failure(raw, &resolved);
        return fallback_icon(&resolved);
    };

    let png_path = cache_dir.join(format!(
        "{}-{}.png",
        cache_file_stem(raw),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&png_path);
    let rendered = render(base, None, &png_path);
    unsafe {
        let _ = DestroyIcon(base);
    }
    if rendered.is_none() {
        let _ = std::fs::remove_file(&png_path);
        log::warn(&format!("图标缓存：绘制 {resolved} 失败"));
        return fallback_icon(&resolved);
    }

    let png = match std::fs::read(&png_path) {
        Ok(png) => png,
        Err(error) => {
            let _ = std::fs::remove_file(&png_path);
            log::warn(&format!("图标缓存：读取临时 PNG 失败：{error}"));
            return fallback_icon(&resolved);
        }
    };
    let _ = std::fs::remove_file(&png_path);

    let temp_ico = cache_dir.join(format!(
        "{}-{}.ico.tmp",
        cache_file_stem(raw),
        std::process::id()
    ));
    if let Err(error) = write_ico(&png, &temp_ico) {
        let _ = std::fs::remove_file(&temp_ico);
        log::warn(&format!("图标缓存：写入 ICO 失败：{error}"));
        return fallback_icon(&resolved);
    }
    if std::fs::rename(&temp_ico, &target).is_err() {
        let _ = std::fs::remove_file(&temp_ico);
        if !valid_icon_file(&target) {
            log::warn("图标缓存：无法写入缓存文件");
            return fallback_icon(&resolved);
        }
    }
    format!("{}", target.display())
}

/// Removes stale cache files at most once per day. Called from
/// `EnumSubCommands`, never from `GetIcon`, so opening the menu repeatedly does
/// not rescan the cache directory.
pub(crate) fn cleanup_periodically(commands: &[CommandSpec]) {
    let Some(cache_dir) = cache_dir() else {
        return;
    };
    if !cache_dir.is_dir() || !cleanup_due(&cache_dir) {
        return;
    }

    let mut referenced = HashSet::new();
    for command in commands {
        let raw = command.icon.trim();
        if !raw.is_empty() {
            referenced.insert(cache_file_name(raw));
        }
    }

    cleanup_orphans(&cache_dir, &referenced);
    mark_cleanup(&cache_dir);
}

pub(crate) fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("QuickTools").join("icon-cache"))
}

/// Splits `"file.dll,3"` into its path and icon index.
pub(crate) fn split_icon(icon: &str) -> Option<(String, i32)> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    if let Some((file, index)) = icon.rsplit_once(',') {
        if let Ok(index) = index.trim().parse::<i32>() {
            let file = file.trim();
            if !file.is_empty() {
                return Some((file.to_owned(), index));
            }
        }
    }
    Some((icon.to_owned(), 0))
}

pub(crate) fn ensure_gdiplus() -> bool {
    *GDIPLUS.get_or_init(|| {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: BOOL(0),
            SuppressExternalCodecs: BOOL(0),
        };
        let mut token = 0usize;
        unsafe { GdiplusStartup(&mut token, &input, std::ptr::null_mut()) == Status(0) }
    })
}

pub(crate) fn extract_icon(file: &str, index: i32) -> Option<HICON> {
    let file = wide(file);
    let size = (ICON_SIZE as u32) | ((ICON_SIZE as u32) << 16);
    let mut icon = HICON::default();
    let result =
        unsafe { SHDefExtractIconW(PCWSTR(file.as_ptr()), index, 0, Some(&mut icon), None, size) };
    result.ok().ok()?;
    (!icon.is_invalid()).then_some(icon)
}

/// Draws `base` (and an optional UAC shield) onto a transparent canvas and
/// saves it as PNG.
pub(crate) fn render(base: HICON, shield: Option<HICON>, target: &Path) -> Option<()> {
    let mut canvas: *mut GpBitmap = std::ptr::null_mut();
    let mut base_bitmap: *mut GpBitmap = std::ptr::null_mut();
    let mut shield_bitmap: *mut GpBitmap = std::ptr::null_mut();
    let mut graphics: *mut GpGraphics = std::ptr::null_mut();

    let result = (|| -> Option<()> {
        if unsafe {
            GdipCreateBitmapFromScan0(
                ICON_SIZE,
                ICON_SIZE,
                0,
                PIXEL_FORMAT_32BPP_ARGB,
                None,
                &mut canvas,
            )
        } != Status(0)
        {
            return None;
        }
        if unsafe { GdipCreateBitmapFromHICON(base, &mut base_bitmap) } != Status(0) {
            return None;
        }
        if let Some(shield) = shield {
            if unsafe { GdipCreateBitmapFromHICON(shield, &mut shield_bitmap) } != Status(0) {
                return None;
            }
        }
        if unsafe { GdipGetImageGraphicsContext(canvas.cast(), &mut graphics) } != Status(0) {
            return None;
        }

        let target_w = wide_path(target);
        unsafe {
            let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
            let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            let _ = GdipDrawImageRectI(graphics, base_bitmap.cast(), 0, 0, ICON_SIZE, ICON_SIZE);
            if !shield_bitmap.is_null() {
                let _ = GdipDrawImageRectI(
                    graphics,
                    shield_bitmap.cast(),
                    ICON_SIZE - SHIELD_SIZE,
                    ICON_SIZE - SHIELD_SIZE,
                    SHIELD_SIZE,
                    SHIELD_SIZE,
                );
            }
            if GdipSaveImageToFile(
                canvas.cast(),
                PCWSTR(target_w.as_ptr()),
                &PNG_ENCODER,
                std::ptr::null(),
            ) != Status(0)
            {
                return None;
            }
        }
        Some(())
    })();

    unsafe {
        if !graphics.is_null() {
            let _ = GdipDeleteGraphics(graphics);
        }
        if !shield_bitmap.is_null() {
            let _ = GdipDisposeImage(shield_bitmap as *mut GpImage);
        }
        if !base_bitmap.is_null() {
            let _ = GdipDisposeImage(base_bitmap as *mut GpImage);
        }
        if !canvas.is_null() {
            let _ = GdipDisposeImage(canvas as *mut GpImage);
        }
    }
    result
}

/// Writes a PNG-compressed 256x256 frame as a single-image ICO file.
pub(crate) fn write_ico(png: &[u8], target: &Path) -> std::io::Result<()> {
    use std::io::Write;

    let mut file = std::fs::File::create(target)?;
    file.write_all(&0u16.to_le_bytes())?; // reserved
    file.write_all(&1u16.to_le_bytes())?; // type: icon
    file.write_all(&1u16.to_le_bytes())?; // image count
    file.write_all(&[0, 0, 0, 0])?; // 256x256, no palette, reserved
    file.write_all(&1u16.to_le_bytes())?; // planes
    file.write_all(&32u16.to_le_bytes())?; // bits per pixel
    file.write_all(&(png.len() as u32).to_le_bytes())?;
    file.write_all(&22u32.to_le_bytes())?; // image offset
    file.write_all(png)?;
    Ok(())
}

fn cache_file_stem(icon: &str) -> String {
    format!("icon-{:016x}", cache_key(icon))
}

fn cache_file_name(icon: &str) -> String {
    format!("{}.ico", cache_file_stem(icon))
}

fn cache_key(icon: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in CACHE_VERSION
        .iter()
        .copied()
        .chain(std::iter::once(0))
        .chain(icon.as_bytes().iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub(crate) fn valid_icon_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() < 22 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 6];
    file.read_exact(&mut header).is_ok()
        && header[..4] == [0, 0, 1, 0]
        && u16::from_le_bytes([header[4], header[5]]) > 0
}

fn fallback_icon(resolved: &str) -> String {
    let file = split_icon(resolved).map(|(file, _)| file);
    if file
        .as_deref()
        .is_some_and(|file| Path::new(file).is_file())
    {
        resolved.to_owned()
    } else {
        crate::package_icon_path()
    }
}

/// Missing icons are expected for commands whose program is not installed;
/// log at most once per icon value per COM host to avoid bloating shell.log on
/// every menu open.
fn warn_extraction_failure(raw: &str, resolved: &str) {
    let first = {
        let mut warned = EXTRACTION_WARNINGS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        warned
            .get_or_insert_with(HashSet::new)
            .insert(raw.to_owned())
    };
    if first {
        log::warn(&format!("图标缓存：无法从 {resolved} 提取图标"));
    }
}

fn cleanup_due(cache_dir: &Path) -> bool {
    {
        let last = LAST_CLEANUP
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if last.is_some_and(|time| {
            time.elapsed()
                .map(|age| age < CLEANUP_INTERVAL)
                .unwrap_or(false)
        }) {
            return false;
        }
    }

    let state = cache_dir.join(CACHE_STATE_FILE);
    let Ok(metadata) = std::fs::metadata(state) else {
        return true;
    };
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_none_or(|age| age >= CLEANUP_INTERVAL)
}

fn mark_cleanup(cache_dir: &Path) {
    let now = SystemTime::now();
    *LAST_CLEANUP
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(now);
    let _ = std::fs::write(cache_dir.join(CACHE_STATE_FILE), b"1");
}

fn cleanup_orphans(cache_dir: &Path, referenced: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;

    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let age = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .unwrap_or_default();
        let remove = if name.starts_with("icon-") {
            if name.ends_with(".ico") {
                !referenced.contains(name) && age >= ORPHAN_MAX_AGE
            } else {
                (name.ends_with(".png") || name.ends_with(".ico.tmp")) && age >= TEMP_MAX_AGE
            }
        } else if name.starts_with("elevated-") {
            if name.ends_with(".ico") {
                age >= ELEVATED_MAX_AGE
            } else {
                (name.ends_with(".png") || name.ends_with(".ico.tmp")) && age >= TEMP_MAX_AGE
            }
        } else {
            false
        };

        if remove && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }

    if removed > 0 {
        log::info(&format!("图标缓存：已清理 {removed} 个过期文件"));
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{cache_dir, cache_file_name, cache_key, cached_icon, split_icon};
    use std::path::Path;

    #[test]
    fn cache_keys_follow_the_icon_configuration() {
        assert_eq!(cache_key("shell32.dll,3"), cache_key("shell32.dll,3"));
        assert_ne!(cache_key("shell32.dll,3"), cache_key("shell32.dll,4"));
        assert_ne!(
            cache_file_name("shell32.dll,3"),
            cache_file_name("shell32.dll,4")
        );
        assert!(cache_file_name("Code.exe").ends_with(".ico"));
    }

    #[test]
    fn splits_optional_icon_indexes() {
        assert_eq!(
            split_icon("shell32.dll,3"),
            Some((String::from("shell32.dll"), 3))
        );
        assert_eq!(
            split_icon(r"C:\Icons\app.ico"),
            Some((String::from(r"C:\Icons\app.ico"), 0))
        );
        assert_eq!(split_icon("  "), None);
    }

    #[test]
    fn caches_an_icon_before_its_source_disappears() {
        if cache_dir().is_none() {
            return;
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("packaging")
            .join("Assets")
            .join("QuickTools.ico");
        let temp = std::env::temp_dir().join(format!(
            "QuickToolsIconCacheTest-{}-{}.ico",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos()
        ));
        std::fs::copy(&source, &temp).expect("copy test icon");
        let raw = format!("{}", temp.display());

        let first = cached_icon(&raw);
        assert!(
            Path::new(&first).is_file(),
            "cache was not created: {first}"
        );
        let second = cached_icon(&raw);
        assert_eq!(first, second);

        std::fs::remove_file(&temp).expect("remove test icon");
        let third = cached_icon(&raw);
        assert_eq!(first, third);

        let _ = std::fs::remove_file(first);
    }
}
