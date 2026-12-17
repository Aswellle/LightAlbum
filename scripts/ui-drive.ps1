# Deterministic UI driver for the real LightAlbum window.
# Focuses the app, then clicks/types at absolute screen coordinates.
# Usage:
#   powershell -NoProfile -File scripts\ui-drive.ps1 -Action focus
#   powershell -NoProfile -File scripts\ui-drive.ps1 -Action click -X 508 -Y 91
#   powershell -NoProfile -File scripts\ui-drive.ps1 -Action type -Text "发票"
#   powershell -NoProfile -File scripts\ui-drive.ps1 -Action keys -Text "^f"
param(
  [Parameter(Mandatory = $true)][ValidateSet('focus', 'click', 'dblclick', 'type', 'keys')][string]$Action,
  [int]$X = 0,
  [int]$Y = 0,
  [string]$Text = ''
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class Ui {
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
if ($h -eq [IntPtr]::Zero) { throw 'no main window handle' }

[Ui]::ShowWindow($h, 9) | Out-Null
[Ui]::SetForegroundWindow($h) | Out-Null
Start-Sleep -Milliseconds 500

$rect = New-Object Ui+RECT
[Ui]::GetWindowRect($h, [ref]$rect) | Out-Null
"window rect: $($rect.Left),$($rect.Top) - $($rect.Right),$($rect.Bottom)"

switch ($Action) {
  'focus' { 'focused' }
  'click' {
    $sx = $rect.Left + $X
    $sy = $rect.Top + $Y
    [Ui]::SetCursorPos($sx, $sy) | Out-Null
    Start-Sleep -Milliseconds 120
    [Ui]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)   # left down
    [Ui]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)   # left up
    "clicked $sx,$sy"
  }
  'dblclick' {
    $sx = $rect.Left + $X
    $sy = $rect.Top + $Y
    [Ui]::SetCursorPos($sx, $sy) | Out-Null
    Start-Sleep -Milliseconds 120
    [Ui]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
    [Ui]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 80
    [Ui]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
    [Ui]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
    "double-clicked $sx,$sy"
  }
  'type' {
    [System.Windows.Forms.SendKeys]::SendWait($Text)
    "typed: $Text"
  }
  'keys' {
    [System.Windows.Forms.SendKeys]::SendWait($Text)
    "keys: $Text"
  }
}
Start-Sleep -Milliseconds 300
