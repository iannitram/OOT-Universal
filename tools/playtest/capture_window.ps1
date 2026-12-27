# SPDX-License-Identifier: MIT
# Adapted from iannitram/ACNH-Universal tools/capture.ps1 at b7cc8f74405e32454a227ebd36d80239091b688a
# (MIT, Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp), Copyright (c) 2026 ACNHRecomp
# contributors). The window is chosen by process or window class, with no defaults.
#
# Capture one window of a running game to a PNG (Windows only; docs/play-tests.md).
#
#   tools\playtest\capture_window.ps1 -Process <process name> -Out shot.png
#   tools\playtest\capture_window.ps1 -Id <process id> -Out shot.png
#   tools\playtest\capture_window.ps1 -Class <window class> -Out shot.png
#
# -Process and -Id take the process's main window; -Class finds a top-level window by its class
# name. PrintWindow with PW_RENDERFULLCONTENT reads GPU-presented (Vulkan, D3D) windows too, and
# other windows on top do not get into the picture.
[CmdletBinding(DefaultParameterSetName = "Process")]
param(
    [Parameter(Mandatory, ParameterSetName = "Process")][string]$Process,
    [Parameter(Mandatory, ParameterSetName = "Id")][int]$Id,
    [Parameter(Mandatory, ParameterSetName = "Class")][string]$Class,
    [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = "Stop"
# .NET resolves a relative path against the process folder, not PowerShell's current one.
$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class PlaytestCapture {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    public struct RECT { public int Left, Top, Right, Bottom; }
}
"@

switch ($PSCmdlet.ParameterSetName) {
    "Class" { $h = [PlaytestCapture]::FindWindow($Class, $null) }
    "Id" { $h = (Get-Process -Id $Id).MainWindowHandle }
    default { $h = (Get-Process -Name $Process | Where-Object { $_.MainWindowHandle -ne [IntPtr]::Zero } | Select-Object -First 1).MainWindowHandle }
}
if (-not $h -or $h -eq [IntPtr]::Zero) { Write-Error "window not found"; exit 1 }

$r = New-Object PlaytestCapture+RECT
[PlaytestCapture]::GetWindowRect($h, [ref]$r) | Out-Null
$w = $r.Right - $r.Left; $hgt = $r.Bottom - $r.Top
if ($w -le 0 -or $hgt -le 0) { Write-Error "the window has no size (minimised?)"; exit 1 }

$bmp = New-Object System.Drawing.Bitmap $w, $hgt
$g = [System.Drawing.Graphics]::FromImage($bmp)
$hdc = $g.GetHdc()
[PlaytestCapture]::PrintWindow($h, $hdc, 2) | Out-Null   # PW_RENDERFULLCONTENT: works for GPU-presented windows
$g.ReleaseHdc($hdc)
$g.Dispose()
$parent = Split-Path -Parent $Out
if ($parent) { New-Item -ItemType Directory -Force $parent | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
"$Out ($w x $hgt)"
