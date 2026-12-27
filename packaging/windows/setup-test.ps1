# Installs and removes Rusty Teams with the compiled setup, on a machine without it (a CI runner).
# The binary inside may be any program that keeps running.
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'
if (-not $env:CI) { throw 'This test removes Rusty Teams and its data. It runs only on a CI machine.' }

$folder = "$env:LOCALAPPDATA\Programs\Rusty Teams"
$app = "$folder\teams.exe"
$shortcut = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Rusty Teams.lnk"
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{5F0B7C0E-6B0B-4B7E-9C39-8E1D2B6A7C41}_is1'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$registered = 'HKCU:\Software\RegisteredApplications'
$data = "$env:LOCALAPPDATA\RustyTeams", "$env:LOCALAPPDATA\RustyTeams-work", "$env:APPDATA\RustyTeams"
$foreign = "$env:LOCALAPPDATA\RustyTeamsOther"

function Check([bool]$ok, [string]$what) {
    if (-not $ok) { throw "failed: $what" }
    Write-Host "ok: $what"
}
function Install {
    $setup = Start-Process $Setup '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait -PassThru
    Check ($setup.ExitCode -eq 0) 'setup ends without an error'
    Check (Test-Path $app) 'the app is there'
}
function Uninstall([string[]]$more) {
    $flags = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') + $more
    Start-Process "$folder\unins000.exe" $flags -Wait
    # The uninstaller goes on in a copy of itself.
    for ($i = 0; $i -lt 120 -and ((Test-Path $entry) -or (Get-Process '_unins*', '_iu*' -ErrorAction Ignore)); $i++) {
        Start-Sleep -Milliseconds 500
    }
}
function Entries([string]$id, [string]$name, [string]$exe) {
    New-Item "HKCU:\Software\Classes\$id.link\shell\open\command" -Value "`"$exe`" --handled-link `"%1`"" -Force | Out-Null
    New-Item "HKCU:\Software\$id\Capabilities" -Force | Out-Null
    if (-not (Test-Path $registered)) { New-Item $registered | Out-Null }
    New-ItemProperty $registered $name -Value "Software\$id\Capabilities" -Force | Out-Null
    if (-not (Test-Path $run)) { New-Item $run | Out-Null }
    New-ItemProperty $run $name -Value "`"$exe`" --autostart" -Force | Out-Null
}
function HasValue([string]$key, [string]$name) {
    $null -ne (Get-ItemProperty $key $name -ErrorAction Ignore)
}

Install
Check (Test-Path $shortcut) 'the start menu has the app'
Check ((Get-ItemProperty $entry).DisplayName -eq 'Rusty Teams') 'Windows lists the app'
Check ((Get-ItemProperty $entry).InstallLocation.TrimEnd('\') -eq $folder) 'Windows knows its folder'

# What the app writes while it is used, and the same entries of another copy.
New-Item "$folder\update" -ItemType Directory | Out-Null
'old' | Set-Content "$folder\update\teams.exe", "$folder\update\version.txt", "$folder\update\nightly-channel"
'starter' | Set-Content "$folder\teams.com", "$folder\teams.old.exe"
foreach ($path in $data + $foreign) {
    New-Item "$path\data" -ItemType Directory -Force | Out-Null
    'text' | Set-Content "$path\data\file.txt"
}
Entries 'RustyTeams' 'Rusty Teams' $app
Entries 'RustyTeams-work' 'Rusty Teams (work)' $app
Entries 'RustyTeams-other' 'Rusty Teams (other)' 'C:\Other\teams.exe'
cmdkey '/generic:abc-1.rusty-teams.caldav' /user:somebody /pass:secret | Out-Null
cmdkey '/generic:other-app' /user:somebody /pass:secret | Out-Null

# Over the running app, as a newer setup does it.
$started = Start-Process $app -PassThru
Start-Sleep 2
Install
Check (-not (Test-Path "$folder\update\teams.exe")) 'a waiting update does not replace the new version'
Check (Test-Path "$folder\update\nightly-channel") 'the choice of nightly versions stays'

if ($started.HasExited) { $started = Start-Process $app -PassThru; Start-Sleep 2 }
Uninstall
$started.Refresh()
Check $started.HasExited 'the running app is closed'
Check (-not (Test-Path $folder)) 'the program folder is gone'
Check (-not (Test-Path $shortcut)) 'the start menu entry is gone'
Check (-not (Test-Path $entry)) 'Windows no longer lists the app'
foreach ($name in 'Rusty Teams', 'Rusty Teams (work)') {
    Check (-not (HasValue $run $name)) "autostart is gone: $name"
    Check (-not (HasValue $registered $name)) "the link handler is gone: $name"
}
Check (-not (Test-Path 'HKCU:\Software\Classes\RustyTeams-work.link')) 'the link type is gone'
Check (-not (Test-Path 'HKCU:\Software\RustyTeams')) 'its capabilities are gone'
Check (HasValue $run 'Rusty Teams (other)') 'autostart of another copy stays'
Check (Test-Path 'HKCU:\Software\Classes\RustyTeams-other.link') 'the link handler of another copy stays'
foreach ($path in $data) { Check (Test-Path "$path\data\file.txt") "the data stays: $path" }
Check ([bool](cmdkey /list | Select-String 'abc-1.rusty-teams.caldav' -SimpleMatch)) 'the calendar password stays'

Install
Uninstall '/DELETEDATA'
foreach ($path in $data) { Check (-not (Test-Path $path)) "the data is gone: $path" }
Check (Test-Path "$foreign\data\file.txt") 'a folder with a similar name stays'
Check (-not (cmdkey /list | Select-String 'rusty-teams' -SimpleMatch)) 'the calendar password is gone'
Check ([bool](cmdkey /list | Select-String 'other-app' -SimpleMatch)) 'the password of another app stays'
Write-Host 'all checks passed'
