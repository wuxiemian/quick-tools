param(
    [string]$PackagePath,
    [switch]$RestartExplorer,
    [switch]$ClassicFileHandler
)

$ErrorActionPreference = "Stop"
$scriptDir = $PSScriptRoot
$configDir = Join-Path $env:LOCALAPPDATA "QuickTools"
$configPath = Join-Path $configDir "commands.json"
$certificateStatePath = Join-Path $configDir "certificate.txt"
$preferenceRoot = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\ContextMenu\Preferences\extensions"

# Windows 10 2004（19041）开始默认允许侧载带包标识的应用；更早的版本需要
# 单独处理旁加载策略，不在本项目的支持范围内。Windows 11 的版本号从 22000 开始。
# 用注册表里的 CurrentBuildNumber，避免 Windows PowerShell 5.1 的 OSVersion
# 兼容性清单导致版本号被报告为旧值。
try {
    $osBuild = [int](Get-ItemPropertyValue "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion" -Name CurrentBuildNumber -ErrorAction Stop)
}
catch {
    $osBuild = [Environment]::OSVersion.Version.Build
}
$isWindows11 = $osBuild -ge 22000
if ($osBuild -lt 19041) {
    throw "QuickTools 需要 Windows 10 2004（内部版本 19041）或更高版本。当前系统内部版本：$osBuild。"
}

# 经典菜单文件入口使用的进程内 CLSID，必须与 crates/shell-ext/src/lib.rs 中的
# CLSID_CLASSIC 一致。
$classicClsid = "{F528BCBC-AA6B-4D86-87D2-3F9F65A6C70A}"

