# SPDX-License-Identifier: MIT
# Rewritten from iannitram/ACNH-Universal tools/record_run.ps1 at b7cc8f74405e32454a227ebd36d80239091b688a
# (MIT, Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp), Copyright (c) 2026 ACNHRecomp
# contributors): its ffmpeg capture, client-area and frame-sampling steps. It no longer starts the
# game, and its two detectors tuned to one game are replaced by frames.py stats.
#
# Record the window of a game that is already running, then cut the video into frames and check
# them (Windows only; docs/play-tests.md).
#
#   tools\playtest\record_window.ps1 -Process <process name> -Out runs\rec-1 -Seconds 120
#   tools\playtest\record_window.ps1 -Id <process id> -Out runs\rec-1
#   tools\playtest\record_window.ps1 -Class <window class> -Out runs\rec-1 -Height 540
#
# Capture: ffmpeg's gfxcapture source (Windows.Graphics.Capture, needs ffmpeg 8 or newer) records
# the window itself, so other windows on top do not matter. Without it the script falls back to
# gdigrab of the window's client area on the desktop, with the window brought to the front
# (gdigrab's title= input gives white frames for a Vulkan window, so it is not used). -Capture
# desktop picks gdigrab on purpose. The video is scaled to -Height rows (default 1080, the computer
# target; 720 for a phone or foldable build, 540 for small files), the width following the
# window's aspect, x264 ultrafast.
#
# It stops after -Seconds, when the game exits, or on Ctrl+C, and always closes the video with
# 'q'. Then: a frame every 0.5 s (frames\NNNNN.png; frame n is at (n-1)/2 s of video), frames.py
# stats on each (stats.txt), the frames that are mostly near-black or show magenta (flagged.txt),
# and one contact sheet per -SheetEvery frames. Needs ffmpeg on PATH (or -Ffmpeg) and, for the
# analysis, Python with Pillow (-Python).
[CmdletBinding(DefaultParameterSetName = "Process")]
param(
    [Parameter(Mandatory, ParameterSetName = "Process")][string]$Process,
    [Parameter(Mandatory, ParameterSetName = "Id")][int]$Id,
    [Parameter(Mandatory, ParameterSetName = "Class")][string]$Class,
    [Parameter(Mandatory)][string]$Out,
    [int]$Seconds = 60,
    [int]$Framerate = 30,
    [int]$Height = 1080,
    [ValidateSet("window", "desktop")][string]$Capture = "window",
    [string]$Ffmpeg = "",
    [string]$Python = "python",
    [int]$SheetEvery = 60,
    [double]$BlackShare = 0.9,           # flag a frame this share near-black or more
    [double]$MagentaShare = 0.01,        # flag a frame this share magenta or more
    [switch]$NoAnalysis
)
$ErrorActionPreference = "Stop"
$frames = Join-Path $PSScriptRoot "frames.py"
if (-not $Ffmpeg) { $Ffmpeg = (Get-Command ffmpeg -ErrorAction SilentlyContinue).Source }
if (-not $Ffmpeg) { Write-Error "ffmpeg not found: put it on PATH or pass -Ffmpeg"; exit 2 }
$version = (& $Ffmpeg -hide_banner -version | Select-Object -First 1)
if ($Capture -eq "window" -and -not (& $Ffmpeg -hide_banner -filters | Select-String '\bgfxcapture\b')) {
    Write-Warning "this ffmpeg has no gfxcapture (needs ffmpeg 8 or newer): recording the desktop area instead"
    $Capture = "desktop"
}

Add-Type @"
using System; using System.Runtime.InteropServices;
public static class PlaytestRecord {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct PT { public int X, Y; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref PT p);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
}
"@

# The game: already running, never started here.
switch ($PSCmdlet.ParameterSetName) {
    "Class" {
        $hwnd = [PlaytestRecord]::FindWindow($Class, $null)
        if ($hwnd -eq [IntPtr]::Zero) { Write-Error "no window of class '$Class'"; exit 1 }
        $owner = 0; [PlaytestRecord]::GetWindowThreadProcessId($hwnd, [ref]$owner) | Out-Null
        $game = Get-Process -Id $owner
    }
    "Id" { $game = Get-Process -Id $Id; $hwnd = $game.MainWindowHandle }
    default {
        $game = Get-Process -Name $Process -ErrorAction SilentlyContinue |
            Where-Object { $_.MainWindowHandle -ne [IntPtr]::Zero } | Select-Object -First 1
        if (-not $game) { Write-Error "no running '$Process' with a window"; exit 1 }
        $hwnd = $game.MainWindowHandle
    }
}
if ($hwnd -eq [IntPtr]::Zero) { Write-Error "the process has no window"; exit 1 }
$title = $game.MainWindowTitle

