# Type arbitrary Unicode text into the focused control via the clipboard.
# SendKeys mangles characters like ' + ^ % ( ), so paste instead.
# Usage: powershell -NoProfile -File scripts\ui-type-text.ps1 -Text "DeepSeek"
param([Parameter(Mandatory = $true)][string]$Text)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms

Set-Clipboard -Value $Text
Start-Sleep -Milliseconds 150
[System.Windows.Forms.SendKeys]::SendWait('^v')
Start-Sleep -Milliseconds 400
"pasted: $Text"
