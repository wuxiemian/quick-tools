# QuickTools（快捷工具）

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

QuickTools 是一个由配置驱动的 Windows 资源管理器右键菜单扩展。它以带包标识的 MSIX 安装，通过原生 COM `IExplorerCommand` 接入 Windows 11 新版右键菜单和 Windows 10/11 的经典右键菜单。菜单命令不写死在程序里，而是在每次打开菜单时从 `%LOCALAPPDATA%\QuickTools\commands.json` 读取。

你可以把常用程序、终端、脚本和文件操作放进右键菜单。普通命令只需编辑 JSON；复杂流程可以用内置的 Rhai 脚本完成。增删命令不需要重新打包、重新安装或重启资源管理器。

> **自带菜单是示例。** 安装后默认出现的「新建文件夹」「解除占用」「在终端(管理员)中打开」「使用 pwsh 打开」「复制路径(正斜杠)」「使用微信输入法隔空传送」「在此处打开 Claude」等，都是用来演示内置能力和常见用法的示例配置，不是 QuickTools 的固定功能。它们可以全部删除、替换或新增；安装脚本只在配置文件不存在时写入默认内容。

## 功能特性

- **原生 Windows 10/11 菜单集成**：带包标识的 MSIX + COM `IExplorerCommand`，在 Windows 11 新版右键菜单和 Windows 10/11 的经典右键菜单中可用，出现在文件夹、文件夹空白处、驱动器根目录；文件上是否出现由命令的作用域和扩展名过滤决定。没有常驻服务或托盘程序，菜单打开时才由系统 COM 代理加载。
- **配置驱动，改完即生效**：每次打开菜单都会重新读取 `commands.json`（按修改时间和大小缓存），新增/删除/修改命令不需要重新打包或重启资源管理器。
- **两种动作类型**：启动程序（`run`）和执行 Rhai 脚本（`script`）。可使用脚本实现复杂的功能。
- **启动程序**：支持 PATH / App Paths 查找、绝对路径、参数占位符（`{path}`、`{file}`、`{fileName}`、`{stem}`、`{extension}`、`{count}`、`{files}` 等）；多选时 `{files}` 可作为独立参数传给程序；`elevated: true` 通过 UAC 提权并自动合成系统盾牌，`errorUi: "dialog"` 可在启动失败时弹窗。
- **按位置、文件类型和运行条件显示**：`scopes` 支持 `directory`、`background`、`drive`、`file`、`multiple`；`extensions` 可按扩展名过滤（多选时要求每个文件都匹配）；`requiresProgram` / `requiresEnv` / `requiresPath` / `requiresShellVerb` 可让命令只在满足条件时出现。受 Windows 11 现代菜单限制（经典菜单也保持一层平铺），不支持分组或嵌套子菜单（见下方“功能边界”）。
- **Rhai 脚本**：提供 `system`、`fs`、`proc`、`ui` 四组内置对象，可读写文本/二进制文件（支持 UTF-8、UTF-16、ANSI 编码）、计算 SHA-256/SHA-512/MD5、遍历目录和通配符查找、解析/生成 JSON、复制/移动/删除/回收（支持冲突策略）、访问系统已知文件夹、启动进程并向 stdin 写入输入、提权、**查找并强制解除文件/文件夹占用**、调用其他软件注册的 Shell 动词、读写剪贴板、文件/文件夹选择器、系统通知、自绘对话框、带取消按钮的进度窗口和独立线程加载窗口、在 Explorer 中选中项目；支持 inline / background 模式、超时、错误提示策略、脚本导入和命令参数。
- **Explorer 深度集成**：`fs.newFolder` 创建目录后，`ui.beginRename` 可复用当前 Explorer 视图进入内联重命名；脚本还能选中、定位、刷新视图。
- **可调试**：附带 `QuickToolsLauncher.exe`，支持 `--list [--json]`、`--check-config`、`--check-icons`、`--param`、`--open-config`、`--open-log` 和 `--dry-run`；运行日志写入 `%LOCALAPPDATA%\QuickTools\logs\shell.log`，并按大小自动轮转。
- **安装即用**：installer ZIP 内置证书校验与一次 UAC 信任流程，更新时自动清理旧证书；Release 提供 `SHA256SUMS.txt` 校验下载文件。

## 使用场景

- **开发者日常**：在项目目录右键打开终端、PowerShell 或 Claude；直接运行 `.ps1`；复制正斜杠路径粘贴到脚本、配置或 Markdown 中；用脚本初始化 Git / Vite 项目并打开编辑器。
- **文件整理**：快捷新建文件夹；批量列出、移动、复制或清理文件，危险操作前用确认框拦截；文件或文件夹被其他程序占用、无法删除或重命名时，右键强制解除占用；选中文件后直接调用微信输入法“隔空传送”发到手机或其他电脑。
- **把常用工具放进右键菜单**：给 VS Code、7-Zip、图片压缩、格式转换等任意 GUI/命令行程序配置菜单项，不需要编写 COM 代码或注册表脚本。
- **统一工作流**：把 `commands.json` 和 `.rhai` 脚本放进自己的 dotfiles 或团队仓库分发，在不同机器上按需调整程序路径。
- **安全敏感或离线环境**：从源码构建，只信任本机生成的证书；扩展本身不提供网络 API，联网行为只来自你显式调用的外部程序。

## 默认菜单（示例）

