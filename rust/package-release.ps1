# PDM tools（Rust 版）一键打包发布脚本
#
# 流程：单元测试 -> cargo release 构建 -> 同步到 dist\PDM tools (Rust)
#      -> 可选代码签名（exe/dll）-> WiX 生成 PDM tools.msi -> 可选签名 MSI
#      -> 可选：调用 VersionPublisher 上传安装包与 ver.dat
#
# 用法示例：
#   .\package-release.ps1                 # 测试、构建、生成 MSI 并上传到服务器
#   .\package-release.ps1 -NoUpload       # 只在本机生成 dist 与 MSI，不上传
#   .\package-release.ps1 -SkipTests      # 跳过 cargo test（仍构建）
#   .\package-release.ps1 -Version 1.0.1 -NoUpload
#
# 代码签名（可选，环境变量）：
#   PDM_SIGN_PFX_BASE64  + PDM_SIGN_PFX_PASSWORD：PFX 证书的 Base64 与密码（CI 用 GitHub Secrets）
#   PDM_SIGN_PFX_PATH：本地 PFX 文件路径（与 PDM_SIGN_PFX_PASSWORD 搭配）
#   未提供时不签名，仅打印提示。
#
# 上传凭据优先级：-SftpUser/-SftpPass > 环境变量 PDM_SFTP_* > dist 目录下的 server_creds.bin
# 服务器地址优先级：-SftpHost > 环境变量 PDM_SFTP_HOST / server_creds.bin 中的 Host（无内置默认地址，未提供则报错）

[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$DistDir = "",
    [switch]$SkipTests,
    [switch]$SkipBuild,
    [switch]$NoUpload,
    [string]$SftpHost = "",
    [int]$SftpPort = 0,
    [string]$SftpUser = "",
    [string]$SftpPass = "",
    [string]$RemoteDir = ""
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $scriptDir

# 让 cargo / rustc 链接到 MSYS2 ucrt64 运行时
$env:PATH = "C:\msys64\ucrt64\bin;$env:USERPROFILE\.cargo\bin;$env:PATH"

if (-not $DistDir) {
    $DistDir = Join-Path (Split-Path -Parent $scriptDir) "dist\PDM tools (Rust)"
}
if (-not (Test-Path -LiteralPath $DistDir)) {
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
}
$DistDir = (Resolve-Path -LiteralPath $DistDir).Path

# 读取版本号（唯一来源：crates/pdm-core/src/lib.rs 的 APP_VERSION）
if (-not $Version) {
    $libPath = Join-Path $scriptDir "crates\pdm-core\src\lib.rs"
    $libText = Get-Content -LiteralPath $libPath -Raw -Encoding UTF8
    if ($libText -match 'APP_VERSION:\s*&str\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "无法从 $libPath 读取 APP_VERSION"
    }
}
if ($Version -notmatch '^\d+\.\d+\.\d+(\.\d+)?$') {
    throw "版本号必须为三段式或四段式（如 1.0.0 或 1.0.0.0），当前为：$Version"
}
# MSI 使用四段式 ProductVersion
$wixVersion = if ($Version -match '^\d+\.\d+\.\d+$') { "$Version.0" } else { $Version }

# 校验 exe 资源版本（app.rc）与 Cargo.toml 版本一致
$rcPath = Join-Path $scriptDir "crates\pdm-tools\resources\app.rc"
$rcText = Get-Content -LiteralPath $rcPath -Raw -Encoding UTF8
if ($rcText -notmatch [regex]::Escape($Version)) {
    throw "crates\pdm-tools\resources\app.rc 的 FileVersion/ProductVersion 与 $Version 不一致，请先同步后再打包。"
}
$cargoText = Get-Content -LiteralPath (Join-Path $scriptDir "Cargo.toml") -Raw -Encoding UTF8
if ($cargoText -match '(?m)^version\s*=\s*"([^"]+)"') {
    $cargoVersion = $Matches[1]
    $shortVersion = ($Version -split '\.')[0..2] -join '.'
    if ($cargoVersion -ne $shortVersion) {
        throw "Cargo.toml 的 workspace 版本（$cargoVersion）与 APP_VERSION（$Version）不一致（应为 $shortVersion），请先同步。"
    }
}

# ============================ 代码签名（可选） ============================
$signPfxPath = $env:PDM_SIGN_PFX_PATH
$signPfxB64 = $env:PDM_SIGN_PFX_BASE64
$signPfxPassword = $env:PDM_SIGN_PFX_PASSWORD
$signTempPfx = $null
$signTool = $null
$signThumbprint = $null
$signEnabled = [bool]($signPfxPath -or $signPfxB64)

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $roots = @(
        (Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"),
        (Join-Path $env:ProgramFiles "Windows Kits\10\bin")
    )
    foreach ($root in $roots) {
        if ($root -and (Test-Path -LiteralPath $root)) {
            $found = Get-ChildItem -LiteralPath $root -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -match '\\x64\\signtool\.exe$' } |
                Sort-Object FullName -Descending | Select-Object -First 1
            if ($found) { return $found.FullName }
        }
    }
    return $null
}

