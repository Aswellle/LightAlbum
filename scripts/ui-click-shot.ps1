# Atomic: force LightAlbum to foreground, click, wait, capture.
# Retries the foreground call until the target window is actually active.
param(
  [Parameter(Mandatory = $true)][int]$X,
  [Parameter(Mandatory = $true)][int]$Y,
  [int]$WaitMs = 1500,
  [int]$Count = 1,
  [string]$Out = 'out\shot.png'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class A {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@

$app = Get-Process light-album -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $app) { throw 'light-album is not running' }
$h = $app.MainWindowHandle

# Force foreground; verify it actually took effect before clicking.
for ($i = 0; $i -lt 12; $i++) {
  [A]::ShowWindow($h, 9) | Out-Null
  [A]::BringWindowToTop($h) | Out-Null
  [A]::SetForegroundWindow($h) | Out-Null
  Start-Sleep -Milliseconds 300
  if ([A]::GetForegroundWindow() -eq $h) { break }
}
if ([A]::GetForegroundWindow() -ne $h) {
  throw 'could not bring LightAlbum to the foreground (another window keeps focus)'
}

$rect = New-Object A+RECT
[A]::GetWindowRect($h, [ref]$rect) | Out-Null
$sx = $rect.Left + $X
$sy = $rect.Top + $Y

[A]::SetCursorPos($sx, $sy) | Out-Null
Start-Sleep -Milliseconds 200
for ($c = 0; $c -lt $Count; $c++) {
  [A]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
  [A]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
  if ($Count -gt 1) { Start-Sleep -Milliseconds 90 }
}
"clicked $sx,$sy (x$Count)"

Start-Sleep -Milliseconds $WaitMs

$bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$bmp = New-Object System.Drawing.Bitmap $bounds.Width, $bounds.Height
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
$full = Join-Path (Get-Location) $Out
$bmp.Save($full, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
"saved: $full"
