# Axon 全仓门禁执行器：命令与 .github/workflows/ci.yml 逐条对齐（Windows 可运行子集）。
#
# 为什么需要「隔离运行」这一步：
#   凡是会执行仓库代码的门禁（cargo test、性能测量）都会打开运行态库。运行态根由
#   USERPROFILE/HOME 推导，测试不做隔离就会连到真实的 ~/.axon，与真实 daemon 抢租约与
#   写锁：真实 daemon 会因 lease fencing 自行退出，桌面端随即报「网关响应超时」。
#   因此在临时的 USERPROFILE/HOME 下执行，并显式钉死 CARGO_HOME/RUSTUP_HOME
#   （切了 USERPROFILE 之后 cargo 默认会去找 <USERPROFILE>\.cargo）。
#
# 为什么不能只设 AXON_RUNTIME_ROOT：
#   runtime_axon_root_path 对「由真实 home 派生的配置路径」仍会回落成 config 所在目录，
#   只设运行态环境变量挡不住这条路，必须连 USERPROFILE/HOME 一起切。
#
# 真实环境守卫：
#   开工前记录真实 daemon 的 PID，收工时校验它仍在且 PID 未变。门禁一旦波及真实运行，
#   直接判失败并点名，而不是让「跑门禁把服务跑挂」静默发生。
[CmdletBinding()]
param(
    # 仓库根目录；缺省取本脚本上一级目录。
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot),
    # 只跑指定门禁（按名字模糊匹配），便于定向复测；空表示全跑。
    [string[]]$Only = @(),
    # 失败时保留隔离舞台便于取证；成功时自动清理。
    [switch]$KeepStage,
    # 性能契约。默认不跑：它为了读数稳定必须用 CARGO_INCREMENTAL=0 独立构建，
    # 与日常门禁的 fingerprint 不一致，每次都会全量重编（axon-cli 单个 lib 目标实测 201s），
    # 成本与代码门禁的迭代频率不匹配。发布前或改动性能敏感路径时显式加 -Perf。
    [switch]$Perf,
    # 全量模式（发布前用）：忽略变更闭包，各门禁按全仓跑，不做增量裁剪。
    [switch]$Full,
    # 启用 sccache 作为 RUSTC_WRAPPER。首次会触发一次全量重编，之后跨 worktree 与
    # 跨 feature 组合复用对象文件。
    [switch]$Sccache
)

$ErrorActionPreference = 'Continue'
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = $utf8
$PSStyle.OutputRendering = 'PlainText'
Set-Location $RepoRoot

$results = [System.Collections.Generic.List[object]]::new()
$script:lastCode = 0

# 并发预算：固定 6 路，不跟随逻辑核数。
#
# 为什么不动态推导：采样时刻的可用内存不可靠——启动门禁时若已有别的编译在跑会算出 1 路，
# 门禁反而慢一个数量级；编译进行中的可用内存更没参考价值（会被编译自己吃满）；
# 而 cargo 没有「启动前钩子」可以在真正开始前采样。固定值才可预测，也省掉一次 WMI 采样。
#
# 为什么是 6：本仓 43 个 crate，debug 单进程峰值 300 到 1340MB，release 更高；
# 实测 8 路 release 编译期间可用内存被压到 1333MB，已进入换页区间。6 路峰值约 8GB，
# 给同机的真实 daemon、桌面端与 IDE 留出余量。内存更紧时临时设更小的 CARGO_BUILD_JOBS。
$gateJobs = 6
$env:CARGO_BUILD_JOBS = "$gateJobs"
$env:RUST_TEST_THREADS = "$gateJobs"
Write-Host "[gate] 并发预算：固定 $gateJobs 路（内存约束下的经验值）" -ForegroundColor Cyan

