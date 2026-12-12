# QuickTools 配置与脚本手册

本文档说明 `commands.json` 的完整结构、内置脚本对象、Rhai 语法和常用案例。配置文件每次打开右键菜单时重新读取（按修改时间和大小缓存）；保存后不需要重启资源管理器。`commands.schema.json` 是与本文档同步的 JSON Schema，可在 VS Code 等编辑器中获得补全和校验。

> 提示：修改 `commands.json` 等同于允许 QuickTools 执行其中的程序或脚本。请只修改自己的用户目录下的配置。

---

## 1. 配置文件

位置：

```
%LOCALAPPDATA%\QuickTools\commands.json
```

脚本文件可以放在同一目录（推荐 `%LOCALAPPDATA%\QuickTools\scripts\`），在 `action.file` 中填写相对于配置文件的路径。

测试或便携场景可以用环境变量覆盖位置：`QUICKTOOLS_CONFIG_DIR` 指定配置目录，`QUICKTOOLS_CONFIG_FILE` 直接指定配置文件（优先级更高）。

### 1.1 顶层结构

```json
{
  "configVersion": 2,
  "menuTitle": "快捷工具",
  "commands": []
}
```

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `configVersion` | 数字 | 必填。当前为 `2`。 |
| `menuTitle` | 字符串 | “快捷工具”子菜单的标题；缺省为 `快捷工具`。 |
| `commands` | 数组 | 子菜单命令，按 `order` 升序排列。 |

### 1.2 命令通用字段

每条命令：

| 字段 | 类型 | 必填 | 说明 |
| --- | --- | --- | --- |
| `id` | 字符串 | 是 | 唯一标识；重复时后一条覆盖前一条并记录警告。 |
| `title` | 字符串 | 是 | 菜单显示文字，支持占位符（见下文）。 |
| `description` | 字符串 | 否 | 鼠标悬停提示（tooltip），支持与 `title` 相同的占位符。 |
| `icon` | 字符串 | 否 | 可执行文件名、绝对路径或 `dll,索引`（如 `shell32.dll,3`）。为空时显示 QuickTools 图标。 |
| `scopes` | 字符串数组 | 否 | `directory`、`background`、`drive`、`file`、`multiple`；缺省为前三个。 |
| `extensions` | 字符串/字符串数组 | 否 | 扩展名过滤，如 `"ps1"` 或 `["ps1", ".psm1"]`（大小写、前导点不敏感）。需要 `scopes` 包含 `file` 或 `multiple`；多选时要求每个选中项都匹配才显示。 |
| `requiresProgram` | 字符串/字符串数组 | 否 | 运行条件：这些程序必须能在 PATH/App Paths 中找到，否则菜单中隐藏该命令。 |
| `requiresEnv` | 字符串/字符串数组 | 否 | 运行条件：这些环境变量必须存在。 |
| `requiresPath` | 字符串/字符串数组 | 否 | 运行条件：这些路径必须存在。支持 `%VAR%`；相对路径按 `commands.json` 所在目录解析。 |
| `requiresShellVerb` | 字符串/字符串数组 | 否 | 运行条件：这些 Shell 动词必须已注册，检查 `*`、`AllFilesystemObjects`、`Directory`、`Directory\Background`、`Drive` 下的 `shell\<动词>`。 |
| `requiresAny` | 对象数组 | 否 | 或条件组：每个对象可写 `program` / `env` / `path` / `shellVerb`，对象内需全部满足，对象之间满足任意一个即可；顶层 `requires*` 仍须同时满足。 |
| `order` | 数字 | 否 | 越小越靠前，缺省 `100`。 |
| `elevated` | 布尔 | 否 | 命令级提权标记。脚本命令调用 `proc.runElevated` 时设为 `true`，菜单图标会合成 UAC 盾牌；`run` 动作仍可在 `action` 内设置 `elevated`。 |
| `action` | 对象/字符串 | 是 | 动作定义，见下文。 |

未知字段不会导致整份配置失效：QuickTools 会写一条警告并忽略该字段（`action` 内部的未知字段同样如此）。可以运行 `--check-config` 查看警告。

菜单项标题和提示中的占位符与 `run.arguments` 相同：

| 占位符 | 含义 |
| --- | --- |
| `{path}` | 当前目录（右键空白处、文件夹或驱动器根目录）；文件右键时为文件所在目录。 |
| `{name}` | 当前目录名。 |
| `{parent}` | 当前目录的上级目录。 |
| `{file}` | 第一个选中项的完整路径。 |
| `{fileName}` | 第一个选中项的名称。 |
| `{stem}` | 第一个选中项去掉扩展名的名称。 |
| `{extension}`（或 `{ext}`） | 第一个选中项的扩展名（不含点）。 |
| `{count}` | 选中项数量。 |
| `{files}` | 所有选中项路径，以空格连接。 |

占位符替换是单遍的：插入的路径或文件名即使包含 `{name}` 之类的文字，也不会被再次展开。未知占位符保持原样。

图标首次成功解析后会缓存到 `%LOCALAPPDATA%\QuickTools\icon-cache`。之后即使源文件被移动或
删除，菜单也会继续使用缓存；修改 `icon` 字段后会重新解析并生成新的缓存。如果首次使用时
源文件就已经不存在，则回退到 QuickTools 图标。

### 1.3 动作类型

#### `run`：启动程序

```json
{
  "id": "vscode",
  "title": "用 VS Code 打开",
  "icon": "Code.exe",
  "scopes": ["directory", "background", "drive"],
  "order": 20,
  "action": {
    "type": "run",
    "executable": "Code.exe",
    "arguments": ["{path}"],
    "elevated": false
  }
}
```

| 字段 | 说明 |
| --- | --- |
| `executable` | 程序名（按 PATH/App Paths 查找）或绝对路径。 |
| `arguments` | 参数数组，必须全部是字符串。支持通用占位符（见 1.2）。单独作为一项的 `{files}` 会展开成每个选中项一个参数，适合 `cmd /c` 之类的命令；写在其他文本中的 `{files}` 则用空格连接。 |
| `elevated` | `true` 时通过 `runas` 启动（UAC），菜单图标会自动合成盾牌。 |
| `errorUi` | `log`（默认）只写日志；`dialog` 在启动失败时弹出错误对话框。 |

```json
{
  "type": "run",
  "executable": "Code.exe",
  "arguments": ["-g", "{files}"],
  "elevated": false,
  "errorUi": "dialog"
}
```

上面的配置在多选时会把每个文件作为一个独立参数传给 VS Code。

#### `script`：执行 Rhai 脚本

```json
{
  "id": "new-git-project",
  "title": "新建 Git 项目",
  "icon": "git.exe",
  "scopes": ["directory", "background", "drive"],
  "order": 30,
  "action": {
    "type": "script",
    "mode": "inline",
    "timeoutMs": 2000,
    "errorUi": "log",
    "source": [
      "let dir = fs.newFolder(\"MyProject\");",
      "proc.run(\"git\", [\"init\"], #{ cwd: dir });",
      "ui.beginRename(dir);"
    ]
  }
}
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `source` | 二选一 | 脚本源码。可以是字符串，或字符串数组（每项一行，自动用换行拼接）。 |
| `file` | 二选一 | 脚本文件路径；相对路径按 `commands.json` 所在目录解析。 |
| `mode` | 否 | `inline`（默认）或 `background`。 |
| `timeoutMs` | 否 | 墙钟超时。`inline` 默认 2000，最大 10000；`background` 默认 60000，最大 600000。`background` 设为 `0` 表示不限制墙钟时间（Rhai 操作数上限仍然有效）。等待用户关闭 `ui.alert` / `ui.confirm` / `ui.input` 对话框的时间不计入超时。 |
| `errorUi` | 否 | `log`（默认）只写日志；`dialog` 额外弹出错误对话框。 |
| `params` | 否 | 传递给脚本的对象，脚本中通过 `system.params` 读取。值可以是任意 JSON 类型。 |

`source` 和 `file` 同时存在时优先使用 `source`，并记录警告。脚本在加载配置时读取，因此修改脚本文件后，下次打开菜单生效。

脚本可以使用 Rhai 的 `import`：

- 由 `file` 加载的脚本，从脚本文件所在目录导入；
- 内联脚本从 `commands.json` 所在目录导入。

例如 `import "helper" as helper;` 会加载同目录下的 `helper.rhai`，然后调用 `helper::函数名(...)`。出于兼容性考虑，`eval` 仍然禁用。配置缓存会检查脚本文件的修改时间和大小，修改后自动重新读取；`import` 的模块在每次执行脚本时由 Rhai 从磁盘加载。

