# Builds dist\CaptureBoost.exe with the C# compiler included in Windows.
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$uvVersion = '0.13.12'
$uvSha256 = '12c4aa5774d2924cbc8b9b7a6b351951f9dfc5d7f11995742ed558434114bd1d'

New-Item -ItemType Directory -Force "$root\dist", "$root\obj" | Out-Null
$source = (Get-Content "$root\launcher\Launcher.cs" -Raw).Replace('@UV_VERSION@', $uvVersion).Replace('@UV_SHA256@', $uvSha256)
Set-Content "$root\obj\Launcher.cs" $source -Encoding utf8

$csc = "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
& $csc /nologo /target:exe /platform:x64 "/out:$root\dist\CaptureBoost.exe" `
    /reference:System.IO.Compression.dll /reference:System.IO.Compression.FileSystem.dll `
    "/resource:$root\app\captureboost.py,captureboost.py" "$root\obj\Launcher.cs"
if ($LASTEXITCODE -ne 0) { throw "Compile failed" }
Write-Host "Built $root\dist\CaptureBoost.exe"
