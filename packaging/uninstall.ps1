param(
    [switch]$KeepCertificate,
    [switch]$RestartExplorer
)

$ErrorActionPreference = "Stop"
$scriptDir = $PSScriptRoot
$configDir = Join-Path $env:LOCALAPPDATA "QuickTools"
$certificateStatePath = Join-Path $configDir "certificate.txt"
$preferenceRoot = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\ContextMenu\Preferences\extensions"

$certificateHelper = Join-Path $scriptDir "certificate.ps1"
if (-not (Test-Path $certificateHelper)) {
    throw "缺少证书辅助脚本：$certificateHelper"
}
. $certificateHelper

$certOpsPath = Join-Path $scriptDir "cert-ops.ps1"
$exitCode = 0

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
