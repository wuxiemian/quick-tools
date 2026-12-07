//! Diagnostic/test launcher for QuickTools.
//!
//! The packaged shell extension never starts this executable; it exists so the
//! command registry and actions can be tested without opening Explorer, and so
//! the MSIX package has a full-trust application entry point.

use quicktools_core::config::{Action, Scope};
use quicktools_core::{
    config_dir, ensure_config_file, load_config, CommandSpec, ExecutionContext, HeadlessHost,
    Invocation, ShellRequest,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn usage() {
    println!(
        "QuickTools 命令行测试工具\n\
         \n\
         用法：\n\
         QuickToolsLauncher --list [--json]\n\
         QuickToolsLauncher --check-config [--check-icons]\n\
         QuickToolsLauncher --check-icons\n\
         QuickToolsLauncher --init-config\n\
         QuickToolsLauncher --open-config\n\
         QuickToolsLauncher --open-log\n\
         QuickToolsLauncher --version\n\
         QuickToolsLauncher --command <id> [--path <目录>] [--scope directory|background|drive|file|multiple] [--param key=value]... [--dry-run]\n\
         QuickToolsLauncher --shell-invoke <请求文件>（内部使用）\n\
         \n\
         全局选项：--config <文件> 使用指定的配置文件\n\
         \n\
         示例：\n\
         QuickToolsLauncher --list\n\
         QuickToolsLauncher --check-config --check-icons\n\
         QuickToolsLauncher --command new-folder --path D:\\workspace --dry-run\n\
         QuickToolsLauncher --command claude --path D:\\workspace --dry-run"
    );
}

fn scope_for_path(path: &Path) -> Scope {
    if path.is_file() {
        Scope::File
    } else if path.parent().is_none() {
        Scope::Drive
    } else {
        Scope::Directory
    }
}

fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Directory => "directory",
        Scope::Background => "background",
        Scope::Drive => "drive",
        Scope::File => "file",
        Scope::Multiple => "multiple",
    }
}

fn error_ui_name(error_ui: quicktools_core::ErrorUi) -> &'static str {
    match error_ui {
        quicktools_core::ErrorUi::Log => "log",
        quicktools_core::ErrorUi::Dialog => "dialog",
    }
}

fn action_json(command: &CommandSpec) -> serde_json::Value {
    match &command.action {
        Action::Run {
            executable,
            arguments,
            elevated,
            error_ui,
        } => json!({
            "type": "run",
            "executable": executable,
            "arguments": arguments,
            "elevated": elevated,
            "errorUi": error_ui_name(*error_ui),
        }),
        Action::Script(script) => json!({
            "type": "script",
            "mode": script.mode.as_str(),
            "timeoutMs": script.timeout_ms,
            "origin": script.origin,
            "errorUi": error_ui_name(script.error_ui),
            "params": script.params,
        }),
    }
}

fn check_icon(icon: &str) -> Result<(), String> {
    let raw = icon.trim();
    if raw.is_empty() {
        return Ok(());
    }
    let file = match raw.rsplit_once(',') {
        Some((file, index)) if index.trim().parse::<i32>().is_ok() => file.trim(),
        _ => raw,
    };
    let path = Path::new(file);
    if path.is_absolute() || path.components().count() > 1 {
        return if path.is_file() {
            Ok(())
        } else {
            Err(format!("图标文件不存在：{}", path.display()))
        };
    }
    if quicktools_core::launch::which(file).is_some() {
        return Ok(());
    }
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"))
    {
        // System DLLs such as shell32.dll are resolved by the shell from the
        // system directory, not from PATH.
        return Ok(());
    }
    Err(format!("无法解析图标来源：{file}（将显示默认图标）"))
}

fn open_with_shell(path: &Path) -> Result<(), String> {
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法打开 {}：{error}", path.display()))
}

