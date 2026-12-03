use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_CONFIG: &str = include_str!("../../../packaging/default-commands.json");
const DEFAULT_MENU_TITLE: &str = "快捷工具";
const CURRENT_CONFIG_VERSION: u32 = 2;
const MAX_SCRIPT_BYTES: usize = 256 * 1024;

/// Where a command can appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Directory,
    Background,
    Drive,
    File,
    Multiple,
}

impl Scope {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "directory" | "dir" => Some(Self::Directory),
            "background" | "folder-background" => Some(Self::Background),
            "drive" => Some(Self::Drive),
            "file" => Some(Self::File),
            "multiple" | "multi" => Some(Self::Multiple),
            _ => None,
        }
    }

    fn default_scopes() -> Vec<Self> {
        vec![Self::Directory, Self::Background, Self::Drive]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptMode {
    /// Runs on the Explorer menu thread. UI operations are allowed, including
    /// entering inline rename mode. Keep this mode short.
    Inline,
    /// Runs on a worker thread. Use this for slow work (`proc.runSync`,
    /// downloads, builds). Inline rename is not available.
    Background,
}

impl ScriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Background => "background",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inline" | "sync" => Some(Self::Inline),
            "background" | "async" => Some(Self::Background),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorUi {
    Log,
    Dialog,
}

impl ErrorUi {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "log" | "none" => Some(Self::Log),
            "dialog" | "alert" => Some(Self::Dialog),
            _ => None,
        }
    }
}

/// A Rhai script configured in `commands.json`.
#[derive(Clone, Debug)]
pub struct ScriptSpec {
    /// Script source. Files are read while loading the config, so editing a
    /// script takes effect the next time the menu is opened.
    pub source: String,
    /// Human-readable origin used in logs (inline source or a file path).
    pub origin: String,
    pub mode: ScriptMode,
    /// Wall-clock limit. `0` means no wall-clock limit (background only);
    /// Rhai's operation limits still apply.
    pub timeout_ms: u64,
    pub error_ui: ErrorUi,
}

#[derive(Clone, Debug)]
pub enum Action {
    Run {
        executable: String,
        arguments: Vec<String>,
        elevated: bool,
    },
    Script(ScriptSpec),
}

#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub id: String,
    pub title: String,
    pub icon: String,
    pub scopes: Vec<Scope>,
    /// Optional file-extension filter (without dots, lowercase). Empty means
    /// every file. Only single-file invocations are matched when non-empty.
    pub extensions: Vec<String>,
    pub order: i32,
    pub action: Action,
}

impl CommandSpec {
    pub fn applicable(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    /// Whether this command should be visible for a concrete invocation.
    pub fn matches(&self, invocation: &Invocation) -> bool {
        if !self.applicable(invocation.scope) {
            return false;
        }
        if self.extensions.is_empty() {
            return true;
        }
        if invocation.scope != Scope::File {
            return false;
        }
        let Some(path) = invocation.selected.first() else {
            return false;
        };
        let Some(extension) = path.extension() else {
            return false;
        };
        let extension = extension.to_string_lossy();
        self.extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(&extension))
    }

    pub fn is_elevated(&self) -> bool {
        matches!(self.action, Action::Run { elevated: true, .. })
    }
}