# 编译缓存策略（2026-12-07 实测的根因，不是调参）：
# 1) 关掉增量编译。门禁是一次性全量验证，用不到 crate 内增量；而每换一次编译参数
#    （profile、feature、环境变量）cargo 就新建一个 incremental 目录且永不回收，
#    本机实测堆到 5781 个目录、266.2 GB。每次 cargo 启动都要在这堆目录上做 I/O，
#    这是「cargo 启动几十秒」「单 crate 测试编译 201.7s」的直接来源。
# 2) sccache 只在显式 -Sccache 时启用：它改变 RUSTC_WRAPPER 会让 cargo 判定所有
#    crate 都需重编，首次门禁要付一次全量构建。它真正省的是跨 worktree、跨 feature
#    组合的重复编译，日常单 target 迭代并不需要。
$env:CARGO_INCREMENTAL = '0'
if ($Sccache) {
    if (Get-Command sccache -ErrorAction SilentlyContinue) {
        if (-not $env:RUSTC_WRAPPER) { $env:RUSTC_WRAPPER = 'sccache' }
        & sccache --start-server 2>$null | Out-Null
        Write-Host ("[gate] 编译缓存：CARGO_INCREMENTAL=0 · RUSTC_WRAPPER={0}" -f $env:RUSTC_WRAPPER) -ForegroundColor Cyan
    } else {
        Write-Host '[gate] 请求 -Sccache 但未找到 sccache' -ForegroundColor DarkYellow
    }
} else {
    Write-Host '[gate] 编译缓存：CARGO_INCREMENTAL=0（需要跨 worktree 复用时加 -Sccache）' -ForegroundColor Cyan
}

# 耗时台账：每个门禁结束后追加一行 JSONL，供后续定位瓶颈。放在 target/ 下（已被忽略），
# 不进版本库、不污染工作区；汇总时按本次运行排序，直接看出谁最慢。
$timingsPath = Join-Path $RepoRoot 'target\gate-timings.jsonl'
New-Item -ItemType Directory -Force (Split-Path $timingsPath) | Out-Null
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'

# 本次改动涉及的 crate：只看 .rs 与 Cargo.toml，目录名即 cargo 包名。
function Get-ChangedCrates {
    @(git status --porcelain --untracked-files=all 2>$null) |
        Where-Object { $_ -match '\.(rs|toml)$' } |
        ForEach-Object { $_.Substring(3).Trim() } |
        ForEach-Object { if ($_ -match ' -> ') { ($_ -split ' -> ')[-1] } else { $_ } } |
        ForEach-Object { if ($_ -match '^(?:crates|apps)/([^/]+)/') { $Matches[1] } } |
        Where-Object { $_ } |
        Where-Object { (Test-Path -LiteralPath (Join-Path $RepoRoot "crates/$_/Cargo.toml")) -or (Test-Path -LiteralPath (Join-Path $RepoRoot "apps/$_/Cargo.toml")) } |
        Sort-Object -Unique
}

$changedCrates = @(Get-ChangedCrates)
$scope = if ($changedCrates.Count) { $changedCrates -join ', ' } else { '无（跳过全部 Rust 门禁）' }
Write-Host "[gate] 变更闭包：$scope" -ForegroundColor Yellow

# 变更的 .rs 文件（相对仓库根、正斜杠），供架构门禁做增量扫描。
$changedPaths = @(git status --porcelain --untracked-files=all 2>$null) |
    ForEach-Object { $_.Substring(3).Trim() } |
    Where-Object { $_ } |
    ForEach-Object { $_ -replace '\\', '/' } |
    Sort-Object -Unique
