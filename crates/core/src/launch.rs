use crate::config::{Action, CommandSpec, Invocation};
use crate::host::Host;
use crate::{log, platform};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_ROUTINE_FLAGS, RRF_NOEXPAND,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub(crate) fn search_path(name: &str) -> Option<String> {
    let path = Path::new(name);
    if path.is_absolute() || path.components().count() > 1 {
        return path.is_file().then(|| path.to_string_lossy().into_owned());
    }

    let mut names = vec![name.to_string()];
    if path.extension().is_none() {
        names.push(format!("{name}.exe"));
    }

    // Search PATH explicitly. `SearchPathW` with a null path relies on the
    // process search path and misses normal user PATH entries in packaged
    // processes, which made `hasProgram("git")` and relative icons fail.
    if let Some(paths) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&paths) {
            if directory.as_os_str().is_empty() {
                continue;
            }
            for name in &names {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }

    for name in &names {
        if let Some(path) = app_path(name) {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

fn app_path(name: &str) -> Option<PathBuf> {
    const APP_PATHS: [&str; 2] = [
        r"Software\Microsoft\Windows\CurrentVersion\App Paths",
        r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths",
    ];
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for base in APP_PATHS {
            let key = format!(r"{base}\{name}");
            if let Some(path) = read_app_path(root, &key) {
                return Some(path);
            }
        }
    }
    None
}

fn read_app_path(root: HKEY, key: &str) -> Option<PathBuf> {
    let key_w = wide(key);
    let flags = REG_ROUTINE_FLAGS(RRF_RT_REG_SZ.0 | RRF_RT_REG_EXPAND_SZ.0 | RRF_NOEXPAND.0);
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key_w.as_ptr()),
            PCWSTR::null(),
            flags,
            None,
            None,
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS || size < 2 {
        return None;
    }
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    let mut buffer_size = size;
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(key_w.as_ptr()),
            PCWSTR::null(),
            flags,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut buffer_size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let length = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..length]);
    let text = text.trim().trim_matches('"');
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(platform::expand_env(text));
    path.is_file().then_some(path)
}

pub(crate) fn resolve_executable(executable: &str) -> String {
    let path = Path::new(executable);
    if path.is_absolute() || path.components().count() > 1 {
        return executable.to_string();
    }

    if let Some(found) = search_path(executable) {
        return found;
    }

    // Windows Terminal is often installed as an execution alias that some
    // SearchPathW calls miss; fall back to its well-known location.
    if executable.eq_ignore_ascii_case("wt.exe") {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let candidate = PathBuf::from(local)
                .join("Microsoft")
                .join("WindowsApps")
                .join("wt.exe");
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }

    executable.to_string()
}

/// Quotes one argument using the same rules as the MSVC runtime /
/// `CommandLineToArgvW`: wrap in quotes if needed and double trailing
/// backslashes that precede the closing quote.
pub fn quote_arg(argument: &str) -> String {
    if !argument.is_empty()
        && !argument
            .chars()
            .any(|ch| ch == ' ' || ch == '\t' || ch == '"' || ch == '\n' || ch == '\x0B')
    {
        return argument.to_string();
    }

    let mut output = String::with_capacity(argument.len() + 2);
    output.push('"');
    let mut backslashes = 0usize;
    for ch in argument.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                output.push_str(&"\\".repeat(backslashes * 2 + 1));
                output.push('"');
                backslashes = 0;
            }
            _ => {
                output.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                output.push(ch);
            }
        }
    }
    output.push_str(&"\\".repeat(backslashes * 2));
    output.push('"');
    output
}

pub(crate) fn substitute(template: &str, base: &Path, selected: &[PathBuf]) -> String {
    let invocation = Invocation {
        scope: crate::config::Scope::Background,
        base_dir: Some(base.to_path_buf()),
        selected: selected.to_vec(),
    };
    crate::template::render(template, &invocation)
}

/// Expands `{files}` into one argument per selected path. When the token is
/// embedded in a larger argument, the paths are joined with spaces.
fn expand_arguments(arguments: &[String], base: &Path, selected: &[PathBuf]) -> Vec<String> {
    let mut expanded = Vec::new();
    for argument in arguments {
        if argument == "{files}" {
            expanded.extend(selected.iter().map(|path| format!("{}", path.display())));
        } else {
            expanded.push(substitute(argument, base, selected));
        }
    }
    expanded
}