#[derive(Clone, Debug)]
pub struct Invocation {
    pub scope: Scope,
    pub base_dir: Option<PathBuf>,
    pub selected: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct LoadedConfig {
    pub config_version: u32,
    pub menu_title: String,
    pub commands: Vec<CommandSpec>,
    pub warnings: Vec<String>,
    pub path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct ConfigFile {
    #[serde(rename = "configVersion", default)]
    config_version: Option<u32>,
    #[serde(rename = "menuTitle", default)]
    menu_title: Option<String>,
    #[serde(default)]
    commands: Vec<ExternalCommand>,
}

#[derive(Debug, Deserialize)]
struct ExternalCommand {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    icon: String,
    #[serde(default)]
    scopes: Vec<String>,
    /// Extension filter, as a string or an array of strings.
    #[serde(default)]
    extensions: Option<Value>,
    #[serde(default)]
    order: Option<i32>,
    #[serde(default)]
    action: Option<Value>,
}

fn add_default_config_warnings(warnings: &mut Vec<String>) {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        warnings.push(format!(
            "默认命令配置已写入 {}；如需修改请编辑该文件，改完无需重新安装。",
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("QuickTools")
                .join("commands.json")
                .display()
        ));
    }
}

/// `%LOCALAPPDATA%\QuickTools\commands.json`
pub fn config_path() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("QuickTools")
            .join("commands.json");
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile)
            .join("AppData")
            .join("Local")
            .join("QuickTools")
            .join("commands.json");
    }
    std::env::temp_dir()
        .join("QuickTools")
        .join("commands.json")
}

/// Creates the config directory and the default config if no config exists yet.
pub fn ensure_config_file() -> PathBuf {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !path.exists() {
        let _ = fs::write(&path, DEFAULT_CONFIG);
    }
    path
}

pub fn load_config() -> LoadedConfig {
    let path = ensure_config_file();
    let mut warnings = Vec::new();

    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            warnings.push(format!("读取命令配置失败：{}（将使用内置默认配置）", error));
            add_default_config_warnings(&mut warnings);
            DEFAULT_CONFIG.to_string()
        }
    };

    let parsed = match serde_json::from_str::<ConfigFile>(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            warnings.push(format!(
                "解析命令配置失败：{}（将使用内置默认配置；修好 JSON 后菜单自动恢复）",
                error
            ));
            serde_json::from_str::<ConfigFile>(DEFAULT_CONFIG)
                .expect("built-in default-commands.json must be valid")
        }
    };

    let config_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let (config_version, menu_title, commands, mut parse_warnings) =
        build_config(parsed, config_dir);
    warnings.append(&mut parse_warnings);

    LoadedConfig {
        config_version,
        menu_title,
        commands,
        warnings,
        path,
    }
}

fn build_config(
    parsed: ConfigFile,
    config_dir: &Path,
) -> (u32, String, Vec<CommandSpec>, Vec<String>) {
    let declared_version = parsed.config_version;
    let config_version = declared_version.unwrap_or(CURRENT_CONFIG_VERSION);
    let menu_title = parsed
        .menu_title
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_MENU_TITLE.to_string());

    let mut warnings = Vec::new();
    if declared_version.is_none() {
        warnings.push(format!(
            "配置缺少 configVersion（当前为 {CURRENT_CONFIG_VERSION}），已按 {CURRENT_CONFIG_VERSION} 解析"
        ));
    } else if config_version != CURRENT_CONFIG_VERSION {
        warnings.push(format!(
            "configVersion={config_version} 不受支持（当前为 {CURRENT_CONFIG_VERSION}），配置可能无法正确解析"
        ));
    }
    let mut commands: BTreeMap<String, CommandSpec> = BTreeMap::new();

    for external in parsed.commands {
        let id = external.id.trim().to_string();
        let title = external.title.trim().to_string();
        if id.is_empty() || title.is_empty() {
            warnings.push("忽略了一条缺少 id/title 的命令配置".to_string());
            continue;
        }

        let mut scopes = Vec::new();
        for value in &external.scopes {
            match Scope::parse(value) {
                Some(scope) => {
                    if !scopes.contains(&scope) {
                        scopes.push(scope);
                    }
                }
                None => warnings.push(format!("命令 {} 的 scopes 中有无法识别的值：{value}", id)),
            }
        }
        if scopes.is_empty() {
            scopes = Scope::default_scopes();
        }

        let extensions = parse_extensions(external.extensions.as_ref(), &id, &mut warnings);

        let Some(action) = parse_action(&external, &id, config_dir, &mut warnings) else {
            continue;
        };

        let spec = CommandSpec {
            id: id.clone(),
            title,
            icon: external.icon.trim().to_string(),
            scopes,
            extensions,
            order: external.order.unwrap_or(100),
            action,
        };
        if commands.insert(id.clone(), spec).is_some() {
            warnings.push(format!("命令 {id} 重复，后一条覆盖前一条"));
        }
    }

    let mut commands: Vec<CommandSpec> = commands.into_values().collect();
    commands.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.title.cmp(&b.title)));

    (config_version, menu_title, commands, warnings)
}

