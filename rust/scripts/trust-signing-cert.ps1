# Import the self-signed code signing certificate into the current user's
# Trusted Root Certification Authorities and Trusted Publishers stores.
# No administrator rights are required; only affects the current Windows user.
#
# Usage:
#   pwsh -File .\scripts\trust-signing-cert.ps1
#   pwsh -File .\scripts\trust-signing-cert.ps1 -CerPath C:\path\to\cert.cer
param(
    [string]$CerPath = ""
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $CerPath) {
    $CerPath = Join-Path (Split-Path -Parent $scriptDir) "certs\PDM-tools-code-signing.cer"
}
if (-not (Test-Path -LiteralPath $CerPath)) {
    throw "Certificate not found: $CerPath"
}

$cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($CerPath)
Write-Host ("Certificate : {0}" -f $cert.Subject)
Write-Host ("Thumbprint  : {0}" -f $cert.Thumbprint)
Write-Host ("Valid until : {0:yyyy-MM-dd}" -f $cert.NotAfter)

foreach ($storeName in @("Root", "TrustedPublisher")) {
    $store = [System.Security.Cryptography.X509Certificates.X509Store]::new(
        $storeName,
        [System.Security.Cryptography.X509Certificates.StoreLocation]::CurrentUser
    )
    $store.Open([System.Security.Cryptography.X509Certificates.OpenFlags]::ReadWrite)
    try {
        $exists = $store.Certificates | Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
        if ($exists) {
            Write-Host ("Already trusted in CurrentUser\{0}" -f $storeName)
        } else {
            $store.Add($cert)
            Write-Host ("Installed into CurrentUser\{0}" -f $storeName)
        }
    } finally {
        $store.Close()
    }
}

Write-Host "Done. New signatures from this certificate will show publisher 'BeginnerWu'."
