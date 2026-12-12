use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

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

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Directory => "directory",
            Self::Background => "background",
            Self::Drive => "drive",
            Self::File => "file",
            Self::Multiple => "multiple",
        }
    }

    fn default_scopes() -> Vec<Self> {
        vec![Self::Directory, Self::Background, Self::Drive]
    }
}

/// Optional prerequisites for showing a command. A command is hidden when any
/// prerequisite is missing, so a menu item does not fail after the user clicks
/// it simply because an external program is not installed.
#[derive(Clone, Debug, Default)]
pub struct CommandRequirements {
    pub programs: Vec<String>,
    pub environment: Vec<String>,
    pub paths: Vec<PathBuf>,
    pub shell_verbs: Vec<String>,
    /// OR alternatives. When non-empty, at least one group must match in
    /// addition to the top-level conditions above, e.g. QQ or WeChat.
    pub any: Vec<RequirementGroup>,
}

/// One `requiresAny` alternative. Conditions inside a group are AND-ed.
#[derive(Clone, Debug, Default)]
pub struct RequirementGroup {
    pub programs: Vec<String>,
    pub environment: Vec<String>,
    pub paths: Vec<PathBuf>,
    pub shell_verbs: Vec<String>,
}

impl RequirementGroup {
    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
            && self.environment.is_empty()
            && self.paths.is_empty()
            && self.shell_verbs.is_empty()
    }

    pub fn satisfied(&self) -> bool {
        conditions_satisfied(
            &self.programs,
            &self.environment,
            &self.paths,
            &self.shell_verbs,
        )
    }
}

fn conditions_satisfied(
    programs: &[String],
    environment: &[String],
    paths: &[PathBuf],
    shell_verbs: &[String],
) -> bool {
    programs
        .iter()
        .all(|program| crate::launch::which(program).is_some())
        && environment
            .iter()
            .all(|name| std::env::var_os(name).is_some())
        && paths.iter().all(|path| path.exists())
        && shell_verbs
            .iter()
            .all(|verb| crate::platform::shell_verb_registered(verb))
}

impl CommandRequirements {
    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
            && self.environment.is_empty()
            && self.paths.is_empty()
            && self.shell_verbs.is_empty()
            && self.any.is_empty()
    }

    pub fn satisfied(&self) -> bool {
        conditions_satisfied(
            &self.programs,
            &self.environment,
            &self.paths,
            &self.shell_verbs,
        ) && (self.any.is_empty() || self.any.iter().any(RequirementGroup::satisfied))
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
    /// For file scripts, the source file. Used to invalidate the config cache
    /// when the script is edited.
    pub source_path: Option<PathBuf>,
    /// Directory Rhai `import` statements resolve against.
    pub import_dir: Option<PathBuf>,
    /// Values exposed to the script as `system.params`.
    pub params: BTreeMap<String, Value>,
    pub command_id: String,
    pub command_title: String,
}

#[derive(Clone, Debug)]
pub enum Action {
    Run {
        executable: String,
        arguments: Vec<String>,
        elevated: bool,
        error_ui: ErrorUi,
    },
    Script(ScriptSpec),
}

#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub id: String,
    /// Raw title. It may contain `{path}`, `{file}`, `{count}` and other
    /// placeholders that are expanded for the current invocation.
    pub title: String,
    /// Tooltip shown by Explorer. May contain the same placeholders.
    pub description: String,
    pub icon: String,
    pub scopes: Vec<Scope>,
    /// Optional file-extension filter (without dots, lowercase). Empty means
    /// every file. For a multi-selection, every selected file must match.
    pub extensions: Vec<String>,
    pub order: i32,
    /// Command-level elevation marker. Scripts that call `proc.runElevated`
    /// can set this to make the menu show the UAC shield; `run` actions can
    /// also set `elevated` inside the action itself.
    pub elevated: bool,
    pub requirements: CommandRequirements,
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
        if !self.requirements.is_empty() && !self.requirements.satisfied() {
            return false;
        }
        if self.extensions.is_empty() {
            return true;
        }
        if invocation.scope == Scope::Multiple {
            return !invocation.selected.is_empty()
                && invocation
                    .selected
                    .iter()
                    .all(|path| extension_matches(path, &self.extensions));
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
        self.elevated || matches!(self.action, Action::Run { elevated: true, .. })
    }

    /// Title for the current selection, with placeholders expanded.
    pub fn title_for(&self, invocation: &Invocation) -> String {
        crate::template::render(&self.title, invocation)
    }

    /// Tooltip for the current selection, with placeholders expanded.
    pub fn description_for(&self, invocation: &Invocation) -> String {
        crate::template::render(&self.description, invocation)
    }
}

