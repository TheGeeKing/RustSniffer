# Compares scan time and memory with other disk space programs, on the same folder.
#
#   pwsh scripts/compare.ps1 C:\Windows -WinDirStat path\WinDirStat.exe -SpaceSniffer path\SpaceSniffer.exe
#
# Runs copies in a temporary folder and ends them without saving, so your settings
# are left alone. Do not use the computer meanwhile. Every program runs in a window
# of the same size, one at a time, with the rights of the shell this is started from.
# As administrator, WinDirStat scans whole NTFS drives in a faster way.
#
# The end of a scan is seen from outside, the same way for all: the last moment the
# program was still making many file system calls. It is ready when it no longer uses
# the processor either, and memory is read a few seconds after that. Compare private
# memory: WinDirStat hands its working set back to Windows after a scan, which makes
# that number small without freeing anything.
param(
    [Parameter(Mandatory)][string]$Folder,
    [string]$WinDirStat,
    [string]$SpaceSniffer,
    [int]$Runs = 3,
    # Stop waiting for a program after this many seconds.
    [int]$Limit = 120,
    # Seconds without work that mean the scan is over.
    [double]$Quiet = 4,
    # Also write all samples to this folder.
    [string]$Samples
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
# Every program starts in a folder of its own.
$Folder = (Resolve-Path -LiteralPath $Folder).ProviderPath
$work = Join-Path ([IO.Path]::GetTempPath()) "rustsniffer-compare-$PID"

Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Probe {
  [StructLayout(LayoutKind.Sequential)] public struct Io { public ulong Reads, Writes, Others, ReadBytes, WriteBytes, OtherBytes; }
  [DllImport("kernel32.dll")] static extern bool GetProcessIoCounters(IntPtr process, out Io io);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr window, int x, int y, int w, int h, bool paint);
  public static Io Get(IntPtr process) { Io io; GetProcessIoCounters(process, out io); return io; }
}
'@