/// Executes a command request written by the Explorer shell extension.
///
/// The extension uses this mode for run actions and background scripts because
/// the packaged COM surrogate that hosts it is torn down a few seconds after
/// `Invoke` returns. This process owns its own lifetime, so the command and its
/// windows can run as long as needed.
fn execute_shell_request(
    path: &Path,
    config: &quicktools_core::LoadedConfig,
) -> Result<(), String> {
    let payload = std::fs::read(path)
        .map_err(|error| format!("无法读取命令请求 {}：{error}", path.display()))?;
    let _ = std::fs::remove_file(path);
    let request: ShellRequest =
        serde_json::from_slice(&payload).map_err(|error| format!("命令请求格式无效：{error}"))?;
    let invocation = request
        .invocation()
        .ok_or_else(|| format!("无法识别作用域：{}", request.scope))?;
    let spec = config
        .commands
        .iter()
        .find(|command| command.id == request.command_id)
        .cloned()
        .ok_or_else(|| format!("找不到命令：{}", request.command_id))?;
    if !spec.matches(&invocation) {
        return Err(format!(
            "命令 {} 不适用于当前路径/作用域 {:?}（scopes：{:?}，extensions：{:?}）",
            spec.id, invocation.scope, spec.scopes, spec.extensions
        ));
    }
    let context = ExecutionContext::new(false, Rc::new(HeadlessHost));
    let result = quicktools_core::execute(&spec, &invocation, &context);
    // `ui.toast` and asynchronous stdin writers run on detached threads owned by
    // this process. Keep it alive until they finish (35s covers the maximum
    // toast duration of 30s), otherwise they are torn down with the process as
    // soon as the script returns.
    quicktools_core::script::wait_for_detached_workers(std::time::Duration::from_secs(35));
    result
}

