# Run only in a disposable Windows CI account. Never target a user's installation.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'This check is restricted to disposable GitHub-hosted runners.'
}
$installer = (Get-ChildItem "$PSScriptRoot/../artifacts/T3 Fleet_*-setup.exe" | Select-Object -First 1).FullName
$dir = Join-Path $env:LOCALAPPDATA 'T3 Fleet'
if (Test-Path -LiteralPath $dir) {throw 'Expected a clean account'}
$payload = @('t3fleet.exe','t3fleet-mcp.exe','skills/t3fleet/SKILL.md','skills/t3fleet/agents/openai.yaml','optional/dispatch.mjs','optional/watchdog.mjs')
function Invoke-InstallerStep([string]$Path) {
    $proc = Start-Process -FilePath $Path -ArgumentList '/S' -PassThru -Wait -WindowStyle Hidden
    if ($proc.ExitCode -ne 0){throw "Installer exited $($proc.ExitCode)"}
}
foreach ($stage in @('clean install','reinstall')){
    Invoke-InstallerStep $installer
    foreach ($file in $payload){
        if (!(Test-Path -LiteralPath (Join-Path $dir $file))){throw "$stage missing $file"}
    }
}
Invoke-InstallerStep "$dir/uninstall.exe"
# NSIS can finish removal in a temporary process after its launcher returns.
$timer = [Diagnostics.Stopwatch]::StartNew()
do {
    $remaining = @($payload | Where-Object { Test-Path -LiteralPath (Join-Path $dir $_) })
    if (!$remaining.Count) {break}
    if ($timer.Elapsed.TotalSeconds -ge 30) {
        throw "Uninstall left installed files after 30 seconds: $($remaining -join ', ')"
    }
    Start-Sleep -Milliseconds 250
} while ($true)
Write-Output "Verified T3 Fleet payload removal after $($timer.ElapsedMilliseconds) ms."
