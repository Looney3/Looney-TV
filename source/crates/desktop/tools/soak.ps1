# soak.ps1 [-App <exe folder>] [-Data <QA data folder>] [-Seconds 60] [-Panic main|worker] [-Kill] [-Shot <png>]
# Start a QA copy muted, move through the tabs with arrow keys (never OK: nothing is opened or played), sample memory,
# handles and threads, close it, and say what it left behind. Runs in the desktop session (tools/pc/pc screen).
param([string]$App='C:\LooneyTV\agents\solid\run', [string]$Data='C:\LooneyTV\agents\solid\data', [int]$Seconds=60, [string]$Panic='', [switch]$Kill, [string]$Shot='', [string]$Out="$Data\..\soak.txt")
Add-Type 'using System;using System.Runtime.InteropServices;public class W{[DllImport("user32.dll")]public static extern bool PostMessage(IntPtr h,uint m,IntPtr w,IntPtr l);[DllImport("user32.dll")]public static extern uint MapVirtualKey(uint c,uint t);}'
function key($h,$vk){ $ext= if($vk -ge 33 -and $vk -le 40){0x1000000}else{0}; $l=1 -bor ([W]::MapVirtualKey($vk,0) -shl 16) -bor $ext
  [void][W]::PostMessage($h,0x100,[IntPtr]$vk,[IntPtr]$l); Start-Sleep -Milliseconds 40; [void][W]::PostMessage($h,0x101,[IntPtr]$vk,[IntPtr]([long]$l -bor 0xC0000000L)) }
function say($s){ $s | Add-Content $Out }
function family($id){ $all=Get-CimInstance Win32_Process; $ids=@($id); $r=@(); while($ids.Count){ $kids=@($all | ?{ $ids -contains $_.ParentProcessId }); $r+=$kids; $ids=@($kids | %{$_.ProcessId}) }; $r }
"soak $(Get-Date -f s) app $App" | Set-Content $Out
$log="$Data\looneytv.log"; Remove-Item $log -EA 0
$env:LOONEYTV_DATA=$Data; $env:LOONEYTV_MUTE='1'; $env:LOONEYTV_PANIC=$Panic
$t0=Get-Date
$p=Start-Process "$App\LooneyTV.exe" -ArgumentList '--muted' -PassThru
$me=$p.Id
while((Get-Date) -lt $t0.AddSeconds(20)){ $p.Refresh(); if($p.MainWindowHandle -ne 0){break}; Start-Sleep -Milliseconds 50 }
say ("window after {0:n0} ms" -f ((Get-Date)-$t0).TotalMilliseconds)
Start-Sleep 6
# right along a row, down, back, up to the tabs and on to the next one
$walk=@(40,39,39,39,39,40,39,39,37,38,38,38,39,40,40,39,39,38,38,38,39)
$i=0; $seen=@{}; $end=$t0.AddSeconds($Seconds); $next=Get-Date
while((Get-Date) -lt $end){
  $p=Get-Process -Id $me -EA 0
  if(-not $p){ $again=Get-Process LooneyTV -EA 0 | ?{ $_.Path -like "$App*" -or $_.Path -like 'C:\LooneyTV\agents\solid\*' } | select -First 1
    if($again){ say "process $me ended, running again as $($again.Id)"; $me=$again.Id; Start-Sleep 3; continue } else { say "process $me ended"; break } }
  if((Get-Date) -ge $next){ $next=(Get-Date).AddSeconds(5)
    $k=@(family $me); foreach($c in $k){ $seen[[int]$c.ProcessId]=$c.Name }
    say ("t={0,3:n0}s working {1,5:n0} MB private {2,5:n0} MB handles {3,5} threads {4,3} children {5}" -f ((Get-Date)-$t0).TotalSeconds, ($p.WorkingSet64/1MB), ($p.PrivateMemorySize64/1MB), $p.HandleCount, $p.Threads.Count, (($k | %{$_.Name}) -join ',')) }
  if($p.MainWindowHandle -ne 0){ key $p.MainWindowHandle $walk[$i % $walk.Count]; $i++ }
  Start-Sleep -Milliseconds 300
}
if($Shot){ Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; $bm=New-Object Drawing.Bitmap $b.Width,$b.Height; [Drawing.Graphics]::FromImage($bm).CopyFromScreen($b.Location,[Drawing.Point]::Empty,$b.Size); $bm.Save($Shot) }
say "keys sent: $i"
$p=Get-Process -Id $me -EA 0
if($p){
  foreach($c in @(family $me)){ $seen[[int]$c.ProcessId]=$c.Name }
  $t=Get-Date
  if($Kill){ $p.Kill() } else { [void]$p.CloseMainWindow() }
  if($p.WaitForExit(15000)){ say ("{0} in {1:n0} ms" -f $(if($Kill){'killed'}else{'closed'}), ((Get-Date)-$t).TotalMilliseconds) } else { say "STILL RUNNING 15 s after close"; $p.Kill() }
}
Start-Sleep 2
$left=@($seen.Keys | ?{ $x=Get-Process -Id $_ -EA 0; $x -and $x.Name+'.exe' -eq $seen[$_] } | %{ "$($seen[$_]) $_" })
say "children seen: $(($seen.Values | sort -Unique) -join ',')  still running: $(if($left){$left -join ', '}else{'none'})"
say '--- log'
Get-Content $log -EA 0 | Select-String -NotMatch '^\s+\d+: |^\s+at ' | Select-Object -First 60 | %{ say $_.Line }