$changedRustFiles = @($changedPaths | Where-Object { $_ -match '\.rs$' -and (Test-Path -LiteralPath $_) })
$changedManifests = @($changedPaths | Where-Object { $_ -match 'Cargo\.toml$' })
$changedMarkdown = @($changedPaths | Where-Object { $_ -match '\.md$' })
$changedDesktopUi = @($changedPaths | Where-Object { $_ -match '^crates/axon-desktop/ui/' })
$changedMobileUi = @($changedPaths | Where-Object { $_ -match '^crates/axon-mobile/ui/' })
# 共享前端包 @axon/ui-core 被两端同时消费：desktop 与 mobile 的 tsconfig 都把
# packages/axon-ui-core/src 纳入 include，只改共享包而不重编任一端，等于这次改动
# 一次类型检查都没做过。因此它同时点亮两端 UI 门禁，而不是各自只认自己的 ui/ 目录。
$changedSharedUi = @($changedPaths | Where-Object { $_ -match '^packages/axon-ui-core/' })
$needDesktopUi = ($changedDesktopUi.Count -gt 0) -or ($changedSharedUi.Count -gt 0)
$needMobileUi = ($changedMobileUi.Count -gt 0) -or ($changedSharedUi.Count -gt 0)
Write-Host (("[gate] 变更：Rust {0} · 清单 {1} · Markdown {2} · 桌面 UI {3} · 移动 UI {4} · 共享 UI {5}") -f `
        $changedRustFiles.Count, $changedManifests.Count, $changedMarkdown.Count, $changedDesktopUi.Count, $changedMobileUi.Count, $changedSharedUi.Count) -ForegroundColor Yellow

# 隔离舞台：临时用户主目录与其下的 .axon 运行态根。
$stageRoot = Join-Path ([IO.Path]::GetTempPath()) ("axon-gate-stage-" + (Get-Date -Format "yyyyMMdd-HHmmss"))
$stageHome = Join-Path $stageRoot 'home'
$stageAxonRoot = Join-Path $stageHome '.axon'
New-Item -ItemType Directory -Force $stageAxonRoot | Out-Null
$realProfile = [Environment]::GetFolderPath('UserProfile')
# 钉死真实工具链目录：切了 USERPROFILE 之后 cargo 默认会去找 <USERPROFILE>\.cargo。
$realCargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $realProfile '.cargo' }
$realRustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $realProfile '.rustup' }

Write-Host "[gate] 隔离舞台：$stageRoot" -ForegroundColor Cyan
Write-Host "[gate] 真实工具链：CARGO_HOME=$realCargoHome RUSTUP_HOME=$realRustupHome" -ForegroundColor Cyan

function Get-RealDaemonPid {
    $pidFile = Join-Path $realProfile '.axon\data\daemon.pid'
    if (-not (Test-Path $pidFile)) { return 0 }
    $value = 0
    $raw = Get-Content -LiteralPath $pidFile -Raw -ErrorAction SilentlyContinue
    if ($raw -and [int]::TryParse($raw.Trim(), [ref]$value)) { return $value }
    return 0
}

$realDaemonPidBefore = Get-RealDaemonPid
Write-Host "[gate] 真实 daemon PID（开工前）：$realDaemonPidBefore" -ForegroundColor Cyan

# 在隔离环境里执行：临时 USERPROFILE/HOME + 临时运行态根，工具链目录显式钉回真实值。
function Invoke-Isolated([scriptblock]$action) {
    $saved = @{
        USERPROFILE       = $env:USERPROFILE
        HOME              = $env:HOME
        CARGO_HOME        = $env:CARGO_HOME
        RUSTUP_HOME       = $env:RUSTUP_HOME
        AXON_RUNTIME_ROOT = $env:AXON_RUNTIME_ROOT
        AXON_CONFIG_PATH  = $env:AXON_CONFIG_PATH
    }
    $env:USERPROFILE = $stageHome
    $env:HOME = $stageHome
    $env:CARGO_HOME = $realCargoHome
    $env:RUSTUP_HOME = $realRustupHome
    $env:AXON_RUNTIME_ROOT = $stageAxonRoot
    $env:AXON_CONFIG_PATH = Join-Path $stageAxonRoot 'config.toml'
    try {
        & $action
    } finally {
        foreach ($key in $saved.Keys) {
            if ($null -eq $saved[$key]) { Remove-Item "Env:$key" -ErrorAction SilentlyContinue }
            else { Set-Item "Env:$key" $saved[$key] }
        }
    }
}

function Invoke-Gate([string]$name, [scriptblock]$action) {
    if ($Only.Count -gt 0 -and -not ($Only | Where-Object { $name -like "*$_*" })) {
        Write-Host "[gate] 跳过（不在 -Only 列表）：$name" -ForegroundColor DarkGray
        return
    }
    Write-Host "`n===== [GATE] $name =====" -ForegroundColor Cyan
    $started = Get-Date
    $code = 0
    try {
        # 跳过分支只写一行日志就 return，若不先清零，会把上一条门禁的退出码
        # 当成自己的结果（实测 UI 门禁因此被记成 FAIL(-1)）。
        $global:LASTEXITCODE = 0
        & $action
        if ($null -ne $LASTEXITCODE) { $code = $LASTEXITCODE }
    } catch {
        Write-Host "[gate error] $($_.Exception.Message)" -ForegroundColor Red
        $code = 1
    }
    $elapsed = [int]((Get-Date) - $started).TotalSeconds
    $status = if ($code -eq 0) { 'PASS' } else { "FAIL($code)" }
    $color = if ($code -eq 0) { 'Green' } else { 'Red' }
    Write-Host "===== [GATE] $name -> $status ($elapsed s) =====" -ForegroundColor $color
    $results.Add([pscustomobject]@{ Gate = $name; Status = $status; Seconds = $elapsed })
    Add-GateTiming -Name $name -Status $status -Seconds $elapsed
    $script:lastCode = $code
}