fn parse_extensions(value: Option<&Value>, id: &str, warnings: &mut Vec<String>) -> Vec<String> {
    let items: Vec<&Value> = match value {
        None | Some(Value::Null) => return Vec::new(),
        Some(value @ Value::String(_)) => vec![value],
        Some(Value::Array(items)) => items.iter().collect(),
        Some(_) => {
            warnings.push(format!(
                "命令 {id} 的 extensions 必须是字符串或字符串数组，已忽略"
            ));
            return Vec::new();
        }
    };

    let mut extensions = Vec::new();
    for item in items {
        let Some(extension) = item.as_str() else {
            warnings.push(format!(
                "命令 {id} 的 extensions 中有非字符串项，已忽略该项"
            ));
            continue;
        };
        let extension = extension
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if extension.is_empty() {
            warnings.push(format!("命令 {id} 的 extensions 中有空扩展名，已忽略该项"));
        } else if !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    extensions
}

fn parse_action(
    external: &ExternalCommand,
    id: &str,
    config_dir: &Path,
    warnings: &mut Vec<String>,
) -> Option<Action> {
    let (kind, options) = match &external.action {
        None => {
            warnings.push(format!("命令 {id} 缺少 action，已忽略"));
            return None;
        }
        Some(Value::String(name)) => (normalize_kind(name), None),
        Some(Value::Object(map)) => {
            let Some(kind) = map.get("type").and_then(Value::as_str) else {
                warnings.push(format!("命令 {id} 的 action 缺少 type 字段，已忽略"));
                return None;
            };
            (normalize_kind(kind), Some(map))
        }
        Some(_) => {
            warnings.push(format!("命令 {id} 的 action 必须是字符串或对象，已忽略"));
            return None;
        }
    };

    match kind.as_str() {
        "run" => parse_run(id, options, warnings),
        "script" => parse_script(id, options, config_dir, warnings),
        _ => {
            warnings.push(format!("命令 {id} 的 action.type 无法识别：{kind}，已忽略"));
            None
        }
    }
}

fn parse_run(
    id: &str,
    options: Option<&serde_json::Map<String, Value>>,
    warnings: &mut Vec<String>,
) -> Option<Action> {
    let Some(executable) = options
        .and_then(|map| map.get("executable"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
    else {
        warnings.push(format!("命令 {id} 缺少 executable，已忽略"));
        return None;
    };

    let arguments = match options.and_then(|map| map.get("arguments")) {
        Some(Value::Array(items)) => {
            let mut arguments = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(value) => arguments.push(value.to_string()),
                    None => warnings.push(format!(
                        "命令 {id} 的 arguments 必须全部是字符串，已忽略这一项"
                    )),
                }
            }
            arguments
        }
        Some(_) => {
            warnings.push(format!("命令 {id} 的 arguments 必须是数组，已按空参数处理"));
            Vec::new()
        }
        None => Vec::new(),
    };

    let elevated = options
        .and_then(|map| map.get("elevated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Some(Action::Run {
        executable,
        arguments,
        elevated,
    })
}

fn parse_script(
    id: &str,
    options: Option<&serde_json::Map<String, Value>>,
    config_dir: &Path,
    warnings: &mut Vec<String>,
) -> Option<Action> {
    let Some(options) = options else {
        warnings.push(format!(
            "命令 {id} 的 action 为 script，但缺少 source/file，已忽略"
        ));
        return None;
    };

    let mut mode = ScriptMode::Inline;
    if let Some(value) = options.get("mode").and_then(Value::as_str) {
        match ScriptMode::parse(value) {
            Some(parsed) => mode = parsed,
            None => warnings.push(format!(
                "命令 {id} 的 mode 无法识别：{value}，按 inline 处理"
            )),
        }
    }

    let inline_source = options.get("source");
    let file_source = options.get("file").and_then(Value::as_str).map(str::trim);
    let (source, origin) = if let Some(value) = inline_source {
        if file_source.is_some() {
            warnings.push(format!(
                "命令 {id} 同时配置了 source 和 file，已优先使用 source"
            ));
        }
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Array(lines) => {
                let mut text = String::new();
                let mut valid = true;
                for line in lines {
                    match line.as_str() {
                        Some(line) => {
                            text.push_str(line);
                            text.push('\n');
                        }
                        None => {
                            warnings.push(format!(
                                "命令 {id} 的 source 数组必须全部是字符串，已忽略该命令"
                            ));
                            valid = false;
                            break;
                        }
                    }
                }
                if !valid {
                    return None;
                }
                text
            }
            _ => {
                warnings.push(format!(
                    "命令 {id} 的 source 必须是字符串或字符串数组，已忽略"
                ));
                return None;
            }
        };
        (text, format!("命令 {id} 的内联脚本"))
    } else if let Some(file) = file_source.filter(|value| !value.is_empty()) {
        let path = if Path::new(file).is_absolute() {
            PathBuf::from(file)
        } else {
            config_dir.join(file)
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                warnings.push(format!(
                    "命令 {id} 无法读取脚本文件 {}：{error}",
                    path.display()
                ));
                return None;
            }
        };
        (text, path.display().to_string())
    } else {
        warnings.push(format!(
            "命令 {id} 的 script 必须提供 source 或 file，已忽略"
        ));
        return None;
    };

    if source.trim().is_empty() {
        warnings.push(format!("命令 {id} 的脚本内容为空，已忽略"));
        return None;
    }
    if source.len() > MAX_SCRIPT_BYTES {
        warnings.push(format!(
            "命令 {id} 的脚本超过 {} KiB，已忽略",
            MAX_SCRIPT_BYTES / 1024
        ));
        return None;
    }

    let default_timeout = match mode {
        ScriptMode::Inline => 2_000,
        ScriptMode::Background => 60_000,
    };
    let max_timeout = match mode {
        ScriptMode::Inline => 10_000,
        ScriptMode::Background => 600_000,
    };
    let timeout_ms = match options.get("timeoutMs").and_then(Value::as_u64) {
        None => default_timeout,
        Some(0) if mode == ScriptMode::Background => 0,
        Some(0) => default_timeout,
        Some(value) => value.clamp(100, max_timeout),
    };

    let error_ui = options
        .get("errorUi")
        .and_then(Value::as_str)
        .map(|value| {
            ErrorUi::parse(value).unwrap_or_else(|| {
                warnings.push(format!(
                    "命令 {id} 的 errorUi 无法识别：{value}，按 log 处理"
                ));
                ErrorUi::Log
            })
        })
        .unwrap_or(ErrorUi::Log);

    Some(Action::Script(ScriptSpec {
        source,
        origin,
        mode,
        timeout_ms,
        error_ui,
    }))
}

