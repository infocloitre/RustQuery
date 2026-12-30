# Clique une seule fois, avec la vraie souris, à « x,y » dans la fenêtre de RustQuery.
param([string]$Place)
Add-Type -Namespace Rq -Name Souris -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct Point { public int X; public int Y; }
[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref Point p);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, UIntPtr e);
'@
$h = (Get-Process rustquery | Where-Object MainWindowHandle -ne 0 | Select-Object -First 1).MainWindowHandle
$x, $y = $Place.Split(',')
$p = New-Object Rq.Souris+Point
$p.X = [int]$x
$p.Y = [int]$y
$null = [Rq.Souris]::ClientToScreen($h, [ref]$p)
$null = [Rq.Souris]::SetForegroundWindow($h)
$null = [Rq.Souris]::SetCursorPos($p.X, $p.Y)
Start-Sleep -Milliseconds 400
[Rq.Souris]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 80
[Rq.Souris]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
Write-Output "robot : clic en $($p.X),$($p.Y)"
