# Focus LightAlbum, optionally run one UI action, then capture the screen.
# Keeping focus + action + capture in one process avoids the user's other
# windows stealing focus between steps.
# Usage:
#   powershell -NoProfile -File scripts\ui-shot.ps1 -Action focus
#   powershell -NoProfile -File scripts\ui-shot.ps1 -Action keys -Text "^f"
#   powershell -NoProfile -File scripts\ui-shot.ps1 -Action paste -Text "DeepSeek"
#   powershell -NoProfile -File scripts\ui-shot.ps1 -Action click -X 508 -Y 91
param(
  [ValidateSet('focus', 'keys', 'paste', 'click', 'dblclick', 'wait')][string]$Action = 'focus',
  [string]$Text = '',
  [int]$X = 0,
  [int]$Y = 0,
  [int]$WaitMs = 900,
  [string]$Out = 'out\shot.png'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class Shot {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@

$app = Get-Process light-album -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $app) { throw 'light-album is not running' }
$h = $app.MainWindowHandle

[Shot]::ShowWindow($h, 9) | Out-Null
[Shot]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 450

$rect = New-Object Shot+RECT
[Shot]::GetWindowRect($h, [ref]$rect) | Out-Null

switch ($Action) {
  'keys'  { [System.Windows.Forms.SendKeys]::SendWait($Text) }
  'paste' {
    Set-Clipboard -Value $Text
    Start-Sleep -Milliseconds 120
    [System.Windows.Forms.SendKeys]::SendWait('^v')
  }
  'click' {
    [Shot]::SetCursorPos($rect.Left + $X, $rect.Top + $Y) | Out-Null
    Start-Sleep -Milliseconds 100
    [Shot]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
    [Shot]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
  }
  'dblclick' {
    [Shot]::SetCursorPos($rect.Left + $X, $rect.Top + $Y) | Out-Null
    Start-Sleep -Milliseconds 100
    [Shot]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
    [Shot]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 70
    [Shot]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
    [Shot]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
  }
  'wait' { Start-Sleep -Milliseconds $WaitMs }
}

Start-Sleep -Milliseconds $WaitMs

# Bring the app forward again right before capturing, so the shot shows it.
[Shot]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 350

$bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$bmp = New-Object System.Drawing.Bitmap $bounds.Width, $bounds.Height
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
$full = Join-Path (Get-Location) $Out
$bmp.Save($full, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $bmp.Dispose()
"saved: $full"
