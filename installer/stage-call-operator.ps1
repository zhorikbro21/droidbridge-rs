[CmdletBinding()]
param(
    [string]$Python = 'python.exe',
    [string]$Destination = (Join-Path $PSScriptRoot '../target/operator-package/call_operator'),
    [string]$AndroidSdk = $env:ANDROID_HOME
)

$ErrorActionPreference = 'Stop'
$source = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../call_operator')).Path
$stage = [IO.Path]::GetFullPath($Destination)
if (Test-Path -LiteralPath $stage) {
    throw "Use a new staging directory: $stage"
}
$base = & $Python -I -c 'import sys, tkinter; assert sys.version_info[:2] == (3,13); print(sys.base_prefix)'
if ($LASTEXITCODE -ne 0 -or -not $base) { throw 'A full Windows CPython 3.13 installation with Tk is required.' }
$base = [string]$base
& (Join-Path $source 'android/build.ps1') -SdkRoot $AndroidSdk
$jar = Join-Path $source 'android/build/call-audio.jar'
if (-not (Test-Path -LiteralPath $jar -PathType Leaf)) { throw 'Missing Android call-audio.jar.' }

$runtime = Join-Path $stage 'runtime'
$dex = Join-Path $stage 'android/build'
$null = New-Item -ItemType Directory -Path $runtime,$dex -Force
foreach ($name in 'operator_ui.py','phone_link.py','openai_live.py','requirements-live.txt','operator-prompt.txt','README.md') {
    Copy-Item -LiteralPath (Join-Path $source $name) -Destination $stage
}
Copy-Item -LiteralPath $jar -Destination $dex
# CPython's embeddable ZIP omits Tk. Stage the normal relocatable runtime and
# its Tcl/Tk libraries, excluding the build machine's installed site packages.
foreach ($name in 'python.exe','pythonw.exe','python3.dll','python313.dll','LICENSE.txt') {
    Copy-Item -LiteralPath (Join-Path $base $name) -Destination $runtime
}
Get-ChildItem -LiteralPath $base -Filter 'vcruntime*.dll' -File | Copy-Item -Destination $runtime
foreach ($name in 'Lib','DLLs','tcl') {
    & robocopy.exe (Join-Path $base $name) (Join-Path $runtime $name) /E /XD site-packages __pycache__ test tests /XF *.pyc /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "Failed to copy Python $name." }
}
$site = Join-Path $runtime 'Lib/site-packages'
& $Python -I -m pip install --disable-pip-version-check --no-compile --no-deps --only-binary=:all: --target $site -r (Join-Path $stage 'requirements-live.txt')
if ($LASTEXITCODE -ne 0) { throw 'Unable to stage the Live adapter dependencies.' }
& (Join-Path $runtime 'python.exe') -I -c 'import pathlib,sys,tkinter,websockets; assert pathlib.Path(websockets.__file__).resolve().is_relative_to(pathlib.Path(sys.executable).parent.resolve()); root=tkinter.Tk(); root.withdraw(); root.destroy()'
if ($LASTEXITCODE -ne 0) { throw 'Packaged Python, Tcl/Tk or websockets verification failed.' }
Write-Output "Staged DroidBridge call operator in $stage"