# 快检模式下的显式跳过：必须记成 SKIP 而不是 PASS，否则「没跑」会被读成「跑过且干净」。
# 与 Invoke-Gate 共用同一套 -Only 过滤，否则定向复测时会被无关的 SKIP 记录污染台账。
function Skip-Gate([string]$name, [string]$reason) {
    if ($Only.Count -gt 0 -and -not ($Only | Where-Object { $name -like "*$_*" })) {
        Write-Host "[gate] 跳过（不在 -Only 列表）：$name" -ForegroundColor DarkGray
        return
    }
    Write-Host "`n===== [GATE] $name -> SKIP（$reason）=====" -ForegroundColor DarkGray
    $results.Add([pscustomobject]@{ Gate = $name; Status = 'SKIP'; Seconds = 0 })
    Add-GateTiming -Name $name -Status 'SKIP' -Seconds 0
}

# 追加一行耗时台账；写失败只告警，不因此判门禁失败。
function Add-GateTiming([string]$Name, [string]$Status, [int]$Seconds) {
    try {
        [pscustomobject]@{
            run = $runId
            at = (Get-Date).ToString('o')
            gate = $Name
            status = $Status
            seconds = $Seconds
            jobs = $gateJobs
        } | ConvertTo-Json -Compress | Add-Content -LiteralPath $timingsPath -Encoding utf8
    } catch {
        Write-Host "[gate] 耗时台账写入失败：$($_.Exception.Message)" -ForegroundColor DarkYellow
    }
}


# 1) 文档门禁：只在 Markdown 有改动时跑（全仓链接扫描实测 14.5 秒）
Invoke-Gate 'check-docs.py' {
    if (-not $Full -and $changedMarkdown.Count -eq 0) {
        Write-Host '[gate] 无 Markdown 改动，跳过'
        return
    }
    & python -X utf8 ./tools/check-docs.py
}

# 2) 架构与代码边界门禁
#    增量模式：全量扫 2000 多个源文件实测 75.1 秒；逐文件规则只需看本次改动，
#    Cargo.toml 依赖边界与配置范围仍在脚本内部跑全量。
Invoke-Gate 'check-architecture.py' {
    if (-not $Full -and $changedRustFiles.Count -eq 0 -and $changedManifests.Count -eq 0) {
        Write-Host '[gate] 无 Rust 源码或清单改动，跳过架构检查'
        return
    }
    if ($Full) { & python -X utf8 ./tools/check-architecture.py }
    else { & python -X utf8 ./tools/check-architecture.py --changed-files @changedRustFiles }
}

