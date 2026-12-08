param(
    [switch]$KeepSettings,
    [string]$InstallDir,
    [switch]$Force
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    $InstallDir = $PSScriptRoot
}
$InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\', '/')
$root = [IO.Path]::GetPathRoot($InstallDir).TrimEnd('\', '/')
if ([string]::IsNullOrWhiteSpace($InstallDir) -or $InstallDir -eq $root) {
    Write-Host "Refusing to remove '$InstallDir': it is not an installation directory."
    exit 1
}
if (-not $Force -and -not (Test-Path -LiteralPath (Join-Path $InstallDir "HiyoDyna.exe"))) {
    Write-Host "Refusing to remove $InstallDir because it does not contain HiyoDyna.exe."
    Write-Host "Pass -InstallDir <path> to choose the installation or -Force to remove it anyway."
    exit 1
}
$DataDir = Join-Path $env:LOCALAPPDATA "HiyoDyna"
$SettingsDir = Join-Path $env:APPDATA "HiyoDyna"
$StartupDir = [Environment]::GetFolderPath("Startup")
$LegacyShortcut = if ([string]::IsNullOrWhiteSpace($StartupDir)) { $null } else { Join-Path $StartupDir "HiyoDyna updater.lnk" }
$LegacyPid = Join-Path $DataDir "watch-update.pid"
$LegacyWatcher = Join-Path $InstallDir "watch-update.ps1"

function Stop-LegacyWatcher {
    if (Test-Path -LiteralPath $LegacyPid) {
        $watcherPid = 0
        $rawPid = Get-Content -LiteralPath $LegacyPid -Raw -ErrorAction SilentlyContinue
        if (-not [string]::IsNullOrWhiteSpace($rawPid)) {
            [void][int]::TryParse($rawPid.Trim(), [ref]$watcherPid)
        }
        if ($watcherPid -gt 0) {
            $process = Get-CimInstance Win32_Process -Filter "ProcessId = $watcherPid" -ErrorAction SilentlyContinue
            if ($process -and $process.CommandLine -and
                $process.CommandLine.IndexOf("watch-update.ps1", [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
                Stop-Process -Id $watcherPid -Force -ErrorAction SilentlyContinue
            }
        }
        Remove-Item -LiteralPath $LegacyPid -Force -ErrorAction SilentlyContinue
    }
    Get-CimInstance Win32_Process -Filter "Name = 'powershell.exe'" -ErrorAction SilentlyContinue |
        Where-Object {
            $_.CommandLine -and
            $_.CommandLine.IndexOf($LegacyWatcher, [System.StringComparison]::OrdinalIgnoreCase) -ge 0
        } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

function Remove-LegacyWatcher {
    if ($LegacyShortcut) {
        Remove-Item -LiteralPath $LegacyShortcut -Force -ErrorAction SilentlyContinue
    }
    foreach ($name in @("watch-update.ps1", "watch-update.vbs", "update-state.json")) {
        Remove-Item -LiteralPath (Join-Path $InstallDir $name) -Force -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath (Join-Path $DataDir "pause") -Force -ErrorAction SilentlyContinue
}

function Stop-Apps {
    $processes = @(Get-Process -Name "HiyoDyna" -ErrorAction SilentlyContinue)
    if ($processes.Count -eq 0) {
        return
    }
    if (-not ("HiyoDyna.UninstallAppShutdown" -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace HiyoDyna {
    public static class UninstallAppShutdown {
        private delegate bool WindowCallback(IntPtr window, IntPtr parameter);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool EnumWindows(WindowCallback callback, IntPtr parameter);

        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern int GetClassNameW(IntPtr window, StringBuilder name, int length);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool PostMessageW(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);

        public static void RequestClose(int processId) {
            EnumWindows(delegate(IntPtr window, IntPtr parameter) {
                uint ownerId;
                GetWindowThreadProcessId(window, out ownerId);
                if (ownerId == (uint)processId) {
                    var className = new StringBuilder(256);
                    // Closing a debug build's console can terminate it before UI cleanup.
                    if (GetClassNameW(window, className, className.Capacity) > 0 &&
                        className.ToString() != "ConsoleWindowClass") {
                        PostMessageW(window, 0x0010, IntPtr.Zero, IntPtr.Zero); // WM_CLOSE
                    }
                }
                return true;
            }, IntPtr.Zero);
        }
    }
}
'@
    }
    # EnumWindows includes tool windows that .NET's MainWindowHandle skips.
    foreach ($process in $processes) {
        if (-not $process.HasExited) {
            [HiyoDyna.UninstallAppShutdown]::RequestClose($process.Id)
        }
    }
    $shutdown = [Diagnostics.Stopwatch]::StartNew()
    while ($shutdown.Elapsed.TotalSeconds -lt 3) {
        $remaining = @(Get-Process -Name "HiyoDyna" -ErrorAction SilentlyContinue)
        if ($remaining.Count -eq 0) {
            return
        }
        # An update helper may launch a replacement, or create its window later.
        foreach ($process in $remaining) {
            if (-not $process.HasExited) {
                [HiyoDyna.UninstallAppShutdown]::RequestClose($process.Id)
            }
        }
        Start-Sleep -Milliseconds 200
    }
    Get-Process -Name "HiyoDyna" -ErrorAction SilentlyContinue |
        Where-Object { -not $_.HasExited } |
        Stop-Process -Force -ErrorAction SilentlyContinue
}

Stop-LegacyWatcher
Stop-Apps
Remove-LegacyWatcher

$desktop = [Environment]::GetFolderPath("Desktop")
if (-not [string]::IsNullOrWhiteSpace($desktop)) {
    Remove-Item -LiteralPath (Join-Path $desktop "HiyoDyna.lnk") -Force -ErrorAction SilentlyContinue
}
$programs = [Environment]::GetFolderPath("Programs")
if (-not [string]::IsNullOrWhiteSpace($programs)) {
    Remove-Item -LiteralPath (Join-Path $programs "HiyoDyna") -Recurse -Force -ErrorAction SilentlyContinue
}

Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" `
    -Name "HiyoDyna" -ErrorAction SilentlyContinue
Remove-Item -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\HiyoDyna" `
    -Recurse -Force -ErrorAction SilentlyContinue

Set-Location $env:TEMP
for ($attempt = 1; $attempt -le 10; $attempt++) {
    try {
        Remove-Item -LiteralPath $InstallDir -Recurse -Force -ErrorAction Stop
        break
    } catch {
        Start-Sleep -Milliseconds 300
    }
}

if (Test-Path -LiteralPath $InstallDir) {
    Write-Host "HiyoDyna could not remove $InstallDir"
    exit 1
}

Remove-Item -LiteralPath (Join-Path $DataDir "update-state.ini") -Force -ErrorAction SilentlyContinue
if (-not $KeepSettings) {
    Remove-Item -LiteralPath $SettingsDir -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $DataDir -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "HiyoDyna was uninstalled."
if ($KeepSettings) {
    Write-Host "Settings and fonts were kept in $SettingsDir and $DataDir."
}
