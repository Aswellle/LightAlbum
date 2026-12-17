# Drive LightAlbum's native folder picker deterministically.
# Usage: powershell -NoProfile -File scripts\import-folder.ps1 -Path "D:\...\testing-images"
param([Parameter(Mandatory = $true)][string]$Path)

$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class Win {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string name);
  [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
}
"@

function Focus-Window([IntPtr]$h) {
  if ($h -eq [IntPtr]::Zero) { return $false }
  [Win]::ShowWindow($h, 9) | Out-Null
  Start-Sleep -Milliseconds 250
  [Win]::SetForegroundWindow($h) | Out-Null
  Start-Sleep -Milliseconds 250
  return $true
}

$app = Get-Process light-album -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $app) { throw 'light-album is not running' }
Focus-Window $app.MainWindowHandle | Out-Null
Start-Sleep -Milliseconds 600

# 1. Open the picker with the toolbar's import button (physical click via SendInput is
#    not available here, so use the keyboard path: the button is the default action
#    only when focused; instead invoke the dialog through a synthetic click.)
#    DeskDive handles the click; this script only manages the dialog afterwards.

$dialog = [IntPtr]::Zero
for ($i = 0; $i -lt 40; $i++) {
  $dialog = [Win]::FindWindow('#32770', '选择文件夹')
  if ($dialog -ne [IntPtr]::Zero) { break }
  Start-Sleep -Milliseconds 250
}
if ($dialog -eq [IntPtr]::Zero) { throw 'folder picker did not open' }

Focus-Window $dialog | Out-Null
Start-Sleep -Milliseconds 400

# 2. Type the target path into the address bar, then navigate.
[System.Windows.Forms.SendKeys]::SendWait('^l')
Start-Sleep -Milliseconds 300
[System.Windows.Forms.SendKeys]::SendWait($Path)
Start-Sleep -Milliseconds 400
[System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
Start-Sleep -Milliseconds 1200

# 3. Confirm the selection. After navigating, focus sits in the file list, so
#    Enter accepts the current folder.
if (-not [Win]::IsWindow($dialog)) { 'dialog already closed'; exit 0 }
Focus-Window $dialog | Out-Null
[System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
Start-Sleep -Milliseconds 1500

if ([Win]::IsWindow($dialog)) {
  # Fallback: Alt+S is the access key for 「选择文件夹」 in the zh-CN dialog.
  Focus-Window $dialog | Out-Null
  [System.Windows.Forms.SendKeys]::SendWait('%s')
  Start-Sleep -Milliseconds 1200
}

if ([Win]::IsWindow($dialog)) { throw 'folder picker still open after confirm' }
'dialog confirmed'
