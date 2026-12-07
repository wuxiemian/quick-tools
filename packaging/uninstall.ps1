param(
    [switch]$KeepCertificate,
    [switch]$RestartExplorer
)

$ErrorActionPreference = "Stop"
$scriptDir = $PSScriptRoot
$configDir = Join-Path $env:LOCALAPPDATA "QuickTools"
$certificateStatePath = Join-Path $configDir "certificate.txt"
$preferenceRoot = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\ContextMenu\Preferences\extensions"

# 与 install.ps1 / crates/shell-ext/src/lib.rs 中的 CLSID_CLASSIC 保持一致。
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
        Write-Warning "未能安排经典菜单处理器的自动清理：$($_.Exception.Message)"
    }
}

function Remove-QuickToolsClassicFileHandler {
    $removed = $false
    foreach ($path in @("Software\Classes\*\shell\QuickToolsClassic", "Software\Classes\CLSID\$classicClsid")) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($path)
        if (-not $key) {
            continue
        }
        $key.Close()
        try {
            [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($path, $false)
            $removed = $true
        }
        catch {
            Write-Warning "未能清理经典菜单注册表项 $path：$($_.Exception.Message)"
        }
    }

    $classicRoot = Join-Path $configDir "classic"
    if (Test-Path $classicRoot) {
        try {
            Remove-Item $classicRoot -Recurse -Force -ErrorAction Stop
            $removed = $true
        }
        catch {
            $pendingDirs = @(Get-ChildItem $classicRoot -Directory -ErrorAction SilentlyContinue |
                ForEach-Object { $_.FullName })
            if ($pendingDirs.Count -eq 0) {
                $pendingDirs = @($classicRoot)
            }
            Register-QuickToolsClassicCleanup -Directories $pendingDirs
            Write-Host "经典菜单处理器正被资源管理器占用，将在下次登录时自动删除。"
            Write-Warning "未能立即删除经典菜单处理器：$($_.Exception.Message)"
        }
    }

    if ($removed) {
        Write-Host "已清理经典菜单文件入口。"
    }
}

$certificateHelper = Join-Path $scriptDir "certificate.ps1"
if (-not (Test-Path $certificateHelper)) {
    throw "缺少证书辅助脚本：$certificateHelper"
}
. $certificateHelper

$certOpsPath = Join-Path $scriptDir "cert-ops.ps1"
$exitCode = 0

Remove-QuickToolsClassicFileHandler

$packages = @(Get-AppxPackage -Name "Wumian.QuickTools")
if ($packages.Count -eq 0) {
    Write-Host "未安装：Wumian.QuickTools"
}
foreach ($package in $packages) {
    Write-Host "卸载：$($package.PackageFullName)"
    Remove-AppxPackage -Package $package.PackageFullName

    $key = Join-Path $preferenceRoot $package.PackageFamilyName
    if (Test-Path $key) {
        Remove-Item $key -Recurse -Force
        Write-Host "已清理主菜单显示设置：$($package.PackageFamilyName)"
    }
}

if ($KeepCertificate) {
    Write-Host "发布证书保留未删除（-KeepCertificate）。"
}
else {
    $extraThumbprints = @()
    $candidates = @()
    $candidates += Get-ChildItem $scriptDir -Filter "QuickTools_*.msix" -File -ErrorAction SilentlyContinue
    $outDir = Join-Path $scriptDir "out"
    if (Test-Path $outDir) {
        $candidates += Get-ChildItem $outDir -Filter "QuickTools_*.msix" -File -ErrorAction SilentlyContinue
    }
    $msix = $candidates |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if ($msix) {
        try {
            $signature = Get-AuthenticodeSignature -FilePath $msix.FullName
            if ($signature.SignerCertificate) {
                $extraThumbprints += $signature.SignerCertificate.Thumbprint
            }
        }
        catch {
            Write-Warning "无法读取 $($msix.FullName) 的签名证书：$($_.Exception.Message)"
        }
    }

    $thumbprints = @(Get-QuickToolsCertificateThumbprints `
        -StatePath $certificateStatePath `
        -ExtraThumbprints $extraThumbprints)
    $initialCount = $thumbprints.Count

    $userErrors = @()
    try {
        $userCleanup = Remove-QuickToolsCurrentUserCertificates -Thumbprints $thumbprints
        foreach ($thumbprint in @($userCleanup.Removed)) {
            Write-Host "已从当前用户 TrustedPeople 移除发布证书：$thumbprint"
        }
        $userErrors += @($userCleanup.Errors)
    }
    catch {
        $userErrors += "当前用户：$($_.Exception.Message)"
    }

    $machineErrors = @()
    $removedMachine = @()
    if ($thumbprints.Count -gt 0) {
        if (-not (Test-Path $certOpsPath)) {
            $machineErrors += "缺少证书操作脚本：$certOpsPath"
        }
        else {
            try {
                $operation = Invoke-QuickToolsCertificateOperation `
                    -CertOpsPath $certOpsPath `
                    -RemoveThumbprints $thumbprints
                $removedMachine = @($operation.Removed)
                if (-not $operation.Ok) {
                    $machineErrors += "证书库操作未完成。"
                }
                $machineErrors += @($operation.Errors)
            }
            catch {
                $machineErrors += $_.Exception.Message
            }
        }
    }

    foreach ($thumbprint in $removedMachine) {
        Write-Host "已从本机 TrustedPeople 移除发布证书：$thumbprint"
    }
    foreach ($message in $userErrors) {
        Write-Warning "当前用户证书清理：$message"
    }
    foreach ($message in $machineErrors) {
        Write-Warning "本机证书清理：$message"
    }

    $failed = (@($userErrors).Count + @($machineErrors).Count) -gt 0
    $remaining = @(Get-QuickToolsCertificateThumbprints)
    if ($failed -or $remaining.Count -gt 0) {
        if ($remaining.Count -gt 0) {
            try {
                Write-QuickToolsCertificateState -Path $certificateStatePath -Thumbprints $remaining
            }
            catch {
                Write-Warning "未能更新证书状态：$($_.Exception.Message)"
            }
        }
        Write-Host "证书未全部清理，已保留证书记录，可再次运行卸载脚本重试。" -ForegroundColor Yellow
        $exitCode = 1
    }
    else {
        Remove-Item $certificateStatePath -Force -ErrorAction SilentlyContinue
        if ($initialCount -eq 0) {
            Write-Host "未找到需要清理的发布证书。"
        }
        else {
            Write-Host "已清理所有 QuickTools 发布证书。"
        }
    }
}

if ($RestartExplorer) {
    Write-Host "正在重启资源管理器..."
    Stop-Process -Name explorer -Force -ErrorAction SilentlyContinue
}

Write-Host "命令配置与日志仍保留在：$configDir"
exit $exitCode
