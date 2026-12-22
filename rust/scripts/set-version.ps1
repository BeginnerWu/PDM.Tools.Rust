# 更新源码中的版本号（发布脚本 / GitHub Actions 共用）
# 用法：.\scripts\set-version.ps1 -Version 1.0.1
# 会同步修改：
#   Cargo.toml（workspace.package.version）
#   crates/pdm-core/src/lib.rs（APP_VERSION）
#   crates/pdm-tools/resources/app.rc（FILEVERSION / StringFileInfo）
#   installer/PDM.Installer/PDM.Installer.wixproj（默认 ProductVersion）

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version
)

$ErrorActionPreference = "Stop"

if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)$') {
    throw "版本号必须为三段式（如 1.0.0），当前为：$Version"
}
$major = $Matches[1]
$minor = $Matches[2]
$patch = $Matches[3]
$version4 = "$Version.0"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Split-Path -Parent $scriptDir

function Read-Text([string]$rel) {
    $path = Join-Path $root $rel
    if (-not (Test-Path -LiteralPath $path)) { throw "文件不存在：$path" }
    return [System.IO.File]::ReadAllText($path, [System.Text.Encoding]::UTF8)
}

function Write-Text([string]$rel, [string]$text) {
    $path = Join-Path $root $rel
    [System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding($false)))
}

function Replace-Regex([string]$text, [string]$pattern, [string]$replacement, [string]$label) {
    $rx = New-Object System.Text.RegularExpressions.Regex($pattern)
    $count = $rx.Matches($text).Count
    if ($count -lt 1) { throw "未找到需要更新的版本字段：$label" }
    return $rx.Replace($text, $replacement)
}

# 1. Cargo.toml：只修改 [workspace.package] 下的第一处 version
$cargo = Read-Text "Cargo.toml"
$cargo = Replace-Regex $cargo '(?m)^version\s*=\s*"[^"]+"' ('version = "' + $Version + '"') "Cargo.toml workspace version"
Write-Text "Cargo.toml" $cargo

# 2. pdm-core APP_VERSION
$lib = Read-Text "crates\pdm-core\src\lib.rs"
$lib = Replace-Regex $lib 'APP_VERSION:\s*&str\s*=\s*"[^"]+"' ('APP_VERSION: &str = "' + $Version + '"') "pdm-core APP_VERSION"
Write-Text "crates\pdm-core\src\lib.rs" $lib

# 3. app.rc：数值版本与字符串版本
$rc = Read-Text "crates\pdm-tools\resources\app.rc"
$rc = Replace-Regex $rc '(?m)^FILEVERSION\s+[0-9,]+\s*$' ("FILEVERSION $major,$minor,$patch,0") "app.rc FILEVERSION"
$rc = Replace-Regex $rc '(?m)^PRODUCTVERSION\s+[0-9,]+\s*$' ("PRODUCTVERSION $major,$minor,$patch,0") "app.rc PRODUCTVERSION"
$rc = Replace-Regex $rc 'VALUE\s+"FileVersion",\s*"[^"]+"' ('VALUE "FileVersion", "' + $Version + '"') "app.rc FileVersion"
$rc = Replace-Regex $rc 'VALUE\s+"ProductVersion",\s*"[^"]+"' ('VALUE "ProductVersion", "' + $Version + '"') "app.rc ProductVersion"
Write-Text "crates\pdm-tools\resources\app.rc" $rc

# 4. WiX 工程默认 ProductVersion（MSI 使用四段式）
$wix = Read-Text "installer\PDM.Installer\PDM.Installer.wixproj"
$wix = Replace-Regex $wix '(<ProductVersion[^>]*>)[^<]+(</ProductVersion>)' ('${1}' + $version4 + '${2}') "PDM.Installer.wixproj ProductVersion"
Write-Text "installer\PDM.Installer\PDM.Installer.wixproj" $wix

Write-Host "Version set to $Version (MSI: $version4)"
