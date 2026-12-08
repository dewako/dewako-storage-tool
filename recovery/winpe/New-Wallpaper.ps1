<#
.SYNOPSIS
  Draws the Dewako Storage Suite wallpaper for the recovery environment (a JPEG).
#>
param([Parameter(Mandatory)][string]$Path, [string]$Product = 'Dewako Storage Suite', [string]$Version = '')
Add-Type -AssemblyName System.Drawing
$w, $h = 1920, 1080
$bmp = New-Object System.Drawing.Bitmap $w, $h
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = 'AntiAlias'; $g.TextRenderingHint = 'AntiAliasGridFit'
$rect = New-Object System.Drawing.Rectangle 0, 0, $w, $h
$top = [System.Drawing.Color]::FromArgb(255, 18, 32, 58)
$bottom = [System.Drawing.Color]::FromArgb(255, 6, 10, 20)
$brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush $rect, $top, $bottom, 90
$g.FillRectangle($brush, $rect)
$accent = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 90, 160, 255))
$g.FillRectangle($accent, 120, 820, 520, 6)
$white = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(235, 255, 255, 255))
$grey = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(170, 200, 210, 230))
$g.DrawString($Product, (New-Object System.Drawing.Font 'Segoe UI', 64, ([System.Drawing.FontStyle]::Bold)), $white, 110, 680)
$g.DrawString("Recovery Environment  $Version", (New-Object System.Drawing.Font 'Segoe UI', 28), $grey, 120, 840)
$g.DrawString('Storage - Backup and restore - Clone - Partitions - Hardware diagnostics', (New-Object System.Drawing.Font 'Segoe UI', 18), $grey, 122, 900)
$codec = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object MimeType -eq 'image/jpeg'
$q = New-Object System.Drawing.Imaging.EncoderParameters 1
$q.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter ([System.Drawing.Imaging.Encoder]::Quality), 90L
$bmp.Save($Path, $codec, $q)
$g.Dispose(); $bmp.Dispose()
