param(
    [string]$Exe = 'E:\StarArc\dist\简压.exe'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$launcher = Join-Path $PSScriptRoot 'ui_shot_isolated.ps1'
$styleDir = Join-Path $env:APPDATA 'JianYa'
New-Item -ItemType Directory -Force -Path $styleDir | Out-Null
$stylePath = Join-Path $styleDir 'ui_style.txt'
$tmpDir = Join-Path $env:TEMP 'StarArcSwitchTest'
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

function Test-Switch([string]$From, [string]$To, [string]$BmpName, [int]$ExpectW, [int]$ExpectH, [string]$Desk) {
    Set-Content -LiteralPath $stylePath -Value $From -Encoding ascii
    $bmp = Join-Path $tmpDir $BmpName
    $dummy = Join-Path $tmpDir ($BmpName + '.png')
    Remove-Item -LiteralPath $bmp, $dummy -ErrorAction SilentlyContinue
    $env:STARARC_SHOT = $bmp
    $env:STARARC_TEST_SWITCH = $To
    $null = & $launcher -Exe $Exe -OutPng $dummy -DesktopName $Desk
    $style = (Get-Content -LiteralPath $stylePath -Raw).Trim()
    if (-not (Test-Path -LiteralPath $bmp)) { throw "${From} -> ${To}: screenshot missing" }
    $img = [System.Drawing.Image]::FromFile($bmp)
    $w = $img.Width; $h = $img.Height
    $img.Dispose()
    Remove-Item -LiteralPath $bmp, $dummy -ErrorAction SilentlyContinue
    if ($style -ne $To) { throw "${From} -> ${To}: style=$style, expected $To" }
    if ($w -ne $ExpectW -or $h -ne $ExpectH) { throw "${From} -> ${To}: size=${w}x${h}, expected ${ExpectW}x${ExpectH}" }
    return "$From->$To ${w}x${h} style=$style"
}

try {
    $a = Test-Switch 'minimal' 'detailed' 'switch_detail.bmp' 1170 960 'StarArcSwitchTestA'
    $b = Test-Switch 'detailed' 'minimal' 'switch_minimal.bmp' 780 570 'StarArcSwitchTestB'
    Write-Output "PASS $a; $b"
} finally {
    Remove-Item Env:STARARC_SHOT, Env:STARARC_TEST_SWITCH -ErrorAction SilentlyContinue
    Set-Content -LiteralPath $stylePath -Value 'minimal' -Encoding ascii
}