fn main() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let _ = windows::Win32::System::Console::SetConsoleOutputCP(65001);
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }

    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.is_empty() || args.iter().any(|argument| argument == "--help") {
        usage();
        return;
    }

    let mut dry_run = false;
    let mut list = false;
    let mut check = false;
    let mut init = false;
    let mut check_icons = false;
    let mut open_config = false;
    let mut open_log = false;
    let mut as_json = false;
    let mut command_id: Option<String> = None;
    let mut path: Option<PathBuf> = None;
    let mut scope: Option<Scope> = None;
    let mut shell_invoke: Option<PathBuf> = None;
    let mut params: BTreeMap<String, serde_json::Value> = BTreeMap::new();

    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        match argument.as_str() {
            "--dry-run" => dry_run = true,
            "--list" => list = true,
            "--check-config" => check = true,
            "--check-icons" => check_icons = true,
            "--init-config" => init = true,
            "--open-config" => open_config = true,
            "--open-log" => open_log = true,
            "--json" => as_json = true,
            "--version" => {
                println!("QuickToolsLauncher {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--config" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("--config 缺少文件路径");
                    std::process::exit(2);
                };
                std::env::set_var("QUICKTOOLS_CONFIG_FILE", value);
            }
            "--param" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("--param 缺少 key=value");
                    std::process::exit(2);
                };
                let Some((key, value)) = value.split_once('=') else {
                    eprintln!("--param 必须使用 key=value 格式：{value}");
                    std::process::exit(2);
                };
                if key.trim().is_empty() {
                    eprintln!("--param 的键不能为空");
                    std::process::exit(2);
                }
                params.insert(
                    key.trim().to_owned(),
                    serde_json::Value::String(value.to_owned()),
                );
            }
            "--command" => {
                index += 1;
                command_id = args.get(index).cloned();
            }
            "--shell-invoke" => {
                index += 1;
                shell_invoke = args.get(index).map(PathBuf::from);
            }
            "--path" => {
                index += 1;
                path = args.get(index).map(PathBuf::from);
            }
            "--scope" => {
                index += 1;
                scope = args.get(index).and_then(|value| Scope::parse(value));
                if scope.is_none() {
                    eprintln!("无法识别 --scope 参数");
                    std::process::exit(2);
                }
            }
            other => {
                eprintln!("无法识别的参数：{other}");
                usage();
                std::process::exit(2);
            }
        }
        index += 1;
    }

    if open_config {
        let path = ensure_config_file();
        if let Err(error) = open_with_shell(&path) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if open_log {
        let path = config_dir().join("logs").join("shell.log");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            eprintln!("无法创建日志文件：{error}");
            std::process::exit(1);
        }
        if let Err(error) = open_with_shell(&path) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if init {
        let path = ensure_config_file();
        println!("命令配置：{}", path.display());
        return;
    }

    let config = load_config();
    for warning in &config.warnings {
        eprintln!("[警告] {warning}");
    }

    if let Some(request_path) = shell_invoke {
        if let Err(error) = execute_shell_request(&request_path, &config) {
            quicktools_core::log::error(&format!("命令执行失败：{error}"));
            eprintln!("命令执行失败：{error}");
            std::process::exit(1);
        }
        return;
    }

    let mut failed = false;

    if check_icons {
        for command in &config.commands {
            match check_icon(&command.icon) {
                Ok(()) => println!("[图标] {}  {}", command.id, command.icon),
                Err(error) => {
                    failed = true;
                    eprintln!("[图标缺失] {}：{error}", command.id);
                }
            }
        }
        if !list && !check {
            if failed {
                std::process::exit(1);
            }
            return;
        }
    }

    if check {
        failed |= config.warnings.iter().any(|warning| {
            warning.starts_with("解析命令配置失败") || warning.starts_with("读取命令配置失败")
        });
        for command in &config.commands {
            if let Action::Script(script) = &command.action {
                match quicktools_core::script::validate_script(script) {
                    Ok(()) => println!(
                        "[OK] {}  {}（{}）",
                        command.id, command.title, script.origin
                    ),
                    Err(error) => {
                        failed = true;
                        eprintln!("[错误] {}：{error}", command.id);
                    }
                }
            }
            if !command.requirements.is_empty() && !command.requirements.satisfied() {
                println!(
                    "[提示] {} 的运行条件当前不满足，菜单中会隐藏该命令",
                    command.id
                );
            }
        }
        println!(
            "配置检查完成：configVersion={}，共 {} 条命令",
            config.config_version,
            config.commands.len()
        );
        if failed {
            std::process::exit(1);
        }
        return;
    }

    if list {
        if as_json {
            let commands: Vec<serde_json::Value> = config
                .commands
                .iter()
                .map(|command| {
                    json!({
                        "id": command.id,
                        "title": command.title,
                        "description": command.description,
                        "icon": command.icon,
                        "scopes": command.scopes.iter().map(|scope| scope_name(*scope)).collect::<Vec<_>>(),
                        "extensions": command.extensions,
                        "order": command.order,
                        "requirements": {
                            "programs": command.requirements.programs,
                            "environment": command.requirements.environment,
                            "paths": command.requirements.paths,
                            "shellVerbs": command.requirements.shell_verbs,
                            "any": command.requirements.any.iter().map(|group| json!({
                                "programs": group.programs,
                                "environment": group.environment,
                                "paths": group.paths,
                                "shellVerbs": group.shell_verbs,
                            })).collect::<Vec<_>>(),
                        },
                        "action": action_json(command),
                    })
                })
                .collect();
            let output = json!({
                "configVersion": config.config_version,
                "menuTitle": config.menu_title,
                "path": config.path,
                "warnings": config.warnings,
                "commands": commands,
            });
            match serde_json::to_string_pretty(&output) {
                Ok(text) => println!("{text}"),
                Err(error) => {
                    eprintln!("生成 JSON 失败：{error}");
                    std::process::exit(1);
                }
            }
        } else {
            println!(
                "菜单标题：{}（configVersion {}）",
                config.menu_title, config.config_version
            );
            println!("配置文件：{}", config.path.display());
            for command in &config.commands {
                let action = match &command.action {
                    Action::Run {
                        executable,
                        arguments,
                        elevated,
                        ..
                    } => format!(
                        "run {} {} elevated={elevated}",
                        executable,
                        arguments.join(" ")
                    ),
                    Action::Script(script) => format!(
                        "script mode={} timeoutMs={} origin={}",
                        script.mode.as_str(),
                        script.timeout_ms,
                        script.origin
                    ),
                };
                let extensions = if command.extensions.is_empty() {
                    String::new()
                } else {
                    format!(" extensions={}", command.extensions.join(","))
                };
                println!(
                    "  {:<16} {:<24} order={:<4} icon={:<20} scopes={:?}{}\n      {}",
                    command.id,
                    command.title,
                    command.order,
                    command.icon,
                    command.scopes,
                    extensions,
                    action
                );
            }
        }
        return;
    }

    let Some(command_id) = command_id else {
        usage();
        std::process::exit(2);
    };

    let spec = config
        .commands
        .iter()
        .find(|command| command.id == command_id)
        .cloned();
    let Some(spec) = spec else {
        eprintln!("找不到命令：{command_id}");
        std::process::exit(1);
    };

    let base = path.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let scope = scope.unwrap_or_else(|| scope_for_path(&base));
    let base_dir = if scope == Scope::File {
        base.parent().map(Path::to_path_buf)
    } else {
        Some(base.clone())
    };
    let invocation = Invocation {
        scope,
        base_dir,
        selected: vec![base.clone()],
    };

    if !spec.matches(&invocation) {
        eprintln!(
            "命令 {} 不适用于当前路径/作用域 {:?}（scopes：{:?}，extensions：{:?}）",
            spec.id, scope, spec.scopes, spec.extensions
        );
        std::process::exit(1);
    }

    let context = ExecutionContext::new(dry_run, Rc::new(HeadlessHost)).with_params(params);
    match quicktools_core::execute(&spec, &invocation, &context) {
        Ok(()) => {
            if dry_run {
                println!("[dry-run] 命令 {} 通过检查", spec.id);
            } else {
                println!("命令 {} 已执行", spec.id);
            }
        }
        Err(error) => {
            eprintln!("命令 {} 执行失败：{error}", spec.id);
            std::process::exit(1);
        }
    }
}