# 3) 空白与冲突痕迹
Invoke-Gate 'git diff --check' {
    $unstaged = git diff --check
    $staged = git diff --cached --check
    $all = @($unstaged) + @($staged)
    if ($all) { $all; $global:LASTEXITCODE = 1 }
}

# 4) 格式检查
#    全量模式保持 cargo fmt --all（语义不变）；快检只查本次改动的 .rs：
#    全仓 rustfmt 要扫 2301 个文件、固定 20 秒以上且与改动量无关。
Invoke-Gate 'cargo fmt --all --check' {
    if (-not $Full -and $changedRustFiles.Count -eq 0) {
        Write-Host '[gate] 无 Rust 改动，跳过格式检查'
        return
    }
    if ($Full) {
        Write-Host '[gate] 全量模式：cargo fmt --all --check'
        & cargo fmt --all --check
    } else {
        $edition = (Select-String -Path 'Cargo.toml' -Pattern '^\s*edition\s*=\s*"(\d+)"' | Select-Object -First 1).Matches.Groups[1].Value
        if (-not $edition) { throw '无法从 Cargo.toml 解析 edition' }
        Write-Host ("[gate] 只检查 {0} 个变更文件（edition {1}）" -f $changedRustFiles.Count, $edition)
        & rustfmt "--edition" $edition "--check" @changedRustFiles
    }
}

# 5) 编译期 lint 豁免检查
Invoke-Gate 'check-lint-allows.py' { & python -X utf8 ./tools/check-lint-allows.py }

# 6) 编译检查（只编译不执行，不需要隔离）
#    快检跳过：clippy 内部就是 cargo check 加 lint，两者会各编一遍全仓（实测 273s）；
#    快检只保留 clippy，省掉重复的那一遍。
Skip-Gate 'cargo check --locked --workspace --all-targets' '由 clippy 覆盖：两者会各编一遍全仓，实测重复 273s'

# 7) Clippy 静态分析（只编译不执行，不需要隔离）
#    默认只编变更 crate；反向依赖不在此编译，提交前可手动补跑全量 cargo clippy --workspace。
Invoke-Gate 'cargo clippy --locked --workspace --all-targets -D warnings' {
    if (-not $Full -and $changedCrates.Count -eq 0) {
        Write-Host '[gate] 无 Rust 改动，跳过 clippy'
        return
    }
    if ($Full) {
        Write-Host '[gate] 全量模式：cargo clippy --workspace'
        cargo clippy --locked --workspace --all-targets -- -D warnings 2>&1 | Select-Object -Last 40
    } else {
        $pkgArgs = @($changedCrates | ForEach-Object { @('-p', $_) })
        Write-Host ("[gate] 只分析变更 crate（反向依赖未编译）：{0}" -f ($changedCrates -join ', '))
        cargo clippy --locked @pkgArgs --all-targets -- -D warnings 2>&1 | Select-Object -Last 40
    }
}

# 8) 单元测试：必须隔离，测试会打开运行态库
#    全量实测 1439 秒，是整套门禁里最大的一项，且几乎全是编译时间。
#    默认只编并跑变更 crate，反向依赖的用例不在其中（全仓测试请补跑隔离全量）。
Invoke-Gate 'cargo test --locked --workspace' {
    if (-not $Full -and $changedCrates.Count -eq 0) {
        Write-Host '[gate] 无 Rust 改动，跳过测试'
        return
    }
    if ($Full) {
        Write-Host '[gate] 全量模式：cargo test --workspace'
        Invoke-Isolated { cargo test --locked --workspace 2>&1 | Select-Object -Last 60 }
    } else {
        $pkgArgs = @($changedCrates | ForEach-Object { @('-p', $_) })
        Write-Host ("[gate] 只跑变更 crate（反向依赖未覆盖）：{0}" -f ($changedCrates -join ', '))
        Invoke-Isolated { cargo test --locked @pkgArgs 2>&1 | Select-Object -Last 60 }
    }
}

