//! Lightweight custom-drawn modal dialogs.
//!
//! The dialogs still use the standard Win32 dialog manager, so tab order,
//! Enter/Esc handling, IME input and accessibility work like native dialogs.
//! Everything visible is drawn by us with GDI and GDI+ to match the QuickTools
//! dark/light visual style instead of the classic message-box look.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_SUCCESS, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, MonitorFromWindow, ReleaseDC,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CALCRECT, DT_CENTER, DT_EDITCONTROL, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC,
    HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    TRANSPARENT,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipAddPathLine, GdipClosePathFigure, GdipCreateFromHDC,
    GdipCreatePath, GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics,
    GdipDeletePath, GdipDeletePen, GdipDrawPath, GdipFillEllipse, GdipFillPath,
    GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBrush,
    GpGraphics, GpPath, GpPen, GpSolidFill, PixelOffsetModeHalf, SmoothingModeAntiAlias, UnitPixel,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::SystemServices::{SS_LEFT, SS_NOPREFIX};
use windows::Win32::UI::Controls::{
    SetWindowTheme, ShowScrollBar, DRAWITEMSTRUCT, EM_SETLIMITTEXT, EM_SETMARGINS, EM_SETSEL,
    ODS_SELECTED, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DialogBoxIndirectParamW, EndDialog, GetClientRect, GetDlgCtrlID,
    GetDlgItem, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, SendDlgItemMessageW, SendMessageW, SetDlgItemTextW, SetWindowLongPtrW,
    SetWindowPos, BS_OWNERDRAW, DLGTEMPLATE, DM_SETDEFID, DS_SETFONT, DS_SETFOREGROUND,
    EC_LEFTMARGIN, EC_RIGHTMARGIN, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_LEFT, ES_MULTILINE,
    ES_PASSWORD, ES_READONLY, ES_WANTRETURN, GWLP_USERDATA, GWL_EXSTYLE, GWL_STYLE, HICON,
    ICONINFO, ICON_BIG, ICON_SMALL, SB_VERT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_INITDIALOG, WM_KILLFOCUS,
    WM_MOUSEMOVE, WM_PAINT, WM_SETFOCUS, WM_SETFONT, WM_SETICON, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const ID_PRIMARY: i32 = 1;
const ID_SECONDARY: i32 = 2;
const ID_INPUT: i32 = 1001;
const ID_BODY: i32 = 1002;
const ID_PROMPT: i32 = 1003;

const INPUT_TEXT_CAPACITY: usize = 32 * 1024;
const SUBCLASS_ID: usize = 1;

const DLG_CLASS_BUTTON: u16 = 0x0080;
const DLG_CLASS_EDIT: u16 = 0x0081;
const DLG_CLASS_STATIC: u16 = 0x0082;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Icon {
    None,
    Info,
    Warning,
    Error,
    Question,
}

#[derive(Clone, Debug)]
pub(crate) struct ButtonSpec {
    pub label: String,
}

#[derive(Clone, Debug)]
pub(crate) enum Content {
    Message(String),
    Input {
        prompt: String,
        initial: String,
        multiline: bool,
        password: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct DialogSpec {
    pub title: String,
    pub content: Content,
    pub icon: Icon,
    pub primary: ButtonSpec,
    pub secondary: Option<ButtonSpec>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogResult {
    Primary,
    Secondary,
}

#[derive(Debug)]
pub(crate) struct DialogReturn {
    pub outcome: DialogResult,
    pub value: String,
}

/// Shows the dialog and blocks until it closes.
pub(crate) fn run(spec: DialogSpec) -> Result<DialogReturn, String> {
    let template = build_template(&spec);
    let mut state = DialogState::new(spec);

    let result = unsafe {
        DialogBoxIndirectParamW(
            None,
            template.as_ptr() as *const DLGTEMPLATE,
            None,
            Some(dialog_proc),
            LPARAM(&mut state as *mut DialogState as isize),
        )
    };

    if result == -1 {
        return Err(format!(
            "创建对话框失败：{}",
            windows::core::Error::from_thread()
        ));
    }

    Ok(DialogReturn {
        outcome: state.outcome.unwrap_or(DialogResult::Secondary),
        value: state.input_value,
    })
}

#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

const fn rgb(hex: u32) -> Rgb {
    Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Rgb {
    fn colorref(self) -> COLORREF {
        COLORREF(self.0 as u32 | (self.1 as u32) << 8 | (self.2 as u32) << 16)
    }

    fn argb(self) -> u32 {
        0xFF00_0000 | (self.0 as u32) << 16 | (self.1 as u32) << 8 | self.2 as u32
    }

    fn mix(self, other: Self, weight: f32) -> Self {
        let weight = weight.clamp(0.0, 1.0);
        let blend = |a: u8, b: u8| (a as f32 * weight + b as f32 * (1.0 - weight)).round() as u8;
        Self(
            blend(self.0, other.0),
            blend(self.1, other.1),
            blend(self.2, other.2),
        )
    }
}

#[derive(Clone, Copy)]
struct Theme {
    dark: bool,
    bg: Rgb,
    text: Rgb,
    field: Rgb,
    border: Rgb,
    accent: Rgb,
    accent_hover: Rgb,
    accent_pressed: Rgb,
    on_accent: Rgb,
    button: Rgb,
    button_hover: Rgb,
    button_pressed: Rgb,
    info: Rgb,
    warning: Rgb,
    error: Rgb,
    question: Rgb,
}

fn theme(dark: bool) -> Theme {
    if dark {
        Theme {
            dark,
            bg: rgb(0x1E1E2E),
            text: rgb(0xF1F3F9),
            field: rgb(0x262739),
            border: rgb(0x3C3F55),
            accent: rgb(0x7C93FF),
            accent_hover: rgb(0x8FA3FF),
            accent_pressed: rgb(0x6279F0),
            on_accent: rgb(0x101223),
            button: rgb(0x2A2B3D),
            button_hover: rgb(0x33344A),
            button_pressed: rgb(0x3A3B52),
            info: rgb(0x7C93FF),
            warning: rgb(0xFBBF24),
            error: rgb(0xF87171),
            question: rgb(0xA78BFA),
        }
    } else {
        Theme {
            dark,
            bg: rgb(0xFAFBFC),
            text: rgb(0x1F2328),
            field: rgb(0xFFFFFF),
            border: rgb(0xD0D5DD),
            accent: rgb(0x4F6BED),
            accent_hover: rgb(0x4059D6),
            accent_pressed: rgb(0x3549B8),
            on_accent: rgb(0xFFFFFF),
            button: rgb(0xFFFFFF),
            button_hover: rgb(0xF3F5F8),
            button_pressed: rgb(0xE9EDF2),
            info: rgb(0x4F6BED),
            warning: rgb(0xD97706),
            error: rgb(0xDC2626),
            question: rgb(0x7C3AED),
        }
    }
}

fn theme_for_system() -> Theme {
    // Debug builds can force a palette so both looks can be checked without
    // changing the system setting. Release builds always follow Windows.
    #[cfg(debug_assertions)]
    {
        if let Ok(value) = std::env::var("QUICKTOOLS_DIALOG_THEME") {
            return theme(value.eq_ignore_ascii_case("dark"));
        }
    }
    theme(!read_light_theme())
}

/// The dialog manager gives every dialog the host application icon. A fully
/// transparent icon keeps the title bar clean without a custom non-client area.
fn transparent_icon() -> Option<HICON> {
    static ICON: OnceLock<Option<isize>> = OnceLock::new();
    let raw = *ICON.get_or_init(|| unsafe {
        let size = 32;
        let mask_bits = vec![0xFFu8; (size * size / 8) as usize];
        let color_bits = vec![0u32; (size * size) as usize];
        let mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr() as *const c_void));
        let color = CreateBitmap(
            size,
            size,
            1,
            32,
            Some(color_bits.as_ptr() as *const c_void),
        );
        let mut result = None;
        if !mask.0.is_null() && !color.0.is_null() {
            let info = ICONINFO {
                fIcon: BOOL(1),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: color,
            };
            if let Ok(icon) = CreateIconIndirect(&info) {
                result = Some(icon.0 as isize);
            }
        }
        if !mask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
        if !color.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
        result
    });
    raw.map(|raw| HICON(raw as *mut c_void))
}

fn read_light_theme() -> bool {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut value: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    status == ERROR_SUCCESS && value != 0
}

fn icon_color(kind: Icon, theme: &Theme) -> Rgb {
    match kind {
        Icon::None => theme.accent,
        Icon::Info => theme.info,
        Icon::Warning => theme.warning,
        Icon::Error => theme.error,
        Icon::Question => theme.question,
    }
}

fn icon_glyph(kind: Icon) -> &'static str {
    match kind {
        Icon::None => "",
        Icon::Info => "i",
        Icon::Warning => "!",
        Icon::Error => "\u{00D7}",
        Icon::Question => "?",
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Multiline EDIT controls only break lines on CRLF. Normalize caller-provided
/// text so `\n` in scripts is displayed the way users expect.
fn normalize_newlines(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                output.push('\r');
                if chars.peek() == Some(&'\n') {
                    output.push('\n');
                    chars.next();
                } else {
                    output.push('\n');
                }
            }
            '\n' => output.push_str("\r\n"),
            _ => output.push(ch),
        }
    }
    output
}

fn scale(value: i32, dpi: u32) -> i32 {
    (value as f32 * dpi as f32 / 96.0).round() as i32
}

fn scale_f32(value: f32, dpi: u32) -> f32 {
    value * dpi as f32 / 96.0
}

#[derive(Default)]
struct Fonts {
    body: Option<HFONT>,
    button: Option<HFONT>,
    icon: Option<HFONT>,
}

impl Fonts {
    fn create(dpi: u32) -> Self {
        unsafe {
            Self {
                body: create_font(14, FW_NORMAL.0 as i32, "Segoe UI Variable Text", dpi),
                button: create_font(14, FW_SEMIBOLD.0 as i32, "Segoe UI Variable Text", dpi),
                icon: create_font(24, FW_SEMIBOLD.0 as i32, "Segoe UI Variable Display", dpi),
            }
        }
    }

    fn apply(&self, hwnd: HWND) {
        unsafe {
            if let Some(font) = self.body {
                for id in [ID_BODY, ID_PROMPT, ID_INPUT] {
                    if let Ok(control) = GetDlgItem(Some(hwnd), id) {
                        SendMessageW(
                            control,
                            WM_SETFONT,
                            Some(WPARAM(font.0 as usize)),
                            Some(LPARAM(1)),
                        );
                    }
                }
            }
            if let Some(font) = self.button {
                for id in [ID_PRIMARY, ID_SECONDARY] {
                    if let Ok(control) = GetDlgItem(Some(hwnd), id) {
                        SendMessageW(
                            control,
                            WM_SETFONT,
                            Some(WPARAM(font.0 as usize)),
                            Some(LPARAM(1)),
                        );
                    }
                }
            }
        }
    }

    fn destroy(&mut self) {
        for font in [self.body.take(), self.button.take(), self.icon.take()]
            .into_iter()
            .flatten()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
}

unsafe fn create_font(size: i32, weight: i32, face: &str, dpi: u32) -> Option<HFONT> {
    let height = -scale(size, dpi).max(1);
    let face: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
    let font = CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
        PCWSTR(face.as_ptr()),
    );
    if font.0.is_null() {
        None
    } else {
        Some(font)
    }
}

struct DialogState {
    spec: DialogSpec,
    theme: Theme,
    dpi: u32,
    fonts: Fonts,
    bg_brush: Option<HBRUSH>,
    field_brush: Option<HBRUSH>,
    icon_rect: Option<RECT>,
    field_rect: Option<RECT>,
    body_overflow: bool,
    hover_id: i32,
    hwnd: HWND,
    input_value: String,
    outcome: Option<DialogResult>,
}

impl DialogState {
    fn new(spec: DialogSpec) -> Self {
        Self {
            spec,
            theme: theme_for_system(),
            dpi: 96,
            fonts: Fonts::default(),
            bg_brush: None,
            field_brush: None,
            icon_rect: None,
            field_rect: None,
            body_overflow: false,
            hover_id: 0,
            hwnd: HWND::default(),
            input_value: String::new(),
            outcome: None,
        }
    }

    fn is_input(&self) -> bool {
        matches!(self.spec.content, Content::Input { .. })
    }

    fn install_subclasses(&self, hwnd: HWND) {
        let data = self as *const DialogState as usize;
        unsafe {
            for id in [ID_PRIMARY, ID_SECONDARY] {
                if let Ok(button) = GetDlgItem(Some(hwnd), id) {
                    let _ =
                        SetWindowSubclass(button, Some(button_subclass_proc), SUBCLASS_ID, data);
                }
            }
            if self.is_input() {
                if let Ok(edit) = GetDlgItem(Some(hwnd), ID_INPUT) {
                    let _ = SetWindowSubclass(edit, Some(field_subclass_proc), SUBCLASS_ID, data);
                }
            }
        }
    }

    fn remove_subclasses(&self, hwnd: HWND) {
        unsafe {
            for id in [ID_PRIMARY, ID_SECONDARY] {
                if let Ok(button) = GetDlgItem(Some(hwnd), id) {
                    let _ = RemoveWindowSubclass(button, Some(button_subclass_proc), SUBCLASS_ID);
                }
            }
            if self.is_input() {
                if let Ok(edit) = GetDlgItem(Some(hwnd), ID_INPUT) {
                    let _ = RemoveWindowSubclass(edit, Some(field_subclass_proc), SUBCLASS_ID);
                }
            }
        }
    }

    fn apply_dwm(&self, hwnd: HWND) {
        unsafe {
            let dark = i32::from(self.theme.dark);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const c_void,
                std::mem::size_of_val(&corner) as u32,
            );
            for (attribute, color) in [
                (DWMWA_CAPTION_COLOR, self.theme.bg),
                (DWMWA_TEXT_COLOR, self.theme.text),
                (DWMWA_BORDER_COLOR, self.theme.border),
            ] {
                let value = color.colorref().0;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    attribute,
                    &value as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }

    fn relayout(&mut self, hwnd: HWND, position: Option<RECT>) {
        let dpi = self.dpi.max(96);
        let pad = scale(24, dpi);
        let gap = scale(16, dpi);
        let icon_size = scale(40, dpi);
        let width = scale(460, dpi);
        let button_h = scale(38, dpi);
        let button_gap = scale(10, dpi);
        let button_min = scale(88, dpi);
        let button_pad = scale(40, dpi);
        let max_body = scale(220, dpi);

        unsafe {
            let hdc = GetDC(Some(hwnd));
            let line_h = if hdc.0.is_null() {
                scale(20, dpi)
            } else {
                let sample: Vec<u16> = "国Ag".encode_utf16().collect();
                let mut size = SIZE::default();
                let old = self
                    .fonts
                    .body
                    .map(|font| SelectObject(hdc, HGDIOBJ(font.0)));
                let _ = GetTextExtentPoint32W(hdc, &sample, &mut size);
                if let Some(old) = old {
                    SelectObject(hdc, old);
                }
                size.cy.max(scale(18, dpi))
            };

            let mut body_rect = None;
            let mut prompt_rect = None;
            let mut input_rect = None;
            let mut field_rect = None;
            let content_bottom;

            match &self.spec.content {
                Content::Message(text) => {
                    let left = if self.spec.icon == Icon::None {
                        pad
                    } else {
                        pad + icon_size + gap
                    };
                    let body_width = (width - left - pad).max(scale(120, dpi));
                    let measured = if hdc.0.is_null() {
                        line_h
                    } else {
                        measure_wrapped(hdc, self.fonts.body, text, body_width, true)
                    }
                    .max(line_h);
                    self.body_overflow = measured > max_body;
                    let body_h = if self.body_overflow {
                        max_body
                    } else {
                        measured + scale(2, dpi)
                    };
                    let row_h = if self.spec.icon == Icon::None {
                        body_h
                    } else {
                        body_h.max(icon_size)
                    };
                    let top = pad + (row_h - body_h) / 2;
                    body_rect = Some(RECT {
                        left,
                        top,
                        right: left + body_width,
                        bottom: top + body_h,
                    });
                    content_bottom = pad + row_h;
                }
                Content::Input {
                    prompt, multiline, ..
                } => {
                    let field_width = width - pad * 2;
                    let measured = if hdc.0.is_null() {
                        line_h
                    } else {
                        measure_wrapped(hdc, self.fonts.body, prompt, field_width, false)
                    }
                    .max(line_h);
                    let prompt_h = measured + scale(2, dpi);
                    prompt_rect = Some(RECT {
                        left: pad,
                        top: pad,
                        right: pad + field_width,
                        bottom: pad + prompt_h,
                    });
                    let field_top = pad + prompt_h + scale(12, dpi);
                    let field_h = if *multiline {
                        scale(120, dpi)
                    } else {
                        scale(40, dpi)
                    };
                    let field = RECT {
                        left: pad,
                        top: field_top,
                        right: pad + field_width,
                        bottom: field_top + field_h,
                    };
                    field_rect = Some(field);
                    input_rect = Some(if *multiline {
                        RECT {
                            left: field.left + 1,
                            top: field.top + scale(8, dpi),
                            right: field.right - 1,
                            bottom: field.bottom - scale(8, dpi),
                        }
                    } else {
                        RECT {
                            left: field.left + scale(13, dpi),
                            top: field.top + 1,
                            right: field.right - scale(13, dpi),
                            bottom: field.bottom - 1,
                        }
                    });
                    content_bottom = field.bottom;
                }
            }

            let primary_w = if hdc.0.is_null() {
                button_min
            } else {
                button_min.max(
                    measure_button(hdc, self.fonts.button, &self.spec.primary.label) + button_pad,
                )
            };
            let secondary_w = self
                .spec
                .secondary
                .as_ref()
                .map(|secondary| {
                    if hdc.0.is_null() {
                        button_min
                    } else {
                        button_min.max(
                            measure_button(hdc, self.fonts.button, &secondary.label) + button_pad,
                        )
                    }
                })
                .unwrap_or(0);

            let buttons_y = content_bottom + pad;
            let count = if self.spec.secondary.is_some() { 2 } else { 1 };
            let total = primary_w + secondary_w + button_gap * (count - 1);
            let mut x = width - pad - total;
            let primary_rect = RECT {
                left: x,
                top: buttons_y,
                right: x + primary_w,
                bottom: buttons_y + button_h,
            };
            x += primary_w + button_gap;
            let secondary_rect = RECT {
                left: x,
                top: buttons_y,
                right: x + secondary_w,
                bottom: buttons_y + button_h,
            };
            let client_h = buttons_y + button_h + pad;

            if hdc.0.is_null() {
                // Still release nothing; GetDC failed.
            } else {
                ReleaseDC(Some(hwnd), hdc);
            }

            let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
            let ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
            let mut frame = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: client_h,
            };
            if AdjustWindowRectExForDpi(&mut frame, style, false, ex_style, dpi).is_err() {
                frame.right = width;
                frame.bottom = client_h;
            }
            let outer_w = frame.right - frame.left;
            let outer_h = frame.bottom - frame.top;

            if let Some(position) = position {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    position.left,
                    position.top,
                    outer_w,
                    outer_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            } else {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    outer_w,
                    outer_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                center_window(hwnd);
            }

            if let Some(rect) = body_rect {
                position_control(hwnd, ID_BODY, &rect);
            }
            if let Some(rect) = prompt_rect {
                position_control(hwnd, ID_PROMPT, &rect);
            }
            if let Some(rect) = input_rect {
                position_control(hwnd, ID_INPUT, &rect);
            }
            position_control(hwnd, ID_PRIMARY, &primary_rect);
            if self.spec.secondary.is_some() {
                position_control(hwnd, ID_SECONDARY, &secondary_rect);
            }

            self.icon_rect = if self.spec.icon == Icon::None {
                None
            } else {
                Some(RECT {
                    left: pad,
                    top: pad,
                    right: pad + icon_size,
                    bottom: pad + icon_size,
                })
            };
            self.field_rect = field_rect;

            let scroll_theme: Vec<u16> = (if self.theme.dark {
                "DarkMode_Explorer"
            } else {
                "Explorer"
            })
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

            if let Ok(body) = GetDlgItem(Some(hwnd), ID_BODY) {
                let _ = ShowScrollBar(body, SB_VERT, self.body_overflow);
                let _ = SetWindowTheme(
                    body,
                    PCWSTR(scroll_theme.as_ptr()),
                    PCWSTR(std::ptr::null()),
                );
            }

            if let Ok(edit) = GetDlgItem(Some(hwnd), ID_INPUT) {
                if matches!(
                    self.spec.content,
                    Content::Input {
                        multiline: true,
                        ..
                    }
                ) {
                    let margin = scale(12, dpi);
                    let _ = SendMessageW(
                        edit,
                        EM_SETMARGINS,
                        Some(WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize)),
                        Some(LPARAM((margin | (margin << 16)) as isize)),
                    );
                    let _ = ShowScrollBar(edit, SB_VERT, true);
                    let _ = SetWindowTheme(
                        edit,
                        PCWSTR(scroll_theme.as_ptr()),
                        PCWSTR(std::ptr::null()),
                    );
                }
            }

            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
        }
    }

    fn collect_input(&mut self, hwnd: HWND) {
        if !self.is_input() {
            return;
        }
        unsafe {
            if let Ok(edit) = GetDlgItem(Some(hwnd), ID_INPUT) {
                let length = GetWindowTextLengthW(edit).max(0) as usize;
                let mut buffer = vec![0u16; length + 1];
                let copied = GetWindowTextW(edit, &mut buffer).max(0) as usize;
                buffer.truncate(copied.min(length));
                self.input_value = String::from_utf16_lossy(&buffer);
            }
        }
    }
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_INITDIALOG => {
            let pointer = lparam.0 as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            state.hwnd = hwnd;
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0);
            state.dpi = {
                let dpi = GetDpiForWindow(hwnd);
                if dpi == 0 {
                    let dpi = GetDpiForSystem();
                    if dpi == 0 {
                        96
                    } else {
                        dpi
                    }
                } else {
                    dpi
                }
            };
            state.bg_brush = {
                let brush = CreateSolidBrush(state.theme.bg.colorref());
                if brush.0.is_null() {
                    None
                } else {
                    Some(brush)
                }
            };
            state.field_brush = {
                let brush = CreateSolidBrush(state.theme.field.colorref());
                if brush.0.is_null() {
                    None
                } else {
                    Some(brush)
                }
            };
            state.fonts = Fonts::create(state.dpi);
            state.fonts.apply(hwnd);

            match &state.spec.content {
                Content::Message(text) => {
                    let text = wide(text);
                    let _ = SetDlgItemTextW(hwnd, ID_BODY, PCWSTR(text.as_ptr()));
                }
                Content::Input {
                    prompt,
                    initial,
                    multiline,
                    ..
                } => {
                    let prompt = wide(prompt);
                    let _ = SetDlgItemTextW(hwnd, ID_PROMPT, PCWSTR(prompt.as_ptr()));
                    let initial = if *multiline {
                        normalize_newlines(initial)
                    } else {
                        initial.to_string()
                    };
                    let initial = wide(&initial);
                    let _ = SetDlgItemTextW(hwnd, ID_INPUT, PCWSTR(initial.as_ptr()));
                    let _ = SendDlgItemMessageW(
                        hwnd,
                        ID_INPUT,
                        EM_SETLIMITTEXT,
                        WPARAM(INPUT_TEXT_CAPACITY - 1),
                        LPARAM(0),
                    );
                }
            }

            state.relayout(hwnd, None);
            if state.is_input() {
                // Select after the control has its final size, otherwise a
                // tiny template control leaves the text scrolled to its end.
                let _ = SendDlgItemMessageW(hwnd, ID_INPUT, EM_SETSEL, WPARAM(0), LPARAM(-1));
            }
            state.apply_dwm(hwnd);
            state.install_subclasses(hwnd);
            let _ = SendMessageW(
                hwnd,
                DM_SETDEFID,
                Some(WPARAM(ID_PRIMARY as usize)),
                Some(LPARAM(0)),
            );
            for icon_kind in [ICON_SMALL, ICON_BIG] {
                if let Some(icon) = transparent_icon() {
                    let _ = SendMessageW(
                        hwnd,
                        WM_SETICON,
                        Some(WPARAM(icon_kind as usize)),
                        Some(LPARAM(icon.0 as isize)),
                    );
                }
            }
            1
        }
        WM_COMMAND => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            let id = (wparam.0 & 0xFFFF) as i32;
            if id == ID_PRIMARY {
                state.collect_input(hwnd);
                state.outcome = Some(DialogResult::Primary);
                let _ = EndDialog(hwnd, ID_PRIMARY as isize);
                return 1;
            }
            if id == ID_SECONDARY {
                state.outcome = Some(if state.spec.secondary.is_some() {
                    DialogResult::Secondary
                } else {
                    DialogResult::Primary
                });
                let _ = EndDialog(hwnd, ID_SECONDARY as isize);
                return 1;
            }
            0
        }
        WM_CLOSE => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            state.outcome = Some(if state.spec.secondary.is_some() {
                DialogResult::Secondary
            } else {
                DialogResult::Primary
            });
            let _ = EndDialog(hwnd, 0);
            1
        }
        WM_DRAWITEM => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            let item = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if item.CtlID != ID_PRIMARY as u32 && item.CtlID != ID_SECONDARY as u32 {
                return 0;
            }
            draw_button(state, item);
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            let hdc = HDC(wparam.0 as *mut c_void);
            let control = HWND(lparam.0 as *mut c_void);
            let is_input = GetDlgItem(Some(hwnd), ID_INPUT)
                .map(|edit| edit == control)
                .unwrap_or(false);
            let (background, brush) = if is_input {
                (state.theme.field, state.field_brush)
            } else {
                (state.theme.bg, state.bg_brush)
            };
            let _ = SetTextColor(hdc, state.theme.text.colorref());
            let _ = SetBkColor(hdc, background.colorref());
            brush.map(|brush| brush.0 as isize).unwrap_or(0)
        }
        WM_PAINT => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            if let Some(brush) = state.bg_brush {
                let _ = FillRect(hdc, &client, brush);
            }
            if state.field_rect.is_some() {
                paint_field(state, hdc);
            }
            if state.icon_rect.is_some() {
                paint_icon(state, hdc);
            }
            let _ = EndPaint(hwnd, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_DPICHANGED => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            let dpi = (wparam.0 & 0xFFFF) as u32;
            if dpi == 0 {
                return 0;
            }
            let suggested = &*(lparam.0 as *const RECT);
            let mut old_fonts = std::mem::replace(&mut state.fonts, Fonts::create(dpi));
            state.dpi = dpi;
            state.fonts.apply(hwnd);
            old_fonts.destroy();
            state.relayout(hwnd, Some(*suggested));
            1
        }
        WM_DESTROY => {
            let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogState;
            if pointer.is_null() {
                return 0;
            }
            let state = &mut *pointer;
            state.remove_subclasses(hwnd);
            state.fonts.destroy();
            for brush in [state.bg_brush.take(), state.field_brush.take()]
                .into_iter()
                .flatten()
            {
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            0
        }
        _ => 0,
    }
}

