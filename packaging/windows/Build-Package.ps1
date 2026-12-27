# 组装 LADON 安装包：整理文件夹 + 校验和 + zip。安装向导入口是文件夹里的 Setup.cmd。
# 用法：Build-Package.ps1 -Binary <ladon.exe 路径> [-GuiBinary <ladon-gui.exe 路径>] [-OutDir E:\LADON-dist] [-Version 0.0.4]
param(
  [Parameter(Mandatory = $true)][string]$Binary,
  [string]$GuiBinary = '',
  [string]$OutDir = 'E:\LADON-dist',
  [string]$Version = '0.5.0'
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$repo = Resolve-Path (Join-Path $here '..\..')
if (-not (Test-Path -LiteralPath $Binary)) { throw "找不到二进制：$Binary" }
$name = "LADON-$Version-Setup"
$stage = Join-Path $OutDir $name
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$map = @(
  @($Binary, 'ladon.exe'),
  @((Join-Path $repo 'LICENSE'), 'LICENSE'),
  @((Join-Path $repo 'config\default.yaml'), 'default.yaml'),
  @((Join-Path $repo 'config\examples\.LADONignore'), 'LADONignore.example'),
  @((Join-Path $repo 'logo\platform\windows\LADON_Explorer.ico'), 'LADON_Explorer.ico')
)
function Assert-PeHasIcon([string]$Path) {
  $bytes = [System.IO.File]::ReadAllBytes($Path)
  if ($bytes.Length -lt 64 -or [BitConverter]::ToUInt16($bytes, 0) -ne 0x5A4D) {
    throw "无效 PE 头：$Path"
  }
  $peOff = [BitConverter]::ToUInt32($bytes, 0x3C)
  if ($peOff + 24 -gt $bytes.Length -or [BitConverter]::ToUInt32($bytes, $peOff) -ne 0x00004550) {
    throw "无效 PE 签名：$Path"
  }
  $numSec = [BitConverter]::ToUInt16($bytes, $peOff + 6)
  $optOff = $peOff + 24
  $optSize = [BitConverter]::ToUInt16($bytes, $peOff + 20)
  $magic = [BitConverter]::ToUInt16($bytes, $optOff)
  $ddOff = if ($magic -eq 0x20B) { $optOff + 112 } elseif ($magic -eq 0x10B) { $optOff + 96 } else { throw "未知 PE OptionalHeader：$Path" }
  $rsrcRva = [BitConverter]::ToUInt32($bytes, $ddOff + 16)
  $rsrcSize = [BitConverter]::ToUInt32($bytes, $ddOff + 20)
  if ($rsrcRva -eq 0 -or $rsrcSize -lt 16) {
    throw "可执行文件缺少资源节（RT_GROUP_ICON / RT_ICON）：$Path"
  }
  $secOff = $optOff + $optSize
  $rsrcBase = $null
  for ($i = 0; $i -lt $numSec; $i++) {
    $s = $secOff + ($i * 40)
    $vSize = [BitConverter]::ToUInt32($bytes, $s + 8)
    $vAddr = [BitConverter]::ToUInt32($bytes, $s + 12)
    $rSize = [BitConverter]::ToUInt32($bytes, $s + 16)
    $rPtr = [BitConverter]::ToUInt32($bytes, $s + 20)
    $span = [Math]::Max($vSize, $rSize)
    if ($rsrcRva -ge $vAddr -and $rsrcRva -lt ($vAddr + $span)) {
      $rsrcBase = $rPtr + ($rsrcRva - $vAddr)
      break
    }
  }
  if ($null -eq $rsrcBase) { throw "无法定位资源目录：$Path" }
  $named = [BitConverter]::ToUInt16($bytes, $rsrcBase + 12)
  $byId = [BitConverter]::ToUInt16($bytes, $rsrcBase + 14)
  $ids = @()
  for ($i = 0; $i -lt $byId; $i++) {
    $entry = $rsrcBase + 16 + (($named + $i) * 8)
    $ids += [BitConverter]::ToUInt32($bytes, $entry)
  }
  if (-not ($ids -contains 3) -or -not ($ids -contains 14)) {
    throw "可执行文件缺少图标资源 RT_ICON(3)/RT_GROUP_ICON(14)：$Path（实际资源类型 ID: $($ids -join ',')）"
  }
}

Assert-PeHasIcon $Binary
if ($GuiBinary) {
  if (-not (Test-Path -LiteralPath $GuiBinary)) { throw "找不到图形程序：$GuiBinary" }
  Assert-PeHasIcon $GuiBinary
  $map += , @($GuiBinary, 'ladon-gui.exe')
}
foreach ($f in 'Setup.cmd', 'Install-LADON.ps1', 'Uninstall-LADON.ps1', 'LADON-Shell.ps1', 'LADON-Common.ps1', 'QUICKSTART.txt', 'README_TRIAL.txt') {
  $map += , @((Join-Path $here $f), $f)
}
foreach ($m in $map) {
  if (-not (Test-Path -LiteralPath $m[0])) { throw "缺少文件：$($m[0])" }
  Copy-Item -LiteralPath $m[0] -Destination (Join-Path $stage $m[1]) -Force
}
# The installer reads its version from this file, so the wizard and the uninstall entry show the built version.
Set-Content -LiteralPath (Join-Path $stage 'VERSION') -Value $Version -Encoding ASCII
$sums = Get-ChildItem -LiteralPath $stage -File | Sort-Object Name | ForEach-Object {
  '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name
}
$sums | Set-Content -LiteralPath (Join-Path $stage 'SHA256SUMS.txt') -Encoding ASCII
Write-Output "安装包目录：$stage（$((Get-ChildItem -LiteralPath $stage -File | Measure-Object).Count) 个文件）"

$zip = Join-Path $OutDir "$name.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
$h = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLower()
Write-Output ("压缩包：{0}（{1:N1} MB），SHA256：{2}" -f $zip, ((Get-Item -LiteralPath $zip).Length / 1MB), $h)
Write-Output "启动安装向导：双击 $stage\Setup.cmd（zip 需先完整解压再运行）"