/// Shared execution state for one invocation.
///
/// `host` is only used by UI actions. It is `Rc` because the Explorer host
/// holds COM interfaces that are used on the menu thread.
#[derive(Clone)]
pub struct ExecutionContext {
    pub dry_run: bool,
    pub host: Rc<dyn Host>,
    /// Extra script parameters supplied by the CLI. They override values from
    /// `action.params` for the current invocation only.
    pub params: std::collections::BTreeMap<String, serde_json::Value>,
}

impl ExecutionContext {
    pub fn new(dry_run: bool, host: Rc<dyn Host>) -> Self {
        Self {
            dry_run,
            host,
            params: std::collections::BTreeMap::new(),
        }
    }

    pub fn with_params(
        mut self,
        params: std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Self {
        self.params = params;
        self
    }
}

pub(crate) fn create_new_folder(base: &Path, name: &str, dry_run: bool) -> Result<PathBuf, String> {
    if !base.is_dir() {
        return Err(format!("目标不是文件夹：{}", base.display()));
    }

    let name = name.trim();
    let name = if name.is_empty() {
        "新建文件夹"
    } else {
        name
    };

    let mut index = 1u32;
    loop {
        let candidate_name = if index == 1 {
            name.to_string()
        } else {
            format!("{name} ({index})")
        };
        let candidate = base.join(&candidate_name);
        if dry_run {
            log::info(&format!("[dry-run] 新建文件夹：{}", candidate.display()));
            return Ok(candidate);
        }
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                log::info(&format!("已创建文件夹：{}", candidate.display()));
                platform::notify_new_directory(&candidate);
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                index += 1;
                if index > 1000 {
                    return Err("无法生成不重名的新文件夹名称".to_string());
                }
            }
            Err(error) => {
                return Err(format!(
                    "创建文件夹失败：{}（{error}）",
                    candidate.display()
                ));
            }
        }
    }
}

pub(crate) fn run_program(
    executable: &str,
    arguments: &[String],
    elevated: bool,
    base: &Path,
    selected: &[PathBuf],
    dry_run: bool,
) -> Result<(), String> {
    let resolved = resolve_executable(executable);
    let expanded_arguments = expand_arguments(arguments, base, selected);
    let parameters = expanded_arguments
        .iter()
        .map(|argument| quote_arg(argument))
        .collect::<Vec<_>>()
        .join(" ");
    let verb = if elevated { "runas" } else { "open" };

    if dry_run {
        log::info(&format!(
            "[dry-run] ShellExecuteEx verb={verb} file={resolved} parameters={parameters} directory={}",
            base.display()
        ));
        return Ok(());
    }

    let verb_w = wide(verb);
    let file_w = wide(&resolved);
    let parameters_w = wide(&parameters);
    let directory_w = wide_path(base);

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: HWND::default(),
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(parameters_w.as_ptr()),
        lpDirectory: PCWSTR(directory_w.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|error| format!("启动 {resolved} 失败（可能取消了 UAC）：{error}"))?;

    log::info(&format!(
        "已启动：{resolved} {parameters}（工作目录 {}，elevated={elevated}）",
        base.display()
    ));
    Ok(())
}

/// Runs one configured command for the given invocation.
pub fn execute(
    spec: &CommandSpec,
    invocation: &Invocation,
    context: &ExecutionContext,
) -> Result<(), String> {
    log::info(&format!(
        "执行命令 id={} title={} scope={:?} base={:?} selected={:?}",
        spec.id, spec.title, invocation.scope, invocation.base_dir, invocation.selected
    ));

    match &spec.action {
        Action::Run {
            executable,
            arguments,
            elevated,
            error_ui,
        } => {
            let base = invocation
                .base_dir
                .as_ref()
                .ok_or_else(|| "无法确定当前文件夹".to_string())?;
            if !base.is_dir() {
                return Err(format!("目标不是文件夹：{}", base.display()));
            }
            let result = run_program(
                executable,
                arguments,
                *elevated,
                base,
                &invocation.selected,
                context.dry_run,
            );
            if let Err(error) = &result {
                if *error_ui == crate::config::ErrorUi::Dialog && !context.dry_run {
                    platform::message_box(
                        &format!("命令 {} 启动失败：\n\n{error}", spec.title),
                        "QuickTools",
                        platform::MessageKind::Error,
                    );
                }
            }
            result
        }
        Action::Script(script) => crate::script::run(script, invocation, context),
    }
}

