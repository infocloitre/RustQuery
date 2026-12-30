# Lance une commande avec l'identité réseau d'un compte Kerberos (comme « runas /netonly », sans clavier).
param([string]$Compte, [string]$Domaine, [string]$MotDePasse, [string]$Commande)
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class Session {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct Startup { public int cb; public string r, desktop, title; public int x, y, xs, ys, xc, yc, fill, flags; public short show, cb2; public IntPtr r2, i, o, e; }
  [StructLayout(LayoutKind.Sequential)]
  struct Info { public IntPtr process, thread; public int pid, tid; }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool CreateProcessWithLogonW(string user, string domain, string password, int logon, string app, System.Text.StringBuilder cmd, int flags, IntPtr env, string dir, ref Startup s, out Info i);
  [DllImport("kernel32.dll")] static extern int WaitForSingleObject(IntPtr h, int ms);
  [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out int code);
  public static int Run(string user, string domain, string password, string cmd, string dir) {
    var s = new Startup(); s.cb = Marshal.SizeOf(s);
    Info i;
    // 2 : identité pour le réseau seulement ; 0x08000000 : sans fenêtre.
    if (!CreateProcessWithLogonW(user, domain, password, 2, null, new System.Text.StringBuilder(cmd), 0x08000000, IntPtr.Zero, dir, ref s, out i)) throw new Win32Exception();
    if (WaitForSingleObject(i.process, 300000) != 0) return 258;
    int c; GetExitCodeProcess(i.process, out c); return c;
  }
}
'@
$f = Join-Path $env:RUNNER_TEMP ('s' + [guid]::NewGuid().ToString('N'))
# La nouvelle session ne reçoit pas les variables de celle-ci.
$vars = Get-ChildItem env: | Where-Object Name -match '^(RQ_|CI$|TEMP$|TMP$|RUST)' | ForEach-Object { "set ""$($_.Name)=$($_.Value -replace '%','%%')""" }
[IO.File]::WriteAllLines("$f.cmd", @('@echo off') + $vars + @("$Commande > ""$f.txt"" 2>&1"), [Text.UTF8Encoding]::new($false))
$c = [Session]::Run($Compte, $Domaine, $MotDePasse, "cmd.exe /c ""$f.cmd""", (Get-Location).Path)
Get-Content "$f.txt" -Encoding UTF8 -ErrorAction SilentlyContinue
exit $c
