param(
    [string]$OutputDir = (Join-Path $PSScriptRoot "Assets")
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null

function New-QuickToolsBitmap {
    param([int]$Size)

    $bitmap = [System.Drawing.Bitmap]::new($Size, $Size)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $graphics.Clear([System.Drawing.Color]::Transparent)

    $radius = [Math]::Max(2.0, $Size * 0.22)
    $rect = [System.Drawing.RectangleF]::new(0, 0, $Size, $Size)
    $path = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $diameter = $radius * 2
    $path.AddArc(0, 0, $diameter, $diameter, 180, 90)
    $path.AddArc($Size - $diameter, 0, $diameter, $diameter, 270, 90)
    $path.AddArc($Size - $diameter, $Size - $diameter, $diameter, $diameter, 0, 90)
    $path.AddArc(0, $Size - $diameter, $diameter, $diameter, 90, 90)
    $path.CloseFigure()

    $brush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        $rect,
        [System.Drawing.Color]::FromArgb(255, 37, 99, 235),
        [System.Drawing.Color]::FromArgb(255, 124, 58, 237),
        45.0
    )
    $graphics.FillPath($brush, $path)

    $bolt = @(
        [System.Drawing.PointF]::new($Size * 0.56, $Size * 0.10),
        [System.Drawing.PointF]::new($Size * 0.24, $Size * 0.55),
        [System.Drawing.PointF]::new($Size * 0.46, $Size * 0.55),
        [System.Drawing.PointF]::new($Size * 0.38, $Size * 0.90),
        [System.Drawing.PointF]::new($Size * 0.76, $Size * 0.43),
        [System.Drawing.PointF]::new($Size * 0.53, $Size * 0.43)
    )
    $graphics.FillPolygon([System.Drawing.Brushes]::White, $bolt)

    $path.Dispose()
    $brush.Dispose()
    $graphics.Dispose()
    return $bitmap
}

function Save-Png {
    param([System.Drawing.Bitmap]$Bitmap, [string]$Path)
    $Bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
}

$square44 = New-QuickToolsBitmap 44
Save-Png $square44 (Join-Path $OutputDir "Square44x44Logo.png")
$square44.Dispose()

$square150 = New-QuickToolsBitmap 150
Save-Png $square150 (Join-Path $OutputDir "Square150x150Logo.png")
$square150.Dispose()

$storeLogo = New-QuickToolsBitmap 50
Save-Png $storeLogo (Join-Path $OutputDir "StoreLogo.png")
$storeLogo.Dispose()

# Multi-resolution .ico (PNG-compressed frames, supported by Vista+).
$iconSizes = @(16, 24, 32, 48, 64, 128, 256)
$frames = @()
foreach ($size in $iconSizes) {
    $bitmap = New-QuickToolsBitmap $size
    $stream = [System.IO.MemoryStream]::new()
    $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    $frames += ,@($size, $stream.ToArray())
    $stream.Dispose()
    $bitmap.Dispose()
}

$icoPath = Join-Path $OutputDir "QuickTools.ico"
$file = [System.IO.File]::Create($icoPath)
$writer = [System.IO.BinaryWriter]::new($file)
try {
    $writer.Write([UInt16]0)
    $writer.Write([UInt16]1)
    $writer.Write([UInt16]$frames.Count)

    $offset = 6 + 16 * $frames.Count
    foreach ($frame in $frames) {
        $size = [int]$frame[0]
        $data = [byte[]]$frame[1]
        $writer.Write([byte]$(if ($size -ge 256) { 0 } else { $size }))
        $writer.Write([byte]$(if ($size -ge 256) { 0 } else { $size }))
        $writer.Write([byte]0)
        $writer.Write([byte]0)
        $writer.Write([UInt16]1)
        $writer.Write([UInt16]32)
        $writer.Write([UInt32]$data.Length)
        $writer.Write([UInt32]$offset)
        $offset += $data.Length
    }
    foreach ($frame in $frames) {
        $writer.Write([byte[]]$frame[1])
    }
}
finally {
    $writer.Dispose()
    $file.Dispose()
}

Write-Host "Assets written to $OutputDir"
Get-ChildItem $OutputDir | Select-Object Name, Length
