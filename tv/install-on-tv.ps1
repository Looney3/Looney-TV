# Puts the Looney TV apps on a Fire Stick or X96 over your home network. Started by "Install on Fire Stick.cmd" or
# "Install on X96.cmd" (double-click one of those, not this file).
param(
  [Parameter(Mandatory)][ValidateSet('firestick', 'x96')][string]$Device,
  [string]$Address = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$name = if ($Device -eq 'x96') { 'X96 box' } else { 'Fire Stick' }
$apps = Join-Path $PSScriptRoot "apps\$Device"
$tools = Join-Path $env:LOCALAPPDATA 'LooneyTV-setup'
$adb = Join-Path $tools 'platform-tools\adb.exe'

function Say($text, $color = 'Gray') { Write-Host "  $text" -ForegroundColor $color }
# adb writes normal messages to stderr; collect them as text without treating them as errors
function Adb { $ErrorActionPreference = 'Continue'; $o = & $adb @args 2>&1 | ForEach-Object { "$_" }; return ($o -join "`n") }

try {
  Write-Host ''
  Write-Host "  LOONEY TV - setup for the $name" -ForegroundColor White
  Write-Host ''

  $files = @(Get-ChildItem $apps -Filter *.apk -ErrorAction SilentlyContinue)
  if (-not $files) { throw "There are no app files (.apk) in $apps yet. See the guide for where to get them." }

  if (-not (Test-Path $adb)) {
    Say 'Getting the free connection tool from Google (one time only)...'
    New-Item -ItemType Directory -Force $tools | Out-Null
    $zip = Join-Path $tools 'platform-tools.zip'
    Invoke-WebRequest -UseBasicParsing 'https://dl.google.com/android/repository/platform-tools-latest-windows.zip' -OutFile $zip
    Expand-Archive $zip $tools -Force
    Remove-Item $zip
  }

  if (-not $Address) { $Address = (Read-Host "  Type the IP address of the $name (looks like 192.168.1.50)").Trim() }
  $ip = $null
  if ($Address -notmatch '^\d{1,3}(\.\d{1,3}){3}$' -or -not [Net.IPAddress]::TryParse($Address, [ref]$ip)) { throw "'$Address' is not an IP address. It is four numbers with dots, like 192.168.1.50." }
  $target = "${Address}:5555"

  Say "Connecting. If your TV asks 'Allow USB debugging?', pick Always allow, then OK." 'White'
  $ready = $false
  for ($i = 0; $i -lt 20 -and -not $ready; $i++) {
    [void](Adb connect $target)
    $ready = (Adb -s $target get-state) -eq 'device'
    if (-not $ready) { Start-Sleep 2 }
  }
  if (-not $ready) { throw "Could not reach the $name at $Address. Check that it is on, on the same Wi-Fi as this PC, and that debugging is turned on (see the guide)." }

  foreach ($f in $files) {
    Say "Installing $($f.BaseName)..."
    # copied first, then installed: a direct install of a big file can hang over Wi-Fi
    $there = '/data/local/tmp/looney-setup.apk'
    [void](Adb -s $target push $f.FullName $there)
    $r = Adb -s $target shell pm install -r $there
    [void](Adb -s $target shell rm $there)
    if ($r -notmatch 'Success') { throw "$($f.Name) did not install: $r" }
  }

  if ($Device -eq 'x96') { [void](Adb -s $target shell cmd package set-home-activity tv.looney.launcher/android.app.NativeActivity) }
  [void](Adb -s $target shell am start -n tv.looney.launcher/android.app.NativeActivity)
  Write-Host ''
  Say 'Done! Looney TV is opening on your TV.' 'Green'
  exit 0
}
catch {
  Write-Host ''
  Say "Setup stopped: $($_.Exception.Message)" 'Yellow'
  exit 1
}
