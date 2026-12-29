# Run only in a disposable Windows CI account. Never target a user's installation.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'This check is restricted to disposable GitHub-hosted runners.'
}
$installer = (Get-ChildItem "$PSScriptRoot/../artifacts/T3 Fleet_*-setup.exe" | Select-Object -First 1).FullName
$dir = Join-Path $env:LOCALAPPDATA 'T3 Fleet'
if (Test-Path -LiteralPath $dir) {throw 'Expected a clean account'}
function Invoke-InstallerStep([string]$Path) {
    $proc = Start-Process -FilePath $Path -ArgumentList '/S' -PassThru -Wait -WindowStyle Hidden
    if ($proc.ExitCode -ne 0){throw "Installer exited $($proc.ExitCode)"}
}
foreach ($stage in @('clean install','reinstall')){
    Invoke-InstallerStep $installer
    foreach ($file in @('t3fleet.exe','t3fleet-mcp.exe','skills/t3fleet/SKILL.md','optional/dispatch.mjs')){
        if (!(Test-Path -LiteralPath (Join-Path $dir $file))){throw "$stage missing $file"}
    }
}
Invoke-InstallerStep "$dir/uninstall.exe"
if (Test-Path -LiteralPath "$dir/t3fleet.exe"){throw 'Uninstall left the coordinator installed'}