fn extension_matches(path: &Path, extensions: &[String]) -> bool {
    let Some(extension) = path.extension() else {
        return false;
    };
    let extension = format!("{}", Path::new(extension).display());
    extensions
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(&extension))
}

#[derive(Clone, Debug)]
pub struct Invocation {
    pub scope: Scope,
    pub base_dir: Option<PathBuf>,
    pub selected: Vec<PathBuf>,
}

/// One command invocation handed from the Explorer extension to a separate
/// `QuickToolsLauncher.exe` process.
///
/// The packaged COM surrogate that hosts the shell extension is shut down by
/// Windows a few seconds after `Invoke` returns. Detached threads inside it do
/// not keep it alive, so long-running commands (run actions and background
/// scripts) and their dialogs or progress windows are killed mid-flight. Those
/// commands are serialized to a temporary JSON file and executed by the
/// launcher instead, which owns its own lifetime.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellRequest {
    pub command_id: String,
    pub scope: String,
    pub base_dir: Option<PathBuf>,
    pub selected: Vec<PathBuf>,
}

impl ShellRequest {
    pub fn new(command_id: impl Into<String>, invocation: &Invocation) -> Self {
        Self {
            command_id: command_id.into(),
            scope: invocation.scope.as_str().to_string(),
            base_dir: invocation.base_dir.clone(),
            selected: invocation.selected.clone(),
        }
    }

