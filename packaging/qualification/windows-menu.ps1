# Run in Windows PowerShell on an interactive desktop. Uses an isolated profile.
param([Parameter(Mandatory = $true)][string] $Executable)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class SonafolioMenuProbe {
    [DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, int msg, IntPtr wp, IntPtr lp);
}
'@

function Find-SonafolioControl([string] $Name) {
    $query = New-Object Windows.Automation.PropertyCondition(
        [Windows.Automation.AutomationElement]::NameProperty, $Name)
    $root.FindFirst([Windows.Automation.TreeScope]::Descendants, $query)
}

function Send-SonafolioKey([int] $Message, [int] $Key, [int] $Data = 0) {
    if (-not [SonafolioMenuProbe]::PostMessage($window, $Message, [IntPtr]$Key, [IntPtr]$Data)) {
        throw 'Failed to send a key to the test window.'
    }
}

$start = New-Object Diagnostics.ProcessStartInfo
$start.FileName = (Resolve-Path -LiteralPath $Executable).Path
$start.WorkingDirectory = Split-Path -Parent $start.FileName
$start.UseShellExecute = $false
$isolated = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
$profileDir = Join-Path $isolated 'SonafolioPreview'
$app = $null
try {
    New-Item -ItemType Directory -Path $profileDir -Force | Out-Null
    foreach ($key in 'LOCALAPPDATA', 'APPDATA', 'USERPROFILE') {
        $start.EnvironmentVariables[$key] = $isolated
    }
    $settings = '{"runtimeUpdates":{"setupPaused":true},"assistantEnabled":false,"appearance":{"language":"english"}}'
    [IO.File]::WriteAllText((Join-Path $profileDir 'settings.json'), $settings)
    $app = [Diagnostics.Process]::Start($start)
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    do {
        Start-Sleep -Milliseconds 200
        $app.Refresh()
        if ($app.HasExited) { throw 'Menu test exited during startup.' }
        $window = $app.MainWindowHandle
        if ($window -ne [IntPtr]::Zero) {
            $root = [Windows.Automation.AutomationElement]::FromHandle($window)
            $button = Find-SonafolioControl 'Application menu'
            if ($button) { break }
        }
        if ([DateTime]::UtcNow -gt $deadline) { throw 'Application menu button missing.' }
    } while ($true)
    if ([SonafolioMenuProbe]::GetMenu($window) -ne [IntPtr]::Zero) { throw 'Unexpected menu strip.' }

    foreach ($viaButton in $true, $false) {
        if ($viaButton) {
            $button.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
        } else {
            Send-SonafolioKey 0x100 0x79 0x440001 # F10
            Send-SonafolioKey 0x101 0x79 0x440001
        }
        # Keep the popup open while GPUI processes its background timers.
        Start-Sleep -Milliseconds 1200
        if ($app.HasExited) { throw 'Application exited with the menu open.' }
        if ($viaButton) {
            Send-SonafolioKey 0x102 86 # View
            Start-Sleep -Milliseconds 200
            Send-SonafolioKey 0x102 65 # Agenda
            $expected = 'Use a calendar link'
        } else {
            Send-SonafolioKey 0x102 70 # File
            Start-Sleep -Milliseconds 200
            Send-SonafolioKey 0x102 83 # Settings
            $expected = 'General'
        }
        $deadline = [DateTime]::UtcNow.AddSeconds(6)
        while (-not (Find-SonafolioControl $expected)) {
            if ($app.HasExited -or [DateTime]::UtcNow -gt $deadline) {
                throw "Menu did not navigate to the page containing '$expected'."
            }
            Start-Sleep -Milliseconds 200
        }
    }
    Write-Output 'Windows menu passed by button and F10.'
} finally {
    if ($app -and -not $app.HasExited) {
        $app.Kill()
        $app.WaitForExit()
    }
    if (Test-Path -LiteralPath $isolated) { Remove-Item -LiteralPath $isolated -Recurse -Force }
}
