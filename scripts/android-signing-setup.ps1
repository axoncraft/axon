# 生成 Android 发布签名密钥，并输出需要写入 GitHub Secrets 的五个值。
#
# 为什么必须由人来跑这一步：签名私钥等于发行身份，进仓库等于公开私钥；而换身份会让
# 已安装用户必须卸载重装。所以密钥只生成一次、由维护者保管，CI 只从 Secrets 读取。
#
# 用法（在仓库根执行）：
#   pwsh -File scripts/android-signing-setup.ps1
#   pwsh -File scripts/android-signing-setup.ps1 -Alias axon-release -Force
#
# 产物默认落在 $HOME/.axon-android-signing/，与仓库同级、不受版本控制。
# 上传完 Secrets 后请删除整个目录。
[CmdletBinding()]
param(
    # 密钥别名；CI 里的 ANDROID_KEY_ALIAS 必须与它一致。
    [string]$Alias = 'axon-release',
    # 证书主体；只影响展示，不影响校验。
    [string]$Dname = 'CN=Axon Release, OU=Release, O=Axon, C=CN',
    # 有效天数；默认 25 年，长于任何可预期的发版周期。
    [int]$ValidDays = 9125,
    # 输出目录；缺省在用户主目录下，避免误提交。
    [string]$OutputDir = (Join-Path $HOME '.axon-android-signing'),
    # keytool 路径；留空时自动探测。
    [string]$Keytool = '',
    # 已存在密钥时允许覆盖。覆盖会更换发行身份，老用户必须卸载重装。
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = $utf8

function Stop-Setup([string]$reason) {
    Write-Host "[signing] $reason" -ForegroundColor Red
    exit 1
}

function Find-Keytool([string]$explicit) {
    if ($explicit) {
        if (Test-Path $explicit) { return $explicit }
        Stop-Setup "指定的 keytool 不存在：$explicit"
    }
    $onPath = Get-Command keytool -CommandType Application -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    if ($env:JAVA_HOME) {
        $candidate = Join-Path $env:JAVA_HOME 'bin/keytool.exe'
        if (Test-Path $candidate) { return $candidate }
        $candidate = Join-Path $env:JAVA_HOME 'bin/keytool'
        if (Test-Path $candidate) { return $candidate }
    }
    $roots = @('C:\Program Files\Java', 'C:\Program Files\Eclipse Adoptium', '/usr/lib/jvm') | Where-Object { Test-Path $_ }
    foreach ($root in $roots) {
        $found = Get-ChildItem $root -Recurse -Depth 3 -Filter 'keytool*' -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -in @('keytool.exe', 'keytool') } | Select-Object -First 1
        if ($found) { return $found.FullName }
    }
    Stop-Setup '未找到 keytool。请安装 JDK 或通过 -Keytool 指定路径。'
}

function New-RandomPassword([int]$length) {
    $alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789'
    $bytes = [byte[]]::new($length)
    [Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
    -join ($bytes | ForEach-Object { $alphabet[$_ % $alphabet.Length] })
}

$keytool = Find-Keytool $Keytool
Write-Host "[signing] keytool：$keytool" -ForegroundColor Cyan

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$keystore = Join-Path $OutputDir 'axon-release.jks'
if ((Test-Path $keystore) -and -not $Force) {
    Stop-Setup "密钥已存在：$keystore`n覆盖会更换发行身份（老用户必须卸载重装）。确认要覆盖时加 -Force。"
}

$storePass = New-RandomPassword 28
$keyPass = $storePass

Write-Host '[signing] 生成密钥……' -ForegroundColor Cyan
& $keytool -genkeypair `
    -keystore $keystore `
    -alias $Alias `
    -keyalg RSA `
    -keysize 4096 `
    -validity $ValidDays `
    -dname $Dname `
    -storepass $storePass `
    -keypass $keyPass 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { Stop-Setup 'keytool 生成密钥失败。' }

# 校验并取证书指纹：CI 用它确认发布包的身份没有被换掉。
$listOutput = (& $keytool -list -v -keystore $keystore -alias $Alias -storepass $storePass 2>&1) -join "`n"
if ($listOutput -notmatch 'SHA256:') { Stop-Setup '未能从 keytool 输出中取到 SHA-256 指纹。' }
$fingerprintLine = ($listOutput -split "`n" | Where-Object { $_ -match 'SHA256:' } | Select-Object -First 1)
$fingerprint = (($fingerprintLine -split 'SHA256:')[1]).Trim().Replace(':', '').ToLowerInvariant()

$base64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($keystore))
$secretsFile = Join-Path $OutputDir 'secrets.txt'
$lines = @(
    '# 写入 GitHub 仓库 Settings → Secrets and variables → Actions',
    '# 上传完成后请删除本目录（含 keystore 私钥）。',
    '',
    "ANDROID_KEYSTORE_BASE64=$base64",
    "ANDROID_KEYSTORE_PASSWORD=$storePass",
    "ANDROID_KEY_ALIAS=$Alias",
    "ANDROID_KEY_PASSWORD=$keyPass",
    "ANDROID_CERT_SHA256=$fingerprint"
)
[IO.File]::WriteAllLines($secretsFile, $lines, $utf8)

Write-Host ''
Write-Host '[signing] 完成。需要写入仓库 Secrets 的五个值：' -ForegroundColor Green
Write-Host "  密钥库：$keystore"
Write-Host "  取值文件：$secretsFile"
Write-Host ''
Write-Host '  ANDROID_KEYSTORE_BASE64   见取值文件（单行 base64，较长）'
Write-Host "  ANDROID_KEYSTORE_PASSWORD 已生成（随机 28 位）"
Write-Host "  ANDROID_KEY_ALIAS         $Alias"
Write-Host "  ANDROID_KEY_PASSWORD      与 KEYSTORE_PASSWORD 相同"
Write-Host "  ANDROID_CERT_SHA256       $fingerprint"
Write-Host ''
Write-Host '注意：这把密钥一旦用于正式发行，就必须一直用同一把。' -ForegroundColor Yellow
Write-Host '更换密钥意味着现有用户无法覆盖升级，必须先卸载再安装。' -ForegroundColor Yellow
