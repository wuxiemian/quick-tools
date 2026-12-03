# 从 PowerShell 7 启动 Windows PowerShell 5.1 时，会继承 PS7 的 PSModulePath，
# 可能导致 5.1 加载不兼容的 Microsoft.PowerShell.Security 模块。这里固定为
# Windows PowerShell 自带的模块路径，保证 Get-AuthenticodeSignature 可用。
$script:QuickToolsWindowsPowerShellModulePath = @(
    (Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\Modules"),
    (Join-Path $env:ProgramFiles "WindowsPowerShell\Modules"),
    (Join-Path $env:USERPROFILE "Documents\WindowsPowerShell\Modules")
) -join ";"

if ($PSVersionTable.PSEdition -eq "Desktop") {
    $env:PSModulePath = $script:QuickToolsWindowsPowerShellModulePath
}

$script:QuickToolsPublisherSubject = "CN=Wumian QuickTools"
$script:QuickToolsCodeSigningOid = "1.3.6.1.5.5.7.3.3"

function ConvertTo-QuickToolsPowerShellLiteral {
    param([Parameter(Mandatory = $true)][string]$Value)

    "'" + $Value.Replace("'", "''") + "'"
}

function Test-QuickToolsAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-QuickToolsSignerCertificate {
    param([Parameter(Mandatory = $true)][string]$PackagePath)

    $signature = Get-AuthenticodeSignature -FilePath $PackagePath
    if ($signature.Status -eq "HashMismatch") {
        throw "MSIX 签名校验失败，文件可能不完整或已损坏：$PackagePath"
    }

    $certificate = $signature.SignerCertificate
    if (-not $certificate) {
        throw "无法从 MSIX 读取签名证书，请确认下载的是完整的已签名安装包：$PackagePath"
    }
    if ($certificate.Subject -ne $script:QuickToolsPublisherSubject) {
        throw "MSIX 的签名证书主体为「$($certificate.Subject)」，不是预期的 $($script:QuickToolsPublisherSubject)，已停止安装。"
    }

    $eku = @($certificate.EnhancedKeyUsageList | ForEach-Object { $_.ObjectId })
    if ($eku -notcontains $script:QuickToolsCodeSigningOid) {
        throw "MSIX 的签名证书不是代码签名证书（缺少代码签名 EKU），已停止安装。"
    }

    $basicConstraints = $certificate.Extensions |
        Where-Object { $_ -is [System.Security.Cryptography.X509Certificates.X509BasicConstraintsExtension] } |
        Select-Object -First 1
    if ($basicConstraints -and $basicConstraints.CertificateAuthority) {
        throw "MSIX 的签名证书带有 CA 基本约束，不应作为应用签名证书使用，已停止安装。"
    }

    if ($certificate.NotAfter -lt (Get-Date)) {
        throw "MSIX 的签名证书已过期（$($certificate.NotAfter)），请使用更新的安装包。"
    }

    # 首次安装时证书尚未受信任，状态可能是 NotTrusted/UnknownError；这两种状态
    # 是预期情况，由后续的信任步骤处理。其他状态通常意味着签名本身有问题。
    if ($signature.Status.ToString() -notin @("Valid", "NotTrusted", "UnknownError")) {
        throw "MSIX 签名状态异常：$($signature.Status) $($signature.StatusMessage)"
    }

    $certificate
}

function Read-QuickToolsCertificateState {
    param([string]$Path)

    if (-not $Path -or -not (Test-Path $Path)) {
        return @()
    }

    @(Get-Content $Path -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Trim() } |
        Where-Object { $_ -match "^[0-9A-Fa-f]{40}$|^[0-9A-Fa-f]{64}$" } |
        ForEach-Object { $_.ToUpperInvariant() } |
        Sort-Object -Unique)
}