$dir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
New-Item -ItemType Directory -Force $dir | Out-Null
$video = Join-Path $dir "video.mp4"
$scale = "scale=-2:$Height"
$enc = "-c:v libx264 -preset ultrafast -crf 30 -pix_fmt yuv420p `"$video`""
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $Ffmpeg
if ($Capture -eq "desktop") {
    # The window's client area on the screen: its own width and height, rounded down to even.
    [PlaytestRecord]::SetForegroundWindow($hwnd) | Out-Null
    Start-Sleep -Milliseconds 500
    $rc = New-Object PlaytestRecord+RECT; [PlaytestRecord]::GetClientRect($hwnd, [ref]$rc) | Out-Null
    $pt = New-Object PlaytestRecord+PT; [PlaytestRecord]::ClientToScreen($hwnd, [ref]$pt) | Out-Null
    $w = $rc.R - $rc.L; $w -= $w % 2
    $h = $rc.B - $rc.T; $h -= $h % 2
    if ($w -le 0 -or $h -le 0) { Write-Error "the window has no client area (minimised?)"; exit 1 }
    $psi.Arguments = "-hide_banner -loglevel error -nostats -y -f gdigrab -framerate $Framerate -draw_mouse 0 " +
        "-offset_x $($pt.X) -offset_y $($pt.Y) -video_size ${w}x${h} -i desktop -vf $scale $enc"
} else {
    $psi.Arguments = "-hide_banner -loglevel error -nostats -y -f lavfi " +
        "-i `"gfxcapture=hwnd=$($hwnd.ToInt64()):max_framerate=$($Framerate):capture_cursor=0`" " +
        "-vf `"hwdownload,format=bgra,fps=$Framerate,$scale`" $enc"
}
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.CreateNoWindow = $true
$ff = [System.Diagnostics.Process]::Start($psi)
$started = Get-Date
Write-Host ("recording '{0}' (pid {1}, {2}) for up to {3} s; Ctrl+C stops early" -f $title, $game.Id, $Capture, $Seconds)
try {
    while (-not $ff.HasExited -and -not $game.HasExited -and ((Get-Date) - $started).TotalSeconds -lt $Seconds) {
        Start-Sleep -Milliseconds 250
    }
} finally {
    # 'q' lets ffmpeg close the mp4 properly, also after Ctrl+C.
    if (-not $ff.HasExited) {
        try { $ff.StandardInput.Write("q"); $ff.StandardInput.Flush() } catch { }
    }
    if (-not $ff.WaitForExit(20000)) { $ff.Kill() }
    @("title      $title", "process    $($game.ProcessName) (pid $($game.Id))", "capture    $Capture",
      "ffmpeg     $version", "height     $Height", "framerate  $Framerate",
      ("started    {0:yyyy-MM-dd HH:mm:ss}" -f $started),
      ("seconds    {0:N1}" -f ((Get-Date) - $started).TotalSeconds)) | Set-Content -Encoding utf8 (Join-Path $dir "meta.txt")
}
if ($NoAnalysis -or -not (Test-Path $video)) { exit 0 }

# A frame every 0.5 s, the generic black and magenta check, contact sheets.
$frameDir = Join-Path $dir "frames"
New-Item -ItemType Directory -Force $frameDir | Out-Null
& $Ffmpeg -hide_banner -loglevel error -i $video -vf fps=2 (Join-Path $frameDir "%05d.png")
$all = @(Get-ChildItem $frameDir -Filter *.png | Sort-Object Name)
if (-not $all) { Write-Host "no frames in the video"; exit 0 }
$stats = @(& $Python $frames stats @($all | ForEach-Object { $_.FullName }))
$stats | Set-Content -Encoding utf8 (Join-Path $dir "stats.txt")
$flagged = @(foreach ($line in $stats) {
    if ($line -match '^(\d+)\.png: brightness [\d.]+, near-black ([\d.]+)%, magenta ([\d.]+)%') {
        $at = ([int]$Matches[1] - 1) / 2
        if ([double]$Matches[2] / 100 -ge $BlackShare -or [double]$Matches[3] / 100 -ge $MagentaShare) {
            "{0:N1} s  {1}" -f $at, $line
        }
    }
})
$flagged | Set-Content -Encoding utf8 (Join-Path $dir "flagged.txt")
Write-Host ("frames: {0}; flagged near-black or magenta: {1} (flagged.txt)" -f $all.Count, $flagged.Count)
for ($k = 0; $k * $SheetEvery -lt $all.Count; $k++) {
    $tmp = Join-Path $dir "sheet-tmp"
    New-Item -ItemType Directory -Force $tmp | Out-Null
    $all | Select-Object -Skip ($k * $SheetEvery) -First $SheetEvery | ForEach-Object { Copy-Item $_.FullName $tmp }
    & $Python $frames sheet $tmp (Join-Path $dir ("sheet-{0:D2}.png" -f $k)) | Out-Null
    Remove-Item -Recurse -Force $tmp
}
Write-Host "sheets: $(Join-Path $dir 'sheet-*.png') ($SheetEvery frames, $($SheetEvery / 2) s each)"
