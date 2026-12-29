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
# 1001 : nom du fichier à enregistrer ; 1148 : nom du fichier à ouvrir.
$champ = $null
foreach ($id in '1001', '1148') {
    foreach ($e in $box.FindAll($T::Descendants, (Cond $A::AutomationIdProperty $id))) {
        $v = $null
        if ($e.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$v) -and -not $v.Current.IsReadOnly) { $champ = $v }
    }
}
$ok = $box.FindFirst($T::Descendants, (New-Object System.Windows.Automation.AndCondition((Cond $A::AutomationIdProperty '1'), (Cond $A::ClassNameProperty 'Button'))))
if (-not $champ -or -not $ok) {
    Write-Output 'robot : champ ou bouton introuvable. Éléments :'
    $box.FindAll($T::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { Write-Output "  $($_.Current.AutomationId) [$($_.Current.ClassName)] $($_.Current.Name)" }
    exit 1
}
$champ.SetValue($Texte)
Start-Sleep -Milliseconds 300
Write-Output "robot : « $($champ.Current.Value) », puis « $($ok.Current.Name) »"
$ok.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