if ($signEnabled) {
    if (-not $signPfxPath) {
        $signTempPfx = Join-Path ([IO.Path]::GetTempPath()) ("pdm-sign-{0}.pfx" -f [guid]::NewGuid().ToString("N"))
        [IO.File]::WriteAllBytes($signTempPfx, [Convert]::FromBase64String($signPfxB64))
        $signPfxPath = $signTempPfx
    }
    if (-not (Test-Path -LiteralPath $signPfxPath)) { throw "代码签名证书不存在：$signPfxPath" }
    $signTool = Find-SignTool
    if (-not $signTool) { throw "未找到 signtool.exe（请安装 Windows SDK 或将其加入 PATH）" }
    # 若仓库带有公钥证书，则用其指纹校验签名结果（非自签名证书可忽略 PDM_SIGN_CERT_THUMBPRINT）
    $expectedCer = Join-Path $scriptDir "certs\PDM-tools-code-signing.cer"
    if ($env:PDM_SIGN_CERT_THUMBPRINT) {
        $signThumbprint = $env:PDM_SIGN_CERT_THUMBPRINT
    } elseif (Test-Path -LiteralPath $expectedCer) {
        $signThumbprint = ([System.Security.Cryptography.X509Certificates.X509Certificate2]::new($expectedCer)).Thumbprint
    }
    Write-Host "代码签名已启用：证书指纹 $signThumbprint"
}

function Invoke-CodeSign {
    param([string[]]$Files)
    if (-not $signEnabled) { return }
    foreach ($file in $Files) {
        if (-not (Test-Path -LiteralPath $file)) { throw "待签名文件不存在：$file" }
        $baseArgs = @("sign", "/fd", "SHA256", "/f", $signPfxPath)
        if ($signPfxPassword) { $baseArgs += @("/p", $signPfxPassword) }
        $baseArgs += @("/d", "PDM tools", "/du", "https://github.com/BeginnerWu/PDM.Tools.Rust")
        # 优先带 RFC3161 时间戳；时间戳服务不可用时回退为不带时间戳
        & $signTool @($baseArgs + @("/tr", "http://timestamp.digicert.com", "/td", "SHA256", $file)) | Out-Host
        if ($LASTEXITCODE -ne 0) {
            Write-Warning "带时间戳签名失败，改为不带时间戳重试：$file"
            & $signTool @($baseArgs + @($file)) | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "代码签名失败：$file（signtool 退出码 $LASTEXITCODE）" }
        }
        $sig = Get-AuthenticodeSignature -LiteralPath $file
        if (-not $sig.SignerCertificate) { throw "代码签名校验失败：$file" }
        if ($signThumbprint -and $sig.SignerCertificate.Thumbprint -ne $signThumbprint) {
            throw "代码签名证书不匹配：$file（实际 $($sig.SignerCertificate.Thumbprint)，期望 $signThumbprint）"
        }
        Write-Host ("  已签名: {0}  [{1}]" -f (Split-Path -Leaf $file), $sig.SignerCertificate.Thumbprint.Substring(0, 8))
    }
}

Write-Host "== 打包 PDM tools $Version ==" -ForegroundColor Cyan
Write-Host "发布目录: $DistDir"

if (-not $SkipBuild) {
    if (-not $SkipTests) {
        Write-Host "`n[1/4] cargo test --workspace" -ForegroundColor Cyan
        & cargo test --workspace
        if ($LASTEXITCODE -ne 0) { throw "单元测试失败（退出码 $LASTEXITCODE）" }
    } else {
        Write-Host "`n[1/4] 跳过 cargo test" -ForegroundColor Yellow
    }

    Write-Host "`n[2/4] cargo build --release --workspace" -ForegroundColor Cyan
    & cargo build --release --workspace
    if ($LASTEXITCODE -ne 0) { throw "release 构建失败（退出码 $LASTEXITCODE）" }
} else {
    Write-Host "`n[1-2/4] 跳过构建，使用现有 target\release 产物" -ForegroundColor Yellow
}