首次安装且配置文件不存在时，安装脚本会写入下面这些示例命令：

| 示例命令 | 演示的能力 | 外部依赖 |
| --- | --- | --- |
| 新建文件夹 | inline 脚本组合 `fs.newFolder` + `ui.beginRename`，创建后进入内联重命名 | 无 |
| 解除占用 | background 脚本用 Restart Manager 查找占用文件/文件夹的进程，确认后强制结束；支持文件、文件夹和多选 | 无；结束其他用户或管理员进程需要相应权限 |
| 在终端(管理员)中打开 | inline 脚本按 PowerShell 7 → Windows PowerShell 5.1 → cmd 选择终端，并通过 `elevated` 自动加 UAC 盾牌 | UAC；终端使用系统现有组件 |
| 使用 pwsh 打开 | `file` 作用域 + `extensions: ["ps1"]` 过滤 | PowerShell 7（`pwsh.exe`） |
| 使用 pwsh (管理员) 打开 | 同上，并通过 UAC 提权 | PowerShell 7、UAC |
| 复制路径(正斜杠) | inline Rhai 脚本、多选、剪贴板 | 无 |
| 使用微信输入法隔空传送 | `proc.shellVerb` 调用微信输入法注册的 `WeTypeFileTransfer` Shell 动词，支持文件和文件夹、多选 | 微信输入法 |
| 在此处打开 Claude | inline 脚本按 PowerShell 7 → Windows PowerShell 5.1 → cmd 的顺序选择可用终端并启动命令行工具 | Claude Code CLI（`claude`）；终端使用系统现有组件 |

这些命令只是起点：不需要的可以删除，想用的程序可以照着改。默认配置已经为依赖外部程序的命令声明了 `requiresProgram` / `requiresShellVerb`：没有安装 PowerShell 7、微信输入法或 Claude Code CLI 时，对应命令会从菜单中隐藏，而不是点击后才报错，也不影响其他命令。完整的字段、脚本 API 和更多案例见 **[docs/commands.md](docs/commands.md)**。

## 界面示例

在文件夹空白处右键：

![文件夹空白处的快捷工具子菜单](docs/images/quicktools-menu.png)

在 `.ps1` 文件上右键（同一套命令通过 `scopes` / `extensions` 过滤，只显示适用于当前文件类型的项）：

![.ps1 文件上的快捷工具子菜单](docs/images/quicktools-menu-file.png)

截图来自实际安装效果；实际菜单内容以你的 `commands.json` 为准。

## 系统要求与兼容性

| 项目 | 说明 |
| --- | --- |
| 操作系统 | Windows 10 x64 2004（`10.0.19041.0`）及更高版本，以及 Windows 11 x64 21H2（`10.0.22000.0`）及更高版本。Windows 10 推荐 LTSC 2021（19044）/ 22H2（19045）；Windows 11 开发与主要验证环境为 26H2。更旧的 Windows 10 版本未列入支持范围，更旧的 Windows 11 版本未逐一实测。 |
| 处理器架构 | 仅 x64。当前不提供 ARM64 安装包，ARM64 设备未验证。 |
| Windows 10 | 支持 2004（19041）及以上 x64 客户端，使用经典右键菜单。1809–1909 需要额外处理旁加载策略，未列入支持范围。 |
| Windows Server | 未测试，不作为支持平台。 |
| 右键菜单版本 | Windows 10：经典右键菜单。Windows 11：新版右键菜单和「显示更多选项」经典菜单，同一个「快捷工具」入口会同时出现在两种菜单中（已在 26H2 实测）；Windows 11 经典菜单的文件项由安装脚本补充一个按用户注册的进程内处理器。 |
| 右键位置 | 文件夹、文件夹空白处、驱动器根目录默认可用；文件上是否出现取决于命令的 `scopes` 和 `extensions`。默认配置只在 `.ps1` 文件上显示 pwsh 命令，并在所有文件上显示「解除占用」。 |
| 多选 | 支持；命令需要声明 `multiple` 作用域（示例中的「复制路径」「解除占用」支持多选）。 |
| 管理员权限 | 安装、证书更新和卸载时的证书清理需要一次 UAC；日常菜单以当前用户权限运行，`elevated: true` 的命令会单独触发 UAC。 |
| 后台常驻 | 不需要。没有常驻服务或托盘程序，菜单打开时才加载系统 COM 代理中的扩展。 |
| 网络 | 扩展本身不需要联网；示例中的 Claude 等外部程序是否联网由它们自己决定。 |

### 功能边界

- **不支持分组或嵌套子菜单**：Windows 11 现代右键菜单的结构是「根命令 + 一层子命令」，`IExplorerCommand::EnumSubCommands` 只对根命令生效；子命令再实现它也不会被渲染，把 QuickTools 放进「应用扩展」子菜单同样只有两层，现代菜单也不渲染自定义分隔线。Windows 10 的经典菜单虽然允许嵌套，但为了让 Windows 10 和 Windows 11 的菜单结构保持一致，本项目同样保持一层平铺。QuickTools 曾尝试把相同 `group` 的命令折叠成一个可点击项，点击后由自己绘制仿 Win11 的弹出菜单；但自绘弹层无法获得系统菜单的键盘焦点、无障碍和输入处理，实际交互体验明显不如原生菜单，因此该功能已移除。现在配置中的 `group` 会被当作未知字段忽略并在日志中警告；需要组织相近命令时，请使用 `title` 前缀（如「Git：提交」）和 `order` 排序。
- Windows 11 按 MSIX 包分组，无法把同一个包里的某一条命令单独提升为一级菜单项；需要独立一级项时必须拆成另一个 MSIX 包。
- 配置和脚本只保存在本机当前用户目录，不提供云同步；多机使用请自行复制配置。
- QuickTools 只负责菜单入口和命令执行，不替代文件管理器、启动器或热键工具。

