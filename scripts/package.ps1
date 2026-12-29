[CmdletBinding()]
param([switch]$SkipNpmInstall)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
Set-Location -LiteralPath $root
function Assert-BuildExit {
    if ($LASTEXITCODE -ne 0) {throw "Build command failed with exit code $LASTEXITCODE"}
}
$metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
Assert-BuildExit
$target = $metadata.target_directory
cargo build -p t3fleet-mcp --release --locked
Assert-BuildExit
$resources = Join-Path $root 'apps/desktop/resources'
New-Item -ItemType Directory -Force -Path "$resources/skills" | Out-Null
Copy-Item -LiteralPath "$target/release/t3fleet-mcp.exe" -Destination $resources -Force
Copy-Item -LiteralPath "$root/skills/t3fleet" -Destination "$resources/skills/" -Recurse -Force
Copy-Item -LiteralPath "$root/optional" -Destination "$resources/" -Recurse -Force
Set-Location -LiteralPath "$root/apps/desktop"
if (!$SkipNpmInstall) {
    npm ci --no-fund --no-audit
    Assert-BuildExit
}
npm run tauri -- build --ci --bundles nsis
Assert-BuildExit
Set-Location -LiteralPath $root
$artifacts = Join-Path $root artifacts
New-Item -ItemType Directory -Force -Path $artifacts | Out-Null
$installer = Get-ChildItem -Path "$target/release/bundle/nsis/T3 Fleet_*-setup.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (!$installer) {throw "NSIS installer missing"}
foreach ($path in @($installer.FullName,"$target/release/t3fleet.exe","$target/release/t3fleet-mcp.exe")){
    Copy-Item -LiteralPath $path -Destination $artifacts -Force
}
Get-Item -LiteralPath "$artifacts/$($installer.Name)","$artifacts/t3fleet.exe","$artifacts/t3fleet-mcp.exe" | Get-FileHash -Algorithm SHA256 | ForEach-Object {
    "$($_.Hash.ToLower())  $(Split-Path $_.Path -Leaf)"
} | Set-Content "$artifacts/SHA256SUMS" -Encoding ascii
Get-ChildItem $artifacts
