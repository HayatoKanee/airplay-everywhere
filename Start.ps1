param(
    [string]$Name,
    [string]$InterfaceAlias,
    [string]$Python = 'python',
    [switch]$SharedClock,
    [ValidateRange(-2000,2000)][int]$RealtimeCorrectionMs = 250,
    [switch]$PrepareOnly
)

$ErrorActionPreference = 'Stop'
$runtime = Join-Path $PSScriptRoot '.runtime'
$receiverPython = Join-Path $runtime 'venv\Scripts\python.exe'
if (-not (Test-Path -LiteralPath $receiverPython)) {
    & $Python -m venv (Join-Path $runtime 'venv')
    if ($LASTEXITCODE -ne 0) { throw 'Creating the Python 3.12 environment failed.' }
}

$prepareArgs = @((Join-Path $PSScriptRoot 'prepare.py'))
if ($SharedClock) { $prepareArgs += '--native' }
& $receiverPython @prepareArgs
if ($LASTEXITCODE -ne 0) { throw 'Preparing the receiver failed.' }
if ($PrepareOnly) { return }

if (-not $InterfaceAlias) {
    $wired = @(Get-NetAdapter -Physical | Where-Object { $_.Status -eq 'Up' -and $_.MediaType -eq '802.3' })
    if ($wired.Count -ne 1) { throw 'Pass -InterfaceAlias with the LAN adapter name shown by Get-NetAdapter.' }
    $InterfaceAlias = $wired[0].Name
}

$receiverArgs = @((Join-Path $PSScriptRoot 'receiver.py'), $InterfaceAlias)
if ($Name) { $receiverArgs += $Name }
if ($SharedClock) { $receiverArgs += @('--shared-clock', '--realtime-correction-ms', [string]$RealtimeCorrectionMs) }
& $receiverPython @receiverArgs
exit $LASTEXITCODE