unsafe extern "system" fn button_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    refdata: usize,
) -> LRESULT {
    let state = &mut *(refdata as *mut DialogState);
    let control_id = GetDlgCtrlID(hwnd);
    match message {
        WM_MOUSEMOVE => {
            if state.hover_id != control_id {
                state.hover_id = control_id;
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: u32::MAX,
                };
                let _ = TrackMouseEvent(&mut track);
            }
        }
        WM_MOUSELEAVE => {
            if state.hover_id == control_id {
                state.hover_id = 0;
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
            }
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
            if let Some(field) = state.field_rect {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                    Some(state.hwnd),
                    Some(&field),
                    false,
                );
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

unsafe extern "system" fn field_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    refdata: usize,
) -> LRESULT {
    if message == WM_SETFOCUS || message == WM_KILLFOCUS {
        let state = &mut *(refdata as *mut DialogState);
        if let Some(field) = state.field_rect {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                Some(state.hwnd),
                Some(&field),
                false,
            );
        }
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

unsafe fn draw_button(state: &DialogState, item: &DRAWITEMSTRUCT) {
    let id = item.CtlID as i32;
    let primary = id == ID_PRIMARY;
    let label = if primary {
        &state.spec.primary.label
    } else if let Some(secondary) = &state.spec.secondary {
        &secondary.label
    } else {
        return;
    };
    let theme = &state.theme;
    let hover = state.hover_id == id;
    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
    let focused = GetFocus() == item.hwndItem;
    let dpi = state.dpi;

    if let Some(brush) = state.bg_brush {
        let _ = FillRect(item.hDC, &item.rcItem, brush);
    }

    let mut rect = item.rcItem;
    rect.left += 1;
    rect.top += 1;
    rect.right -= 1;
    rect.bottom -= 1;
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let radius = scale(8, dpi) as f32;

    if primary {
        let fill = if pressed {
            theme.accent_pressed
        } else if hover {
            theme.accent_hover
        } else {
            theme.accent
        };
        fill_rounded_rect(item.hDC, &rect, radius, fill, None);
        if focused {
            let inset = scale(3, dpi);
            let mut ring = rect;
            ring.left += inset;
            ring.top += inset;
            ring.right -= inset;
            ring.bottom -= inset;
            stroke_rounded_rect(
                item.hDC,
                &ring,
                (radius - inset as f32).max(2.0),
                theme.on_accent,
                scale_f32(2.0, dpi),
            );
        }
    } else {
        let fill = if pressed {
            theme.button_pressed
        } else if hover {
            theme.button_hover
        } else {
            theme.button
        };
        let border = if focused { theme.accent } else { theme.border };
        let border_width = if focused {
            scale_f32(2.0, dpi)
        } else {
            scale_f32(1.0, dpi)
        };
        fill_rounded_rect(item.hDC, &rect, radius, fill, Some((border, border_width)));
    }

    if let Some(font) = state.fonts.button {
        let old = SelectObject(item.hDC, HGDIOBJ(font.0));
        let _ = SetBkMode(item.hDC, TRANSPARENT);
        let _ = SetTextColor(
            item.hDC,
            if primary { theme.on_accent } else { theme.text }.colorref(),
        );
        let mut text: Vec<u16> = label.encode_utf16().collect();
        let mut text_rect = item.rcItem;
        let _ = DrawTextW(
            item.hDC,
            &mut text,
            &mut text_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(item.hDC, old);
    }
}

unsafe fn paint_field(state: &DialogState, hdc: HDC) {
    let Some(rect) = state.field_rect else {
        return;
    };
    let focused = GetDlgItem(Some(state.hwnd), ID_INPUT)
        .map(|edit| GetFocus() == edit)
        .unwrap_or(false);
    let radius = scale(8, state.dpi) as f32;
    let stroke = if focused {
        (state.theme.accent, scale_f32(2.0, state.dpi))
    } else {
        (state.theme.border, scale_f32(1.0, state.dpi))
    };
    fill_rounded_rect(hdc, &rect, radius, state.theme.field, Some(stroke));
}

unsafe fn paint_icon(state: &DialogState, hdc: HDC) {
    let Some(rect) = state.icon_rect else {
        return;
    };
    let color = icon_color(state.spec.icon, &state.theme);
    let badge = color.mix(state.theme.bg, 0.16);
    fill_ellipse(hdc, &rect, badge);
    if let Some(font) = state.fonts.icon {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color.colorref());
        let mut glyph: Vec<u16> = icon_glyph(state.spec.icon).encode_utf16().collect();
        let mut text_rect = rect;
        let _ = DrawTextW(
            hdc,
            &mut glyph,
            &mut text_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old);
    }
}

unsafe fn measure_wrapped(
    hdc: HDC,
    font: Option<HFONT>,
    text: &str,
    width: i32,
    edit: bool,
) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let old = font.map(|font| SelectObject(hdc, HGDIOBJ(font.0)));
    let mut buffer: Vec<u16> = text.encode_utf16().collect();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width.max(1),
        bottom: 0,
    };
    let mut flags = DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX;
    if edit {
        flags |= DT_EDITCONTROL;
    }
    let height = DrawTextW(hdc, &mut buffer, &mut rect, flags);
    if let Some(old) = old {
        SelectObject(hdc, old);
    }
    height.max(0)
}