Write-Host "`n[3/4] 同步可执行文件到发布目录" -ForegroundColor Cyan
$stageFiles = @(
    @{ Src = "target\release\pdm-tools.exe";        Dst = "PDM tools.exe" },
    @{ Src = "target\release\pdm_com.dll";          Dst = "pdm_com.dll" },
    @{ Src = "target\release\PDMUpdateManager.exe"; Dst = "PDMUpdateManager.exe" },
    @{ Src = "target\release\VersionPublisher.exe"; Dst = "VersionPublisher.exe" }
)
foreach ($f in $stageFiles) {
    $src = Join-Path $scriptDir $f.Src
    if (-not (Test-Path -LiteralPath $src)) { throw "缺少构建产物：$src" }
    Copy-Item -LiteralPath $src -Destination (Join-Path $DistDir $f.Dst) -Force
    Write-Host ("  {0} -> {1}" -f $f.Src, $f.Dst)
}
Copy-Item -LiteralPath (Join-Path $scriptDir "README.md") -Destination (Join-Path $DistDir "README.md") -Force

if ($signEnabled) {
    Write-Host "`n[签名] 对可执行文件与 COM DLL 进行代码签名" -ForegroundColor Cyan
    $binFiles = @($stageFiles | ForEach-Object { Join-Path $DistDir $_.Dst })
    Invoke-CodeSign -Files $binFiles
} else {
    Write-Host "`n[签名] 未提供证书环境变量（PDM_SIGN_PFX_BASE64 / PDM_SIGN_PFX_PATH），跳过代码签名" -ForegroundColor Yellow
}

Write-Host "`n[4/4] 生成 MSI 安装包" -ForegroundColor Cyan
$wixproj = Join-Path $scriptDir "installer\PDM.Installer\PDM.Installer.wixproj"
& dotnet build $wixproj -c Release "-p:ProductVersion=$wixVersion" "-p:StageDir=$DistDir" --nologo
if ($LASTEXITCODE -ne 0) { throw "MSI 构建失败（退出码 $LASTEXITCODE）" }

$builtMsi = Join-Path $scriptDir "installer\PDM.Installer\bin\x64\Release\PDM tools.msi"
if (-not (Test-Path -LiteralPath $builtMsi)) { throw "未找到生成的 MSI：$builtMsi" }
$msiPath = Join-Path $DistDir "PDM tools.msi"
Copy-Item -LiteralPath $builtMsi -Destination $msiPath -Force
if ($signEnabled) {
    Write-Host "`n[签名] 对 MSI 安装包进行代码签名" -ForegroundColor Cyan
    Invoke-CodeSign -Files @($msiPath)
}
$msiSize = [Math]::Round((Get-Item -LiteralPath $msiPath).Length / 1MB, 2)
Write-Host ("  MSI 已生成: {0} ({1} MB)" -f $msiPath, $msiSize)

if (-not $NoUpload) {
    Write-Host "`n[上传] 上传安装包与 ver.dat 到服务器" -ForegroundColor Cyan
    $vp = Join-Path $DistDir "VersionPublisher.exe"
    $vpArgs = @(
        "-assembly", (Join-Path $DistDir "PDM tools.exe"),
        "-msi", $msiPath
    )
    if ($SftpHost) { $vpArgs += @("-host", $SftpHost) }
    if ($SftpPort -gt 0) { $vpArgs += @("-port", "$SftpPort") }
    if ($SftpUser) { $vpArgs += @("-user", $SftpUser) }
    if ($SftpPass) { $vpArgs += @("-pass", $SftpPass) }
    if ($RemoteDir) { $vpArgs += @("-dir", $RemoteDir) }
    & $vp @vpArgs
    if ($LASTEXITCODE -ne 0) { throw "上传失败（退出码 $LASTEXITCODE）" }
} else {
    Write-Host "`n[上传] 已跳过（-NoUpload）" -ForegroundColor Yellow
    Write-Host "  上传命令示例：`"$DistDir\VersionPublisher.exe`" -assembly `"$DistDir\PDM tools.exe`" -msi `"$msiPath`""
}

if ($signTempPfx -and (Test-Path -LiteralPath $signTempPfx)) {
    Remove-Item -LiteralPath $signTempPfx -Force -ErrorAction SilentlyContinue
}

Write-Host "`n完成：PDM tools $Version" -ForegroundColor Green
