# Tape un chemin dans la fenêtre active, puis Entrée.
param([string]$Texte)
Add-Type -AssemblyName System.Windows.Forms
[System.Windows.Forms.SendKeys]::SendWait(($Texte -replace '([+^%~(){}\[\]])', '{$1}'))
Start-Sleep -Milliseconds 500
[System.Windows.Forms.SendKeys]::SendWait('{ENTER}')