## 一个完整的配置示例

配置支持 **Rhai 脚本**。例如“新建 Git 项目”可以在 JSON 中描述为：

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
      "proc.run(\"git\", [\"init\"], #{ cwd: dir });",
      "ui.beginRename(dir);"
    ]
  }
}
```

完整的配置字段、内置对象、Rhai 语法和案例见 **[docs/commands.md](docs/commands.md)**。

## 原理与架构

这是 **带包标识的 MSIX + 原生 COM `IExplorerCommand` 扩展**，而不是传统的 HKCU 注册表 verb。Windows 11 的新版右键菜单只认可具有包标识的扩展；Windows 10 和 Windows 11 的经典菜单则由同一个包扩展注册。

Windows 11 25H2/26H2 默认把应用扩展收进“应用扩展”子菜单。本项目只使用**一个 MSIX 包、一个顶层 `IExplorerCommand`**，安装脚本在 Windows 11 上把它标记为“显示在主菜单”，因此右键菜单一级直接出现“快捷工具”；所有命令都是它的子命令。Windows 10 没有这个设置，经典菜单会直接显示“快捷工具”。

Windows 11 的“显示更多选项”经典菜单不会显示包注册的 `*`（文件）入口，所以安装脚本在 Windows 11 上还会补充一个**只用于文件**的经典菜单处理器：

- 把 `QuickToolsShell.dll`、`QuickToolsLauncher.exe` 和图标复制到 `%LOCALAPPDATA%\QuickTools\classic\<版本-时间戳-PID>`；
- 在 `HKCU\Software\Classes\CLSID\{F528BCBC-AA6B-4D86-87D2-3F9F65A6C70A}` 注册一个按用户安装的进程内 COM 类；
- 在 `HKCU\Software\Classes\*\shell\QuickToolsClassic` 写入 `ExplorerCommandHandler`，只补文件右键菜单。

这个处理器复用同一套 `IExplorerCommand` 命令树，但 `Invoke` 仍把动作交给 `QuickToolsLauncher.exe`，不会在 `explorer.exe` 里执行长任务。Windows 10 的经典菜单直接使用包注册，不需要这个副本；如果 Windows 10 上遇到文件菜单缺失，可以用 `install.ps1 -ClassicFileHandler` 强制启用同一处理器进行排查。

Windows 11 按包分组，无法把同一个包里的某一条命令单独提升为一级。要保持一个包，命令就只能放在“快捷工具”子菜单内；若要做成独立一级项，必须拆成第二个包。本项目采用单包结构。

```
quick-tools/
├─ .github/workflows/   GitHub Actions 自动构建与发布
├─ crates/core/         配置模型、JSON 加载、命令执行、Rhai 脚本运行时、Host/平台抽象
├─ crates/shell-ext/    cdylib，COM 服务器：根命令 + 子命令 + 枚举器 + 类工厂
├─ crates/launcher/     命令行测试工具，同时作为 MSIX 的 FullTrust 入口
├─ docs/commands.md     配置、内置对象、脚本语法与案例（同时打包进 MSIX）
├─ docs/commands.schema.json  commands.json 的 JSON Schema（同时打包进 MSIX）
├─ docs/images/         README 界面截图
├─ packaging/           MSIX 清单、图标、构建/安装/卸载/证书脚本、installer ZIP 生成
└─ LICENSE              MIT 许可证
```

- 包标识为 `Wumian.QuickTools`，仅一个稳定 CLSID
  `05E764C3-0133-4A4C-B7B0-78667853D4BC`，注册在 `Directory` 与 `Directory\Background` 下。
- 根命令的 `EnumSubCommands` 每次打开菜单时读取配置，完全由 `commands.json` 生成；
  新增/修改命令 **不需要改清单、不需要重打包**。
- 每条命令都有 `action`：`run` 启动程序，`script` 执行 Rhai 脚本。
- inline 脚本在菜单线程同步执行，可以使用 `ui.beginRename`；background 脚本在独立的
  `QuickToolsLauncher.exe` 进程中执行，不会随系统 COM 代理关闭而中断，适合 `proc.runSync`
  等耗时任务，但不能进入内联重命名。
- 脚本中的提示框、确认框、输入框和进度/加载窗口使用自绘的 Windows 11 风格界面，跟随系统浅色/深色主题，
  支持 Enter/Esc 快捷键、Tab 切换和逐显示器 DPI 缩放；进度窗口运行在独立 UI 线程上，
  计算文件哈希时会显示进度和取消按钮，加载窗口在任意耗时操作期间都能持续动画。
- 示例“新建文件夹”由 inline 脚本组合 `fs.newFolder` 和 `ui.beginRename` 完成：
  创建目录后通过 `IObjectWithSite` 获取当前 Explorer 的
  `IShellView2`，调用 `SelectAndPositionItem(..., SVSI_EDIT ...)` 进入内联重命名；
  如果当前视图不能复用（例如右键点在文件夹图标上，新文件夹在选中文件夹内部），
  则回退到 `SHOpenFolderAndSelectItems(..., OFASI_EDIT)`。
- 启动程序的命令和 background 脚本交给独立的 `QuickToolsLauncher.exe` 进程执行：既不阻塞
  右键菜单，也不会因为托管扩展的系统 COM 代理（约 5 秒后自动退出）而被中断，UAC 提权提示和
  结果对话框可以一直保留到用户处理完。
- 子命令的 `GetState` 根据作用域、`extensions` 和 `requiresProgram` / `requiresEnv` /
  `requiresPath` / `requiresShellVerb` 过滤返回 `ECS_ENABLED` / `ECS_HIDDEN`，所以同一个子菜单可以安全地出现在多种右键位置；
  根菜单只在至少有一条命令适用时出现。Windows 11 现代菜单只支持一层子命令，Microsoft
  也明确说明子命令不能再有子命令；把 QuickTools 放进「应用扩展」子菜单同样不会有第三层
  可用菜单，现代菜单也不渲染 `ECF_SEPARATORBEFORE` / `ECF_SEPARATORAFTER`。Windows 10
  经典菜单虽然允许嵌套，但本项目同样保持一层，避免两套菜单行为不一致。因此本项目
  不提供 `group` 分组或嵌套子菜单；曾尝试过的自绘弹出菜单方案因为无法达到原生菜单的
  交互体验已被移除（原因见“功能边界”）。
- 配置按修改时间和大小缓存；同一次菜单枚举中复用配置与选中项路径解析结果，避免重复 IO。
- `run` 命令的参数和菜单标题支持 `{path}`（当前目录）、`{file}`（选中项完整路径）、
  `{fileName}`、`{stem}`、`{extension}`、`{count}`、`{files}` 等占位符。替换是单遍的，
  插入的路径内容不会被再次当作模板展开。
- 需要提权的 `run` 命令（`elevated: true`）会在 `GetIcon` 中把系统 UAC 盾牌合成到图标右下角，
  结果缓存在 `%LOCALAPPDATA%\QuickTools\icon-cache`。Windows 11 新菜单不会替第三方
  子命令绘制 `ECF_HASLUASHIELD` 盾牌，因此直接画进图标本身。
- 普通命令的图标在首次成功解析后也会缓存到同一目录；之后源图标文件被移动或删除，
  菜单仍使用缓存。修改 `icon` 配置后会生成新的缓存。首次使用时就找不到源文件时回退到
  QuickTools 图标。旧缓存每天最多清理一次，清理只在枚举子菜单时检查，不会在每次
  `GetIcon` 中执行。
- 安装脚本会在 Windows 11 上写入 25H2/26H2 的逐扩展主菜单偏好
  （`HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\ContextMenu\Preferences\extensions\<包族名>\Enabled=1`）；
  仅在值不存在时写入，之后用户在“设置 → 个性化 → 上下文菜单”里的选择优先。
  Windows 10 没有这个设置，安装脚本会跳过。
- `quicktools-core` 不依赖 COM，便于单元测试，也被 launcher 直接复用；脚本的 UI
  操作通过 `Host` trait 由 shell-ext 注入 Explorer 能力，launcher 使用无窗口的
  `HeadlessHost`。

## 构建环境要求

以下仅用于从源码构建或打包；直接使用 Release 安装包不需要这些工具。

- Windows 10 2004+ 或 Windows 11 x64（开发与验证环境为 Windows 11 26H2；MSIX 清单最低支持 Windows 10 2004 / Windows 11 21H2）
- Rust 1.100+（`rust-toolchain.toml` 固定为 1.100.1）
- Windows SDK（提供 `makeappx.exe`、`signtool.exe`）
- PowerShell 7

## 构建

```powershell
cd quick-tools
.\packaging\build.ps1
```

脚本会：

1. 生成图标（`packaging\Assets`）；
2. 以静态 CRT 编译 `target\release\QuickToolsShell.dll` 和 `QuickToolsLauncher.exe`；
3. 组装 `packaging\layout` 并打包为 `packaging\out\QuickTools_<版本>_x64.msix`；
   `docs\commands.md`、`docs\commands.schema.json` 和 `LICENSE` 会一并放入安装包；
4. 首次构建时在当前用户 `Cert:\CurrentUser\My` 创建自签名代码签名证书
   `CN=Wumian QuickTools`（10 年），导出公钥到 `packaging\certs\QuickTools.cer`，并签名 MSIX；
   后续本地构建会复用同一张证书，避免反复信任新证书；
5. 生成 `packaging\out\QuickTools_<版本>_x64_installer.zip`，内含 MSIX、证书、
   安装/卸载脚本、证书辅助脚本、`INSTALL.txt`、`commands.md`、`commands.schema.json`、
   `LICENSE`，以及 bundle 内部的 `SHA256SUMS.txt`（记录 MSIX 和证书）；
6. 生成 `packaging\out\SHA256SUMS.txt`，记录 installer ZIP 的 SHA256。

私钥只保存在当前用户的证书存储中，仓库里没有 PFX，也没有密码。

GitHub Actions 会在 `windows-latest` 上执行同一套构建脚本，上传 installer ZIP 和
`SHA256SUMS.txt`；推送 `v*` 标签时会自动创建 Release，仅附带这两个文件。MSIX 和
`QuickTools.cer` 保留在 installer ZIP 内，不单独发布。CI 的 runner 是一次性的，因此
每个 Release 会生成一张新的临时证书，私钥不会离开该次构建；更新时安装脚本会自动信任
新证书并清理旧证书。

只想验证打包、不签名（不生成 installer ZIP）：

```powershell
.\packaging\build.ps1 -SkipSign
```

## 安装（首次或证书变化时需要一次管理员确认）

从 GitHub Release 下载 `QuickTools_<版本>_x64_installer.zip`，解压后双击 `install.cmd`。

安装脚本会自动：

1. 从 MSIX 签名中读取发布证书，校验证书主体为 `CN=Wumian QuickTools`、用途包含代码签名、
   未过期，并与安装包内的 `QuickTools.cer` 指纹一致；
2. 扫描本机已有的 QuickTools 证书；如果当前证书尚未受信任，或存在旧证书，弹**一次** UAC，
   在同一次提权中把当前证书加入 `LocalMachine\TrustedPeople`，并删除旧的 QuickTools 证书
   （AppX 部署只检查本机证书库；只信任这一张自签名证书，不是根 CA）；
3. 用 `Add-AppxPackage` 安装 MSIX；
4. 如果 `%LOCALAPPDATA%\QuickTools\commands.json` 不存在，写入默认示例配置（即上文“默认菜单（示例）”）；
5. 把安装包内的 `commands.md` 和 `commands.schema.json` 复制到 `%LOCALAPPDATA%\QuickTools\`；
6. 为该包写入“显示在主菜单”的逐扩展偏好（只在值不存在时写入，尊重之后的手动设置）；
7. 安装成功后清理旧版本遗留在当前用户 `TrustedPeople` 中的 QuickTools 证书，并记录本次证书状态。

同一张证书重复安装不会再次导入；如果同时还有旧证书需要清理，安装脚本会用一次 UAC 顺便
处理。CI 的每个 Release 会生成新证书，因此从新 Release 更新时会新增一张证书，但安装脚本
会在同一次 UAC 中清理旧证书，不会越积越多。

本地构建后也可以直接运行 `.\packaging\install.ps1`：脚本会在 `packaging\out` 中找到 MSIX，
并自动完成同样的证书处理。无需手动下载或导入证书。

Release 页面同时提供 `SHA256SUMS.txt`，可用于核对下载的 installer ZIP；解压后也可以用包内的
`SHA256SUMS.txt` 核对 MSIX 和证书。请只从本项目的官方 GitHub Releases 下载，不要使用来源不明的
重新打包版本。

### 从源码构建（推荐给安全敏感用户）

如果不希望信任任何预编译二进制或 Release 证书，可以在本机构建并安装：

```powershell
# 在克隆后的仓库根目录
.\packaging\build.ps1
.\packaging\install.ps1
```

`build.ps1` 会在本机生成（或复用）`CN=Wumian QuickTools` 自签名证书并签名 MSIX；
`install.ps1` 只信任这张本机生成的证书。这样不需要信任本项目 Release 中的二进制和证书，
只需要信任源码与构建工具链。要求 Rust 1.100+、Windows SDK 和 PowerShell 7。

自签名证书只用于 MSIX 侧载，并不证明发布者身份。安全敏感用户应优先选择源码构建；
正式、广泛分发时，微软建议使用受信任 CA 或 Microsoft Store 签名。

首次安装、新增包或更新清单后，需要重启资源管理器（或重新登录）才能加载新的右键菜单。
安装脚本结束时会询问是否立即重启：

```powershell
# 在仓库目录
.\packaging\install.ps1

