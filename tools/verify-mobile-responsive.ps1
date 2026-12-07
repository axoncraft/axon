# 移动端 11 视口 Chromium CDP 响应式巡检的 Windows 入口。

$ErrorActionPreference = 'Stop'

$python = $null
foreach ($candidate in @('python', 'py')) {
    $command = Get-Command $candidate -ErrorAction SilentlyContinue
    if ($null -eq $command) { continue }
    & $command.Source -c 'import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)' 2>$null
    if ($LASTEXITCODE -eq 0) {
        $python = $command.Source
        break
    }
}

if ($null -eq $python) {
    Write-Error 'Python 3 is required to run verify-mobile-responsive.py.'
    exit 1
}

& $python -X utf8 (Join-Path $PSScriptRoot 'verify-mobile-responsive.py') @args
exit $LASTEXITCODE