function Measure-Program($name, $exe, $run) {
    # Other programs slow a scan down, so their load is part of the result.
    $load = (Get-CimInstance Win32_Processor | Measure-Object LoadPercentage -Average).Average
    $clock = [Diagnostics.Stopwatch]::StartNew()
    # Quotes only where needed: the backslash of "C:\" would escape the last one.
    $argument = $Folder -match ' ' ? "`"$Folder`"" : $Folder
    # WinDirStat only knows the bare folder. SpaceSniffer needs the command before it.
    if ($name -ne 'WinDirStat') { $argument = "scan $argument" }
    $process = Start-Process $exe $argument -WorkingDirectory (Split-Path $exe) -PassThru
    try {
        $handle = $process.Handle
        $list = [Collections.Generic.List[object]]::new()
        $sized = $false; $last = 0.0; $before = 0; $readBefore = 0.0; $busy = 0.0; $cpu = 0.0; $since = 0.0
        while ($true) {
            Start-Sleep -Milliseconds 50
            $process.Refresh()
            if ($process.HasExited) { throw "$name stopped with code $($process.ExitCode)" }
            $now = $clock.Elapsed.TotalSeconds
            if (-not $sized -and $process.MainWindowHandle -ne 0) {
                $sized = [Probe]::MoveWindow($process.MainWindowHandle, 50, 50, 1600, 900, $true)
            }
            $io = [Probe]::Get($handle)
            $calls = $io.Reads + $io.Others; $read = $io.ReadBytes / 1MB
            $used = $process.TotalProcessorTime.TotalSeconds
            # Following live changes takes a few calls and a tenth of a core, a scan far more.
            $time = $now - $since
            if ($time -ge 0.25) {
                # As administrator, WinDirStat reads the file table of the drive in a few big pieces.
                if (($calls - $before) / $time -gt 2000 -or ($read - $readBefore) / $time -gt 20) { $last = $now }
                if (($used - $cpu) / $time -gt 0.4) { $busy = $now }
                $since = $now; $before = $calls; $readBefore = $read; $cpu = $used
            }
            $list.Add([pscustomobject]@{
                Seconds = [math]::Round($now, 3); Calls = $calls; ReadMB = $read
                Cpu = $used
                PrivateMB = $process.PrivateMemorySize64 / 1MB; WorkingMB = $process.WorkingSet64 / 1MB
            })
            if ($now - [math]::Max($last, $busy) -gt $Quiet -and $now -gt $Quiet + 2) { break }
            if ($now -gt $Limit) { Write-Warning "$name, run ${run}: still busy after $Limit seconds, left out"; return }
        }
        if ($Samples) { $list | Export-Csv (Join-Path $Samples "$name-$run.csv") }
        [pscustomobject]@{
            Program = $name; Run = $run; LoadBefore = $load; Seconds = [math]::Round($last, 2); ReadySeconds = [math]::Round($busy, 2)
            CpuSeconds = [math]::Round($list[-1].Cpu, 1); Calls = $calls; ReadMB = [math]::Round($read)
            PrivateMB = [math]::Round($list[-1].PrivateMB); WorkingMB = [math]::Round($list[-1].WorkingMB)
            PeakPrivateMB = [math]::Round($process.PeakPagedMemorySize64 / 1MB)
            PeakWorkingMB = [math]::Round($process.PeakWorkingSet64 / 1MB)
        }
    } finally {
        if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
    }
}

New-Item -ItemType Directory -Force $work | Out-Null
if ($Samples) { New-Item -ItemType Directory -Force $Samples | Out-Null }
try {
    $target = (cargo metadata --format-version 1 --no-deps --manifest-path "$repo\Cargo.toml" | ConvertFrom-Json).target_directory
    $programs = [ordered]@{}
    foreach ($view in 'Boxes', 'Tree') {
        $own = New-Item -ItemType Directory "$work\$view"
        Copy-Item "$target\release\rustsniffer.exe" $own
        "view = `"$view`"", 'updates = "Off"' | Set-Content "$own\rustsniffer.toml"
        $programs["RustSniffer ($view)"] = "$own\rustsniffer.exe"
    }
    foreach ($other in @{ Name = 'WinDirStat'; Exe = $WinDirStat }, @{ Name = 'SpaceSniffer'; Exe = $SpaceSniffer }) {
        if (-not $other.Exe) { continue }
        $own = New-Item -ItemType Directory "$work\$($other.Name)"
        Copy-Item $other.Exe $own
        # With this file, WinDirStat keeps its settings beside it. It would wait for an
        # answer on administrator rights before it scans.
        if ($other.Name -eq 'WinDirStat') {
            '[Options]', 'ShowElevationPrompt=0' | Set-Content "$own\WinDirStat.ini" -Encoding unicode
        }
        $programs[$other.Name] = Join-Path $own (Split-Path $other.Exe -Leaf)
    }
    # A scan that does not count fills the disk cache, so that no program gains from its place.
    [void](Measure-Program 'RustSniffer (Boxes)' $programs['RustSniffer (Boxes)'] 0)
    $results = foreach ($run in 1..$Runs) {
        foreach ($name in $programs.Keys) { Measure-Program $name $programs[$name] $run }
    }
    # A program that waits at a question looks fast and small. Every scan opens and
    # lists each folder, so the number of calls gives it away.
    $most = ($results.Calls | Measure-Object -Maximum).Maximum
    foreach ($idle in $results | Where-Object { $_.Calls -lt $most / 10 -and $_.ReadMB -lt 100 }) {
        Write-Warning "$($idle.Program), run $($idle.Run): only $($idle.Calls) calls, it may not have scanned"
    }
    $results | Format-Table | Out-String -Width 200
    function Get-Median($values) { @($values | Sort-Object)[[math]::Floor(@($values).Count / 2)] }
    $results | Group-Object Program | ForEach-Object {
        $row = [ordered]@{ Program = $_.Name }
        foreach ($field in 'Seconds', 'ReadySeconds', 'CpuSeconds', 'PrivateMB', 'PeakPrivateMB', 'WorkingMB', 'PeakWorkingMB') {
            $row[$field] = Get-Median $_.Group.$field
        }
        [pscustomobject]$row
    } | Format-Table | Out-String -Width 200
} finally {
    Remove-Item -Recurse -Force $work
}