# 或在解压后的安装包目录
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

回答 `Y` 会立即重启 `explorer.exe`（未保存的窗口状态可能丢失，请自行判断）；回车或回答 `N`
则不重启，也不会执行其他操作，安装窗口随后自动关闭。非交互环境下不会询问，可加
`-RestartExplorer` 让脚本直接重启。

## 配置命令（无需重新打包）

配置文件：

```
%LOCALAPPDATA%\QuickTools\commands.json
```

完整配置手册随安装包提供，安装脚本会复制到 `%LOCALAPPDATA%\QuickTools\commands.md`。

安装脚本写入的默认配置只是示例；已有配置文件时不会被覆盖。你可以从零开始写，也可以基于示例修改，改完保存即可在下次打开菜单时生效。

最小示例：

```json
{
  "configVersion": 2,
  "menuTitle": "快捷工具",
  "commands": [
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
        "errorUi": "log",
        "source": [
          "let dir = fs.newFolder(\"新建文件夹\");",
          "ui.beginRename(dir);"
        ]
      }
    },
    {
      "id": "vscode",
      "title": "用 VS Code 打开",
      "icon": "Code.exe",
      "scopes": ["directory", "background", "drive"],
      "order": 10,
      "action": {
        "type": "run",
        "executable": "Code.exe",
        "arguments": ["{path}"],
        "elevated": false
      }
    }
  ]
}
```