function Write-QuickToolsCertificateState {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [string[]]$Thumbprints = @()
    )

    $unique = @($Thumbprints |
        Where-Object { $_ -match "^[0-9A-Fa-f]{40}$|^[0-9A-Fa-f]{64}$" } |
        ForEach-Object { $_.ToUpperInvariant() } |
        Sort-Object -Unique)

    if ($unique.Count -eq 0) {
        Remove-Item $Path -Force -ErrorAction SilentlyContinue
        return
    }

    $directory = Split-Path -Parent $Path
    if ($directory) {
        New-Item -ItemType Directory -Force -Path $directory | Out-Null
    }
    Set-Content -Path $Path -Value $unique -Encoding ASCII
}

function Get-QuickToolsCurrentUserStoreCertificates {
    # Windows 11 26H2 上 Cert:\CurrentUser\TrustedPeople 会合并显示本机证书；
    # 直接枚举会误判，甚至尝试删除本机证书。这里改读当前用户的物理注册表库。
    $storePath = "HKCU:\Software\Microsoft\SystemCertificates\TrustedPeople\Certificates"
    if (-not (Test-Path $storePath)) {
        return
    }

    foreach ($key in Get-ChildItem $storePath -ErrorAction SilentlyContinue) {
        $thumbprint = $key.PSChildName
        if ($thumbprint -notmatch "^[0-9A-Fa-f]{40}$|^[0-9A-Fa-f]{64}$") {
            continue
        }

        try {
            $blob = (Get-ItemProperty $key.PSPath -Name Blob -ErrorAction Stop).Blob
            if (-not $blob) {
                continue
            }
            $certificate = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new([byte[]]$blob)
            [pscustomobject]@{
                Thumbprint = $thumbprint.ToUpperInvariant()
                Subject = $certificate.Subject
            }
        }
        catch {
            # 无法解析的条目跳过，不影响其他证书。
        }
    }
}

function Get-QuickToolsCertificateThumbprints {
    param(
        [string]$StatePath,
        [string[]]$ExtraThumbprints = @()
    )

    $thumbprints = @()
    if ($StatePath) {
        $thumbprints += Read-QuickToolsCertificateState -Path $StatePath
    }
    $thumbprints += $ExtraThumbprints

    $thumbprints += @(Get-QuickToolsCurrentUserStoreCertificates |
        Where-Object { $_.Subject -eq $script:QuickToolsPublisherSubject } |
        ForEach-Object { $_.Thumbprint })

    $thumbprints += Get-ChildItem "Cert:\LocalMachine\TrustedPeople" -ErrorAction SilentlyContinue |
        Where-Object { $_.Subject -eq $script:QuickToolsPublisherSubject } |
        ForEach-Object { $_.Thumbprint }

    @($thumbprints |
        Where-Object { $_ } |
        ForEach-Object { $_.ToUpperInvariant() } |
        Sort-Object -Unique)
}

function Remove-QuickToolsCurrentUserCertificates {
    param([string[]]$Thumbprints = @())

    $targets = @($Thumbprints)
    $targets += @(Get-QuickToolsCurrentUserStoreCertificates |
        Where-Object { $_.Subject -eq $script:QuickToolsPublisherSubject } |
        ForEach-Object { $_.Thumbprint })
    $targets = @($targets |
        Where-Object { $_ } |
        ForEach-Object { $_.ToUpperInvariant() } |
        Sort-Object -Unique)

    $result = [pscustomobject]@{
        Removed = @()
        Errors = @()
    }

    $storePath = "HKCU:\Software\Microsoft\SystemCertificates\TrustedPeople\Certificates"
    $certUtil = Join-Path $env:SystemRoot "System32\certutil.exe"

    foreach ($thumbprint in $targets) {
        $keyPath = Join-Path $storePath $thumbprint
        if (-not (Test-Path $keyPath)) {
            continue
        }

        $removedThis = $false
        for ($attempt = 0; $attempt -lt 100; $attempt++) {
            if (-not (Test-Path $keyPath)) {
                break
            }

            try {
                & $certUtil -user -delstore TrustedPeople $thumbprint | Out-Null
                $exitCode = $LASTEXITCODE
                if (-not (Test-Path $keyPath)) {
                    $removedThis = $true
                    break
                }
                if ($exitCode -ne 0) {
                    throw "certutil -user -delstore 失败（退出码 $exitCode）"
                }
            }
            catch {
                $result.Errors += "当前用户：$thumbprint：$($_.Exception.Message)"
                break
            }
        }

        if (Test-Path $keyPath) {
            $result.Errors += "当前用户：$thumbprint：证书仍存在，未能删除。"
        }
        elseif ($removedThis -and $result.Removed -notcontains $thumbprint) {
            $result.Removed += $thumbprint
        }
    }

    $result
}

