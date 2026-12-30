# Packs a built Looney TV into the zip people download from the Releases page.
#   -Exe    the built LooneyTV.exe
#   -Parts  an installed copy to take the helper folders from (mpv, ytdlp, fonts, ext, voice)
#   -Starter  the first-run database: a public catalogue only (providers.json), never a copy of anyone's own database
#   -Out    where the zip goes
# Personal data is never packed: only the named folders below are read, and "seed" is not one of them.
param(
  [Parameter(Mandatory)][string]$Exe,
  [Parameter(Mandatory)][string]$Starter,
  [string]$Parts = 'C:\LooneyTV',
  [string]$Out = "$PSScriptRoot\..\dist"
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot
$stage = Join-Path $Out 'Looney-TV-Windows'
$zip = Join-Path $Out 'Looney-TV-Windows.zip'
if (Test-Path $stage) { throw "Remove the old $stage first." }
New-Item -ItemType Directory -Force "$stage\app" | Out-Null

Copy-Item $Exe "$stage\app\LooneyTV.exe"
foreach ($d in 'mpv', 'ytdlp', 'fonts', 'ext') { Copy-Item "$Parts\$d" "$stage\app\$d" -Recurse }
New-Item -ItemType Directory -Force "$stage\app\seed" | Out-Null
Copy-Item $Starter "$stage\app\seed\looney.db"
# Voice search: the small engine that runs on any PC. The NVIDIA one is over GitHub's file size limit.
New-Item -ItemType Directory -Force "$stage\app\voice\models" | Out-Null
Copy-Item "$Parts\voice\cpu" "$stage\app\voice\cpu" -Recurse
Copy-Item "$Parts\voice\models\ggml-small.en-q5_1.bin" "$stage\app\voice\models\"
Copy-Item "$repo\windows\install.ps1", "$repo\windows\Install Looney TV.cmd" $stage

if (Test-Path $zip) { Remove-Item $zip }
Push-Location $Out
try { & "$env:SystemRoot\System32\tar.exe" -a -c -f $zip 'Looney-TV-Windows'; if ($LASTEXITCODE) { throw "zip failed ($LASTEXITCODE)" } }
finally { Pop-Location }
"{0}  {1:N0} MB  SHA256 {2}" -f $zip, ((Get-Item $zip).Length / 1MB), (Get-FileHash $zip).Hash