常用字段：

| 字段 | 说明 |
| --- | --- |
| `id` | 唯一标识。重复的 `id` 会覆盖前一条命令 |
| `title` | 子菜单显示文字，支持 `{path}`、`{file}`、`{count}` 等占位符 |
| `description` | 鼠标悬停提示（tooltip），支持与 `title` 相同的占位符 |
| `icon` | `可执行文件名`、`绝对路径` 或 `dll,索引`（如 `shell32.dll,3`）。为空时使用 QuickTools 自身图标。应用执行别名（如 Windows Terminal 的 `wt.exe`）会解析到真正的程序，显示其原生图标 |
| `scopes` | `directory`、`background`、`drive`、`file`、`multiple`；缺省为前三个 |
| `extensions` | 只对匹配扩展名的文件显示；多选时要求每个选中项都匹配 |
| `requiresProgram` / `requiresEnv` / `requiresPath` / `requiresShellVerb` | 运行条件；不满足时该命令从菜单中隐藏（`requiresShellVerb` 检查 `*`、`AllFilesystemObjects`、`Directory`、`Directory\Background`、`Drive` 下的 `shell\<动词>`）。这些条件之间是 AND |
| `requiresAny` | 或条件组：数组中的对象可写 `program` / `env` / `path` / `shellVerb`，对象内部为 AND，对象之间满足一个即可；顶层 `requires*` 仍须全部满足 |
| `order` | 排序，越小越靠前 |
| `elevated` | 命令级提权标记：脚本命令（如调用 `proc.runElevated`）设为 `true` 时，菜单图标会合成 UAC 盾牌；`run` 动作也可在 `action` 内设置 `elevated` |
| `action` | `run` / `script`，见下方和完整手册 |