function Invoke-QuickToolsCertificateOperation {
    param(
        [Parameter(Mandatory = $true)][string]$CertOpsPath,
        [string]$AddCertificate = "",
        [string[]]$RemoveThumbprints = @()
    )

    $remove = @($RemoveThumbprints |
        Where-Object { $_ } |
        ForEach-Object { $_.ToUpperInvariant() } |
        Sort-Object -Unique)

    if (-not $AddCertificate -and $remove.Count -eq 0) {
        return [pscustomobject]@{
            Ok = $true
            Added = @()
            Removed = @()
            Errors = @()
        }
    }
    if (-not (Test-Path $CertOpsPath)) {
        throw "缺少证书操作脚本：$CertOpsPath"
    }

    $resultPath = Join-Path ([System.IO.Path]::GetTempPath()) ("QuickTools-cert-ops-" + [Guid]::NewGuid().ToString("N") + ".json")
    Remove-Item $resultPath -Force -ErrorAction SilentlyContinue

    $commandParts = @(
        "& " + (ConvertTo-QuickToolsPowerShellLiteral -Value $CertOpsPath),
        "-ResultPath " + (ConvertTo-QuickToolsPowerShellLiteral -Value $resultPath)
    )
    if ($AddCertificate) {
        $commandParts += "-AddCertificate " + (ConvertTo-QuickToolsPowerShellLiteral -Value $AddCertificate)
    }
    if ($remove.Count -gt 0) {
        $quotedThumbprints = ($remove | ForEach-Object { ConvertTo-QuickToolsPowerShellLiteral -Value $_ }) -join ","
        $commandParts += "-RemoveThumbprints @($quotedThumbprints)"
    }
    $command = $commandParts -join " "
    $encodedCommand = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($command))

    $windowsPowerShell = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
    if (-not (Test-Path $windowsPowerShell)) {
        $windowsPowerShell = "powershell.exe"
    }

    $startParameters = @{
        FilePath = $windowsPowerShell
        ArgumentList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-EncodedCommand", $encodedCommand)
        Wait = $true
        PassThru = $true
        WindowStyle = "Hidden"
    }
    if (-not (Test-QuickToolsAdministrator)) {
        $startParameters.Verb = "RunAs"
    }

    $originalPSModulePath = $env:PSModulePath
    try {
        # 子进程固定使用 Windows PowerShell 的模块路径，避免继承 PowerShell 7 的路径。
        $env:PSModulePath = $script:QuickToolsWindowsPowerShellModulePath
        $process = Start-Process @startParameters
    }
    catch {
        throw "无法启动证书库操作（可能取消了 UAC）：$($_.Exception.Message)"
    }
    finally {
        $env:PSModulePath = $originalPSModulePath
    }

    $operationResult = $null
    try {
        if (Test-Path $resultPath) {
            $operationResult = Get-Content $resultPath -Raw | ConvertFrom-Json
        }
    }
    catch {
        $operationResult = $null
    }
    finally {
        Remove-Item $resultPath -Force -ErrorAction SilentlyContinue
    }

    if ($process.ExitCode -ne 0) {
        $details = ""
        if ($operationResult) {
            $details = @($operationResult.errors | Where-Object { $_ }) -join "；"
        }
        if (-not $details) {
            $details = "退出码 $($process.ExitCode)"
        }
        throw "证书库操作失败：$details"
    }

    if (-not $operationResult) {
        return [pscustomobject]@{
            Ok = $true
            Added = @()
            Removed = @()
            Errors = @()
        }
    }

    [pscustomobject]@{
        Ok = [bool]$operationResult.ok
        Added = @($operationResult.added | Where-Object { $_ })
        Removed = @($operationResult.removed | Where-Object { $_ })
        Errors = @($operationResult.errors | Where-Object { $_ })
    }
}
