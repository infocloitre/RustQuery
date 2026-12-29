# Remplit la fenêtre de fichiers ouverte par RustQuery, puis la valide, par l'accessibilité de Windows.
param([string]$Texte)
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$A = [System.Windows.Automation.AutomationElement]
$T = [System.Windows.Automation.TreeScope]
function Cond($prop, $v) { New-Object System.Windows.Automation.PropertyCondition($prop, $v) }

$app = Get-Process rustquery | Select-Object -First 1
$box = $null
for ($i = 0; $i -lt 40 -and -not $box; $i++) {
    $c = New-Object System.Windows.Automation.AndCondition((Cond $A::ProcessIdProperty $app.Id), (Cond $A::ClassNameProperty '#32770'))
    $box = $A::RootElement.FindFirst($T::Descendants, $c)
    if (-not $box) { Start-Sleep -Milliseconds 250 }
}
if (-not $box) {
    Write-Output 'robot : aucune fenêtre de fichiers. Fenêtres présentes :'
    $A::RootElement.FindAll($T::Children, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { Write-Output "  $($_.Current.ProcessId) [$($_.Current.ClassName)] $($_.Current.Name)" }
    exit 1
}
Write-Output "robot : fenêtre « $($box.Current.Name) »"
# 1001 : nom du fichier à enregistrer ; 1148 : nom du fichier à ouvrir ; bouton 1 : valider.
$edit = $box.FindAll($T::Descendants, (Cond $A::ClassNameProperty 'Edit')) | Where-Object { $_.Current.AutomationId -in '1001', '1148' } | Select-Object -First 1
$ok = $box.FindAll($T::Descendants, (Cond $A::ClassNameProperty 'Button')) | Where-Object { $_.Current.AutomationId -eq '1' } | Select-Object -First 1
if (-not $edit -or -not $ok) {
    Write-Output 'robot : champ ou bouton introuvable. Éléments :'
    $box.FindAll($T::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { Write-Output "  $($_.Current.AutomationId) [$($_.Current.ClassName)] $($_.Current.NativeWindowHandle) $($_.Current.Name)" }
    exit 1
}
Add-Type -Namespace Rq -Name Win -MemberDefinition @'
[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, string l);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
'@
# Tout sélectionner (EM_SETSEL), puis une frappe par caractère (WM_CHAR) : un texte posé d'un bloc serait ignoré.
$h = [IntPtr]$edit.Current.NativeWindowHandle
$null = [Rq.Win]::PostMessageW($h, 0x00B1, [IntPtr]::Zero, [IntPtr](-1))
foreach ($x in $Texte.ToCharArray()) { $null = [Rq.Win]::PostMessageW($h, 0x0102, [IntPtr][int]$x, [IntPtr]::Zero) }
Start-Sleep -Milliseconds 800
# BM_CLICK sur le bouton.
$p = [Rq.Win]::PostMessageW([IntPtr]$ok.Current.NativeWindowHandle, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero)
Write-Output "robot : bouton $($ok.Current.Name) ($p)"
Start-Sleep -Seconds 2
foreach ($d in $A::RootElement.FindAll($T::Descendants, $c)) {
    Write-Output "robot : encore ouverte : $($d.Current.Name)"
    $d.FindAll($T::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.ClassName -in 'Edit', 'Static', 'Element', 'CtrlNotifySink', 'Button' } | ForEach-Object { Write-Output "  $($_.Current.AutomationId) [$($_.Current.ClassName)] $($_.Current.Name)" }
}