### `action` 类型

```json
{ "type": "run", "executable": "wt.exe", "arguments": ["-d", "{path}"], "elevated": true }
```

```json
{
  "type": "script",
  "mode": "inline",
  "timeoutMs": 2000,
  "errorUi": "log",
  "source": ["let dir = fs.newFolder(\"Demo\");", "ui.beginRename(dir);"]
}
```

需要“创建文件夹并进入重命名”时，直接用 `fs.newFolder` + `ui.beginRename` 组合即可，
不需要专门的动作类型；因为重命名依赖当前 Explorer 视图，`mode` 必须是 `inline`。

脚本也可以通过 `file` 指定独立文件（相对 `commands.json` 所在目录）：

```json
{ "type": "script", "mode": "background", "file": "scripts/new-project.rhai", "errorUi": "dialog" }
```

脚本文件可以使用 `import` 导入同目录下的模块；也可以通过 `params` 接收配置参数，在脚本中用 `system.params` 读取：

```json
{ "type": "script", "file": "scripts/new-project.rhai", "params": { "template": "vanilla" } }
```

配置在每次打开右键菜单时重新读取，改完保存即可，无需重启资源管理器。脚本文件也在加载配置时读取。
JSON 写错时菜单回退到内置默认配置，警告写入日志。

### 脚本能力概览

脚本作用域预置四个对象：

| 对象 | 用途 |
| --- | --- |
| `system` | 当前目录、选中项、命令 id/标题/参数、系统已知文件夹、环境变量、JSON、日志、版本 |
| `fs` | 新建/读写/复制/移动/删除/回收文件与目录、遍历/通配符、文本编码、SHA-256/SHA-512/MD5、文件元数据 |
| `proc` | 查找程序、异步/同步进程、stdin 输入、管理员启动、打开文件或 URL、查找/解除文件占用、调用 Shell 动词 |
| `ui` | 内联重命名、选中、文本/文件剪贴板、文件/文件夹选择器、系统通知、提示框、输入框、进度/加载窗口、刷新 |

例如，在后台模式创建项目并打开 VS Code：

```json
{
  "id": "new-project",
  "title": "新建项目",
  "icon": "Code.exe",
  "order": 30,
  "action": {
    "type": "script",
    "mode": "background",
    "timeoutMs": 60000,
    "source": [
      "let dir = fs.newFolder(\"MyProject\");",
      "fs.writeText(dir.join(\"README.md\"), \"# MyProject\\n\");",
      "let r = proc.runSync(\"git\", [\"init\"], #{ cwd: dir, timeoutMs: 15000 });",
      "if r.code != 0 { throw \"git init 失败：\" + r.stderr; }",
      "proc.run(\"Code.exe\", [dir.path]);",
      "ui.select(dir);"
    ]
  }
}
```

完整 API、限制和更多案例见 **[docs/commands.md](docs/commands.md)**。

## 命令行测试

```powershell
# 查看实际加载的配置、命令和动作类型（--json 输出完整字段）
.\target\release\QuickToolsLauncher.exe --list
.\target\release\QuickToolsLauncher.exe --list --json

# 校验 JSON 与所有脚本的语法，并检查图标来源
.\target\release\QuickToolsLauncher.exe --check-config --check-icons

# 只展开参数并打印，不真正执行（脚本中的写入/进程/UI 也会跳过）
.\target\release\QuickToolsLauncher.exe --command claude --path "D:\workspace" --dry-run

# 给命令传参数，脚本中通过 system.params 读取
.\target\release\QuickToolsLauncher.exe --command new-project --path "D:\workspace" --param name=demo --dry-run

# 使用指定的配置文件
.\target\release\QuickToolsLauncher.exe --config "D:\test\commands.json" --list

# 打开配置或日志
.\target\release\QuickToolsLauncher.exe --open-config
.\target\release\QuickToolsLauncher.exe --open-log

# 真正创建文件夹（会像右键菜单一样尝试进入重命名）
.\target\release\QuickToolsLauncher.exe --command new-folder --path "D:\workspace\somewhere"
```