> 文件夹创建不是独立动作类型。需要“新建文件夹并进入重命名”时，在 `script` 中组合
> `fs.newFolder` 和 `ui.beginRename`：
>
> ```json
> {
>   "type": "script",
>   "mode": "inline",
>   "source": ["let dir = fs.newFolder(\"新建文件夹\");", "ui.beginRename(dir);"]
> }
> ```
>
> `fs.newFolder` 返回新目录路径，重名时自动使用 `名称 (2)`、`(3)`…；`ui.beginRename`
> 要求 `inline` 模式。这样创建、重命名和后续操作（例如 `git init`）可以自由组合，
> 不需要为某一种业务流程固化成独立动作类型。

---

## 2. 运行模式

### `inline`（默认）

脚本在 Explorer 的菜单线程同步执行：

- 可以调用 `ui.beginRename`；
- 可以复用当前 Explorer 视图；
- 必须快速结束；默认 2 秒超时（等待 `ui.alert` / `ui.confirm` / `ui.input` 的时间不计入）；
- `proc.runSync`、`ui.alert`、`ui.confirm`、`ui.input` 会阻塞菜单线程，不建议在这里做耗时工作；
- 推荐模式：创建文件夹、写小文件、启动异步进程、进入重命名。

### `background`

脚本在独立的 `QuickToolsLauncher.exe` 进程中执行：

- Windows 会在右键菜单调用返回约 5 秒后关闭托管扩展的系统 COM 代理（`dllhost.exe`）；
  独立进程不随代理退出，因此耗时任务和进度/结果窗口不会被中途结束；
- 适合 `proc.runSync`、构建、下载、`git clone`、大文件哈希等耗时任务；
- **不能**调用 `ui.beginRename`（没有可用的 Explorer 视图）；
- 可以调用 `ui.select`、`ui.notify`、`ui.input`、`ui.pickFile`、`ui.toast` 等；
- 超时默认 60 秒，可设置到 600 秒，或设为 0 不限制墙钟时间。

---

## 3. Rhai 语法速览

