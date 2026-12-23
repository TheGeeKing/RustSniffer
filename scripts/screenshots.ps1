# Takes the pictures of the README, in docs. Shows a made-up drive, never real files.
#
#   pwsh scripts/screenshots.ps1
#
# Works in a temporary folder with settings of its own. Other open copies of the
# program and your settings are left alone.
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$docs = Join-Path $repo 'docs'
$work = Join-Path ([IO.Path]::GetTempPath()) "rustsniffer-screenshots-$PID"

# Name of the picture, and the settings for it.
$shots = [ordered]@{
    'boxes'        = 'view = "Boxes"', 'style = "Classes"'
    'tree-beside'  = 'view = "Tree"', 'panes = "Beside"'
    'tree-classic' = 'view = "Tree"', 'panes = "Classic"'
    'tree-sidebar' = 'view = "Tree"', 'panes = "Sidebar"'
}

Add-Type -AssemblyName System.Drawing, UIAutomationClient, UIAutomationTypes
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Native {
  public struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr window, int name, out Rect value, int size);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
}
'@
[void][Native]::SetThreadDpiAwarenessContext([IntPtr]-4)

function Find-Window($process) {
    $type = [Windows.Automation.AutomationElement]
    $own = [Windows.Automation.PropertyCondition]::new($type::ProcessIdProperty, $process.Id)
    foreach ($try in 1..100) {
        if ($process.HasExited) { throw "The program stopped with code $($process.ExitCode)" }
        $window = $type::RootElement.FindAll('Children', $own) |
            Where-Object { $_.Current.Name -eq 'RustSniffer' } | Select-Object -First 1
        if ($window) { return [IntPtr]$window.Current.NativeWindowHandle }
        Start-Sleep -Milliseconds 100
    }
    throw 'No window appeared'
}

function Save-Picture($window, $path) {
    # The window has invisible borders for resizing, which are cut off.
    $outer = [Native+Rect]::new(); $seen = [Native+Rect]::new()
    [void][Native]::GetWindowRect($window, [ref]$outer)
    [void][Native]::DwmGetWindowAttribute($window, 9, [ref]$seen, 16)
    $full = [Drawing.Bitmap]::new($outer.Right - $outer.Left, $outer.Bottom - $outer.Top)
    $graphics = [Drawing.Graphics]::FromImage($full)
    $dc = $graphics.GetHdc()
    [void][Native]::PrintWindow($window, $dc, 2)
    $graphics.ReleaseHdc($dc); $graphics.Dispose()
    $part = [Drawing.Rectangle]::new($seen.Left - $outer.Left, $seen.Top - $outer.Top,
        $seen.Right - $seen.Left, $seen.Bottom - $seen.Top)
    $picture = $full.Clone($part, $full.PixelFormat)
    $picture.Save($path); $picture.Dispose(); $full.Dispose()
}

New-Item -ItemType Directory -Force $work, $docs | Out-Null
try {
    Push-Location $repo
    # Building this example leaves a running copy of the program alone.
    cargo build --release --example mock
    if ($LASTEXITCODE) { throw 'The build failed' }
    $built = cargo build --release --bin rustsniffer --message-format json 2>$null |
        ConvertFrom-Json | Where-Object { $_.executable } | Select-Object -Last 1
    if (-not $built) { throw 'Close RustSniffer first, so that it can be built' }
    Copy-Item $built.executable $work
    cargo run --release --quiet --example mock -- "$work\Mock drive.rsnif"
    if ($LASTEXITCODE) { throw 'The mock drive was not written' }
    foreach ($name in $shots.Keys) {
        $shots[$name] + 'show_free = true' | Set-Content "$work\rustsniffer.toml"
        # The pictures show this path. A relative one keeps your user name out of them.
        $process = Start-Process "$work\rustsniffer.exe" 'load "Mock drive.rsnif"' -WorkingDirectory $work -PassThru
        try {
            $window = Find-Window $process
            Start-Sleep 3
            Save-Picture $window "$docs\$name.png"
            "docs\$name.png"
        } finally {
            if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
        }
    }
} finally {
    Pop-Location
    Remove-Item -Recurse -Force $work
}
