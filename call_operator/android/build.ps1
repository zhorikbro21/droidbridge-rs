[CmdletBinding()]
param([string]$SdkRoot = $env:ANDROID_HOME)
$ErrorActionPreference = 'Stop'
if (-not $SdkRoot) { $SdkRoot = $env:ANDROID_SDK_ROOT }
if (-not $SdkRoot) { throw 'Set ANDROID_HOME or pass -SdkRoot.' }
$android = Join-Path $SdkRoot 'platforms/android-36/android.jar'
$d8 = Join-Path $SdkRoot 'build-tools/36.0.0/d8.bat'
foreach ($tool in @($android, $d8)) {
    if (-not (Test-Path -LiteralPath $tool -PathType Leaf)) { throw "Missing Android SDK component: $tool" }
}
$out = Join-Path $PSScriptRoot 'build'
$stage = Join-Path $out ([Guid]::NewGuid().ToString('N'))
$classes = Join-Path $stage 'classes'
$null = New-Item -ItemType Directory -Path $classes -Force
$src = @(Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'src') -Recurse -File -Filter '*.java' | ForEach-Object FullName)
try {
    & javac -encoding UTF-8 --release 8 -classpath $android -d $classes @src
    if ($LASTEXITCODE) { throw 'javac failed' }
    $javaJar = Join-Path $stage 'classes.jar'
    & jar cf $javaJar -C $classes '.'
    if ($LASTEXITCODE) { throw 'jar failed' }
    $dexJar = Join-Path $stage 'call-audio.jar'
    & $d8 --min-api 34 --lib $android --output $dexJar $javaJar
    if ($LASTEXITCODE) { throw 'd8 failed' }
    $dest = Join-Path $out 'call-audio.jar'
    Copy-Item -LiteralPath $dexJar -Destination $dest -Force
    Get-Item -LiteralPath $dest | Select-Object FullName,Length
} finally {
    $resolved = (Resolve-Path -LiteralPath $stage).Path
    $outPath = (Resolve-Path -LiteralPath $out).Path
    if ([IO.Path]::GetDirectoryName($resolved) -eq $outPath) {
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
