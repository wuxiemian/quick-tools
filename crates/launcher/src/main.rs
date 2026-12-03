//! Diagnostic/test launcher for QuickTools.
//!
//! The packaged shell extension never starts this executable; it exists so the
//! command registry and actions can be tested without opening Explorer, and so
//! the MSIX package has a full-trust application entry point.

use quicktools_core::config::{Action, Scope};
use quicktools_core::{
    ensure_config_file, load_config, ExecutionContext, HeadlessHost, Invocation,
};
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn usage() {
    println!(
        "QuickTools 命令行测试工具\n\
         \n\
         用法：\n\
         QuickToolsLauncher --list\n\
         QuickToolsLauncher --check-config\n\
         QuickToolsLauncher --init-config\n\
         QuickToolsLauncher --command <id> [--path <目录>] [--scope directory|background|drive|file|multiple] [--dry-run]\n\
         \n\
         示例：\n\
         QuickToolsLauncher --list\n\
         QuickToolsLauncher --check-config\n\
         QuickToolsLauncher --command new-folder --path D:\\workspace --dry-run\n\
         QuickToolsLauncher --command claude --path D:\\workspace --dry-run\n\
         QuickToolsLauncher --command terminal-admin --path D:\\workspace --dry-run"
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
    let mut command_id: Option<String> = None;
    let mut path: Option<PathBuf> = None;
    let mut scope: Option<Scope> = None;

    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        match argument.as_str() {
            "--dry-run" => dry_run = true,
            "--list" => list = true,
            "--check-config" => check = true,
            "--init-config" => init = true,
            "--command" => {
                index += 1;
                command_id = args.get(index).cloned();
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

    if init {
        let path = ensure_config_file();
        println!("命令配置：{}", path.display());
        return;
    }

    let config = load_config();
    for warning in &config.warnings {
        eprintln!("[警告] {warning}");
    }

    if check {
        let mut failed = config.warnings.iter().any(|warning| {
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

    let context = ExecutionContext::new(dry_run, Rc::new(HeadlessHost));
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