## 日志

```
%LOCALAPPDATA%\QuickTools\logs\shell.log
```

记录菜单加载、配置警告、命令执行参数、脚本 `system.log` 输出、进程启动与错误。
UAC 被取消、目标不是文件夹、脚本超时、启动程序失败等都会记录在这里。

## 卸载

从仓库目录运行：

```powershell
.\packaging\uninstall.ps1
```

或从安装包解压目录双击 `uninstall.cmd`。

默认会卸载 QuickTools 包、清理主菜单显示偏好和 Windows 11 经典菜单文件处理器（
`%LOCALAPPDATA%\QuickTools\classic` 与对应注册表项），并从当前用户和本机 `TrustedPeople`
中移除**所有历史 QuickTools 发布证书**。本机证书的清理会合并为**一次 UAC**，不会因为
更新过多次而连续弹窗；命令配置与日志会保留。如果经典菜单处理器正被资源管理器加载，
无法立即删除的文件副本会在下次登录时通过 HKCU `RunOnce` 自动清理。安装和卸载脚本
也会用同样的方式清理之前版本遗留的旧副本。

如需保留证书，例如稍后重新安装：

```powershell
.\packaging\uninstall.ps1 -KeepCertificate
```

注意：从 Windows“设置 → 已安装的应用”卸载不会执行本脚本，证书会保留在证书库中；
需要清理证书时请运行 `uninstall.cmd` / `uninstall.ps1`。

## 常见问题

**右键没有“快捷工具”**

1. 确认包已安装：
   ```powershell
   Get-AppxPackage -Name Wumian.QuickTools
   ```
2. 重启资源管理器或重新登录；
3. Windows 10：确认打开的是经典右键菜单；Windows 11：确认查看的是新版右键菜单或“显示更多选项”经典菜单（两种菜单都应出现）；
4. Windows 11 的经典菜单文件项依赖按用户安装的处理器：确认 `%LOCALAPPDATA%\QuickTools\classic` 存在，且 `HKCU\Software\Classes\*\shell\QuickToolsClassic` 的 `ExplorerCommandHandler` 为 `{F528BCBC-AA6B-4D86-87D2-3F9F65A6C70A}`；缺失时重新运行 `install.ps1`；
5. 查看 `%LOCALAPPDATA%\QuickTools\logs\shell.log` 是否有加载记录。

**“快捷工具”仍出现在“应用扩展”里，没有到一级菜单**

仅适用于 Windows 11 25H2/26H2。Windows 11 默认把应用扩展收进子菜单，安装脚本会把 QuickTools 设为显示在主菜单；
如果之前手动关过，请在“设置 → 个性化 → 上下文菜单 → 应用扩展”（`ms-settings:personalization-contextmenu`）
中打开 QuickTools。也可以检查：

```powershell
$root = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\ContextMenu\Preferences\extensions"
Get-ChildItem $root | ForEach-Object {
    "$($_.PSChildName) => $((Get-ItemProperty $_.PSPath).Enabled)"
}
```

对应包的 `Enabled` 应为 `1`。修改后通常立即生效，无需重启资源管理器。

**为什么“新建文件夹”在“快捷工具”的二级菜单里？**

Windows 11 26H2 按包分组，一个包里有多条命令时无法只把其中一条提升到一级。
本项目只安装一个包，所以“新建文件夹”作为“快捷工具”的子命令；要让它成为独立一级项，
必须再拆出一个 MSIX 包。

**默认菜单可以删掉吗？**

可以。默认命令只是示例，直接编辑 `commands.json` 即可增删改；安装和更新不会覆盖已有配置。
如果某个位置没有任何命令适用，该位置就不会出现“快捷工具”。

**支持 Windows 10、ARM64 或经典右键菜单吗？**

支持 Windows 10 2004（19041）及以上 x64 客户端；Windows 10 和 Windows 11 的“显示更多选项”经典菜单都能使用，Windows 11 还支持新版右键菜单。当前只提供 x64 安装包，ARM64 设备未验证。详见“系统要求与兼容性”。

**需要一直运行 QuickTools 或联网吗？**

不需要。没有常驻服务或托盘程序，菜单打开时才加载扩展；扩展本身也不访问网络。
示例中的 Claude 等外部程序是否联网，由它们自己决定。

**没安装 PowerShell 7、微信输入法或 Claude 会怎样？**

只影响对应的示例命令：`requiresProgram` / `requiresShellVerb` 会让该命令从菜单中隐藏，
其他命令不受影响。安装相应程序后重新打开菜单即可出现。终端命令会按 PowerShell 7 →
Windows PowerShell 5.1 → cmd 自动回退，不依赖 Windows Terminal；没有安装 Claude Code CLI
时，「在此处打开 Claude」才会隐藏。

**需要「QQ 或微信装任意一个就显示」怎么写？**

用 `requiresAny`：数组里每个对象是一组 AND 条件，组与组之间是 OR。例如：

```json
"requiresAny": [
  { "program": "QQ.exe" },
  { "program": "Weixin.exe" }
]
```

顶层 `requiresProgram` 等条件如果同时写了，仍然要全部满足。注意不要把多个程序写进同一个
`program` 数组，那表示它们必须同时存在；要 OR 就拆成多个对象。

**更新时会重复安装证书吗？**

