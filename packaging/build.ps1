param(
    [switch]$SkipSign
)

$ErrorActionPreference = "Stop"
$scriptDir = $PSScriptRoot
$root = Split-Path -Parent $scriptDir
$layout = Join-Path $scriptDir "layout"
$outDir = Join-Path $scriptDir "out"
$assets = Join-Path $scriptDir "Assets"
$certDir = Join-Path $scriptDir "certs"
$manifestPath = Join-Path $scriptDir "AppxManifest.xml"
$manifest = [xml](Get-Content $manifestPath -Raw)
$packageVersion = $manifest.Package.Identity.Version
$packageName = "QuickTools_${packageVersion}_x64.msix"
$packagePath = Join-Path $outDir $packageName

function Resolve-SdkTool {
    param([string]$Name)

    $command = Get-Command "$Name.exe" -ErrorAction SilentlyContinue
    if ($command) {
        return $command.Source
    }

    $kitsBin = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
    if (Test-Path $kitsBin) {
        $found = Get-ChildItem $kitsBin -Directory |
            Sort-Object Name -Descending |
            ForEach-Object { Join-Path $_.FullName "x64\$Name.exe" } |
            Where-Object { Test-Path $_ } |
            Select-Object -First 1
        if ($found) {
            return $found
        }
    }

    throw "找不到 $Name.exe。请安装 Windows SDK（含 MakeAppx 和 SignTool）。"
}

Write-Host "== 1/6 生成图标资源 =="
$neededAssets = @(
    (Join-Path $assets "QuickTools.ico"),
    (Join-Path $assets "Square44x44Logo.png"),
    (Join-Path $assets "Square150x150Logo.png"),
    (Join-Path $assets "StoreLogo.png")
)
if ($neededAssets | Where-Object { -not (Test-Path $_) }) {
    & (Join-Path $scriptDir "make-assets.ps1")
} else {
    Write-Host "图标资源已存在，跳过。"
}

Write-Host "== 2/6 编译 Rust（静态 CRT） =="
Push-Location $root
try {
    & cargo build --release --locked --manifest-path (Join-Path $root "Cargo.toml")
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build 失败。"
    }
}
finally {
    Pop-Location
}

Write-Host "== 3/6 组装 MSIX 目录 =="
if (Test-Path $layout) {
    Remove-Item $layout -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $layout | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $layout "Assets") | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $layout "docs") | Out-Null

Copy-Item (Join-Path $root "target\release\QuickToolsShell.dll") $layout
Copy-Item (Join-Path $root "target\release\QuickToolsLauncher.exe") $layout
Copy-Item (Join-Path $assets "*") (Join-Path $layout "Assets")
Copy-Item $manifestPath (Join-Path $layout "AppxManifest.xml")
Copy-Item (Join-Path $scriptDir "default-commands.json") $layout
Copy-Item (Join-Path $root "docs\commands.md") (Join-Path $layout "docs")
Copy-Item (Join-Path $root "docs\commands.schema.json") (Join-Path $layout "docs")
Copy-Item (Join-Path $root "LICENSE") $layout

Write-Host "== 4/6 打包 MSIX =="
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
Get-ChildItem $outDir -Filter "QuickTools_*.msix" -ErrorAction SilentlyContinue |
    Remove-Item -Force
$makeappx = Resolve-SdkTool makeappx
& $makeappx pack /d $layout /p $packagePath /o
if ($LASTEXITCODE -ne 0) {
    throw "makeappx 打包失败。"
}

if ($SkipSign) {
    Write-Host "已跳过签名（不生成可安装的 installer zip）：$packagePath"
    exit 0
}

Write-Host "== 5/6 签名 MSIX =="
New-Item -ItemType Directory -Force -Path $certDir | Out-Null
$thumbprintFile = Join-Path $certDir "thumbprint.txt"
$certificateFile = Join-Path $certDir "QuickTools.cer"

$certificate = $null
if (Test-Path $thumbprintFile) {
    $thumbprint = (Get-Content $thumbprintFile -Raw).Trim()
    $certificate = Get-ChildItem "Cert:\CurrentUser\My" |
        Where-Object { $_.Thumbprint -eq $thumbprint } |
        Select-Object -First 1
}

