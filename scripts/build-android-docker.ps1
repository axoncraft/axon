<#
.SYNOPSIS
通过 Docker（含远程 Docker 上下文）构建 Axon 移动端 Android APK，不污染本机环境。

.DESCRIPTION
自动完成以下步骤：
1. 若缺失镜像或指定 -RebuildImage，构建 `axon-android-builder:latest`；
2. 除非指定 -SkipUiBuild，在开发机执行 `crates/axon-mobile/ui` 的构建生成最新 `ui/dist`；
3. 通过标准 tar 流将工作区同步至 Docker 命名卷 `axon-android-src:/workspace`（兼容远程 SSH Docker 上下文）；
4. 支持 `-InitOnly`（执行 `cargo tauri android init` 并回传 `crates/axon-mobile/gen/android`）或双架构 APK 构建（回传至 `target/android-apk/`）并校验 `.so` 与 SHA-256。
#>
param(
    [ValidateSet('debug', 'release')]
    [string]$BuildType = 'debug',
    [string[]]$Targets = @('x86_64', 'aarch64'),
    [switch]$RebuildImage,
    [switch]$InitOnly,
    [switch]$SkipUiBuild,
    [string]$ImageName = 'axon-android-builder:latest'
)

$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not (Get-Command docker -ErrorAction SilentlyContinue)) {
    throw '未找到 docker 命令，请先安装并配置可用的 Docker 上下文。'
}

& docker info --format '{{.ServerVersion}}' 1>$null
if ($LASTEXITCODE -ne 0) {
    throw '无法连接到当前 Docker 引擎，请检查 docker context。'
}

$existingImage = (& docker images -q $ImageName 2>$null | Out-String).Trim()
if ($RebuildImage -or [string]::IsNullOrWhiteSpace($existingImage)) {
    Write-Host "==> 构建 Android 构建器镜像 $ImageName ..."
    & docker build -t $ImageName (Join-Path $RepoRoot 'tools\android-builder')
    if ($LASTEXITCODE -ne 0) {
        throw "构建镜像 $ImageName 失败。"
    }
}

$mobileUiDir = Join-Path $RepoRoot 'crates\axon-mobile\ui'
if (-not $SkipUiBuild -and -not $InitOnly) {
    Write-Host "==> 本地构建移动端前端产物（crates/axon-mobile/ui/dist）..."
    # 只有依赖缺失或锁文件比 node_modules 新时才重装：npm ci 会删掉整棵依赖树再还原。
    $uiNodeModules = Join-Path $mobileUiDir 'node_modules'
    $uiLock = Join-Path $mobileUiDir 'package-lock.json'
    $depsStale = (-not (Test-Path $uiNodeModules)) -or
        ((Test-Path $uiLock) -and ((Get-Item $uiLock).LastWriteTime -gt (Get-Item $uiNodeModules).LastWriteTime))
    if ($depsStale) {
        & npm --prefix $mobileUiDir ci
        if ($LASTEXITCODE -ne 0) { throw 'crates/axon-mobile/ui npm ci 失败。' }
    }
    else {
        Write-Host '    package-lock 未变且 node_modules 就绪，跳过 npm ci。'
    }
    & npm --prefix $mobileUiDir run build
    if ($LASTEXITCODE -ne 0) { throw 'crates/axon-mobile/ui npm run build 失败。' }
}

if (-not $InitOnly -and -not (Test-Path (Join-Path $mobileUiDir 'dist\index.html'))) {
    New-Item -ItemType Directory -Force -Path (Join-Path $mobileUiDir 'dist') | Out-Null
    '<!doctype html><title>placeholder</title>' | Set-Content -Path (Join-Path $mobileUiDir 'dist\index.html') -Encoding utf8
}

$volumes = @(
    'axon-android-src',
    'axon-android-cargo-registry',
    'axon-android-cargo-git',
    'axon-android-target',
    'axon-android-gradle',
    'axon-android-keystore'
)
foreach ($vol in $volumes) {
    & docker volume create $vol 1>$null
    if ($LASTEXITCODE -ne 0) { throw "创建 Docker 卷 $vol 失败。" }
}

Write-Host "==> 通过 tar 流同步工作区至容器命名卷 axon-android-src..."
$tarExcludes = @(
    '--exclude=.git',
    '--exclude=target',
    '--exclude=node_modules',
    '--exclude=crates/axon-desktop/ui/dist',
    '--exclude=.tmp-*',
    '--exclude=*.log',
    '--exclude=crates/axon-mobile/gen/android/.gradle',
    '--exclude=crates/axon-mobile/gen/android/build',
    '--exclude=crates/axon-mobile/gen/android/app/build',
    '--exclude=crates/axon-mobile/gen/android/app/src/main/jniLibs'
)

