param(
    [Parameter(Mandatory = $true)][string]$CorpusDir,
    [Parameter(Mandatory = $true)][string]$Tag,
    [string]$Rar = 'C:\Program Files\WinRAR\Rar.exe',
    [string[]]$Engines = @('lzma2', 'lzma2-bcj', 'zpaq5', 'rar5')
)

$ErrorActionPreference = 'Stop'
$bench = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Split-Path -Parent $bench
$exe = Join-Path $root 'target\release\stararc-bench.exe'
if (-not (Test-Path -LiteralPath $exe)) { throw "missing bench exe: $exe" }
if (-not (Test-Path -LiteralPath $CorpusDir)) { throw "missing corpus: $CorpusDir" }

$work = Join-Path $bench ("run_$Tag")
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Path $work | Out-Null

function Invoke-Process {
    param(
        [Parameter(Mandatory = $true)][string]$File,
        [Parameter(Mandatory = $true)][string[]]$Arguments,
        [Parameter(Mandatory = $true)][string]$WorkingDirectory
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $File
    foreach ($a in $Arguments) { $psi.ArgumentList.Add($a) }
    $psi.WorkingDirectory = $WorkingDirectory
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    [void]$proc.Start()
    $outTask = $proc.StandardOutput.ReadToEndAsync()
    $errTask = $proc.StandardError.ReadToEndAsync()
    $peak = 0L
    while (-not $proc.WaitForExit(5)) {
        try {
            $proc.Refresh()
            $p = $proc.PeakWorkingSet64
            if ($p -gt $peak) { $peak = $p }
        } catch { }
    }
    $sw.Stop()
    try {
        $proc.Refresh()
        $p = $proc.PeakWorkingSet64
        if ($p -gt $peak) { $peak = $p }
    } catch { }
    try { $proc.WaitForExit() } catch { }
    $out = $outTask.GetAwaiter().GetResult()
    $err = $errTask.GetAwaiter().GetResult()
    $code = $proc.ExitCode
    $proc.Dispose()
    [pscustomobject]@{
        ExitCode = $code
        Seconds  = [math]::Round($sw.Elapsed.TotalSeconds, 3)
        PeakMB   = [math]::Round($peak / 1MB, 1)
        StdOut   = $out.Trim()
        StdErr   = $err.Trim()
    }
}

$tarPath = Join-Path $work 'corpus.tar'
$mk = Invoke-Process -File $exe -Arguments @('make-tar', $CorpusDir, $tarPath) -WorkingDirectory $work
if ($mk.ExitCode -ne 0) { throw "make-tar failed: $($mk.StdErr)" }
$tarBytes = (Get-Item -LiteralPath $tarPath).Length
$tarHash = (Get-FileHash -LiteralPath $tarPath -Algorithm SHA256).Hash
Write-Host ("corpus={0} tar={1} bytes ({2:N2} MiB) sha256={3}..." -f $Tag, $tarBytes, ($tarBytes / 1MB), $tarHash.Substring(0, 16))

$results = @()

foreach ($engine in $Engines) {
    $archive = $null
    $settings = ''
    switch ($engine) {
        'lzma2' {
            $archive = Join-Path $work 'corpus.tar.xz'
            $settings = 'LZMA2 preset=9e dict=128MiB CRC64 1-thread'
            $cArgs = @('xz-pack', $tarPath, $archive, '--dict-mb', '128')
        }
        'lzma2-bcj' {
            $archive = Join-Path $work 'corpus.tar.bcj.xz'
            $settings = 'x86 BCJ + LZMA2 preset=9e dict=128MiB CRC64 1-thread'
            $cArgs = @('xz-pack', $tarPath, $archive, '--dict-mb', '128', '--bcj', 'x86')
        }
        'zpaq5' {
            $archive = Join-Path $work 'corpus.tar.zpaq'
            $settings = 'ZPAQ method=5 (Ultra) 1-thread'
            $cArgs = @('zpaq-pack', $tarPath, $archive, '--method', '5')
        }
        'rar5' {
            $archive = Join-Path $work 'corpus.rar'
            $settings = 'RAR5 -m5 -md128m -mt1'
            $cArgs = @('a', '-m5', '-ma5', '-md128m', '-mt1', '-idq', '-y', 'corpus.rar', 'corpus.tar')
        }
        default { throw "unknown engine: $engine" }
    }

    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
    $cFile = if ($engine -eq 'rar5') { $Rar } else { $exe }
    $c = Invoke-Process -File $cFile -Arguments $cArgs -WorkingDirectory $work
    if ($c.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $archive)) {
        Write-Warning ("compress failed: engine={0} exit={1} stderr={2} stdout={3}" -f $engine, $c.ExitCode, $c.StdErr, $c.StdOut)
        continue
    }
    $archiveBytes = (Get-Item -LiteralPath $archive).Length

    $restored = $null
    $outDir = Join-Path $work ("out_" + ($engine -replace '[^a-zA-Z0-9]', '_'))
    New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    if ($engine -eq 'rar5') {
        $dArgs = @('x', '-idq', '-y', $archive)
        $d = Invoke-Process -File $Rar -Arguments $dArgs -WorkingDirectory $outDir
        $restored = Join-Path $outDir 'corpus.tar'
    } elseif ($engine -like 'lzma2*') {
        $restored = Join-Path $work ("restored_" + ($engine -replace '[^a-zA-Z0-9]', '_') + '.tar')
        if (Test-Path -LiteralPath $restored) { Remove-Item -LiteralPath $restored -Force }
        $dArgs = @('xz-unpack', $archive, $restored)
        $d = Invoke-Process -File $exe -Arguments $dArgs -WorkingDirectory $work
    } else {
        $restored = Join-Path $work ("restored_" + ($engine -replace '[^a-zA-Z0-9]', '_') + '.tar')
        if (Test-Path -LiteralPath $restored) { Remove-Item -LiteralPath $restored -Force }
        $dArgs = @('zpaq-unpack', $archive, $restored)
        $d = Invoke-Process -File $exe -Arguments $dArgs -WorkingDirectory $work
    }

    $shaOk = $false
    $restoredBytes = 0
    if ($d.ExitCode -eq 0 -and (Test-Path -LiteralPath $restored)) {
        $restoredBytes = (Get-Item -LiteralPath $restored).Length
        $restoredHash = (Get-FileHash -LiteralPath $restored -Algorithm SHA256).Hash
        $shaOk = ($restoredHash -eq $tarHash)
    }

    $res = [pscustomobject]@{
        corpus          = $Tag
        input_bytes     = $tarBytes
        engine          = $engine
        settings        = $settings
        archive_bytes   = $archiveBytes
        ratio           = [math]::Round($tarBytes / $archiveBytes, 4)
        saved_pct       = [math]::Round((1 - $archiveBytes / $tarBytes) * 100, 2)
        compress_s      = $c.Seconds
        compress_mbs    = [math]::Round(($tarBytes / 1MB) / [math]::Max($c.Seconds, 0.001), 2)
        compress_peak_mb = $c.PeakMB
        decompress_s    = $d.Seconds
        decompress_mbs  = [math]::Round(($tarBytes / 1MB) / [math]::Max($d.Seconds, 0.001), 2)
        decompress_peak_mb = $d.PeakMB
        sha256_ok       = $shaOk
        restored_bytes  = $restoredBytes
        decompress_exit = $d.ExitCode
        error           = if ($d.ExitCode -ne 0) { $d.StdErr } else { '' }
    }
    $results += $res
    if (Test-Path -LiteralPath $outDir) { Remove-Item -LiteralPath $outDir -Recurse -Force -ErrorAction SilentlyContinue }
    if ($restored -and (Test-Path -LiteralPath $restored)) { Remove-Item -LiteralPath $restored -Force -ErrorAction SilentlyContinue }
}

$jsonPath = Join-Path $bench ("results_$Tag.json")
$results | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $jsonPath -Encoding utf8
$results | Select-Object engine, @{n='archive_MiB';e={[math]::Round($_.archive_bytes/1MB,2)}}, ratio, saved_pct, compress_s, compress_mbs, compress_peak_mb, decompress_s, decompress_mbs, decompress_peak_mb, sha256_ok |
    Format-Table -AutoSize | Out-String -Width 220 | Write-Host
Write-Host "saved: $jsonPath"