//! Composites a UAC shield badge onto the icon of an elevated command.
//!
//! Windows 11's modern context menu ignores `ECF_HASLUASHIELD` for
//! third-party `IExplorerCommand` subcommands, so the shield is drawn into the
//! icon itself. The composited icon is cached under
//! `%LOCALAPPDATA%\QuickTools\icon-cache`; the cache key includes the icon
//! path and the source file's modification time.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use windows::core::{BOOL, GUID, PCWSTR};
use windows::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromHICON, GdipCreateBitmapFromScan0, GdipDeleteGraphics, GdipDisposeImage,
    GdipDrawImageRectI, GdipGetImageGraphicsContext, GdipSaveImageToFile, GdipSetInterpolationMode,
    GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBitmap, GpGraphics, GpImage,
    InterpolationModeHighQualityBicubic, SmoothingModeAntiAlias, Status,
};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

/// Rendered size of the composited icon.
const ICON_SIZE: i32 = 256;
/// Size of the shield badge in the bottom-right corner.
const SHIELD_SIZE: i32 = 128;
/// `PixelFormat32bppARGB` from `gdipluspixelformats.h`.
const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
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
        None => "imageres.dll,73".to_string(),
    }
}
/// CLSID of the GDI+ PNG encoder.
const PNG_ENCODER: GUID = GUID::from_u128(0x557c_f406_1a04_11d3_9a73_0000_f81e_f32e);

static CACHE_LOCK: Mutex<()> = Mutex::new(());
static GDIPLUS: OnceLock<bool> = OnceLock::new();

/// Returns a cached icon file that is `icon` with a UAC shield badge, or
/// `None` when the base icon cannot be extracted (callers then fall back to
/// the plain icon).
pub(crate) fn icon_with_shield(icon: &str) -> Option<String> {
    let (file, index) = split_icon(icon)?;
    let cache_dir = cache_dir()?;
    let hash = cache_key(icon, &file);
    let target = cache_dir.join(format!("elevated-{hash:016x}.ico"));
    if target.is_file() {
        return Some(target.to_string_lossy().into_owned());
    }

    // Serialize generation inside this COM host; the rename below makes
    // concurrent writers from other hosts harmless.
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if target.is_file() {
        return Some(target.to_string_lossy().into_owned());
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
    let rendered = render(base, shield, &png_path);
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
        if !target.is_file() {
            quicktools_core::log::warn("UAC 盾牌图标：无法写入缓存文件");
            return None;
        }
    }
    Some(target.to_string_lossy().into_owned())
}

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("QuickTools").join("icon-cache"))
}

/// Splits `"file.dll,3"` into its path and icon index.
fn split_icon(icon: &str) -> Option<(String, i32)> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    if let Some((file, index)) = icon.rsplit_once(',') {
        if let Ok(index) = index.trim().parse::<i32>() {
            let file = file.trim();
            if !file.is_empty() {
                return Some((file.to_string(), index));
            }
        }
    }
    Some((icon.to_string(), 0))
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

fn ensure_gdiplus() -> bool {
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

fn extract_icon_by_spec(spec: &str) -> Option<HICON> {
    let (file, index) = split_icon(spec)?;
    extract_icon(&file, index)
}

fn extract_icon(file: &str, index: i32) -> Option<HICON> {
    let file = wide(file);
    let size = (ICON_SIZE as u32) | ((ICON_SIZE as u32) << 16);
    let mut icon = HICON::default();
    let result =
        unsafe { SHDefExtractIconW(PCWSTR(file.as_ptr()), index, 0, Some(&mut icon), None, size) };
    result.ok().ok()?;
    (!icon.is_invalid()).then_some(icon)
}

fn render(base: HICON, shield: HICON, target: &Path) -> Option<()> {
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
        if unsafe { GdipCreateBitmapFromHICON(shield, &mut shield_bitmap) } != Status(0) {
            return None;
        }
        if unsafe { GdipGetImageGraphicsContext(canvas.cast(), &mut graphics) } != Status(0) {
            return None;
        }

        let target_w = wide_path(target);
        unsafe {
            let _ = GdipSetInterpolationMode(graphics, InterpolationModeHighQualityBicubic);
            let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            let _ = GdipDrawImageRectI(graphics, base_bitmap.cast(), 0, 0, ICON_SIZE, ICON_SIZE);
            let _ = GdipDrawImageRectI(
                graphics,
                shield_bitmap.cast(),
                ICON_SIZE - SHIELD_SIZE,
                ICON_SIZE - SHIELD_SIZE,
                SHIELD_SIZE,
                SHIELD_SIZE,
            );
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
fn write_ico(png: &[u8], target: &Path) -> std::io::Result<()> {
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

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}