$syncCmd = 'find /workspace -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} + && tar -xf - -C /workspace'
Push-Location $RepoRoot
try {
    $tarArgs = @($tarExcludes) + @('-cf', '-', '.')
    & tar @tarArgs | & docker run --rm -i `
        -v axon-android-src:/workspace `
        -v axon-android-target:/workspace/target `
        $ImageName sh -c $syncCmd
    if ($LASTEXITCODE -ne 0) {
        throw '同步工作区到 Docker 命名卷失败。'
    }
}
finally {
    Pop-Location
}

if ($InitOnly) {
    Write-Host "==> 在容器内执行 cargo tauri android init..."
    $initCmd = 'set -e; cd /workspace/crates/axon-mobile; mkdir -p ui/dist; [ -f ui/dist/index.html ] || printf "<!doctype html><title>init</title>\n" > ui/dist/index.html; rm -rf gen/android; cargo tauri android init --ci; cargo tauri icon icons/icon.png --ios-color "#20242F"'
    & docker run --rm `
        -e RUSTUP_TOOLCHAIN=1.98.1 `
        -v axon-android-src:/workspace `
        -v axon-android-cargo-registry:/usr/local/cargo/registry `
        -v axon-android-cargo-git:/usr/local/cargo/git `
        -v axon-android-target:/workspace/target `
        -v axon-android-gradle:/root/.gradle `
        $ImageName sh -c $initCmd
    if ($LASTEXITCODE -ne 0) {
        throw 'cargo tauri android init 失败。'
    }

    $genParent = Join-Path $RepoRoot 'crates\axon-mobile\gen'
    if (Test-Path (Join-Path $genParent 'android')) {
        Remove-Item -LiteralPath (Join-Path $genParent 'android') -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $genParent | Out-Null

    Write-Host "==> 导出生成的 crates/axon-mobile/gen/android..."
    & docker run --rm `
        -v axon-android-src:/workspace `
        $ImageName sh -c 'tar -C /workspace/crates/axon-mobile/gen -cf - android' |
        & tar -xf - -C $genParent
    if ($LASTEXITCODE -ne 0) {
        throw '导出 crates/axon-mobile/gen/android 失败。'
    }
    Write-Host "OK: 已生成 $genParent\android"
    exit 0
}

$resolvedTargets = @($Targets | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
$targetFlags = ($resolvedTargets | ForEach-Object { "--target $_" }) -join ' '
$modeFlag = if ($BuildType -eq 'debug') { '--debug ' } else { '' }
$buildScript = @"
set -e
cd /workspace/crates/axon-mobile
cargo tauri android build ${modeFlag}--apk ${targetFlags} --config '{"build":{"beforeBuildCommand":""}}'
"@

Write-Host "==> 容器内构建 Android APK（模式=$BuildType，目标=$($resolvedTargets -join ', ')）..."
& docker run --rm `
    -e RUSTUP_TOOLCHAIN=1.98.1 `
    -v axon-android-src:/workspace `
    -v axon-android-cargo-registry:/usr/local/cargo/registry `
    -v axon-android-cargo-git:/usr/local/cargo/git `
    -v axon-android-target:/workspace/target `
    -v axon-android-gradle:/root/.gradle `
    -v axon-android-keystore:/root/.android `
    $ImageName bash -c ($buildScript -replace "`r`n", "`n")
if ($LASTEXITCODE -ne 0) {
    throw '容器内构建 Android APK 失败。'
}

$apkOutDir = Join-Path $RepoRoot 'target\android-apk'
if (Test-Path $apkOutDir) {
    Remove-Item -LiteralPath $apkOutDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $apkOutDir | Out-Null

$collectCmd = 'set -e; mkdir -p /tmp/apks; find /workspace/crates/axon-mobile/gen/android/app/build/outputs/apk -type f -name "*.apk" -exec cp -f {} /tmp/apks/ \;; ls -1 /tmp/apks | grep -q . || { echo "NO_APK_FOUND" >&2; exit 1; }; tar -C /tmp/apks -cf - .'
& docker run --rm `
    -v axon-android-src:/workspace `
    $ImageName sh -c $collectCmd |
    & tar -xf - -C $apkOutDir
if ($LASTEXITCODE -ne 0) {
    throw '导出 APK 产物失败。'
}

Write-Host "==> APK 构建完成，导出目录：$apkOutDir"
Get-ChildItem -LiteralPath $apkOutDir -Filter '*.apk' | ForEach-Object {
    $hash = (Get-FileHash -LiteralPath $_.FullName).Hash
    $sizeMb = [math]::Round($_.Length / 1MB, 2)
    Write-Host ("APK: {0} | {1} MB ({2} bytes) | SHA256={3}" -f $_.Name, $sizeMb, $_.Length, $hash)
    $listing = & tar -tf $_.FullName 2>$null
    $abis = ($listing | Where-Object { $_ -match '^lib/.+/libaxon_mobile_lib\.so$' }) -join ', '
    Write-Host ("  SO_LIST: {0}" -f $abis)
}
