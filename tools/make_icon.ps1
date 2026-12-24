param(
    [string]$OutDir = (Join-Path $PSScriptRoot '..\assets')
)

Add-Type -AssemblyName System.Drawing
$OutDir = [IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

function New-IconBitmap([int]$size) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    $s = [double]$size
    $pad = $s * 0.055
    $r = $s * 0.20
    $d = $r * 2.0
    $rect = New-Object System.Drawing.RectangleF([float]$pad, [float]$pad, [float]($s - $pad * 2), [float]($s - $pad * 2))
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.AddArc($rect.X, $rect.Y, [float]$d, [float]$d, 180, 90)
    $path.AddArc($rect.Right - [float]$d, $rect.Y, [float]$d, [float]$d, 270, 90)
    $path.AddArc($rect.Right - [float]$d, $rect.Bottom - [float]$d, [float]$d, [float]$d, 0, 90)
    $path.AddArc($rect.X, $rect.Bottom - [float]$d, [float]$d, [float]$d, 90, 90)
    $path.CloseFigure()
    $bgBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 47, 52, 55))
    $g.FillPath($bgBrush, $path)

    $penColor = [System.Drawing.Color]::FromArgb(255, 245, 244, 240)
    $pen = New-Object System.Drawing.Pen($penColor, [float]($s * 0.075))
    $pen.StartCap = [System.Drawing.Drawing2D.LineCap]::Round
    $pen.EndCap = [System.Drawing.Drawing2D.LineCap]::Round

    $cx = $s / 2.0
    $bars = @(
        @(0.46, 0.33),
        @(0.34, 0.50),
        @(0.22, 0.67)
    )
    foreach ($bar in $bars) {
        $w = $s * [double]$bar[0]
        $y = $s * [double]$bar[1]
        $g.DrawLine($pen, [float]($cx - $w / 2.0), [float]$y, [float]($cx + $w / 2.0), [float]$y)
    }

    $pen.Dispose()
    $bgBrush.Dispose()
    $path.Dispose()
    $g.Dispose()
    return $bmp
}

function Get-PngBytes($bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bytes = [byte[]]$ms.ToArray()
    $ms.Dispose()
    return ,$bytes
}

$sizes = @(16, 24, 32, 48, 64, 128, 256)
$frames = @{}
foreach ($sz in $sizes) {
    $bmp = New-IconBitmap $sz
    $frames[$sz] = Get-PngBytes $bmp
    if ($sz -eq 256) {
        $bmp.Save((Join-Path $OutDir 'icon_256.png'), [System.Drawing.Imaging.ImageFormat]::Png)
    }
    $bmp.Dispose()
}

$icoPath = Join-Path $OutDir 'icon.ico'
$fs = [IO.File]::Create($icoPath)
$bw = New-Object IO.BinaryWriter($fs)
$bw.Write([uint16]0)
$bw.Write([uint16]1)
$bw.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
foreach ($sz in $sizes) {
    $data = [byte[]]$frames[$sz]
    $bw.Write([byte]$(if ($sz -ge 256) { 0 } else { $sz }))
    $bw.Write([byte]$(if ($sz -ge 256) { 0 } else { $sz }))
    $bw.Write([byte]0)
    $bw.Write([byte]0)
    $bw.Write([uint16]1)
    $bw.Write([uint16]32)
    $bw.Write([uint32]$data.Length)
    $bw.Write([uint32]$offset)
    $offset += $data.Length
}
foreach ($sz in $sizes) {
    $data = [byte[]]$frames[$sz]
    $bw.Write($data, 0, $data.Length)
}
$bw.Dispose()
$fs.Dispose()

Write-Output "icon.ico  $((Get-Item -LiteralPath $icoPath).Length) bytes"
Write-Output "icon_256.png  $((Get-Item -LiteralPath (Join-Path $OutDir 'icon_256.png')).Length) bytes"