# Explorer 会一直加载已使用的经典菜单 DLL，直到它重启或用户重新登录。
# 删除失败的目录通过 HKCU RunOnce 在下次登录时清理，避免在用户目录里留下副本。
function Register-QuickToolsClassicCleanup {
    param([string[]]$Directories)

    try {
        $runOnce = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Software\Microsoft\Windows\CurrentVersion\RunOnce")
        if (-not $runOnce) {
            return
        }
        try {
            for ($i = 0; $i -lt $Directories.Count; $i++) {
                $name = "QuickToolsClassicCleanup$($i + 1)"
                $runOnce.SetValue($name, "cmd.exe /d /c rmdir /s /q `"$($Directories[$i])`"")
            }
        }
        finally {
            $runOnce.Close()
        }
    }
    catch {
        Write-Warning "未能安排旧经典菜单处理器的自动清理：$($_.Exception.Message)"
    }
}

function Install-QuickToolsClassicFileHandler {
    param(
        [Parameter(Mandatory = $true)][string]$InstallLocation,
        [Parameter(Mandatory = $true)][string]$Version
    )

    # 每次安装使用带时间戳的目录，避免覆盖 explorer.exe 已加载的旧 DLL。
    # 旧目录会在下一次安装或卸载时清理。
    $classicRoot = Join-Path $configDir "classic"
    $classicDir = Join-Path $classicRoot ("{0}-{1}-{2}" -f $Version, (Get-Date -Format "yyyyMMddHHmmss"), $PID)
    $assetsDir = Join-Path $classicDir "Assets"
    New-Item -ItemType Directory -Force -Path $assetsDir | Out-Null

    $sourceDll = Join-Path $InstallLocation "QuickToolsShell.dll"
    $sourceLauncher = Join-Path $InstallLocation "QuickToolsLauncher.exe"
    $sourceIcon = Join-Path $InstallLocation "Assets\QuickTools.ico"
    foreach ($source in @($sourceDll, $sourceLauncher, $sourceIcon)) {
        if (-not (Test-Path $source)) {
            throw "安装包缺少经典菜单所需文件：$source"
        }
    }

    Copy-Item $sourceDll $classicDir -Force
    Copy-Item $sourceLauncher $classicDir -Force
    Copy-Item $sourceIcon $assetsDir -Force
    $dllPath = Join-Path $classicDir "QuickToolsShell.dll"

    $clsidPath = "Software\Classes\CLSID\$classicClsid"
    $clsidKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($clsidPath)
    if (-not $clsidKey) {
        throw "无法创建经典菜单 CLSID 注册表项。"
    }
    try {
        $clsidKey.SetValue("", "QuickTools Classic Menu Handler")
    }
    finally {
        $clsidKey.Close()
    }

    $inprocKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("$clsidPath\InprocServer32")
    if (-not $inprocKey) {
        throw "无法创建经典菜单 InprocServer32 注册表项。"
    }
    try {
        $inprocKey.SetValue("", $dllPath)
        $inprocKey.SetValue("ThreadingModel", "Apartment")
    }
    finally {
        $inprocKey.Close()
    }

    $verbKey = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey("Software\Classes\*\shell\QuickToolsClassic")
    if (-not $verbKey) {
        throw "无法创建经典菜单文件动词注册表项。"
    }
    try {
        $verbKey.SetValue("MUIVerb", "快捷工具")
        $verbKey.SetValue("ExplorerCommandHandler", $classicClsid)
    }
    finally {
        $verbKey.Close()
    }

    $lockedDirs = @()
    Get-ChildItem $classicRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -ne $classicDir } |
        ForEach-Object {
            $dir = $_
            try {
                Remove-Item $dir.FullName -Recurse -Force -ErrorAction Stop
            }
            catch {
                # 旧 DLL 可能仍被 explorer.exe 加载；安排到下次登录时删除。
                $lockedDirs += $dir.FullName
            }
        }
    if ($lockedDirs.Count -gt 0) {
        Register-QuickToolsClassicCleanup -Directories $lockedDirs
    }

    Write-Host "已启用经典菜单文件入口：$dllPath"
}

$certificateHelper = Join-Path $scriptDir "certificate.ps1"
if (-not (Test-Path $certificateHelper)) {
    throw "缺少证书辅助脚本：$certificateHelper"
}
. $certificateHelper

function Find-QuickToolsPackage {
    param([string]$Path)

    if ($Path) {
        if (-not (Test-Path $Path)) {
            throw "MSIX 不存在：$Path"
        }
        return (Resolve-Path $Path).Path
    }

    $candidates = @()
    $candidates += Get-ChildItem $scriptDir -Filter "QuickTools_*.msix" -File -ErrorAction SilentlyContinue
    $outDir = Join-Path $scriptDir "out"
    if (Test-Path $outDir) {
        $candidates += Get-ChildItem $outDir -Filter "QuickTools_*.msix" -File -ErrorAction SilentlyContinue
    }
    $candidate = $candidates |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $candidate) {
        throw "未找到 QuickTools MSIX。请解压安装包后运行本脚本，或先运行 .\packaging\build.ps1。"
    }
    $candidate.FullName
}

$PackagePath = Find-QuickToolsPackage $PackagePath
Unblock-File -Path $PackagePath -ErrorAction SilentlyContinue

# installer ZIP 内的校验和覆盖 MSIX 与证书，防止包内文件被替换。
$checksumsPath = Join-Path $scriptDir "SHA256SUMS.txt"
if (Test-Path $checksumsPath) {
    $verified = 0
    $verifiedPackage = $false
    foreach ($line in Get-Content $checksumsPath) {
        if ($line -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            continue
        }
        $expected = $matches[1].ToLowerInvariant()
        $name = $matches[2].Trim()
        $candidate = Join-Path $scriptDir $name
        if (-not (Test-Path $candidate)) {
            throw "安装包缺少校验文件：$name"
        }
        $actual = (Get-FileHash $candidate -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            throw "文件校验失败：$name（文件可能不完整或被替换）"
        }
        if ((Resolve-Path $candidate).Path -eq $PackagePath) {
            $verifiedPackage = $true
        }
        $verified++
    }
    if ($verified -gt 0 -and -not $verifiedPackage) {
        throw "所选 MSIX 不在安装包校验清单中，已停止安装。"
    }
    if ($verified -gt 0) {
        Write-Host "安装包校验通过（$verified 个文件）。"
    }
}

# 只从 MSIX 签名中读取并校验发布证书，不依赖用户手动导入 .cer。
$certificate = Get-QuickToolsSignerCertificate -PackagePath $PackagePath

# installer ZIP 必须带有与签名一致的公钥证书。这能拦截 MSIX 被单独替换或包内
# 文件不匹配的情况；整套 ZIP 被替换仍需依赖官方下载渠道。
$bundledCertificatePath = Join-Path $scriptDir "QuickTools.cer"
if (-not (Test-Path $bundledCertificatePath)) {
    $bundledCertificatePath = Join-Path $scriptDir "certs\QuickTools.cer"
}
if (-not (Test-Path $bundledCertificatePath)) {
    throw "安装包缺少 QuickTools.cer，无法校验 MSIX 发布证书。请使用官方 installer ZIP，或先运行 packaging\build.ps1。"
}
$bundledCertificate = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($bundledCertificatePath)
if ($bundledCertificate.Thumbprint -ne $certificate.Thumbprint) {
    throw "MSIX 的签名证书与安装包内的 QuickTools.cer 不一致，已停止安装。"
}

Write-Host "发布证书：$($certificate.Subject)"
Write-Host "指纹：$($certificate.Thumbprint)"

$tempCertificate = Join-Path ([System.IO.Path]::GetTempPath()) "QuickTools-$($certificate.Thumbprint).cer"
Export-Certificate -Cert $certificate -FilePath $tempCertificate -Force | Out-Null

$certOpsPath = Join-Path $scriptDir "cert-ops.ps1"
if (-not (Test-Path $certOpsPath)) {
    throw "缺少证书操作脚本：$certOpsPath"
}

try {
    $machineThumbprints = @(Get-ChildItem "Cert:\LocalMachine\TrustedPeople" -ErrorAction SilentlyContinue |
        Where-Object { $_.Subject -eq $script:QuickToolsPublisherSubject } |
        ForEach-Object { $_.Thumbprint } |
        Sort-Object -Unique)
    $oldMachineThumbprints = @($machineThumbprints |
        Where-Object { $_ -ne $certificate.Thumbprint })
    $needsMachineTrust = $machineThumbprints -notcontains $certificate.Thumbprint

    if ($needsMachineTrust -or $oldMachineThumbprints.Count -gt 0) {
        if ($needsMachineTrust -and $oldMachineThumbprints.Count -gt 0) {
            Write-Host "正在请求管理员权限（UAC）：信任当前证书并清理旧证书..."
        }
        elseif ($needsMachineTrust) {
            Write-Host "AppX 安装需要把发布证书加入本机 TrustedPeople，正在请求管理员权限（UAC）..."
        }
        else {
            Write-Host "正在请求管理员权限（UAC）清理旧发布证书..."
        }

        $addCertificatePath = if ($needsMachineTrust) { $tempCertificate } else { "" }
        $operation = Invoke-QuickToolsCertificateOperation `
            -CertOpsPath $certOpsPath `
            -AddCertificate $addCertificatePath `
            -RemoveThumbprints $oldMachineThumbprints

        if (-not $operation.Ok) {
            throw "证书库操作未完成。"
        }
        if (@($operation.Errors).Count -gt 0) {
            Write-Warning ("部分旧证书未能清理：`n" + (@($operation.Errors) -join "`n"))
        }
        else {
            Write-Host "本机 TrustedPeople 已更新。"
        }
    }
    else {
        Write-Host "发布证书已在本机 TrustedPeople 中，且没有旧证书需要清理。"
    }

    $machineTrusted = Get-ChildItem "Cert:\LocalMachine\TrustedPeople" -ErrorAction SilentlyContinue |
        Where-Object { $_.Thumbprint -eq $certificate.Thumbprint } |
        Select-Object -First 1
    if (-not $machineTrusted) {
        throw "证书未出现在本机 TrustedPeople，安装中止。"
    }

    # 在安装前记录当前证书和仍残留的旧证书，这样即使安装失败，卸载脚本也能追踪。
    try {
        $tracked = @($certificate.Thumbprint)
        $tracked += @(Get-ChildItem "Cert:\LocalMachine\TrustedPeople" -ErrorAction SilentlyContinue |
            Where-Object { $_.Subject -eq $script:QuickToolsPublisherSubject } |
            ForEach-Object { $_.Thumbprint })
        Write-QuickToolsCertificateState -Path $certificateStatePath -Thumbprints $tracked
    }
    catch {
        Write-Warning "未能记录证书状态：$($_.Exception.Message)"
    }

    Write-Host "安装 MSIX：$PackagePath"
    try {
        $existing = @(Get-AppxPackage -Name "Wumian.QuickTools")
        if ($existing.Count -gt 0) {
            try {
                Add-AppxPackage -Path $PackagePath -ForceApplicationShutdown -ForceUpdateFromAnyVersion
            }
            catch {
                # 同一版本号但内容不同的本地重打包会被 Windows 拒绝
                # （0x80073CFB）。此时先移除旧包再安装；用户配置在包外，不受影响。
                if ($_.Exception.Message -notmatch "80073CFB|相同的标识|same identity") {
                    throw
                }
                Write-Host "检测到同一版本的旧包内容不同，先移除旧包再安装..." -ForegroundColor Yellow
                foreach ($installed in $existing) {
                    Remove-AppxPackage -Package $installed.PackageFullName
                }
                Add-AppxPackage -Path $PackagePath -ForceApplicationShutdown
            }
        }
        else {
            Add-AppxPackage -Path $PackagePath
        }
    }
    catch {
        $message = $_.Exception.Message
        Write-Host ""
        Write-Host "安装失败：$message" -ForegroundColor Red
        Write-Host "请根据上面的错误处理；如果与证书有关，请允许 UAC 提示后重新运行本脚本。" -ForegroundColor Yellow
        if (-not $isWindows11 -and $message -match '0x80073CFF|0x80073CF3|side.?load|旁加载|开发人员模式|开发者模式') {
            Write-Host "Windows 10 提示旁加载被禁用时，请在「设置 > 更新和安全 > 开发者选项」中启用「旁加载应用」或「开发人员模式」，然后重新运行。" -ForegroundColor Yellow
        }
        throw
    }

    $packages = @(Get-AppxPackage -Name "Wumian.QuickTools")
    if ($packages.Count -eq 0) {
        throw "安装后未能找到 Wumian.QuickTools 包。"
    }
    $package = $packages[0]

    # 旧版本还会把证书导入当前用户 TrustedPeople。AppX 部署只检查本机证书库，
    # 因此这里清理掉当前用户里的 QuickTools 证书，减少不必要的信任面。
    try {
        $userCleanup = Remove-QuickToolsCurrentUserCertificates -Thumbprints @($certificate.Thumbprint)
        if (@($userCleanup.Errors).Count -gt 0) {
            Write-Warning ("未能清理当前用户 TrustedPeople：`n" + (@($userCleanup.Errors) -join "`n"))
        }
        elseif (@($userCleanup.Removed).Count -gt 0) {
            Write-Host "已清理当前用户 TrustedPeople 中的旧发布证书。"
        }
    }
    catch {
        Write-Warning "清理当前用户 TrustedPeople 时出错：$($_.Exception.Message)"
    }

    try {
        $remaining = @(Get-QuickToolsCertificateThumbprints)
        $remaining += $certificate.Thumbprint
        Write-QuickToolsCertificateState -Path $certificateStatePath -Thumbprints $remaining
    }
    catch {
        Write-Warning "未能更新证书状态：$($_.Exception.Message)"
    }

    New-Item -ItemType Directory -Force -Path $configDir | Out-Null
    if (-not (Test-Path $configPath)) {
        $defaultConfig = Join-Path $package.InstallLocation "default-commands.json"
        if (-not (Test-Path $defaultConfig)) {
            $defaultConfig = Join-Path $scriptDir "default-commands.json"
        }
        if (Test-Path $defaultConfig) {
            Copy-Item $defaultConfig $configPath
            Write-Host "已写入默认命令配置：$configPath"
        }
        else {
            Write-Warning "未找到默认命令配置，首次打开菜单时会自动生成。"
        }
    }
    else {
        Write-Host "保留现有命令配置：$configPath"
    }

    $manualSource = Join-Path $package.InstallLocation "docs\commands.md"
    if (Test-Path $manualSource) {
        $manualPath = Join-Path $configDir "commands.md"
        try {
            Copy-Item $manualSource $manualPath -Force
            Write-Host "命令手册：$manualPath"
        }
        catch {
            Write-Warning "未能复制命令手册：$($_.Exception.Message)"
        }
    }

    $schemaSource = Join-Path $package.InstallLocation "docs\commands.schema.json"
    if (-not (Test-Path $schemaSource)) {
        $schemaSource = Join-Path $scriptDir "commands.schema.json"
    }
    if (Test-Path $schemaSource) {
        $schemaPath = Join-Path $configDir "commands.schema.json"
        try {
            Copy-Item $schemaSource $schemaPath -Force
            Write-Host "配置结构定义：$schemaPath"
        }
        catch {
            Write-Warning "未能复制配置结构定义：$($_.Exception.Message)"
        }
    }

    # Windows 11 25H2/26H2 默认把包扩展收进“应用扩展”。本包只有一个顶层命令，
    # 因此把逐扩展偏好设为显示在主菜单；仅在键不存在时写入，尊重用户之后的选择。
    # Windows 10 使用经典右键菜单，没有这个“应用扩展”设置。
    if ($isWindows11) {
        $key = Join-Path $preferenceRoot $package.PackageFamilyName
        if (Test-Path $key) {
            Write-Host "保留现有主菜单显示设置：$($package.PackageFamilyName)"
        }
        else {
            New-Item -Path $key -Force | Out-Null
            New-ItemProperty -Path $key -Name Enabled -PropertyType DWord -Value 1 -Force | Out-Null
            Write-Host "已启用主菜单显示：$($package.PackageFamilyName)"
        }
    }
    else {
        Write-Host "Windows 10 使用经典右键菜单，无需配置「应用扩展」显示方式。"
    }

    # Windows 11 的经典菜单不会显示包注册的 `*`（文件）入口；注册一个按用户
    # 安装的进程内 ExplorerCommandHandler 只补文件场景。Windows 10 的经典菜单
    # 直接使用包注册，不需要这个副本；-ClassicFileHandler 可在 Windows 10 上
    # 强制启用，便于排查。
    if ($isWindows11 -or $ClassicFileHandler) {
        try {
            Install-QuickToolsClassicFileHandler -InstallLocation $package.InstallLocation -Version $package.Version
        }
        catch {
            Write-Warning "经典菜单文件入口安装失败：$($_.Exception.Message)"
        }
    }

    Write-Host ""
    Write-Host "安装完成："
    $packages | Select-Object Name, Version, PackageFullName, InstallLocation | Format-List

    Write-Host ""
    if ($isWindows11) {
        Write-Host "在资源管理器中右键文件夹或文件夹空白处，打开一级「快捷工具」，其中第一项为「新建文件夹」。"
        Write-Host "如菜单仍出现在「应用扩展」中，可在「设置 > 个性化 > 上下文菜单」中把 QuickTools 切到主菜单。"
    }
    else {
        Write-Host "在资源管理器中右键文件夹或文件夹空白处，在经典菜单中打开「快捷工具」，其中第一项为「新建文件夹」。"
        Write-Host "Windows 10 没有「应用扩展」二级菜单，QuickTools 会直接出现在经典右键菜单中。"
    }
    Write-Host "命令配置可在菜单打开前随时修改：$configPath"

    # 最后一步：首次安装或更新后，Explorer 会缓存旧 DLL，需要重启才能加载新菜单。
    # 确认则重启资源管理器；取消则什么也不做，安装窗口随后自动关闭。
    $restart = [bool]$RestartExplorer
    if (-not $restart -and [Environment]::UserInteractive -and -not [Console]::IsInputRedirected) {
        Write-Host ""
        Write-Host "首次安装、新增包或更新清单后，需要重启资源管理器才能加载新的右键菜单。" -ForegroundColor Yellow
        try {
            $answer = Read-Host "是否立即重启资源管理器？(Y/N)"
        }
        catch {
            $answer = ""
        }
        if ($answer -match '^\s*(y|yes|是)\s*$') {
            $restart = $true
        }
        else {
            $restart = $false
        }
    }
    elseif (-not $restart) {
        Write-Host ""
        Write-Host "首次安装、新增包或更新清单后，需要重启资源管理器（或重新登录）才能加载新的右键菜单。" -ForegroundColor Yellow
        Write-Host "也可以重新运行安装脚本并添加 -RestartExplorer 自动重启。" -ForegroundColor Yellow
    }

    if ($restart) {
        Write-Host "正在重启资源管理器..."
        Stop-Process -Name explorer -Force -ErrorAction SilentlyContinue
    }
}
finally {
    Remove-Item $tempCertificate -Force -ErrorAction SilentlyContinue
}