同一张证书不会：安装脚本发现本机 `TrustedPeople` 已有该指纹时会跳过导入。若同时存在旧
证书，则仍会用一次 UAC 清理旧证书。CI 每个 Release 会生成新证书，所以从新 Release 更新时
会新增一张证书，并在同一次 UAC 中删除旧证书。卸载会一次性批量清理所有历史 QuickTools
证书；如果从 Windows“设置 → 已安装的应用”卸载，则不会执行卸载脚本，证书会保留。

**我可以自己生成证书吗？**

只给下载来的 MSIX 重签不会增加真实性，因为包内容仍然是别人构建的。有意义的是从源码构建：
`build.ps1` 会在本机生成证书并签名，`install.ps1` 只信任这张本机证书。

**新建文件夹没有进入重命名状态**

先看日志。扩展会优先复用当前 Explorer 视图；如果当前视图不可复用（例如右键点在
文件夹图标上），会回退为打开该文件夹并选中新文件夹。两条路径都失败时会记录
具体 HRESULT 或错误信息。

**脚本报错 / 不执行**

- 运行 `QuickToolsLauncher.exe --check-config` 检查 JSON 和脚本语法；
- 查看 `%LOCALAPPDATA%\QuickTools\logs\shell.log`；
- 需要弹窗时把 `action.errorUi` 设为 `"dialog"`；
- 确认 `action.file` 的路径相对于 `commands.json` 所在目录。

**脚本里 `ui.beginRename` 报错**

`background` 模式没有 Explorer 视图，不能进入内联重命名。把 `mode` 改为 `inline`，
或改用 `ui.select`。

**inline 脚本超时**

inline 默认 2 秒、最大 10 秒。把耗时命令移到 `background` 模式，或使用
`proc.run`（异步）并让脚本尽快返回。

**点击“在终端(管理员)中打开”没有反应**

查看日志。常见原因是取消了 UAC。默认命令会按 PowerShell 7 → Windows PowerShell 5.1 →
cmd 的顺序选择可用终端，不再依赖 Windows Terminal。

**图标不显示或不正确**

子命令图标通过 PATH / App Paths 解析。若程序不在 PATH 或 App Paths，请在配置中使用绝对路径。
`wt.exe` 这类应用执行别名会自动解析到真正的程序，显示程序原生图标；
`action.type: "run"` 且 `elevated: true` 的命令会自动在图标右下角合成系统 UAC 盾牌。
脚本内调用 `proc.runElevated` 不会自动加盾牌；需要时可自行指定图标。
如果仍看到旧的占位图标，多半是 Explorer 的图标缓存，注销或重启资源管理器后恢复。

## 安全说明

- Windows 11 的经典菜单文件处理器会把 `QuickToolsShell.dll` 复制到当前用户目录
  `%LOCALAPPDATA%\QuickTools\classic`，并在 `HKCU\Software\Classes` 下注册进程内 COM 类。
  它只负责枚举菜单，实际命令仍由 `QuickToolsLauncher.exe` 在独立进程中执行；卸载脚本会
  清理该副本和注册表项。
- MSIX 使用自签名证书，这是 Windows 10/11 侧载带包标识扩展的必要条件。安装脚本会从 MSIX
  签名读取证书，校验主体为 `CN=Wumian QuickTools`、用途包含代码签名、未过期，并与安装包
  内的 `QuickTools.cer` 一致，然后在需要时请求一次 UAC 把它加入
  `LocalMachine\TrustedPeople`。只信任这一张叶子证书，不是根 CA。
- 安装脚本不再写入当前用户 `TrustedPeople`；旧版本留下的当前用户证书会在安装成功后清理。
  更新时旧的 QuickTools 证书会在同一次提权中删除，卸载时会一次性清理所有历史证书。
- **自签名证书只保证安装包内部一致，不能证明“这个包一定来自本项目”**。如果整套 installer
  ZIP（MSIX + `.cer` + 脚本）被替换，安装脚本会信任替换者的证书。真正的安全边界是下载渠道：
  请只从本项目的官方 GitHub Releases 下载，并用 Release 附带的 `SHA256SUMS.txt` 核对文件。
- 不希望信任 Release 证书或预编译二进制的用户，可以按上面的“从源码构建”在本机编译，
  只信任自己生成的证书。
- 微软建议广泛分发的应用使用受信任 CA 或 Microsoft Store 签名；本项目当前采用自签名 +
  官方 Release 校验的方式，后续可切换到受信任签名。
- 签名证书的私钥只存在于本地构建机的当前用户证书存储中，不会写入仓库或安装包。CI 使用
  一次性 runner，证书和私钥随该次构建销毁，不跨 Release 复用。
- 从 Windows“设置 → 已安装的应用”卸载不会执行本项目的卸载脚本，因此不会清理证书；
  需要清理时请运行 `uninstall.cmd` / `uninstall.ps1`。
- 扩展运行在 Explorer 的 COM 代理（`dllhost.exe`）中，只按用户点击执行配置中的命令。
- **配置和脚本等同于代码**：脚本可以读写文件、启动程序、以管理员身份启动程序，并可通过
  `proc.unlock` 强制结束占用文件的进程。请只编辑自己的用户配置目录，不要使用来源不明的
  `commands.json` 或 `.rhai` 文件。
- 脚本不提供网络 API；需要联网时通过 `proc.run` 调用外部程序。

## 许可证

本项目基于 [MIT License](LICENSE) 开源。
