$ErrorActionPreference = "Stop"
$fixtureShell = (Get-Command powershell.exe -CommandType Application).Source

# Load only Stop-Apps; setup and uninstall must never run during this check.
$testDir = Join-Path ([IO.Path]::GetTempPath()) ("hiyodyna-stop-apps-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $testDir | Out-Null
$fixturePath = Join-Path $testDir "window.ps1"
@'
param([string]$ReadyPath, [string]$ClosePath, [switch]$IgnoreClose)
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class ShutdownFixture {
    private delegate IntPtr WindowProcedure(IntPtr window, uint message, UIntPtr wParam, IntPtr lParam);
    private static readonly WindowProcedure Procedure = WindowProc;
    private static string closePath;
    private static bool ignoreClose;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct WindowClass {
        public uint style;
        public WindowProcedure procedure;
        public int classExtra, windowExtra;
        public IntPtr instance, icon, cursor, background;
        public string menuName, className;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Message {
        public IntPtr window;
        public uint message;
        public UIntPtr wParam;
        public IntPtr lParam;
        public uint time;
        public int x, y;
        public uint privateData;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr GetModuleHandleW(string module);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern ushort RegisterClassW(ref WindowClass windowClass);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr CreateWindowExW(uint extendedStyle, string className, string title,
        uint style, int x, int y, int width, int height, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr parameter);
    [DllImport("user32.dll")]
    private static extern IntPtr DefWindowProcW(IntPtr window, uint message, UIntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")]
    private static extern bool DestroyWindow(IntPtr window);
    [DllImport("user32.dll")]
    private static extern void PostQuitMessage(int exitCode);
    [DllImport("user32.dll")]
    private static extern int GetMessageW(out Message message, IntPtr window, uint first, uint last);
    [DllImport("user32.dll")]
    private static extern IntPtr DispatchMessageW(ref Message message);

    private static IntPtr WindowProc(IntPtr window, uint message, UIntPtr wParam, IntPtr lParam) {
        if (message == 0x0010) {
            File.WriteAllText(closePath, "WM_CLOSE");
            if (!ignoreClose) { DestroyWindow(window); }
            return IntPtr.Zero;
        }
        if (message == 0x0002) { PostQuitMessage(0); return IntPtr.Zero; }
        return DefWindowProcW(window, message, wParam, lParam);
    }

    public static void Run(string readyPath, string receiptPath, bool ignore) {
        closePath = receiptPath;
        ignoreClose = ignore;
        var windowClass = new WindowClass {
            procedure = Procedure, instance = GetModuleHandleW(null), className = "HiyoDynaShutdownFixture"
        };
        if (RegisterClassW(ref windowClass) == 0) { throw new InvalidOperationException("RegisterClassW failed"); }
        // A hidden WS_EX_TOOLWINDOW has no .NET main-window handle.
        var window = CreateWindowExW(0x00000080, windowClass.className, "Shutdown fixture", 0x80000000,
            0, 0, 20, 20, IntPtr.Zero, IntPtr.Zero, windowClass.instance, IntPtr.Zero);
        if (window == IntPtr.Zero) { throw new InvalidOperationException("CreateWindowExW failed"); }
        File.WriteAllText(readyPath, "ready");
        Message message;
        while (GetMessageW(out message, IntPtr.Zero, 0, 0) > 0) { DispatchMessageW(ref message); }
    }
}
"@
[ShutdownFixture]::Run($ReadyPath, $ClosePath, $IgnoreClose.IsPresent)
'@ | Set-Content -LiteralPath $fixturePath -Encoding UTF8

$fixtures = [Collections.Generic.List[Diagnostics.Process]]::new()
function Start-ShutdownFixture([string]$Label, [bool]$IgnoreClose) {
    $readyPath = Join-Path $testDir "$Label.ready"
    $closePath = Join-Path $testDir "$Label.close"
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$fixturePath`" -ReadyPath `"$readyPath`" -ClosePath `"$closePath`""
    if ($IgnoreClose) { $arguments += " -IgnoreClose" }
    $fixture = Start-Process -FilePath $fixtureShell -ArgumentList $arguments -PassThru -WindowStyle Hidden
    $fixtures.Add($fixture)
    $startup = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path -LiteralPath $readyPath)) {
        if ($fixture.HasExited) { throw "$Label fixture exited before creating its window" }
        if ($startup.Elapsed.TotalSeconds -ge 10) { throw "$Label fixture did not start" }
        Start-Sleep -Milliseconds 50
    }
    $fixture.Refresh()
    if ($fixture.MainWindowHandle -ne [IntPtr]::Zero) {
        throw "$Label fixture must have no .NET main window"
    }
    return $fixture
}

try {
    foreach ($scriptName in @("setup.ps1", "uninstall.ps1")) {
        $tokens = $null
        $parseErrors = $null
        $ast = [System.Management.Automation.Language.Parser]::ParseFile(
            (Join-Path $PSScriptRoot $scriptName), [ref]$tokens, [ref]$parseErrors)
        if ($parseErrors.Count -ne 0) { throw "$scriptName has syntax errors: $parseErrors" }
        $stopFunction = $ast.Find({
            param($node)
            $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq "Stop-Apps"
        }, $true)
        if (-not $stopFunction) { throw "$scriptName has no Stop-Apps function" }

        foreach ($scenario in @(
            @{ Name = 'graceful'; IgnoreClose = $false; Successor = $null },
            @{ Name = 'force'; IgnoreClose = $true; Successor = $null },
            @{ Name = 'successor'; IgnoreClose = $false; Successor = $false },
            @{ Name = 'successor-force'; IgnoreClose = $false; Successor = $true }
        )) {
            $label = "$scriptName-$($scenario.Name)"
            $closePath = Join-Path $testDir "$label.close"
            $fixtureProcess = Start-ShutdownFixture $label $scenario.IgnoreClose
            $successor = $null
            if ($null -ne $scenario.Successor) {
                $successor = Start-ShutdownFixture "$label-next" $scenario.Successor
            }

            $shutdown = [Diagnostics.Stopwatch]::StartNew()
            & {
                # Isolate process discovery; all window messages and process exits are real.
                function Get-Process {
                    param([string[]]$Name, [string]$ErrorAction)
                    if (@($Name | Where-Object { $_ -ine "HiyoDyna" }).Count -ne 0) {
                        throw "Unexpected process lookup: $Name"
                    }
                    $fixtureProcess.Refresh()
                    if (-not $fixtureProcess.HasExited) { $fixtureProcess }
                    elseif ($successor) {
                        # Simulate an updater replacement arriving after its parent exits.
                        # Both tool windows, their messages and process termination are real.
                        $successor.Refresh()
                        if (-not $successor.HasExited) { $successor }
                    }
                }
                . ([scriptblock]::Create($stopFunction.Extent.Text))
                Stop-Apps
            }
            if (-not (Test-Path -LiteralPath $closePath)) {
                throw "$label was terminated without receiving WM_CLOSE"
            }
            if (-not $fixtureProcess.WaitForExit(2000)) { throw "$label is still running" }
            if ($successor) {
                if (-not (Test-Path -LiteralPath (Join-Path $testDir "$label-next.close"))) {
                    throw "$label replacement never received WM_CLOSE"
                }
                if (-not $successor.WaitForExit(2000)) { throw "$label replacement is still running" }
            }
            if (($scenario.IgnoreClose -or $scenario.Successor -eq $true) -and $shutdown.Elapsed.TotalSeconds -lt 2.8) {
                throw "$label was forced before the graceful shutdown deadline"
            }
            if ($shutdown.Elapsed.TotalSeconds -gt 8) { throw "$label exceeded its shutdown deadline" }
            Write-Host "$label passed (WM_CLOSE received; exited in $([Math]::Round($shutdown.Elapsed.TotalSeconds, 2))s)"
        }
    }
} finally {
    foreach ($fixtureProcess in $fixtures) {
        if (-not $fixtureProcess.HasExited) { $fixtureProcess.Kill(); $fixtureProcess.WaitForExit() }
        $fixtureProcess.Dispose()
    }
    Remove-Item -LiteralPath $testDir -Recurse -Force
}