QuickTools 内嵌 [Rhai](https://rhai.rs/) 脚本引擎。它语法接近 JavaScript/Rust，无需编译。

```rhai
// 变量
let name = "Demo";
let count = 3;

// 条件
if count > 2 {
    system.log("count 很大");
} else {
    system.log("count 很小");
}

// 数组和对象（map）
let items = ["a", "b"];
let options = #{ cwd: system.baseDir, hidden: true };

// 循环
for item in items {
    system.log(item);
}

// 函数
fn greet(who) {
    return "你好，" + who;
}
system.log(greet("QuickTools"));

// 字符串插值（反引号）
system.log(`当前目录：${system.baseDir}`);

// 错误处理
try {
    fs.removeDirAll("build");
} catch (err) {
    ui.alert("清理失败：" + err);
}

// 主动抛错
if !proc.hasProgram("git") {
    throw "未找到 git";
}
```

常用规则：

- 语句结尾分号可选，但建议保留；
- 字符串用双引号，多行文本可用反引号；
- `#{ key: value }` 是对象/映射，用 `map.key` 或 `map["key"]` 访问；
- 数组用 `[ ... ]`，下标从 0 开始；
- `==`、`!=`、`<`、`>` 比较，`&&`、`||` 组合条件；
- 顶层脚本从上到下执行；也可以定义函数后调用；
- 脚本返回值会被忽略。

---

## 4. 内置对象

脚本作用域中预置四个对象：

| 对象 | 用途 |
| --- | --- |
| `system` | 当前目录、选中项、环境变量、日志、版本等上下文 |
| `fs` | 文件与目录操作 |
| `proc` | 启动程序、同步/异步进程、提权、打开文件 |
| `ui` | Explorer 集成、剪贴板、提示框、输入框、刷新 |

另外，`fs`/`ui`/`proc` 返回的路径是 `Path` 类型，可直接继续调用 `.join()`、`.name` 等。

---

### 4.1 `system`

#### 属性

| 名称 | 类型 | 说明 |
| --- | --- | --- |
| `baseDir` | Path | 当前命令的基础目录；无可用目录时为空 Path，用 `hasBaseDir` 判断。 |
| `hasBaseDir` | bool | 是否有基础目录。 |
| `selected` | Path[] | 右键选中的文件/文件夹路径列表。 |
| `scope` | string | `directory`、`background`、`drive`、`file`、`multiple`。 |
| `mode` | string | 当前脚本模式：`inline` 或 `background`。 |
| `dryRun` | bool | 是否 dry-run。 |
| `origin` | string | 脚本来源（内联描述或文件路径）。 |
| `version` | string | QuickTools 版本。 |
| `configDir` | Path | `commands.json` 所在目录。 |
| `localAppData` | Path | `%LOCALAPPDATA%`。 |
| `homeDir` | Path | 当前用户主目录。 |
| `tempDir` | Path | 系统临时目录。 |
| `commandId` | string | 当前命令的 `id`。 |
| `commandTitle` | string | 当前命令的原始 `title`（未展开占位符）。 |
| `params` | map | `action.params` 与运行时参数合并后的对象；可以直接访问 `system.params.name`。 |

#### 方法

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `env(name)` | string | 读取环境变量；不存在时返回空字符串。 |
| `envOr(name, fallback)` | string | 读取环境变量；不存在时返回 `fallback`。 |
| `log(message)` | () | 写入 `%LOCALAPPDATA%\QuickTools\logs\shell.log`。 |
| `uuid()` | string | 生成 GUID。 |
| `timestamp()` | i64 | 当前 Unix 毫秒时间戳。 |
| `expand(text)` | string | 展开 `%VAR%` 形式的环境变量。 |
| `folder(name)` | Path | 获取 Windows 已知文件夹，会遵循 OneDrive 等重定向。名称大小写不敏感。 |
| `jsonParse(text)` | 任意 | 把 JSON 文本解析为 Rhai 值（对象、数组、字符串、数字、布尔、`()`）。 |
| `jsonStringify(value)` | string | 把 Rhai 值序列化为紧凑 JSON。 |
| `jsonStringify(value, pretty)` | string | `pretty: true` 时输出带缩进的多行 JSON。 |

`folder` 支持的名称：`desktop`、`downloads`、`documents`、`pictures`、`music`、`videos`、
`startup`、`startMenu`、`programFiles`、`programFilesX86`、`programData`、`public`、
`profile`、`localAppData`、`roamingAppData`。传入未知名称会报错。

示例：

```rhai
system.log("scope=" + system.scope);
let profile = system.env("USERPROFILE");
let editor = system.envOr("EDITOR", "notepad.exe");
let folder = system.baseDir.join("output");
let downloads = system.folder("downloads");
let backup = downloads.join("backup");
```

---

### 4.2 `fs`

所有相对路径都相对于 `system.baseDir`；绝对路径不受限制。写入类操作在 dry-run 下只记录日志，不真正修改磁盘。

#### 路径与目录

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `newFolder(name)` | Path | 在 `baseDir` 下创建文件夹；默认自动避免重名。 |
| `newFolder(name, options)` | Path | 同上。`options`：`parent`（Path/string）、`unique`（bool，默认 true）。 |
| `mkdir(path)` | Path | 递归创建目录（等同 `create_dir_all`）。 |
| `list(path)` | Path[] | 列出直接子项，按名称排序；最多 10000 项。 |
| `walk(path)` | Path[] | 递归遍历目录。默认包含文件和目录，最多 10000 项。 |
| `walk(path, options)` | Path[] | `options`：`recursive`（默认 true）、`maxDepth`（默认 32，最大 64）、`includeFiles`（默认 true）、`includeDirs`（默认 true）、`followLinks`（默认 false）。 |
| `glob(pattern)` | Path[] | 在 `system.baseDir` 下按通配符查找。`*`、`?` 不跨目录，`**` 跨目录，大小写不敏感。 |
| `glob(pattern, options)` | Path[] | `options.root` 指定搜索根目录；不指定时使用 `system.baseDir`。 |
| `fileName(path)` | string | 文件名（含扩展名）。 |
| `parent(path)` | Path | 上级目录。 |
| `absolute(path)` | Path | 将相对路径解析为基于 `baseDir` 的路径。 |
| `exists(path)` | bool | 路径是否存在。 |
| `isFile(path)` | bool | 是否是文件。 |
| `isDir(path)` | bool | 是否是目录。 |
| `size(path)` | i64 | 文件大小（字节）。 |
| `stat(path)` | map | 读取文件/目录元数据，字段见下表。 |

`stat` 返回的 map：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `size` | i64 | 字节数；目录通常为 0。 |
| `createdMs` / `modifiedMs` / `accessedMs` | i64 | Unix 毫秒时间戳；不可用时为 0。 |
| `isDir` / `isFile` | bool | 类型判断。 |
| `isSymlink` | bool | 是否是符号链接（不会跟随链接读取目标属性）。 |
| `readonly` / `hidden` | bool | Windows 只读/隐藏属性。 |
| `attributes` | i64 | 原始 `FILE_ATTRIBUTE_*` 位掩码。 |

```rhai
let info = fs.stat("large.bin");
if info.size > 100 * 1024 * 1024 {
    ui.alert("文件超过 100 MiB");
}
system.log("修改时间：" + info.modifiedMs);
```

#### 文件读写

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `newFile(name)` | Path | 在 `baseDir` 下创建空文件。 |
| `newFile(name, content)` | Path | 创建文件并写入 UTF-8 内容；默认不覆盖已有文件。 |
| `newFile(name, content, options)` | Path | `options`：`parent`、`overwrite`（默认 false）。 |
| `newFile(name, options)` | Path | 创建空文件，可指定 `parent`/`overwrite`。 |
| `readText(path)` | string | 读取文本，自动识别 UTF-8 BOM、UTF-16 LE/BE BOM；没有 BOM 时先按 UTF-8，失败后按系统 ANSI 代码页。最大 8 MiB。 |
| `readText(path, options)` | string | `options.encoding` 强制使用指定编码，见下表。 |
| `writeText(path, text)` | Path | 以 UTF-8（无 BOM）写入文本并覆盖原内容，自动创建父目录，最大 8 MiB。 |
| `writeText(path, text, options)` | Path | `options.encoding` 指定写入编码。 |
| `readBytes(path)` | Blob | 读取二进制内容，最大 8 MiB。结果支持 `.len`、`.to_array()`、`.as_string()` 等 Blob 操作。 |
| `writeBytes(path, bytes)` | Path | 写入二进制内容，自动创建父目录，最大 8 MiB。 |
| `hash(path)` | string | 计算文件的 SHA-256，返回小写十六进制。 |
| `hash(path, algorithm)` | string | 指定 `sha256`（默认）、`sha512` 或 `md5`；大小写、连字符不敏感。 |
| `appendText(path, text)` | Path | 追加 UTF-8 文本，自动创建父目录。 |

`encoding` 可选值：

| 值 | 说明 |
| --- | --- |
| `auto` | 仅用于读取：按 BOM → UTF-8 → ANSI 的顺序判断。 |
| `utf8` | UTF-8，无 BOM。 |
| `utf8bom` | 带 BOM 的 UTF-8。 |
| `utf16le` | UTF-16 小端；写入时包含 BOM。 |
| `utf16be` | UTF-16 大端；写入时包含 BOM。 |
| `ansi` | 系统当前 ANSI 代码页（`GetACP`）；无法表示的字符会报错。 |

```rhai
let raw = fs.readBytes("data.bin");
if raw.len > 1024 * 1024 {
    throw "文件太大";
}

fs.writeText("config.ini", "[main]\n", #{ encoding: "utf8bom" });
fs.writeText("legacy.txt", "中文", #{ encoding: "ansi" });
let text = fs.readText("legacy.txt", #{ encoding: "ansi" });

system.log("sha256=" + fs.hash("data.bin"));
system.log("sha512=" + fs.hash("data.bin", "sha512"));
system.log("md5=" + fs.hash("data.bin", "md5"));
```

> `md5` 仅用于兼容仍只公布 MD5 的旧下载页；安全校验请使用 SHA-256。

#### 复制、移动、删除、回收

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `copy(from, to)` | Path | 复制单个文件（源必须是文件）。目标已存在时默认报错。 |
| `copy(from, to, options)` | Path | `options.conflict` 指定冲突策略。 |
| `copyDir(from, to)` | Path | 递归复制目录。目标已存在时默认报错。 |
| `copyDir(from, to, options)` | Path | `options.conflict` 指定冲突策略；`overwrite` 时合并到已有目录。 |
| `move(from, to)` | Path | 移动文件或目录；跨卷时自动退化为复制 + 删除源。 |
| `move(from, to, options)` | Path | `options.conflict` 指定冲突策略；目录合并时使用 `overwrite` 语义。 |
| `removeFile(path)` | () | 删除文件。 |
| `removeDir(path)` | () | 删除空目录。 |
| `removeDirAll(path)` | () | 递归删除目录及其内容。**请谨慎使用。** |
| `recycle(paths)` | () | 移入回收站。`paths` 可以是单个路径或 Path[]，相对路径基于 `baseDir`。 |

`conflict` 冲突策略：

| 值 | 行为 |
| --- | --- |
| `error`（默认） | 目标已存在时返回错误，不修改任何文件。 |
| `overwrite` | 覆盖文件；目录会合并，同名文件被替换。 |
| `rename` | 自动改用 `名称 (2).ext`、`名称 (3).ext`…，不会覆盖已有文件。 |

安全限制：

- 源和目标相同时直接报错，避免 `fs.copy` 把文件写到自身导致截断；
- `copyDir` / `move` 不能把文件夹放进它自己的子目录，否则会无限递归，脚本会收到错误；
- 路径判断会规范化 `/`、`\`、`.` 和 `..`，并且大小写不敏感。

```rhai
// 复制并自动改名，不覆盖已有文件
let backup = fs.copy("data.json", "data.backup.json", #{ conflict: "rename" });

// 把整个目录合并到已有备份目录
fs.copyDir(system.baseDir, system.folder("documents").join("backup"), #{ conflict: "overwrite" });
```

`recycle` 通过 Windows Shell 执行，支持文件和目录；dry-run 下只记录日志。回收站不可用、
文件过大或位于不支持回收站的位置时，Windows 可能提示是否永久删除；需要无条件永久删除时
使用 `removeFile` / `removeDirAll`。等待该确认的时间不计入脚本超时。

示例：创建一个项目骨架

```rhai
let dir = fs.newFolder("MyProject");
fs.mkdir(dir.join("src"));
fs.writeText(dir.join("README.md"), "# MyProject\n");
fs.writeText(dir.join("src").join("main.rs"), "fn main() {}\n");
```

#### `Path` 类型

| 属性/方法 | 类型 | 说明 |
| --- | --- | --- |
| `.path` / `.to_string()` | string | 完整路径（Windows 反斜杠形式）。 |
| `.slash` | string | 完整路径，所有反斜杠替换为正斜杠，如 `D:/a/1.txt`。 |
| `.name` | string | 文件名（含扩展名）。 |
| `.stem` | string | 不含扩展名的文件名。 |
| `.parent` | Path | 上级目录。 |
| `.exists` | bool | 是否存在。 |
| `.isFile` / `.isDir` | bool | 类型判断。 |
| `.isAbsolute` | bool | 是否绝对路径。 |
| `.join(segment)` | Path | 拼接路径。 |
| `.withExtension(ext)` | Path | 替换扩展名（`"md"` 或 `".md"` 均可）。 |

```rhai
let readme = fs.absolute("docs/README.md");
system.log(readme.name);          // README.md
system.log(readme.stem);          // README
system.log(readme.parent.name);   // docs
```

---

### 4.3 `proc`

#### 查询程序

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `hasProgram(program)` | bool | 是否能通过 PATH 或 App Paths 找到程序。 |
| `which(program)` | string | 返回完整路径（PATH/App Paths）；找不到时为空字符串。 |

#### 启动进程

`run` 是**异步**的：立即返回 `Process` 句柄，不等待程序结束。适合在 inline 脚本中启动程序。

```rhai
proc.run("notepad.exe", ["file.txt"]);
```

`run` 的重载：

```rhai
proc.run(program)
proc.run(program, args)          // args 是数组
proc.run(program, options)       // options 是 map
proc.run(program, args, options)
```

`options` 字段：

| 字段 | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| `cwd` | Path/string | `system.baseDir` | 工作目录。 |
| `hidden` | bool | true | 使用 `CREATE_NO_WINDOW`，不显示控制台窗口。 |
| `newConsole` | bool | false | 使用 `CREATE_NEW_CONSOLE` 打开新控制台。 |
| `env` | map | 无 | 追加/覆盖环境变量，例如 `#{ FOO: "bar" }`。 |
| `input` | string | 无 | 写入子进程 stdin 的文本；写完后关闭 stdin。适合向 `findstr`、脚本等提供输入。 |

`Process` 句柄：

| 属性/方法 | 返回 | 说明 |
| --- | --- | --- |
| `.id` | i64 | 进程 ID。 |
| `.stdout` / `.stderr` | string | 目前捕获到的输出（UTF-8，失败时按 OEM 代码页解码）。 |
| `.exitCode` | i64 | 退出码；运行中为 `-1`。 |
| `.isRunning` | bool | 是否仍在运行。 |
| `.wait()` | map | 无限等待，返回结果 map。 |
| `.wait(timeoutMs)` | map | 最多等待指定毫秒；`0` 表示无限。 |
| `.waitFor(timeoutMs)` | bool | 最多等待指定毫秒，返回是否已退出。 |
| `.kill()` | () | 终止进程。 |

结果 map 字段：`exited`、`code`、`timedOut`、`stdout`、`stderr`。

脚本结束后，通过 `proc.run` 启动的子进程会继续运行，但捕获 `stdout` / `stderr` 的读取线程属于
脚本进程，会随脚本进程退出而关闭。需要拿到完整输出或让子进程可靠地写完输出，请在脚本内调用
`.wait()` / `.waitFor()`，或直接使用 `runSync`。

```rhai
let p = proc.run("cmd.exe", ["/C", "ping", "127.0.0.1", "-n", "2"]);
let result = p.wait(5000);
if result.timedOut {
    p.kill();
    ui.alert("命令超时");
}
```

`runSync` 同步执行并等待，返回同样的结果 map：

```rhai
let result = proc.runSync("git", ["status", "--short"], #{
    cwd: system.baseDir,
    timeoutMs: 20000
});
if result.code != 0 {
    throw "git status 失败：" + result.stderr;
}
system.log(result.stdout);
```

`runSync` 的重载与 `run` 相同；`options` 额外支持：

| 字段 | 默认 | 说明 |
| --- | --- | --- |
| `timeoutMs` | 30000 | 超时；`0` 表示无限。 |
| `killOnTimeout` | true | 超时后是否终止子进程。 |

**inline 模式不建议使用 `runSync`**：会阻塞菜单线程，且脚本默认只有 2 秒。请在 `background` 模式下使用。

#### 以管理员身份启动

```rhai
proc.runElevated("wt.exe", ["-d", system.baseDir.path]);
```

`runElevated` 的重载与 `run` 相同，`options` 额外支持：

| 字段 | 默认 | 说明 |
| --- | --- | --- |
| `wait` | false | 是否等待进程退出。 |
| `timeoutMs` | 60000 | `wait: true` 时的等待上限；`0` 表示无限。 |

返回 map：`{ started: true }`，等待时可能包含 `code`、`timedOut`。**提权进程无法捕获 stdout/stderr**（Windows 的 `runas` 限制）。

#### 打开文件/文件夹/URL

```rhai
proc.open(system.baseDir.join("README.md"));
proc.open("https://example.com");
```

使用系统默认程序打开，相当于资源管理器双击。异步，不等待。

#### 调用其他应用的 Shell 动作

```rhai
proc.shellVerb("WeTypeFileTransfer", system.selected[0]);
```

调用文件或文件夹上已注册的 Shell 动词，也就是“显示更多选项”里由其他软件添加的菜单项。
`verb` 是注册表里的动词名，例如微信输入法隔空传送的 `WeTypeFileTransfer`。
找不到动词或执行失败时脚本会报错。多个文件可以对每个路径分别调用；微信输入法会把它们
汇总到同一个隔空传送窗口。

#### 查找与解除占用

```rhai
let report = proc.fileLocks(system.selected);
system.log("占用进程数：" + report.processes.len());

let result = proc.unlock(system.selected, #{ includeExplorer: true });
system.log("已结束：" + result.terminated.len());
```

`fileLocks` 和 `unlock` 使用 Windows 的 Restart Manager 找出正在使用目标文件的进程。
参数可以是单个路径或路径数组，文件夹会递归展开为其中的文件（Restart Manager 只接受
文件资源，不能直接查询文件夹）。`unlock` 会**强制结束**检测到的进程，因此未保存的数据
可能丢失。

`options` 字段：

| 字段 | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| `includeExplorer` | bool | false | 是否允许结束 `explorer.exe`。结束资源管理器会关闭所有文件夹窗口，通常会自动重启。 |
| `includeServices` | bool | false | 是否允许结束服务进程。默认跳过所有服务，避免误杀系统服务。 |
| `protect` | string/array | 无 | 额外保护的进程或服务名（不区分大小写，可省略 `.exe`）。只能增加保护，不能移除内置保护。 |
| `maxFiles` | i64 | 10000 | 文件夹最多展开多少个文件；超过后停止并返回 `truncated: true`。 |
| `waitMs` | i64 | 800 | 结束进程后等待其退出并复查占用的毫秒数，最大 10000。 |

`fileLocks` 返回 map：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `processes` | array | 占用进程列表，每项含 `pid`、`name`、`service`、`appType`、`restartable`。 |
| `files` | i64 | 实际检查的文件数。 |
| `truncated` | bool | 文件夹内文件过多，未全部检查。 |
| `unchecked` | i64 | 无法读取占用信息的文件数（例如 `pagefile.sys`、受保护的系统文件）。 |

`appType` 可能是 `application`、`otherWindow`、`service`、`explorer`、`console`、`critical`
或 `unknown`。

`unlock` 返回的 map 包含上面的字段，另外还有：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `dryRun` | bool | 是否为干跑（干跑只检测，不结束进程）。 |
| `terminated` | array | 已成功结束的进程。 |
| `skipped` | array | 因保护规则跳过的进程，额外含 `reason`。 |
| `failed` | array | 结束失败的进程，额外含 `error`。 |
| `remaining` | array | 操作后复查仍然存在的占用进程。 |
| `ok` | bool | `remaining` 和 `failed` 都为空。 |

安全规则：

- 永远不会结束当前 QuickTools 进程、系统关键进程（如 `System`、`csrss`、`lsass`、`svchost`）
  以及 Restart Manager 标记为 critical 的进程。
- 结束进程前会核对进程启动时间，PID 被复用时不会误杀新进程。
- 打开其他用户或管理员权限的进程需要相应权限；权限不足时该进程会出现在 `failed` 中。
- 系统文件、分页文件等可能无法查询占用信息，会计入 `unchecked`；所有文件都无法查询时
  `fileLocks` / `unlock` 会抛出错误。
- 结束进程不会保存文档。交互命令应先列出进程并让用户确认，默认预设“解除占用”就是这样做的。

---

### 4.4 `ui`

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `beginRename(path)` | bool | 进入重命名。inline 专用。返回 `true` 表示复用当前 Explorer 视图，`false` 表示打开了文件夹窗口。 |
| `select(path)` | bool | 在 Explorer 中选中目标；目标不在当前视图时打开其所在文件夹。`true` 表示复用了当前视图。 |
| `copy(text)` | () | 写入文本到剪贴板。 |
| `copyFiles(paths)` | () | 把文件/文件夹以文件列表形式写入剪贴板，之后可在 Explorer 中粘贴。`paths` 可以是单个路径或 Path[]。 |
| `pasteText()` | string | 读取剪贴板文本；剪贴板没有文本时返回空字符串。 |
| `pasteFiles()` | Path[] | 读取剪贴板中的文件列表；没有文件时返回空数组。 |
| `notify(text)` | () | 弹出信息框（阻塞）。 |
| `alert(text)` | () | 弹出警告框（阻塞）。 |
| `error(text)` | () | 弹出错误框（阻塞）。 |
| `confirm(text)` | bool | 是/否确认框；dry-run 下返回 `false`。 |
| `input(prompt)` | string | 弹出输入框，返回输入内容；取消时返回空字符串。 |
| `input(prompt, default)` | string | 同上，第二个参数是初始文本。 |
| `input(prompt, options)` | string | 同上，`options` 见下表。 |
| `inputResult(prompt)` | map | 返回 `#{ ok: bool, value: string, dryRun: bool }`，可区分“取消”和“输入了空字符串”。 |
| `inputResult(prompt, default)` | map | 同上，第二个参数是初始文本。 |
| `inputResult(prompt, options)` | map | 同上。 |
| `refresh(path)` | () | 通知资源管理器刷新该路径。 |
| `pickFile()` / `pickFile(options)` | map | 打开系统文件选择器，返回 `#{ ok: bool, path: Path, paths: Path[], dryRun: bool }`。 |
| `pickFiles()` / `pickFiles(options)` | map | 多选文件，`options.multiple` 强制为 true。 |
| `pickFolder()` / `pickFolder(options)` | map | 选择文件夹，返回结构同上。 |
| `toast(text)` | () | 显示 Windows 通知气泡，不阻塞脚本。 |
| `toast(text, options)` | () | `options.title`（默认 `QuickTools`）、`options.durationMs`（默认 5000，范围 1000–30000）。 |
| `progress(text)` | () | 显示带取消按钮的进度窗口，`text` 是主标题。`fs.hash` 会自动更新进度。 |
| `progress(text, options)` | () | `options.title`（默认 `QuickTools`）。 |
| `progressDone()` | () | 关闭进度窗口；脚本结束时也会自动关闭。 |
| `loading(text)` | () | 显示加载窗口（不确定进度，无取消按钮），适合无法报告进度的耗时操作。 |
| `loading(text, options)` | () | `options.title`（默认 `QuickTools`）。 |
| `loadingDone()` | () | 关闭加载窗口；脚本结束时也会自动关闭。 |

`ui.toast` 的托盘气泡由脚本所在进程持有：`background` 模式会在气泡到期后才退出该进程；`inline`
模式的宿主进程会在菜单调用返回约 5 秒后被 Windows 关闭，气泡可能提前消失。需要让用户确认看到的
提示，请使用 `ui.notify`（阻塞对话框）或把脚本改为 `background` 模式。

选择器的 `options`：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `title` | string | 对话框标题。 |
| `initialDir` | Path/string | 初始目录，相对于 `system.baseDir`。 |
| `filters` | 数组 | 每项是 `"*.txt"` 或 `#{ name: "文本", pattern: "*.txt" }`。 |
| `multiple` | bool | 是否允许多选；`pickFiles` 始终为 true。 |

```rhai
let picked = ui.pickFiles(#{ title: "选择源文件", filters: ["*.log", #{ name: "文本", pattern: "*.txt" }] });
if picked.ok {
    for path in picked.paths {
        system.log("选中：" + path.path);
    }
} else if !picked.dryRun {
    ui.notify("已取消");
}

ui.toast("处理完成", #{ title: "QuickTools", durationMs: 3000 });
```

进度窗口和加载窗口：

```rhai
// 计算哈希：显示文件名、百分比和“取消”按钮
ui.progress("正在计算哈希");
let cancelled = false;
try {
    for path in files {
        system.log(path.name + " = " + fs.hash(path, "sha256"));
    }
} catch (err) {
    if err == "已取消" { cancelled = true; } else { throw err; }
}
ui.progressDone();
if !cancelled {
    ui.notify("计算完成");
}

// 任何耗时操作：不需要报告进度，加载动画也会持续运行
ui.loading("正在同步文件");
proc.runSync("robocopy", ["src", "dst"], #{ timeoutMs: 0 });
ui.loadingDone();
```

- 窗口运行在独立的 UI 线程上，自带消息循环；即使脚本线程阻塞在 `proc.runSync`、
  `proc.wait` 等调用里，加载动画也不会卡住。两个模式都可以使用。
- `ui.progress` 带“取消”按钮，`fs.hash` 会在计算过程中自动更新文件名、总量和百分比；
  点击取消后 `fs.hash` 抛出 `已取消`。`ui.loading` 不带取消按钮，用于无法报告进度的操作。
- 窗口已打开时再次调用只更新文字，不会重复打开；`progressDone` / `loadingDone`
  都会关闭当前窗口。
- 关闭窗口（取消、Esc 或右上角 ×）会把窗口标记为已取消；如果此时 `fs.hash` 正在运行，
  它会立即停止并抛出 `已取消`。其他前台调用不会被中断。
- 脚本正常结束或抛出错误时，尚未关闭的窗口会自动关闭；`dry-run` 下只写日志。

dry-run 下选择器不会弹出，返回 `ok: false`、`dryRun: true`；`toast` 只写日志。选择器等待用户操作的时间不计入脚本超时。

剪贴板说明：

- `copyFiles` 写入的是 `CF_HDROP` 文件列表，不是文本；在 Explorer 中粘贴会复制文件。
  它只表示“复制”，不表示“剪切”。
- `copyFiles` 的相对路径基于 `system.baseDir` 解析；最多写入 10000 个路径，空列表会报错。
- `pasteText` / `pasteFiles` 从系统剪贴板读取。读取不到对应格式时返回空字符串/空数组，不报错。
- dry-run 下 `copyFiles` 不写剪贴板，`pasteText` / `pasteFiles` 返回空值，方便测试脚本。

```rhai
// 复制选中文件，之后可在 Explorer 中粘贴
ui.copyFiles(system.selected);

// 把剪贴板里的文件移动到当前目录
for path in ui.pasteFiles() {
    fs.move(path, system.baseDir.join(path.name));
}

// 使用剪贴板文本作为文件名
let name = ui.pasteText();
if name != "" {
    fs.newFile(name, "created from clipboard");
}
```

`input` / `inputResult` 的 `options`：

| 字段 | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| `title` | string | `QuickTools` | 对话框标题。 |
| `initial` | string | 空 | 初始文本，打开时会全选，直接输入即可替换。 |
| `multiline` | bool | false | 多行输入，Enter 换行；点“确定”提交。 |
| `password` | bool | false | 密码模式，内容显示为圆点。不能与 `multiline` 同时为 true。 |

说明：

- `default` 是 Rhai 的保留关键字，不能直接写成 map 键，所以初始文本字段名为 `initial`；也可以使用 `ui.input(prompt, "初始文本")`。
- 输入框是模态阻塞的，inline 和 background 模式都可以使用；等待输入的时间不计入脚本超时。
- 输入文本最多 32767 个 UTF-16 代码单元。
- `password: true` 只影响显示，脚本拿到的仍是明文；dry-run 日志中会隐藏初始值。
- 取消时 `input` 返回空字符串；如果需要区分取消和空输入，使用 `inputResult`，判断 `result.ok`。
- dry-run 下不弹窗，`input` 直接返回 `initial`（没有则为空字符串），`inputResult` 返回 `ok: true`、`dryRun: true`。
- 所有提示框、确认框和输入框使用自绘的 Windows 11 风格界面，跟随系统浅色/深色主题；
  Enter 触发主按钮，Esc 触发次按钮（确认框为“否”），Tab 在输入框和按钮之间切换。
- 多行输入会把初始文本中的 `\n` 或 `\r` 统一成 `\r\n` 显示，返回的文本也使用 `\r\n`。
  这是 Windows EDIT 控件的换行要求，脚本比较文本时请注意。
- 只有在自绘对话框无法创建时，提示框和确认框才会回退到系统 MessageBox。

```rhai
// 简单场景：取消视为空
let name = ui.input("项目名称", #{ initial: "MyProject", title: "新建项目" });
if name != "" {
    let dir = fs.newFolder(name);
    ui.beginRename(dir);
}

// 需要区分取消：
let result = ui.inputResult("提交信息", #{ multiline: true, title: "Git 提交" });
if !result.ok {
    ui.notify("已取消提交");
} else {
    proc.runSync("git", ["commit", "-m", result.value], #{ cwd: system.baseDir });
}
```

`ui.beginRename` 在 `background` 模式下会直接报错。需要后台任务结束后再命名时，可以：

1. 用 `inline` 脚本先创建文件夹并 `beginRename`，然后用 `proc.run` 启动后台工作；或
2. 用 `background` 完成工作后调用 `ui.select`，让用户自己重命名。

dry-run 下所有 UI 操作只写日志：不弹窗、不打开窗口、不写剪贴板，剪贴板读取也返回空值。

---

## 5. 限制与安全

| 项目 | 限制 |
| --- | --- |
| 脚本源码 | 最大 256 KiB |
| 执行时间 | inline 默认 2000 ms（最大 10000）；background 默认 60000 ms（最大 600000，0 为不限） |
| Rhai 操作数 | 5,000,000 |
| 调用深度 | 64 |
| 表达式深度 | 64 |
| 字符串 | 8 MiB |
| 数组/Map | 各 10,000 项 |
| 变量/函数 | 各 256 |
| 文件读写 | 单次文本 8 MiB |
| 剪贴板文本 | 单次读取 8 MiB |
| 剪贴板文件列表 | 最多 10000 个路径 |
| 输入框文本 | 最多 32767 个 UTF-16 代码单元（约 32K 字符） |
| 进程输出捕获 | 每个流 1 MiB，超出继续排空但不保存 |
| 目录遍历 | `walk` / `glob` 最多 10000 项 |
| 脚本导入 | 支持 `import`（内联脚本从配置目录、文件脚本从脚本目录解析）；`eval` 禁用 |

说明：

- 脚本是**可信配置**。QuickTools 不限制脚本访问文件系统或启动程序；请只编辑自己的配置目录。
- `fs.recycle` 依赖 Windows 回收站；回收站不可用或文件过大时 Windows 可能要求确认永久删除。
- 剪贴板属于用户数据：`ui.pasteText` / `ui.pasteFiles` 会读取当前剪贴板，请避免把敏感内容写入日志。
- 没有内置网络 API；需要网络时通过 `proc.run` 调用外部程序（如 `curl`、`git`）。
- 脚本失败不会自动回滚已经完成的操作（例如已经创建的文件夹、已经启动的进程）。
- 错误会写入日志；`errorUi: "dialog"` 时会额外弹窗。Inline 脚本的错误对话框会阻塞菜单线程。
- 干跑（`--dry-run`）只跳过写入、进程启动和 UI 操作；读取类操作仍会执行。
- `proc.unlock` 会强制结束占用进程，可能丢失未保存的数据；默认保护资源管理器、服务进程和系统关键进程，详细规则见 4.3 节。

---

## 6. 案例

### 6.1 新建文件夹（inline 脚本）

`fs.newFolder` 创建目录并返回路径，`ui.beginRename` 进入内联重命名。
在文件夹背景上执行时会优先复用当前 Explorer 视图；如果当前视图不可复用，
则打开父文件夹并选中新文件夹（与资源管理器自带“新建文件夹”行为一致）。

```json
{
  "id": "new-folder",
  "title": "新建文件夹",
  "icon": "shell32.dll,3",
  "scopes": ["directory", "background", "drive"],
  "order": 0,
  "action": {
    "type": "script",
    "mode": "inline",
    "timeoutMs": 2000,
    "source": [
      "let dir = fs.newFolder(\"新建文件夹\");",
      "ui.beginRename(dir);"
    ]
  }
}
```

### 6.2 新建 Git 项目（inline）

创建文件夹 → 异步启动 `git init` → 进入重命名。`proc.run` 不等待 git，因此不会卡住菜单。

```json
{
  "id": "new-git-project",
  "title": "新建 Git 项目",
  "icon": "git.exe",
  "order": 20,
  "action": {
    "type": "script",
    "mode": "inline",
    "source": [
      "let dir = fs.newFolder(\"MyProject\");",
      "if proc.hasProgram(\"git\") {",
      "    proc.run(\"git\", [\"init\"], #{ cwd: dir });",
      "} else {",
      "    ui.alert(\"未找到 git，可在终端中手动初始化\");",
      "}",
      "ui.beginRename(dir);"
    ]
  }
}
```

> `git.exe` 是控制台程序，它的嵌入图标就是通用控制台窗口。想要 Git 的彩色标志，可以把 `icon` 指向 Git for Windows 的图标文件：`C:\\Program Files\\Git\\mingw64\\share\\git\\git-for-windows.ico`（按实际安装位置调整）。

### 6.3 用 Vite 创建前端项目（background）

适合耗时较长的命令。完成后选中目录；background 模式不能自动进入重命名。

```json
{
  "id": "new-vite",
  "title": "新建 Vite 项目",
  "icon": "node.exe",
  "order": 25,
  "action": {
    "type": "script",
    "mode": "background",
    "timeoutMs": 180000,
    "errorUi": "dialog",
    "source": [
      "let dir = fs.newFolder(\"vite-app\");",
      "let result = proc.runSync(\"npm\", [\"create\", \"vite@latest\", \".\", \"--\", \"--template\", \"vanilla\"], #{ cwd: dir, timeoutMs: 120000 });",
      "if result.code != 0 { throw \"npm 失败：\" + result.stderr; }",
      "ui.select(dir);"
    ]
  }
}
```

### 6.4 新建 README 模板

```json
{
  "id": "new-readme",
  "title": "新建 README.md",
  "icon": "notepad.exe",
  "scopes": ["directory", "background", "drive"],
  "order": 40,
  "action": {
    "type": "script",
    "mode": "inline",
    "source": [
      "let dir = system.baseDir;",
      "let title = dir.name;",
      "let file = fs.newFile(\"README.md\", \"# \" + title + \"\\n\\n\", #{ overwrite: false });",
      "ui.beginRename(file);"
    ]
  }
}
```

`fs.newFile` 默认不覆盖；重复执行会报错并写日志。

### 6.5 复制路径（正斜杠）

适用于文件、文件夹、驱动器根目录、空白处和多选；多选时每行一个路径。`path.slash` 会把 `D:\a\1.txt` 转成 `D:/a/1.txt`。

```json
{
  "id": "copy-path",
  "title": "复制路径(正斜杠)",
  "icon": "shell32.dll,134",
  "scopes": ["file", "directory", "drive", "background", "multiple"],
  "order": 30,
  "action": {
    "type": "script",
    "mode": "inline",
    "source": [
      "let paths = system.selected;",
      "if paths.is_empty() && system.hasBaseDir { paths = [system.baseDir]; }",
      "if paths.is_empty() { throw \"无法确定要复制的路径\"; }",
      "let text = \"\";",
      "for path in paths {",
      "    if text != \"\" { text += \"\\n\"; }",
      "    text += path.slash;",
      "}",
      "ui.copy(text);"
    ]
  }
}
```

### 6.6 以管理员身份打开终端

```json
{
  "id": "admin-terminal",
  "title": "在此处打开管理员终端",
  "icon": "cmd.exe",
  "elevated": true,
  "order": 60,
  "action": {
    "type": "script",
    "mode": "inline",
    "source": [
      "let shell = \"cmd.exe\";",
      "let args = [\"/K\"];",
      "if proc.hasProgram(\"pwsh.exe\") {",
      "    shell = \"pwsh.exe\";",
      "    args = [\"-NoLogo\", \"-NoExit\"];",
      "} else if proc.hasProgram(\"powershell.exe\") {",
      "    shell = \"powershell.exe\";",
      "    args = [\"-NoLogo\", \"-NoExit\"];",
      "}",
      "proc.runElevated(shell, args, #{ cwd: system.baseDir });"
    ]
  }
}
```

脚本按 PowerShell 7 → Windows PowerShell 5.1 → cmd 的顺序选择可用终端，然后通过
`proc.runElevated` 请求 UAC。命令级 `elevated: true` 让菜单图标合成 UAC 盾牌；
`run` 动作也可以继续在 `action` 内用 `elevated: true` 自动加盾牌。

### 6.7 清理构建目录（带确认）

```json
{
  "id": "clean-build",
  "title": "清理 build 目录",
  "icon": "shell32.dll,32",
  "scopes": ["directory", "background", "drive"],
  "order": 70,
  "action": {
    "type": "script",
    "mode": "background",
    "errorUi": "dialog",
    "source": [
      "let dir = system.baseDir.join(\"build\");",
      "if dir.exists {",
      "    if ui.confirm(\"确定删除 \" + dir.path + \" 吗？\") {",
      "        fs.removeDirAll(dir);",
      "        ui.notify(\"已清理 build\");",
      "    }",
      "} else {",
      "    ui.notify(\"没有 build 目录\");",
      "}"
    ]
  }
}
```

### 6.8 遍历选中项并批量处理

```rhai
for path in system.selected {
    if path.isFile && path.name.ends_with(".txt") {
        let text = fs.readText(path);
        fs.writeText(path.withExtension(".bak"), text);
    }
}
ui.refresh(system.baseDir);
```

### 6.9 使用独立脚本文件

`commands.json`：

```json
{
  "configVersion": 2,
  "commands": [
    {
      "id": "new-project",
      "title": "新建项目",
      "icon": "Code.exe",
      "order": 10,
      "action": {
        "type": "script",
        "mode": "background",
        "file": "scripts/new-project.rhai",
        "timeoutMs": 120000,
        "errorUi": "dialog"
      }
    }
  ]
}
```

`%LOCALAPPDATA%\QuickTools\scripts\new-project.rhai`：

```rhai
let dir = fs.newFolder("project-" + system.timestamp());
fs.writeText(dir.join("README.md"), "# 新项目\n");
fs.mkdir(dir.join("src"));

let result = proc.runSync("git", ["init"], #{ cwd: dir, timeoutMs: 15000 });
if result.code != 0 {
    throw "git init 失败：" + result.stderr;
}

ui.select(dir);
```

### 6.10 dry-run 检查

```powershell
# 查看实际加载的命令（--json 便于脚本处理）
QuickToolsLauncher.exe --list
QuickToolsLauncher.exe --list --json

# 校验 JSON、脚本语法，并检查图标来源
QuickToolsLauncher.exe --check-config --check-icons

# 只打印将要执行的操作
QuickToolsLauncher.exe --command new-project --path D:\workspace\demo --dry-run

# 给命令传参数（脚本中通过 system.params 读取）
QuickToolsLauncher.exe --command new-project --path D:\workspace\demo --param name=demo --dry-run

# 使用临时配置文件
QuickToolsLauncher.exe --config D:\test\commands.json --list

# 打开配置/日志
QuickToolsLauncher.exe --open-config
QuickToolsLauncher.exe --open-log

QuickToolsLauncher.exe --version
```

| 选项 | 说明 |
| --- | --- |
| `--list [--json]` | 列出命令；`--json` 输出完整字段（包括 requirements、action）。 |
| `--check-config` | 校验配置与脚本语法；运行条件不满足时输出提示。 |
| `--check-icons` | 检查 `icon` 是否能解析为文件或程序。 |
| `--init-config` | 创建默认配置文件并输出路径。 |
| `--command <id>` | 执行指定命令，需要配合 `--path` / `--scope`。 |
| `--path <路径>` | 模拟右键的路径；缺省为当前目录。 |
| `--scope <scope>` | 覆盖自动推断的作用域。 |
| `--param key=value` | 向脚本传入参数；可重复，值始终是字符串。 |
| `--dry-run` | 跳过写入、进程启动和 UI 操作，只记录日志。 |
| `--config <文件>` | 使用指定配置文件。 |
| `--open-config` / `--open-log` | 用默认程序打开配置文件 / 日志。 |
| `--version` | 输出版本。 |

### 6.11 用 pwsh 打开 .ps1

`extensions` 让命令只对 `.ps1` 文件显示。`-NoExit` 保留窗口查看输出，`-ExecutionPolicy Bypass` 只对本次运行生效；文件右键时工作目录会自动设为脚本所在目录。`requiresProgram` 让没有安装 PowerShell 7 的机器直接隐藏该命令。

```json
{
  "id": "pwsh-open",
  "title": "使用 pwsh 打开",
  "icon": "pwsh.exe",
  "scopes": ["file"],
  "extensions": ["ps1"],
  "requiresProgram": "pwsh.exe",
  "order": 20,
  "action": {
    "type": "run",
    "executable": "pwsh.exe",
    "arguments": ["-NoLogo", "-NoExit", "-ExecutionPolicy", "Bypass", "-File", "{file}"],
    "elevated": false
  }
}
```

管理员版本把 `elevated` 改为 `true`，并把 `id`/`title` 改成不同的值即可；`elevated: true` 会自动在图标右下角合成 UAC 盾牌。

### 6.12 使用微信输入法隔空传送

选中文件或文件夹后，把每个选中项交给微信输入法注册的 `WeTypeFileTransfer` Shell 动词。
微信输入法会把它们汇总到同一个隔空传送窗口，不需要在 QuickTools 里写死微信输入法的安装路径。
`requiresShellVerb` 直接检查该动词是否已注册，不依赖安装目录，卸载或更换版本后也能正确隐藏命令。

```json
{
  "id": "wetype-transfer",
  "title": "使用微信输入法隔空传送",
  "scopes": ["file", "directory", "multiple"],
  "requiresShellVerb": "WeTypeFileTransfer",
  "order": 35,
  "action": {
    "type": "script",
    "mode": "inline",
    "timeoutMs": 10000,
    "source": [
      "if system.selected.is_empty() { throw \"没有选中文件\"; }",
      "for path in system.selected {",
      "    proc.shellVerb(\"WeTypeFileTransfer\", path);",
      "}"
    ]
  }
}
```

> Shell 动词由微信输入法安装或更新时自行注册；默认配置用 `requiresShellVerb` 检查该注册，未安装或动词未注册时命令不会出现在菜单中。没有配置运行条件时，该命令会执行失败并写入日志。

### 6.13 输入项目名称并创建（输入框）

```json
{
  "id": "new-project-prompt",
  "title": "新建项目…",
  "icon": "shell32.dll,3",
  "scopes": ["directory", "background", "drive"],
  "order": 35,
  "action": {
    "type": "script",
    "mode": "inline",
    "timeoutMs": 10000,
    "errorUi": "log",
    "source": [
      "let name = ui.input(\"项目名称\", #{ initial: \"MyProject\", title: \"新建项目\" });",
      "if name == \"\" {",
      "    system.log(\"用户取消了输入\");",
      "} else {",
      "    let dir = fs.newFolder(name);",
      "    if proc.hasProgram(\"git\") {",
      "        proc.run(\"git\", [\"init\"], #{ cwd: dir });",
      "    }",
      "    ui.beginRename(dir);",
      "}"
    ]
  }
}
```

需要多行输入或密码时：

```rhai
let message = ui.inputResult("提交信息", #{ multiline: true, title: "Git 提交", initial: "feat: " });
if message.ok {
    proc.runSync("git", ["commit", "-m", message.value], #{ cwd: system.baseDir });
}

let token = ui.inputResult("访问令牌", #{ password: true, title: "登录" });
if !token.ok { throw "已取消"; }
```

`ui.input` 取消时返回空字符串；`ui.inputResult` 的 `ok` 才是可靠的取消判断。

### 6.14 条件显示和动态标题

下面的命令只在安装了 VS Code 时出现，并在多选时显示选中数量：

```json
{
  "id": "open-in-code",
  "title": "用 VS Code 打开（{count} 项）",
  "description": "在 VS Code 中打开选中的文件",
  "icon": "Code.exe",
  "scopes": ["file", "multiple"],
  "requiresProgram": "Code.exe",
  "order": 10,
  "action": {
    "type": "run",
    "executable": "Code.exe",
    "arguments": ["-g", "{files}"],
    "errorUi": "dialog"
  }
}
```

`requiresProgram` / `requiresEnv` / `requiresPath` / `requiresShellVerb` 不满足时，命令不会出现在菜单里；`--check-config`
会给出提示。

需要「安装任意一个即可」时（例如 QQ 或微信），使用 `requiresAny`。数组里每个对象是一组
AND 条件，组与组之间是 OR；顶层 `requires*` 仍然要全部满足：

```json
{
  "id": "send-to-chat",
  "title": "发送到聊天工具",
  "scopes": ["file", "directory"],
  "requiresAny": [
    { "program": "QQ.exe" },
    { "program": "Weixin.exe" }
  ],
  "action": {
    "type": "run",
    "executable": "QQ.exe",
    "arguments": ["{files}"]
  }
}
```

上面只要 `QQ.exe` 或 `Weixin.exe` 任一能在 PATH/App Paths 中找到，命令就会显示。
每个组内也可以组合多个条件，例如 `{ "program": "Weixin.exe", "shellVerb": "WeTypeFileTransfer" }`
要求两者同时满足。注意 `program` 数组在同一个组内仍是 AND：要表达多个程序的 OR，
应写成多个对象。

Windows 11 的现代右键菜单只支持「根命令 + 一层子命令」，子命令不能再包含子命令，即使把
QuickTools 放进「应用扩展」也是如此；现代菜单也不渲染 `ECF_SEPARATORBEFORE` /
`ECF_SEPARATORAFTER` 分隔线。Windows 10 经典菜单虽然允许嵌套，但本项目同样保持一层，
以保证 Windows 10 和 Windows 11 的菜单结构一致。因此 QuickTools **不支持 `group` 分组或嵌套子菜单**。配置里
如果出现 `group`，会被当作无法识别的字段忽略并在日志中给出警告。需要组织命令时，可以用
`title` 前缀（如「Git：提交」）和 `order` 排序来区分。

### 6.15 按通配符批量备份

`fs.glob` 支持 `**` 递归匹配；`conflict: "rename"` 保证同名文件不会被覆盖。

```json
{
  "id": "backup-logs",
  "title": "备份日志文件",
  "icon": "shell32.dll,3",
  "scopes": ["directory", "background", "drive"],
  "order": 80,
  "action": {
    "type": "script",
    "mode": "background",
    "source": [
      "let dir = fs.newFolder(\"logs-backup\");",
      "let logs = fs.glob(\"**/*.log\");",
      "for path in logs {",
      "    fs.copy(path, dir.join(path.name), #{ conflict: \"rename\" });",
      "}",
      "ui.toast(\"已备份 \" + logs.len + \" 个日志文件\");",
      "ui.refresh(system.baseDir);"
    ]
  }
}
```

### 6.16 查看 SHA-256（进度窗口与取消）

`ui.progress` 显示主标题和取消按钮，`fs.hash` 会自动更新文件名、当前进度和百分比。计算多个文件时先更新标题，再逐个计算；用户取消后 `fs.hash` 抛出 `已取消`，脚本自行决定是否提示。

```json
{
  "id": "view-sha256",
  "title": "查看 SHA-256",
  "description": "计算选中文件的 SHA-256，可随时取消",
  "icon": "shell32.dll,70",
  "scopes": ["file", "multiple"],
  "order": 90,
  "action": {
    "type": "script",
    "mode": "background",
    "timeoutMs": 0,
    "source": [
      "if system.selected.is_empty() { throw \"没有选中文件\"; }",
      "ui.progress(\"正在计算 SHA-256\");",
      "let count = 0;",
      "let cancelled = false;",
      "let text = \"\";",
      "try {",
      "    for path in system.selected {",
      "        count += 1;",
      "        ui.progress(\"正在计算 SHA-256（\" + count + \"/\" + system.selected.len + \"）\");",
      "        if text != \"\" { text += \"\\n\\n\"; }",
      "        text += path.name + \"\\n\" + fs.hash(path, \"sha256\");",
      "    }",
      "} catch (err) {",
      "    if err == \"已取消\" { cancelled = true; } else { throw err; }",
      "}",
      "ui.progressDone();",
      "if cancelled {",
      "    ui.notify(\"已取消\");",
      "} else {",
      "    ui.notify(text);",
      "}"
    ]
  }
}
```

`timeoutMs: 0` 让大文件计算不受墙钟时间限制；取消仍然立即生效。把 `fs.hash` 的第二个参数换成 `"md5"` 即可查看 MD5。

### 6.17 复制目录到备份（加载窗口）

有些操作无法报告进度，例如整目录复制或外部程序。用 `ui.loading` 显示不确定进度的加载窗口，脚本线程阻塞时动画仍然继续。

```json
{
  "id": "backup-folder",
  "title": "复制当前目录到备份",
  "description": "复制到同级的“目录名-backup”，期间显示加载窗口",
  "icon": "shell32.dll,4",
  "scopes": ["directory", "background"],
  "order": 91,
  "action": {
    "type": "script",
    "mode": "background",
    "timeoutMs": 0,
    "source": [
      "let source = system.baseDir;",
      "let target = source.parent.join(source.name + \"-backup\");",
      "let proceed = true;",
      "if target.isDir {",
      "    proceed = ui.confirm(\"目标已存在：\" + target.path + \"\\n继续将覆盖其中的同名文件。是否继续？\");",
      "}",
      "if proceed {",
      "    ui.loading(\"正在复制到 \" + target.name);",
      "    try {",
      "        fs.copyDir(source, target, #{ conflict: \"overwrite\" });",
      "    } catch (err) {",
      "        ui.loadingDone();",
      "        throw err;",
      "    }",
      "    ui.loadingDone();",
      "    ui.notify(\"备份完成：\" + target.path);",
      "}"
    ]
  }
}
```

复制期间没有可用的百分比，加载窗口只显示动画和主标题；`ui.loadingDone` 关闭窗口。`ui.confirm` 的等待时间不计入脚本超时。

### 6.18 解除文件/文件夹占用（内置预设）

默认配置中的“解除占用”命令（`id: "unlock"`）适用于文件、文件夹和多选。它先查找占用并让
用户确认，再强制结束检测到的进程：

```json
{
  "id": "unlock",
  "title": "解除占用",
  "icon": "shell32.dll,47",
  "scopes": ["file", "directory", "multiple"],
  "action": {
    "type": "script",
    "mode": "background",
    "timeoutMs": 120000,
    "errorUi": "dialog",
    "source": [
      "let paths = system.selected;",
      "if paths.is_empty() && system.hasBaseDir { paths = [system.baseDir]; }",
      "if paths.is_empty() { throw \"没有选中文件或文件夹\"; }",
      "let report = proc.fileLocks(paths);",
      "if report.processes.is_empty() {",
      "    ui.notify(\"未发现占用。\");",
      "    return;",
      "}",
      "let list = \"\";",
      "for process in report.processes {",
      "    list += \"- \" + process.name + \"（PID \" + process.pid + \"）\\n\";",
      "}",
      "if !ui.confirm(\"发现 \" + report.processes.len() + \" 个进程正在占用：\\n\\n\" + list + \"\\n是否强制结束？\") { return; }",
      "let result = proc.unlock(paths, #{ includeExplorer: true });",
      "ui.notify(\"已结束 \" + result.terminated.len() + \" 个进程。\");"
    ]
  }
}
```

要点：

- 必须使用 `background` 模式：扫描大文件夹或等待进程退出可能超过 inline 的 2 秒限制。
- `scopes` 要同时包含 `file`、`directory`、`multiple`，否则某一类右键位置不会出现命令。
- `ui.confirm` 的等待时间不计入超时；确认框打开期间脚本超时暂停。
- 结束 `explorer.exe`、服务进程或管理员权限进程需要显式选项或提升权限。默认预设会结束
  资源管理器（确认框中会列出），但跳过服务与系统关键进程；被跳过的进程会出现在
  `result.skipped` 中。
- 文件夹按其中每个文件查询占用；`report.truncated` 表示文件数超过 `maxFiles`，
  `report.unchecked` 表示部分文件（例如系统文件）无法读取占用信息。

---

## 7. 故障排查

| 现象 | 处理 |
| --- | --- |
| 菜单没有出现命令 | 检查 `scopes` 是否包含当前右键位置、`extensions` 是否匹配文件扩展名、`requiresProgram` / `requiresEnv` / `requiresPath` / `requiresShellVerb` / `requiresAny` 是否满足；运行 `--check-config` 或 `--list` 查看实际加载结果。 |
| `.ps1` 文件没有 pwsh 命令 | 确认 `scopes` 包含 `file`、`extensions` 包含 `ps1`。多选时还需要 `scopes` 包含 `multiple`，并且所有选中项都匹配扩展名。 |
| 图标显示为默认图标 | 运行 `--check-icons` 查看无法解析的图标来源；图标首次解析成功后会缓存，修改 `icon` 后缓存会自动失效。 |
| 配置了 `group` 但没有分组 | Windows 11 现代右键菜单只支持一层子命令（Windows 10/11 经典菜单也保持一层），不支持分组/嵌套子菜单；`group` 已被移除，出现时会被忽略并记录警告。请改用 `title` 前缀和 `order` 组织命令。 |
| 修改配置不生效 | QuickTools 每次打开菜单重新读取配置；确认编辑的是 `%LOCALAPPDATA%\QuickTools\commands.json`。 |
| JSON 报错 | 菜单会回退到内置默认配置，并写警告日志；运行 `--check-config` 查看具体位置。 |
| 脚本语法错误 | 运行 `--check-config`；脚本文件路径相对于配置目录。 |
| 脚本执行失败 | 查看 `%LOCALAPPDATA%\QuickTools\logs\shell.log`；可把 `errorUi` 设为 `dialog` 查看弹窗。 |
| `ui.beginRename` 报错 | 脚本处于 `background` 模式；改为 `inline` 或改用 `ui.select`。 |
| `ui.input` 取消后脚本继续执行 | 取消返回空字符串，与输入空字符串无法区分；需要区分时改用 `ui.inputResult` 并检查 `result.ok`。 |
| 中文输出乱码 | QuickTools 先按 UTF-8 解码进程输出，失败时使用系统 OEM 代码页；仍乱码时在命令前 `chcp 65001` 或让程序输出 UTF-8。 |
| inline 脚本超时 | 把耗时操作移到 `background` 模式；inline 默认只有 2 秒。 |
| 想确认脚本会做什么 | 用 `--dry-run` 运行；脚本中的写入、进程、UI 操作都会跳过并记录。 |
| 解除占用提示“无法读取占用信息” | 目标包含受保护或无法访问的文件（如 `System32\config\SAM`、`pagefile.sys`）。检查 `unchecked` 数量；系统文件通常需要管理员权限。 |

日志位置：

```
%LOCALAPPDATA%\QuickTools\logs\shell.log
```