    pub fn invocation(&self) -> Option<Invocation> {
        Some(Invocation {
            scope: Scope::parse(&self.scope)?,
            base_dir: self.base_dir.clone(),
            selected: self.selected.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct LoadedConfig {
    pub config_version: u32,
    pub menu_title: String,
    pub commands: Vec<CommandSpec>,
    pub warnings: Vec<String>,
    pub path: PathBuf,
    /// Script files read while building this config, used for cache
    /// invalidation.
    script_files: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ConfigFile {
    #[serde(rename = "configVersion", default)]
    config_version: Option<u32>,
    #[serde(rename = "menuTitle", default)]
    menu_title: Option<String>,
    #[serde(default)]
    commands: Vec<ExternalCommand>,
    /// Unknown keys are reported instead of silently ignored, so a typo such
    /// as `requiresPrograms` is visible in the log.
    #[serde(flatten, default)]
    extra: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
struct ExternalCommand {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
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
    elevated: bool,
    #[serde(rename = "requiresProgram", default)]
    requires_program: Option<Value>,
    #[serde(rename = "requiresEnv", default)]
    requires_env: Option<Value>,
    #[serde(rename = "requiresPath", default)]
    requires_path: Option<Value>,
    #[serde(rename = "requiresShellVerb", default)]
    requires_shell_verb: Option<Value>,
    #[serde(rename = "requiresAny", default)]
    requires_any: Option<Value>,
    #[serde(default)]
    action: Option<Value>,
    #[serde(flatten, default)]
    extra: BTreeMap<String, Value>,
}

fn add_default_config_warnings(warnings: &mut Vec<String>) {
    warnings.push(format!(
        "已使用内置默认命令配置；如需修改请编辑 {}，改完无需重新安装。",
        config_path().display()
    ));
}

/// Returns the active config file.
///
/// `QUICKTOOLS_CONFIG_FILE` wins, then `QUICKTOOLS_CONFIG_DIR`, then
/// `%LOCALAPPDATA%\QuickTools\commands.json`. The overrides exist mainly for
/// tests and portable diagnostics so they never touch the real user config.
pub fn config_path() -> PathBuf {
    for name in ["QUICKTOOLS_CONFIG_FILE", "QUICKTOOLS_CONFIG_DIR"] {
        let Some(value) = std::env::var_os(name).filter(|value| !value.is_empty()) else {
            continue;
        };
        let path = PathBuf::from(value);
        if name == "QUICKTOOLS_CONFIG_DIR" {
            return path.join("commands.json");
        }
        return path;
    }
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

/// Directory that stores the config, logs and icon cache.
pub fn config_dir() -> PathBuf {
    config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::temp_dir().join("QuickTools"))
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
    let (config_version, menu_title, commands, mut parse_warnings, script_files) =
        build_config(parsed, config_dir);
    warnings.append(&mut parse_warnings);

    LoadedConfig {
        config_version,
        menu_title,
        commands,
        warnings,
        path,
        script_files,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

struct CachedConfig {
    path: PathBuf,
    stamp: Option<FileStamp>,
    scripts: Vec<(PathBuf, Option<FileStamp>)>,
    config: LoadedConfig,
}

static CONFIG_CACHE: Mutex<Option<CachedConfig>> = Mutex::new(None);

/// Loads the config, reusing the previous parse while the config file and every
/// referenced script file keep the same size and modification time.
///
/// Explorer calls `GetTitle`, `GetState` and `EnumSubCommands` for every menu,
/// so avoiding a full JSON parse and script disk read is worthwhile. A failed
/// read or parse is cached too; the menu recovers automatically when the file
/// changes.
pub fn load_config_cached() -> LoadedConfig {
    let path = ensure_config_file();
    let stamp = file_stamp(&path);

    {
        let cache = CONFIG_CACHE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(cached) = cache.as_ref() {
            if cached.path == path
                && cached.stamp == stamp
                && cached
                    .scripts
                    .iter()
                    .all(|(script, expected)| file_stamp(script) == *expected)
            {
                return cached.config.clone();
            }
        }
    }

    let config = load_config();
    let scripts: Vec<(PathBuf, Option<FileStamp>)> = config
        .script_files
        .iter()
        .map(|script| (script.clone(), file_stamp(script)))
        .collect();
    let cached = CachedConfig {
        path,
        stamp,
        scripts,
        config: config.clone(),
    };
    *CONFIG_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(cached);
    config
}

fn build_config(
    parsed: ConfigFile,
    config_dir: &Path,
) -> (u32, String, Vec<CommandSpec>, Vec<String>, Vec<PathBuf>) {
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
    for key in parsed.extra.keys() {
        if key != "$schema" {
            warnings.push(format!("配置中有无法识别的字段：{key}，已忽略"));
        }
    }
    let mut script_files = Vec::new();
    let mut commands: BTreeMap<String, CommandSpec> = BTreeMap::new();

    for external in parsed.commands {
        let id = external.id.trim().to_string();
        let title = external.title.trim().to_string();
        if id.is_empty() || title.is_empty() {
            warnings.push("忽略了一条缺少 id/title 的命令配置".to_string());
            continue;
        }
        for key in external.extra.keys() {
            warnings.push(format!("命令 {id} 中有无法识别的字段：{key}，已忽略"));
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
        if !extensions.is_empty()
            && !scopes
                .iter()
                .any(|scope| matches!(scope, Scope::File | Scope::Multiple))
        {
            warnings.push(format!(
                "命令 {id} 配置了 extensions，但 scopes 中没有 file/multiple，该命令不会显示"
            ));
        }

        let requirements = CommandRequirements {
            programs: parse_string_list(
                external.requires_program.as_ref(),
                "requiresProgram",
                &id,
                &mut warnings,
            ),
            environment: parse_string_list(
                external.requires_env.as_ref(),
                "requiresEnv",
                &id,
                &mut warnings,
            ),
            paths: parse_path_list(
                external.requires_path.as_ref(),
                "requiresPath",
                &id,
                config_dir,
                &mut warnings,
            ),
            shell_verbs: parse_string_list(
                external.requires_shell_verb.as_ref(),
                "requiresShellVerb",
                &id,
                &mut warnings,
            ),
            any: parse_requirement_groups(
                external.requires_any.as_ref(),
                &id,
                config_dir,
                &mut warnings,
            ),
        };

        let Some(action) = parse_action(
            &external,
            &id,
            &title,
            config_dir,
            &mut script_files,
            &mut warnings,
        ) else {
            continue;
        };

        let spec = CommandSpec {
            id: id.clone(),
            title,
            icon: external.icon.trim().to_string(),
            scopes,
            extensions,
            order: external.order.unwrap_or(100),
            elevated: external.elevated,
            requirements,
            description: external.description.trim().to_owned(),
            action,
        };
        if commands.insert(id.clone(), spec).is_some() {
            warnings.push(format!("命令 {id} 重复，后一条覆盖前一条"));
        }
    }

    let mut commands: Vec<CommandSpec> = commands.into_values().collect();
    commands.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.title.cmp(&b.title)));

    (config_version, menu_title, commands, warnings, script_files)
}

/// Parses a string or string array option, warning about and skipping invalid
/// entries instead of silently changing the command's behaviour.
fn parse_string_list(
    value: Option<&Value>,
    field: &str,
    id: &str,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let items: Vec<&Value> = match value {
        None | Some(Value::Null) => return Vec::new(),
        Some(value @ Value::String(_)) => vec![value],
        Some(Value::Array(items)) => items.iter().collect(),
        Some(_) => {
            warnings.push(format!(
                "命令 {id} 的 {field} 必须是字符串或字符串数组，已忽略"
            ));
            return Vec::new();
        }
    };
    let mut values = Vec::new();
    for item in items {
        match item.as_str().map(str::trim).filter(|text| !text.is_empty()) {
            Some(text) => values.push(text.to_owned()),
            None => warnings.push(format!(
                "命令 {id} 的 {field} 中有空值或非字符串项，已忽略该项"
            )),
        }
    }
    values
}

/// Parses a string or string array of paths, expanding `%VAR%` and resolving
/// relative paths against the config directory.
fn parse_path_list(
    value: Option<&Value>,
    field: &str,
    id: &str,
    config_dir: &Path,
    warnings: &mut Vec<String>,
) -> Vec<PathBuf> {
    parse_string_list(value, field, id, warnings)
        .into_iter()
        .map(|value| {
            let expanded = PathBuf::from(crate::platform::expand_env(&value));
            if expanded.is_absolute() {
                expanded
            } else {
                config_dir.join(expanded)
            }
        })
        .collect()
}

/// Parses `requiresAny`: an array of condition objects. Conditions inside one
/// object are AND-ed; the objects themselves are OR alternatives.
fn parse_requirement_groups(
    value: Option<&Value>,
    id: &str,
    config_dir: &Path,
    warnings: &mut Vec<String>,
) -> Vec<RequirementGroup> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        warnings.push(format!("命令 {id} 的 requiresAny 必须是对象数组，已忽略"));
        return Vec::new();
    };
    let mut groups = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            warnings.push(format!(
                "命令 {id} 的 requiresAny[{index}] 必须是对象，已忽略该项"
            ));
            continue;
        };
        for key in object.keys() {
            if !matches!(key.as_str(), "program" | "env" | "path" | "shellVerb") {
                warnings.push(format!(
                    "命令 {id} 的 requiresAny[{index}] 中有无法识别的字段：{key}，已忽略"
                ));
            }
        }
        let group = RequirementGroup {
            programs: parse_string_list(
                object.get("program"),
                &format!("requiresAny[{index}].program"),
                id,
                warnings,
            ),
            environment: parse_string_list(
                object.get("env"),
                &format!("requiresAny[{index}].env"),
                id,
                warnings,
            ),
            paths: parse_path_list(
                object.get("path"),
                &format!("requiresAny[{index}].path"),
                id,
                config_dir,
                warnings,
            ),
            shell_verbs: parse_string_list(
                object.get("shellVerb"),
                &format!("requiresAny[{index}].shellVerb"),
                id,
                warnings,
            ),
        };
        if group.is_empty() {
            warnings.push(format!(
                "命令 {id} 的 requiresAny[{index}] 没有有效条件，已忽略该项"
            ));
        } else {
            groups.push(group);
        }
    }
    groups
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
    title: &str,
    config_dir: &Path,
    script_files: &mut Vec<PathBuf>,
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

    if let Some(options) = options {
        let known: &[&str] = match kind.as_str() {
            "run" => &["type", "executable", "arguments", "elevated", "errorUi"],
            "script" => &[
                "type",
                "source",
                "file",
                "mode",
                "timeoutMs",
                "errorUi",
                "params",
            ],
            _ => &["type"],
        };
        for key in options.keys() {
            if !known.contains(&key.as_str()) {
                warnings.push(format!(
                    "命令 {id} 的 action 中有无法识别的字段：{key}，已忽略"
                ));
            }
        }
    }

    match kind.as_str() {
        "run" => parse_run(id, options, warnings),
        "script" => parse_script(id, title, options, config_dir, script_files, warnings),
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
                let Some(value) = item.as_str() else {
                    warnings.push(format!(
                        "命令 {id} 的 arguments 必须全部是字符串，已忽略该命令"
                    ));
                    return None;
                };
                arguments.push(value.to_owned());
            }
            arguments
        }
        Some(_) => {
            warnings.push(format!(
                "命令 {id} 的 arguments 必须是字符串数组，已忽略该命令"
            ));
            return None;
        }
        None => Vec::new(),
    };

    let elevated = match options.and_then(|map| map.get("elevated")) {
        None => false,
        Some(value) => match value.as_bool() {
            Some(value) => value,
            None => {
                warnings.push(format!("命令 {id} 的 elevated 必须是布尔值，已忽略该命令"));
                return None;
            }
        },
    };

    let error_ui = parse_error_ui(options, id, warnings);

    Some(Action::Run {
        executable,
        arguments,
        elevated,
        error_ui,
    })
}

fn parse_error_ui(
    options: Option<&serde_json::Map<String, Value>>,
    id: &str,
    warnings: &mut Vec<String>,
) -> ErrorUi {
    options
        .and_then(|map| map.get("errorUi"))
        .and_then(Value::as_str)
        .map(|value| {
            ErrorUi::parse(value).unwrap_or_else(|| {
                warnings.push(format!(
                    "命令 {id} 的 errorUi 无法识别：{value}，按 log 处理"
                ));
                ErrorUi::Log
            })
        })
        .unwrap_or(ErrorUi::Log)
}

fn parse_script(
    id: &str,
    title: &str,
    options: Option<&serde_json::Map<String, Value>>,
    config_dir: &Path,
    script_files: &mut Vec<PathBuf>,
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
    let (source, origin, source_path) = if let Some(value) = inline_source {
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
        (text, format!("命令 {id} 的内联脚本"), None)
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
        let origin = format!("{}", path.display());
        script_files.push(path.clone());
        (text, origin, Some(path))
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

    let error_ui = parse_error_ui(Some(options), id, warnings);

    let params = match options.get("params") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        Some(_) => {
            warnings.push(format!("命令 {id} 的 params 必须是对象，已按空参数处理"));
            BTreeMap::new()
        }
    };

    let import_dir = match &source_path {
        Some(path) => path.parent().map(Path::to_path_buf),
        None => Some(config_dir.to_path_buf()),
    };

    Some(Action::Script(ScriptSpec {
        source,
        origin,
        mode,
        timeout_ms,
        error_ui,
        source_path,
        import_dir,
        params,
        command_id: id.to_owned(),
        command_title: title.to_owned(),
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
        let (version, title, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert_eq!(version, 2);
        assert_eq!(title, "工具");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(commands.len(), 2);

        match &commands[0].action {
            Action::Run {
                executable,
                arguments,
                elevated,
                ..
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
    fn builtin_defaults_include_unlock() {
        let parsed: ConfigFile = serde_json::from_str(DEFAULT_CONFIG)
            .expect("built-in default-commands.json must be valid");
        let (version, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert_eq!(version, 2);
        assert!(warnings.is_empty(), "{warnings:?}");

        let unlock = commands
            .iter()
            .find(|command| command.id == "unlock")
            .expect("default config should contain the unlock command");
        assert_eq!(unlock.title, "解除占用");
        assert!(unlock.scopes.contains(&Scope::File));
        assert!(unlock.scopes.contains(&Scope::Directory));
        assert!(unlock.scopes.contains(&Scope::Multiple));
        match &unlock.action {
            Action::Script(spec) => {
                assert_eq!(spec.mode, ScriptMode::Background);
                assert_eq!(spec.timeout_ms, 120_000);
                assert!(spec.source.contains("proc.fileLocks"));
                assert!(spec.source.contains("proc.unlock"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn parses_command_requirements() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "gated",
              "title": "Gated",
              "requiresProgram": ["wt.exe", "pwsh.exe"],
              "requiresEnv": "QUICKTOOLS_TEST_ENV",
              "requiresPath": "%ProgramFiles%\\Tencent\\WeType",
              "requiresShellVerb": "WeTypeFileTransfer",
              "action": { "type": "run", "executable": "wt.exe" }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(commands.len(), 1);

        let requirements = &commands[0].requirements;
        assert_eq!(requirements.programs, ["wt.exe", "pwsh.exe"]);
        assert_eq!(requirements.environment, ["QUICKTOOLS_TEST_ENV"]);
        assert_eq!(requirements.paths.len(), 1);
        assert!(requirements.paths[0].ends_with(Path::new(r"Tencent\WeType")));
        assert_eq!(requirements.shell_verbs, ["WeTypeFileTransfer"]);
        assert!(!requirements.is_empty());
    }

    #[test]
    fn parses_requires_any_groups() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "chat",
              "title": "Chat",
              "requiresProgram": "claude",
              "requiresAny": [
                { "program": ["qq.exe", "QQScLauncher.exe"] },
                { "program": "Weixin.exe", "env": "QUICKTOOLS_TEST_ENV", "shellVerb": "WeTypeFileTransfer" },
                { "path": "relative\\tool" }
              ],
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(commands.len(), 1);

        let requirements = &commands[0].requirements;
        assert_eq!(requirements.programs, ["claude"]);
        assert_eq!(requirements.any.len(), 3);
        assert_eq!(requirements.any[0].programs, ["qq.exe", "QQScLauncher.exe"]);
        assert_eq!(requirements.any[1].environment, ["QUICKTOOLS_TEST_ENV"]);
        assert_eq!(requirements.any[1].shell_verbs, ["WeTypeFileTransfer"]);
        assert!(requirements.any[2].paths[0].ends_with(Path::new(r"relative\tool")));
        assert!(!requirements.is_empty());
    }

    #[test]
    fn requires_any_is_or_between_groups_with_and_inside() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "any-hit",
              "title": "Any hit",
              "requiresAny": [
                { "shellVerb": "find" },
                { "shellVerb": "quicktools-missing-verb-one" }
              ],
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            },
            {
              "id": "any-miss",
              "title": "Any miss",
              "requiresAny": [
                { "shellVerb": "quicktools-missing-verb-one" },
                { "shellVerb": "quicktools-missing-verb-two" }
              ],
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            },
            {
              "id": "base-miss",
              "title": "Base miss",
              "requiresProgram": "quicktools-missing-program",
              "requiresAny": [{ "shellVerb": "find" }],
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            },
            {
              "id": "inner-and-miss",
              "title": "Inner and miss",
              "requiresAny": [
                { "shellVerb": "find", "env": "QUICKTOOLS_TEST_MISSING_ENV" }
              ],
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert!(warnings.is_empty(), "{warnings:?}");
        let command = |id: &str| {
            commands
                .iter()
                .find(|command| command.id == id)
                .expect("command")
        };
        assert!(command("any-hit").requirements.satisfied());
        assert!(!command("any-miss").requirements.satisfied());
        assert!(!command("base-miss").requirements.satisfied());
        assert!(!command("inner-and-miss").requirements.satisfied());
    }

    #[test]
    fn command_level_elevated_marks_scripts() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "admin-script",
              "title": "Admin script",
              "elevated": true,
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            },
            {
              "id": "plain-script",
              "title": "Plain script",
              "action": { "type": "script", "source": ["system.log(\"hi\");"] }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid JSON");
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert!(warnings.is_empty(), "{warnings:?}");
        let admin = commands
            .iter()
            .find(|command| command.id == "admin-script")
            .expect("admin script");
        let plain = commands
            .iter()
            .find(|command| command.id == "plain-script")
            .expect("plain script");
        assert!(admin.is_elevated());
        assert!(!plain.is_elevated());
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
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert!(commands.is_empty());
        assert!(warnings.iter().any(|warning| warning.contains("无法识别")));
    }

    #[test]
    fn extension_filters_match_single_and_multi_selections() {
        let text = r#"{
          "configVersion": 2,
          "commands": [
            {
              "id": "ps",
              "title": "PS",
              "scopes": ["file", "multiple"],
              "extensions": [".PS1", "ps2"],
              "action": { "type": "run", "executable": "pwsh.exe" }
            },
            {
              "id": "ps-single",
              "title": "PS single",
              "scopes": ["file", "multiple"],
              "extensions": "ps1",
              "action": { "type": "run", "executable": "pwsh.exe" }
            }
          ]
        }"#;
        let parsed: ConfigFile = serde_json::from_str(text).expect("valid config");
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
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
        assert!(commands[0].matches(&Invocation {
            scope: Scope::Multiple,
            base_dir: Some(PathBuf::from(r"C:\work")),
            selected: vec![
                PathBuf::from(r"C:\work\a.ps1"),
                PathBuf::from(r"C:\work\b.ps1"),
            ],
        }));
        assert!(!commands[0].matches(&Invocation {
            scope: Scope::Multiple,
            base_dir: Some(PathBuf::from(r"C:\work")),
            selected: vec![
                PathBuf::from(r"C:\work\a.ps1"),
                PathBuf::from(r"C:\work\b.txt"),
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
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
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
        let (_, _, commands, _, _) = build_config(parsed, Path::new("."));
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
        let (_, _, commands, warnings, _) = build_config(parsed, Path::new("."));
        assert!(commands.is_empty());
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("source 或 file")));
    }

    #[test]
    fn shell_request_roundtrips() {
        let invocation = Invocation {
            scope: Scope::Multiple,
            base_dir: Some(PathBuf::from(r"D:\work")),
            selected: vec![
                PathBuf::from(r"D:\work\a b.txt"),
                PathBuf::from(r"D:\work\c.txt"),
            ],
        };
        let request = ShellRequest::new("hash-md5", &invocation);
        let text = serde_json::to_string(&request).expect("serialize");
        assert!(text.contains("\"commandId\":\"hash-md5\""));
        assert!(text.contains("\"scope\":\"multiple\""));

        let decoded: ShellRequest = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(decoded.command_id, "hash-md5");
        let restored = decoded.invocation().expect("valid scope");
        assert_eq!(restored.scope, Scope::Multiple);
        assert_eq!(restored.base_dir, invocation.base_dir);
        assert_eq!(restored.selected, invocation.selected);
    }
}