unsafe fn measure_button(hdc: HDC, font: Option<HFONT>, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let old = font.map(|font| SelectObject(hdc, HGDIOBJ(font.0)));
    let buffer: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &buffer, &mut size);
    if let Some(old) = old {
        SelectObject(hdc, old);
    }
    size.cx.max(0)
}

unsafe fn position_control(hwnd: HWND, id: i32, rect: &RECT) {
    if let Ok(control) = GetDlgItem(Some(hwnd), id) {
        let _ = SetWindowPos(
            control,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

unsafe fn center_window(hwnd: HWND) {
    let mut window = RECT::default();
    if GetWindowRect(hwnd, &mut window).is_err() {
        return;
    }
    let width = window.right - window.left;
    let height = window.bottom - window.top;
    let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
        return;
    }
    let x = info.rcWork.left + (info.rcWork.right - info.rcWork.left - width) / 2;
    let y = info.rcWork.top + (info.rcWork.bottom - info.rcWork.top - height) / 2;
    let _ = SetWindowPos(
        hwnd,
        None,
        x,
        y,
        0,
        0,
        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    );
}

// ---------------------------------------------------------------------------
// GDI+ drawing helpers
// ---------------------------------------------------------------------------

fn gdiplus_ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(|| unsafe {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let mut token = 0usize;
        GdiplusStartup(&mut token, &input, std::ptr::null_mut()).0 == 0
    })
}

unsafe fn with_graphics<R>(hdc: HDC, draw: impl FnOnce(*mut GpGraphics) -> R) -> Option<R> {
    if !gdiplus_ready() {
        return None;
    }
    let mut graphics: *mut GpGraphics = std::ptr::null_mut();
    if GdipCreateFromHDC(hdc, &mut graphics).0 != 0 || graphics.is_null() {
        return None;
    }
    let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
    let _ = GdipSetPixelOffsetMode(graphics, PixelOffsetModeHalf);
    let value = draw(graphics);
    let _ = GdipDeleteGraphics(graphics);
    Some(value)
}

unsafe fn create_round_rect_path(rect: &RECT, radius: f32) -> Option<*mut GpPath> {
    let x = rect.left as f32;
    let y = rect.top as f32;
    let width = (rect.right - rect.left) as f32;
    let height = (rect.bottom - rect.top) as f32;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let radius = radius.max(0.0).min(width / 2.0).min(height / 2.0);
    let mut path: *mut GpPath = std::ptr::null_mut();
    if GdipCreatePath(FillModeAlternate, &mut path).0 != 0 {
        return None;
    }
    GdipAddPathArc(path, x, y, radius * 2.0, radius * 2.0, 180.0, 90.0);
    GdipAddPathLine(path, x + radius, y, x + width - radius, y);
    GdipAddPathArc(
        path,
        x + width - radius * 2.0,
        y,
        radius * 2.0,
        radius * 2.0,
        270.0,
        90.0,
    );
    GdipAddPathLine(path, x + width, y + radius, x + width, y + height - radius);
    GdipAddPathArc(
        path,
        x + width - radius * 2.0,
        y + height - radius * 2.0,
        radius * 2.0,
        radius * 2.0,
        0.0,
        90.0,
    );
    GdipAddPathLine(path, x + width - radius, y + height, x + radius, y + height);
    GdipAddPathArc(
        path,
        x,
        y + height - radius * 2.0,
        radius * 2.0,
        radius * 2.0,
        90.0,
        90.0,
    );
    GdipAddPathLine(path, x, y + height - radius, x, y + radius);
    let _ = GdipClosePathFigure(path);
    Some(path)
}

unsafe fn fill_rounded_rect(
    hdc: HDC,
    rect: &RECT,
    radius: f32,
    fill: Rgb,
    stroke: Option<(Rgb, f32)>,
) {
    let _ = with_graphics(hdc, |graphics| unsafe {
        let Some(path) = create_round_rect_path(rect, radius) else {
            return;
        };
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(fill.argb(), &mut brush).0 == 0 && !brush.is_null() {
            let _ = GdipFillPath(graphics, brush as *mut GpBrush, path);
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
        if let Some((color, width)) = stroke {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(color.argb(), width, UnitPixel, &mut pen).0 == 0 && !pen.is_null() {
                let _ = GdipDrawPath(graphics, pen, path);
                let _ = GdipDeletePen(pen);
            }
        }
        let _ = GdipDeletePath(path);
    });
}

unsafe fn stroke_rounded_rect(hdc: HDC, rect: &RECT, radius: f32, color: Rgb, width: f32) {
    let _ = with_graphics(hdc, |graphics| unsafe {
        let Some(path) = create_round_rect_path(rect, radius) else {
            return;
        };
        let mut pen: *mut GpPen = std::ptr::null_mut();
        if GdipCreatePen1(color.argb(), width, UnitPixel, &mut pen).0 == 0 && !pen.is_null() {
            let _ = GdipDrawPath(graphics, pen, path);
            let _ = GdipDeletePen(pen);
        }
        let _ = GdipDeletePath(path);
    });
}

unsafe fn fill_ellipse(hdc: HDC, rect: &RECT, color: Rgb) {
    let _ = with_graphics(hdc, |graphics| unsafe {
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(color.argb(), &mut brush).0 == 0 && !brush.is_null() {
            let width = (rect.right - rect.left) as f32;
            let height = (rect.bottom - rect.top) as f32;
            let _ = GdipFillEllipse(
                graphics,
                brush as *mut GpBrush,
                rect.left as f32,
                rect.top as f32,
                width,
                height,
            );
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
    });
}

// ---------------------------------------------------------------------------
// Dialog template
// ---------------------------------------------------------------------------

fn build_template(spec: &DialogSpec) -> Vec<u32> {
    let is_input = matches!(spec.content, Content::Input { .. });
    let mut count = 2; // primary button + main content control (body or prompt)
    if is_input {
        count += 1; // input edit next to the prompt
    }
    if spec.secondary.is_some() {
        count += 1;
    }

    let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN).0
        | (DS_SETFONT | DS_SETFOREGROUND) as u32;
    let mut bytes = Vec::with_capacity(1024);
    push_u32(&mut bytes, style);
    push_u32(&mut bytes, WS_EX_TOPMOST.0);
    push_u16(&mut bytes, count);
    push_i16(&mut bytes, 0);
    push_i16(&mut bytes, 0);
    push_i16(&mut bytes, 300);
    push_i16(&mut bytes, 120);
    push_u16(&mut bytes, 0); // no menu
    push_u16(&mut bytes, 0); // default dialog class
    let title = if spec.title.trim().is_empty() {
        "QuickTools"
    } else {
        spec.title.as_str()
    };
    push_wstring(&mut bytes, title);
    push_u16(&mut bytes, 9); // 9pt
    push_wstring(&mut bytes, "Segoe UI");
    align4(&mut bytes);

    let button_style = (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_OWNERDRAW as u32;

    match &spec.content {
        Content::Message(_) => {
            let body_style = (WS_CHILD | WS_VISIBLE).0
                | ES_LEFT as u32
                | ES_MULTILINE as u32
                | ES_READONLY as u32
                | ES_AUTOVSCROLL as u32
                | WS_VSCROLL.0;
            write_item(
                &mut bytes,
                body_style,
                0,
                7,
                7,
                10,
                10,
                ID_BODY as u16,
                DLG_CLASS_EDIT,
                "",
            );
        }
        Content::Input {
            prompt,
            multiline,
            password,
            ..
        } => {
            let prompt_style = (WS_CHILD | WS_VISIBLE).0 | SS_LEFT.0 | SS_NOPREFIX.0;
            write_item(
                &mut bytes,
                prompt_style,
                0,
                7,
                7,
                10,
                10,
                ID_PROMPT as u16,
                DLG_CLASS_STATIC,
                prompt,
            );

            let mut edit_style =
                (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | ES_LEFT as u32 | ES_AUTOHSCROLL as u32;
            if *multiline {
                edit_style |= ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_WANTRETURN as u32
                    | WS_VSCROLL.0;
            }
            if *password {
                edit_style |= ES_PASSWORD as u32;
            }
            write_item(
                &mut bytes,
                edit_style,
                0,
                7,
                7,
                10,
                10,
                ID_INPUT as u16,
                DLG_CLASS_EDIT,
                "",
            );
        }
    }

    write_item(
        &mut bytes,
        button_style,
        0,
        7,
        7,
        10,
        10,
        ID_PRIMARY as u16,
        DLG_CLASS_BUTTON,
        &spec.primary.label,
    );
    if let Some(secondary) = &spec.secondary {
        write_item(
            &mut bytes,
            button_style,
            0,
            7,
            7,
            10,
            10,
            ID_SECONDARY as u16,
            DLG_CLASS_BUTTON,
            &secondary.label,
        );
    }

    let mut template = vec![0u32; bytes.len().div_ceil(4)];
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            template.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }
    template
}

#[allow(clippy::too_many_arguments)]
fn write_item(
    bytes: &mut Vec<u8>,
    style: u32,
    ex_style: u32,
    x: i16,
    y: i16,
    cx: i16,
    cy: i16,
    id: u16,
    class: u16,
    title: &str,
) {
    align4(bytes);
    push_u32(bytes, style);
    push_u32(bytes, ex_style);
    push_i16(bytes, x);
    push_i16(bytes, y);
    push_i16(bytes, cx);
    push_i16(bytes, cy);
    push_u16(bytes, id);
    push_u16(bytes, 0xFFFF);
    push_u16(bytes, class);
    push_wstring(bytes, title);
    push_u16(bytes, 0); // no creation data
}

fn push_u16(bytes: &mut Vec<u8>, value: u16) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_i16(bytes: &mut Vec<u8>, value: i16) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_wstring(bytes: &mut Vec<u8>, text: &str) {
    for unit in text.encode_utf16() {
        push_u16(bytes, unit);
    }
    push_u16(bytes, 0);
}

fn align4(bytes: &mut Vec<u8>) {
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_newlines;

    #[test]
    fn normalizes_line_endings_to_crlf() {
        assert_eq!(normalize_newlines("a\nb"), "a\r\nb");
        assert_eq!(normalize_newlines("a\rb"), "a\r\nb");
        assert_eq!(normalize_newlines("a\r\nb"), "a\r\nb");
        assert_eq!(normalize_newlines("a\r\n\nb"), "a\r\n\r\nb");
        assert_eq!(normalize_newlines("a\r\r\nb"), "a\r\n\r\nb");
        assert_eq!(normalize_newlines(""), "");
        assert_eq!(normalize_newlines("中文\n行"), "中文\r\n行");
    }
}