# 9) 前端：桌面端 UI
if (Test-Path ./crates/axon-desktop/ui/package.json) {
    Invoke-Gate 'desktop ui: npm ci + build' {
        if (-not $Full -and -not $needDesktopUi) { Write-Host '[gate] 无桌面 UI 或共享 UI 改动，跳过'; return }
        # npm ci 会删掉 node_modules 重装（实测 30 到 120 秒）；package-lock 没变时纯属浪费。
        $uiDir = 'crates/axon-desktop/ui'
        $nm = Join-Path $uiDir 'node_modules'
        $lock = Join-Path $uiDir 'package-lock.json'
        $stale = (-not (Test-Path $nm)) -or ((Test-Path $lock) -and ((Get-Item $lock).LastWriteTime -gt (Get-Item $nm).LastWriteTime))
        if ($stale) {
            npm --prefix $uiDir ci 2>&1 | Select-Object -Last 6
            if ($LASTEXITCODE -ne 0) { return }
        } else {
            Write-Host '[gate] package-lock 未变且 node_modules 就绪，跳过 npm ci'
        }
        npm --prefix $uiDir run build 2>&1 | Select-Object -Last 8
    }
    Invoke-Gate 'desktop ui: lint + test' {
        if (-not $Full -and -not $needDesktopUi) { Write-Host '[gate] 无桌面 UI 或共享 UI 改动，跳过'; return }
        npm --prefix crates/axon-desktop/ui run lint 2>&1 | Select-Object -Last 20
        $lintCode = $LASTEXITCODE
        npm --prefix crates/axon-desktop/ui test 2>&1 | Select-Object -Last 25
        if ($lintCode -ne 0) { $global:LASTEXITCODE = $lintCode }
    }
}

# 10) 前端：移动端 UI
if (Test-Path ./crates/axon-mobile/ui/package.json) {
    Invoke-Gate 'mobile ui: npm ci + build' {
        if (-not $Full -and -not $needMobileUi) { Write-Host '[gate] 无移动 UI 或共享 UI 改动，跳过'; return }
        # 同上：锁文件未变就不重装依赖。
        $uiDir = 'crates/axon-mobile/ui'
        $nm = Join-Path $uiDir 'node_modules'
        $lock = Join-Path $uiDir 'package-lock.json'
        $stale = (-not (Test-Path $nm)) -or ((Test-Path $lock) -and ((Get-Item $lock).LastWriteTime -gt (Get-Item $nm).LastWriteTime))
        if ($stale) {
            npm --prefix $uiDir ci 2>&1 | Select-Object -Last 6
            if ($LASTEXITCODE -ne 0) { return }
        } else {
            Write-Host '[gate] package-lock 未变且 node_modules 就绪，跳过 npm ci'
        }
        npm --prefix $uiDir run build 2>&1 | Select-Object -Last 8
    }
    Invoke-Gate 'mobile ui: lint + test' {
        if (-not $Full -and -not $needMobileUi) { Write-Host '[gate] 无移动 UI 或共享 UI 改动，跳过'; return }
        npm --prefix crates/axon-mobile/ui run lint 2>&1 | Select-Object -Last 20
        $lintCode = $LASTEXITCODE
        npm --prefix crates/axon-mobile/ui test 2>&1 | Select-Object -Last 25
        if ($lintCode -ne 0) { $global:LASTEXITCODE = $lintCode }
    }
}

# 11) 版本一致性：各 crate 版本与 Android versionCode 必须同源（CI frontend job 有，本地原先缺失）
Invoke-Gate 'check-versions.py' {
    & python -X utf8 ./tools/check-versions.py
}

# 12) UI 契约门禁
Invoke-Gate 'check-ui-contract.py' {
    if (-not $Full -and -not $needDesktopUi -and -not $needMobileUi) {
        Write-Host '[gate] 无 UI 改动，跳过'
        return
    }
    & python -X utf8 ./tools/check-ui-contract.py
}

