param(
    [string]$AddCertificate = "",
    [string[]]$RemoveThumbprints = @(),
    [string]$ResultPath = ""
)

$ErrorActionPreference = "Stop"

if ($PSVersionTable.PSEdition -eq "Desktop") {
    $env:PSModulePath = @(
        (Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\Modules"),
        (Join-Path $env:ProgramFiles "WindowsPowerShell\Modules"),
        (Join-Path $env:USERPROFILE "Documents\WindowsPowerShell\Modules")
    ) -join ";"
}

$result = [pscustomobject]@{
    ok = $false
    added = @()
    removed = @()
    errors = @()
}

function Save-Result {
    if (-not $ResultPath) {
        return
    }

    try {
        $directory = Split-Path -Parent $ResultPath
        if ($directory) {
            New-Item -ItemType Directory -Force -Path $directory | Out-Null
        }
        $result | ConvertTo-Json -Depth 4 | Set-Content -Path $ResultPath -Encoding UTF8
    }
    catch {
        # 结果文件写入失败时仍以退出码报告整体结果。
    }
}

function Get-TrustedPeopleCertificate {
    param([string]$Thumbprint)

    Get-ChildItem "Cert:\LocalMachine\TrustedPeople" -ErrorAction SilentlyContinue |
        Where-Object { $_.Thumbprint -eq $Thumbprint } |
        Select-Object -First 1
}

try {
    if ($AddCertificate) {
        $certificate = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($AddCertificate)
        $existing = Get-TrustedPeopleCertificate -Thumbprint $certificate.Thumbprint
        if (-not $existing) {
            $certUtil = Join-Path $env:SystemRoot "System32\certutil.exe"
            & $certUtil -addstore -f TrustedPeople $AddCertificate | Out-Null
            if ($LASTEXITCODE -ne 0) {
                throw "certutil -addstore 失败（退出码 $LASTEXITCODE）。"
            }
            $result.added += $certificate.Thumbprint
        }
    }

    $targets = @($RemoveThumbprints |
        Where-Object { $_ } |
        ForEach-Object { $_.ToUpperInvariant() } |
        Sort-Object -Unique)

    foreach ($thumbprint in $targets) {
        try {
            $removedThis = $false
            for ($attempt = 0; $attempt -lt 100; $attempt++) {
                $certificate = Get-TrustedPeopleCertificate -Thumbprint $thumbprint
                if (-not $certificate) {
                    break
                }

                $certUtil = Join-Path $env:SystemRoot "System32\certutil.exe"
                & $certUtil -delstore TrustedPeople $thumbprint | Out-Null
                if ($LASTEXITCODE -ne 0) {
                    throw "certutil -delstore 失败（退出码 $LASTEXITCODE）。"
                }
                $removedThis = $true
            }

            if (Get-TrustedPeopleCertificate -Thumbprint $thumbprint) {
                throw "证书仍存在，未能删除。"
            }
            if ($removedThis -and $result.removed -notcontains $thumbprint) {
                $result.removed += $thumbprint
            }
        }
        catch {
            $result.errors += "${thumbprint}: $($_.Exception.Message)"
        }
    }

    $result.ok = $true
}
catch {
    $result.errors += $_.Exception.Message
}
finally {
    Save-Result
}

if ($result.ok) {
    exit 0
}
exit 1
