param(
    [Parameter(Mandatory = $true)] [string] $Installer,
    [Parameter(Mandatory = $true)] [string] $ReleaseDirectory,
    [switch] $SmokeLaunch
)

$ErrorActionPreference = 'Stop'
$root = Join-Path $env:LOCALAPPDATA 'SonafolioDesktop'
if (Test-Path -LiteralPath $root) {
    throw 'Run this installer smoke test on a clean Windows runner.'
}
$log = Join-Path $env:RUNNER_TEMP 'sonafolio-setup-smoke.log'
$process = Start-Process -FilePath (Resolve-Path -LiteralPath $Installer).Path -Wait -PassThru `
    -ArgumentList @('--silent', '--log', ('"{0}"' -f $log))
if ($process.ExitCode -ne 0) {
    if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 100 }
    throw "Sonafolio Setup exited with $($process.ExitCode)."
}

$current = Join-Path $root 'current'
foreach ($name in @('sonafolio-desktop.exe')) {
    $expected = (Get-FileHash -LiteralPath (Join-Path $ReleaseDirectory $name) -Algorithm SHA256).Hash
    $installed = (Get-FileHash -LiteralPath (Join-Path $current $name) -Algorithm SHA256).Hash
    if ($expected -ne $installed) { throw "Installed $name differs from the release build." }
}
if (Test-Path -LiteralPath (Join-Path $current 'sonafolio-speaker-helper.exe')) {
    throw 'The speaker inference helper must be provisioned separately.'
}
foreach ($name in @('browser','runtimes','models','sonafolio-browser-host.exe','sonafolio-mcp.exe','sonafolio-claude.mcpb')) {
    if (Test-Path -LiteralPath (Join-Path $current $name)) { throw "Unexpected optional component: $name" }
}
& python (Join-Path $PSScriptRoot '..\release\verify_mcp.py') (Join-Path $current 'sonafolio-desktop.exe')
if ($LASTEXITCODE -ne 0) { throw 'Installed MCP handshake failed.' }
$checker = Join-Path $PSScriptRoot '..\release\chrome_store.py'
& python $checker check-host (Join-Path $current 'sonafolio-desktop.exe')
if ($LASTEXITCODE -ne 0) { throw 'Installed Chrome host validation failed.' }
if ($env:SONAFOLIO_VERIFY_GOOGLE_OAUTH -eq 'true') {
    $probe = Start-Process -FilePath (Join-Path $current 'sonafolio-desktop.exe') `
        -ArgumentList '--verify-google-oauth' -Wait -PassThru
    if ($probe.ExitCode -ne 0) { throw 'Installed Google OAuth client validation failed.' }
}
if ($SmokeLaunch) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class SonafolioMenuCheck {
    [DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr window);
}
'@
    $app = Start-Process -FilePath (Join-Path $current 'sonafolio-desktop.exe') -PassThru
    try {
        if ($app.WaitForExit(5000)) { throw "Installed Sonafolio exited during startup with $($app.ExitCode)." }
        # GPUI DirectComposition can leave an attached Win32 menu strip blank.
        # Windows uses a native popup from the application menu button instead.
        $app.Refresh()
        if ($app.MainWindowHandle -eq [IntPtr]::Zero) {
            throw 'The main window did not appear.'
        }
        if ([SonafolioMenuCheck]::GetMenu($app.MainWindowHandle) -ne [IntPtr]::Zero) {
            throw 'Unexpected permanent menu strip on Windows.'
        }
    } finally {
        if (-not $app.HasExited) { Stop-Process -Id $app.Id -ErrorAction SilentlyContinue }
    }
}
Write-Output 'Windows Setup installed the verified desktop and companion binaries.'