# 13) 运行时自检：用安装态入口检查真实运行目录（CI 里用 cargo run，本地已有安装态，免一次编译）
Invoke-Gate 'doctor --check runtime' {
    $installRoot = if ($env:AXON_INSTALL_ROOT) { $env:AXON_INSTALL_ROOT } else { Join-Path $env:USERPROFILE '.axon\bin' }
    $axonEntry = Join-Path $installRoot 'axon.cmd'
    if (-not (Test-Path $axonEntry)) {
        Write-Host '[gate] 未找到安装态 axon 入口，跳过'
        return
    }
    & $axonEntry doctor --check runtime
}

# 14) 性能契约门禁：它自己会 cargo test 跑基准，必须隔离
Invoke-Gate 'check-perf.py --allow-incomplete' {
    if (-not $Perf) {
        Write-Host '[gate] 性能契约默认不跑（需确定性构建会全量重编）；发布前用 -Perf 显式触发'
        return
    }
    Invoke-Isolated { & python -X utf8 ./tools/check-perf.py --allow-incomplete }
}

# 15) 真实环境守卫：门禁跑完后真实 daemon 必须仍是同一个进程且存活
$realDaemonPidAfter = Get-RealDaemonPid
$realDaemonAlive = $realDaemonPidAfter -gt 0 -and $null -ne (Get-Process -Id $realDaemonPidAfter -ErrorAction SilentlyContinue)
$daemonGuardOk = ($realDaemonPidBefore -eq 0) -or ($realDaemonPidAfter -eq $realDaemonPidBefore -and $realDaemonAlive)
Write-Host "`n===== [GATE] 真实 daemon 存活守卫 =====" -ForegroundColor Cyan
Write-Host "  开工前 PID=$realDaemonPidBefore  收工时 PID=$realDaemonPidAfter  存活=$realDaemonAlive"
if ($daemonGuardOk) {
    Write-Host "===== [GATE] 真实 daemon 存活守卫 -> PASS =====" -ForegroundColor Green
    $results.Add([pscustomobject]@{ Gate = 'real daemon survival guard'; Status = 'PASS'; Seconds = 0 })
} else {
    Write-Host "===== [GATE] 真实 daemon 存活守卫 -> FAIL（门禁波及了真实运行态）=====" -ForegroundColor Red
    $results.Add([pscustomobject]@{ Gate = 'real daemon survival guard'; Status = 'FAIL(daemon)'; Seconds = 0 })
}

Write-Host "`n===== 门禁汇总 =====" -ForegroundColor Cyan
Write-Host "[gate] 隔离舞台：$stageRoot（测试与性能测量均在此运行）" -ForegroundColor Cyan
$results | Format-Table -AutoSize | Out-String | Write-Host
$slowest = @($results | Where-Object { $_.Status -ne 'SKIP' } | Sort-Object Seconds -Desc | Select-Object -First 5)
if ($slowest.Count -gt 0) {
    Write-Host "[gate] 本次最慢 5 项：" -ForegroundColor Cyan
    $slowest | Format-Table -AutoSize | Out-String | Write-Host
}
Write-Host "[gate] 耗时台账：$timingsPath（run=$runId）" -ForegroundColor Cyan
$failed = @($results | Where-Object { $_.Status -notin @('PASS', 'SKIP') })
if ($failed.Count -eq 0 -and -not $KeepStage) {
    Write-Host 'ALL GATES PASSED' -ForegroundColor Green
    Remove-Item $stageRoot -Recurse -Force -ErrorAction SilentlyContinue
    exit 0
}
if ($failed.Count -eq 0) {
    Write-Host 'ALL GATES PASSED' -ForegroundColor Green
    Write-Host "[gate] 按 -KeepStage 保留隔离舞台：$stageRoot" -ForegroundColor Yellow
    exit 0
}
Write-Host ("FAILED GATES: " + (($failed | ForEach-Object { $_.Gate }) -join '; ')) -ForegroundColor Red
Write-Host "[gate] 失败时保留隔离舞台以便取证：$stageRoot" -ForegroundColor Yellow
exit 1