fn normalize_kind(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const V2: &str = r#"
    {
      "configVersion": 2,
      "menuTitle": "工具",
      "commands": [
        {
          "id": "admin",
          "title": "管理员",
          "order": 1,
          "action": {
            "type": "run",
            "executable": "cmd.exe",
            "arguments": ["/c", "echo", "hi"],
            "elevated": true
          }
        },
        {
          "id": "hello",
          "title": "脚本",
          "order": 2,
          "action": {
            "type": "script",
            "mode": "background",
            "timeoutMs": 1234,
            "source": ["let x = 1;", "system.log(x);"]
          }
        }
      ]
    }
    "#;

    #[test]
    fn parses_v2_actions() {
        let parsed: ConfigFile = serde_json::from_str(V2).expect("valid v2 config");
        let (version, title, commands, warnings) = build_config(parsed, Path::new("."));
        assert_eq!(version, 2);
        assert_eq!(title, "工具");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(commands.len(), 2);

        match &commands[0].action {
            Action::Run {
                executable,
                arguments,
                elevated,
            } => {
                assert_eq!(executable, "cmd.exe");
                assert_eq!(arguments.len(), 3);
                assert!(*elevated);
            }
            other => panic!("unexpected action: {other:?}"),
        }
        match &commands[1].action {
            Action::Script(spec) => {
                assert_eq!(spec.mode, ScriptMode::Background);
                assert_eq!(spec.timeout_ms, 1234);
                assert!(spec.source.contains("system.log"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn removed_new_folder_action_is_rejected() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "new-folder",
              "title": "新建文件夹",
              "action": { "type": "newFolder", "name": "目录" }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings) = build_config(parsed, Path::new("."));
        assert!(commands.is_empty());
        assert!(warnings.iter().any(|warning| warning.contains("无法识别")));
    }

    #[test]
    fn extension_filters_match_single_files_only() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "ps",
              "title": "PS",
              "scopes": ["file"],
              "extensions": [".PS1", "ps2"],
              "action": { "type": "run", "executable": "pwsh.exe" }
            },
            {
              "id": "ps-single",
              "title": "PS single",
              "scopes": ["file"],
              "extensions": "ps1",
              "action": { "type": "run", "executable": "pwsh.exe" }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid config");
        let (_, _, commands, warnings) = build_config(parsed, Path::new("."));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(commands[0].extensions, vec!["ps1", "ps2"]);
        assert_eq!(commands[1].extensions, vec!["ps1"]);

        let ps1 = Invocation {
            scope: Scope::File,
            base_dir: Some(PathBuf::from(r"C:\work")),
            selected: vec![PathBuf::from(r"C:\work\a.ps1")],
        };
        let txt = Invocation {
            scope: Scope::File,
            base_dir: Some(PathBuf::from(r"C:\work")),
            selected: vec![PathBuf::from(r"C:\work\a.txt")],
        };
        let dir = Invocation {
            scope: Scope::Directory,
            base_dir: Some(PathBuf::from(r"C:\work")),
            selected: vec![PathBuf::from(r"C:\work\a.ps1")],
        };
        assert!(commands[0].matches(&ps1));
        assert!(commands[1].matches(&ps1));
        assert!(!commands[0].matches(&txt));
        assert!(!commands[0].matches(&dir));
        assert!(!commands[0].matches(&Invocation {
            scope: Scope::Multiple,
            base_dir: Some(PathBuf::from(r"C:\work")),
            selected: vec![
                PathBuf::from(r"C:\work\a.ps1"),
                PathBuf::from(r"C:\work\b.ps1"),
            ],
        }));
    }

    #[test]
    fn command_without_action_is_skipped() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "legacy",
              "title": "Legacy",
              "executable": "wt.exe",
              "arguments": ["-d", "{path}"]
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings) = build_config(parsed, Path::new("."));
        assert!(commands.is_empty());
        assert!(warnings.iter().any(|warning| warning.contains("action")));
    }

    #[test]
    fn commands_are_not_injected() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            { "id": "x", "title": "X", "action": { "type": "run", "executable": "cmd.exe" } }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid config");
        let (_, _, commands, _) = build_config(parsed, Path::new("."));
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].id, "x");
    }

    #[test]
    fn invalid_script_is_skipped() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            { "id": "bad", "title": "Bad", "action": { "type": "script" } }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings) = build_config(parsed, Path::new("."));
        assert!(commands.is_empty());
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("source 或 file")));
    }
}