if (-not $certificate) {
    $certificate = Get-ChildItem "Cert:\CurrentUser\My" -CodeSigningCert |
        Where-Object {
            $_.Subject -eq "CN=Wumian QuickTools" -and
            $_.NotAfter -gt (Get-Date).AddDays(30)
        } |
        Sort-Object NotAfter -Descending |
        Select-Object -First 1
}

if (-not $certificate) {
    Write-Host "未找到签名证书，创建自签名代码签名证书（当前用户，10 年）..."
    $certificate = New-SelfSignedCertificate `
        -Type CodeSigningCert `
        -Subject "CN=Wumian QuickTools" `
        -KeyUsage DigitalSignature `
        -FriendlyName "QuickTools Code Signing" `
        -CertStoreLocation "Cert:\CurrentUser\My" `
        -NotAfter (Get-Date).AddYears(10)
}

Set-Content -Path $thumbprintFile -Value $certificate.Thumbprint -NoNewline
Export-Certificate -Cert $certificate -FilePath $certificateFile -Force | Out-Null

$signtool = Resolve-SdkTool signtool
& $signtool sign /fd SHA256 /sha1 $certificate.Thumbprint /a $packagePath
if ($LASTEXITCODE -ne 0) {
    throw "signtool 签名失败。"
}

$signature = Get-AuthenticodeSignature $packagePath
if ($signature.Status -ne "Valid") {
    Write-Warning "签名状态为 $($signature.Status)：$($signature.StatusMessage)"
}

Write-Host "== 6/6 生成安装包（ZIP） =="
$bundleName = "QuickTools_${packageVersion}_x64_installer"
$bundleDir = Join-Path $outDir $bundleName
$zipPath = Join-Path $outDir "$bundleName.zip"
Get-ChildItem $outDir -Filter "QuickTools_*_installer.zip" -ErrorAction SilentlyContinue |
    Remove-Item -Force
if (Test-Path $bundleDir) {
    Remove-Item $bundleDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null

Copy-Item $packagePath $bundleDir
Copy-Item $certificateFile $bundleDir
Copy-Item (Join-Path $scriptDir "install.ps1") $bundleDir
Copy-Item (Join-Path $scriptDir "uninstall.ps1") $bundleDir
Copy-Item (Join-Path $scriptDir "certificate.ps1") $bundleDir
Copy-Item (Join-Path $scriptDir "cert-ops.ps1") $bundleDir
Copy-Item (Join-Path $scriptDir "install.cmd") $bundleDir
Copy-Item (Join-Path $scriptDir "uninstall.cmd") $bundleDir
Copy-Item (Join-Path $scriptDir "INSTALL.txt") $bundleDir
Copy-Item (Join-Path $root "docs\commands.md") (Join-Path $bundleDir "commands.md")
Copy-Item (Join-Path $root "docs\commands.schema.json") (Join-Path $bundleDir "commands.schema.json")
Copy-Item (Join-Path $root "LICENSE") $bundleDir

# 安装包内部校验和：用于验证 ZIP 里的 MSIX 与证书没有被替换。
$bundleHashPath = Join-Path $bundleDir "SHA256SUMS.txt"
$bundleHashLines = @(
    $packagePath,
    $certificateFile
) | ForEach-Object {
    $hash = (Get-FileHash $_ -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $([System.IO.Path]::GetFileName($_))"
}
[System.IO.File]::WriteAllText(
    $bundleHashPath,
    (($bundleHashLines -join "`n") + "`n"),
    [System.Text.Encoding]::ASCII)

Compress-Archive -Path (Join-Path $bundleDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
Remove-Item $bundleDir -Recurse -Force

# Release 级校验和只覆盖实际发布的 ZIP；MSIX/证书的校验和在 ZIP 内部。
$hashPath = Join-Path $outDir "SHA256SUMS.txt"
$hashLines = @($zipPath) | ForEach-Object {
    $hash = (Get-FileHash $_ -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $([System.IO.Path]::GetFileName($_))"
}
[System.IO.File]::WriteAllText(
    $hashPath,
    (($hashLines -join "`n") + "`n"),
    [System.Text.Encoding]::ASCII)

Write-Host ""
Write-Host "构建完成：$packagePath"
Write-Host "安装包：$zipPath"
Write-Host "证书：$certificateFile"
Write-Host "校验和：$hashPath"
Write-Host "指纹：$($certificate.Thumbprint)"
$hashLines | ForEach-Object { Write-Host "  $_" }
Write-Host "下一步：解压安装包并双击 install.cmd，或运行 .\packaging\install.ps1"