/// Resolves an executable name using PATH and App Paths, also exposed for the
/// launcher's diagnostic mode and for icon resolution.
pub fn which(executable: &str) -> Option<String> {
    search_path(executable)
}

#[cfg(test)]
mod tests {
    use super::{create_new_folder, quote_arg, search_path, substitute};
    use std::path::{Path, PathBuf};

    #[test]
    fn creates_unique_new_folders() {
        let base = std::env::temp_dir().join(format!("QuickToolsTest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test folder");

        let first = create_new_folder(&base, "新建文件夹", false).expect("first folder");
        let second = create_new_folder(&base, "新建文件夹", false).expect("second folder");
        assert_eq!(first.file_name().unwrap(), "新建文件夹");
        assert_eq!(second.file_name().unwrap(), "新建文件夹 (2)");
        assert!(first.is_dir());
        assert!(second.is_dir());

        std::fs::remove_dir_all(&base).expect("clean up test folder");
    }

    #[test]
    fn creates_unique_named_folders() {
        let base = std::env::temp_dir().join(format!("QuickToolsTestNamed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test folder");

        let first = create_new_folder(&base, "Project", false).expect("first folder");
        let second = create_new_folder(&base, "Project", false).expect("second folder");
        assert_eq!(first.file_name().unwrap(), "Project");
        assert_eq!(second.file_name().unwrap(), "Project (2)");

        std::fs::remove_dir_all(&base).expect("clean up test folder");
    }

    #[test]
    fn dry_run_does_not_create() {
        let base = std::env::temp_dir().join(format!("QuickToolsTestDry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create test folder");

        let path = create_new_folder(&base, "Nope", true).expect("dry run");
        assert!(!path.exists());
        assert_eq!(path.parent(), Some(Path::new(&base)));

        std::fs::remove_dir_all(&base).expect("clean up test folder");
    }

    #[test]
    fn substitutes_base_and_selected_file() {
        let base = Path::new(r"D:\work");
        let selected = vec![PathBuf::from(r"D:\work\a b.ps1")];
        assert_eq!(
            substitute("-File {file}", base, &selected),
            r"-File D:\work\a b.ps1"
        );
        assert_eq!(
            substitute("{fileName}|{path}|{name}|{parent}", base, &selected),
            r"a b.ps1|D:\work|work|D:\"
        );
    }

    #[test]
    fn finds_programs_through_path() {
        let with_extension = search_path("cmd.exe").expect("cmd.exe on PATH");
        assert!(Path::new(&with_extension).is_file());
        assert!(with_extension.to_ascii_lowercase().ends_with("cmd.exe"));

        let without_extension = search_path("cmd").expect("cmd on PATH");
        assert!(Path::new(&without_extension).is_file());
        assert!(without_extension.to_ascii_lowercase().ends_with("cmd.exe"));
    }

    #[test]
    fn leaves_simple_arguments_alone() {
        assert_eq!(quote_arg("claude"), "claude");
        assert_eq!(quote_arg("-NoExit"), "-NoExit");
    }

    #[test]
    fn quotes_spaces() {
        assert_eq!(quote_arg(r"D:\workspace\a b"), r#""D:\workspace\a b""#);
    }

    #[test]
    fn leaves_unquoted_trailing_backslash_alone() {
        assert_eq!(quote_arg(r"D:\"), r"D:\");
    }

    #[test]
    fn doubles_trailing_backslashes_before_closing_quote() {
        assert_eq!(quote_arg(r"D:\My Folder\"), r#""D:\My Folder\\""#);
    }

    #[test]
    fn escapes_embedded_quotes() {
        assert_eq!(quote_arg("a\"b"), r#""a\"b""#);
    }

    #[test]
    fn quotes_empty_arguments() {
        assert_eq!(quote_arg(""), r#""""#);
    }
}
