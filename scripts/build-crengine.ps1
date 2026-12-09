$root = (Get-Location).Path
$unix = & C:\msys64\usr\bin\cygpath.exe -u $root
$env:MSYSTEM = 'MINGW64'
& C:\msys64\usr\bin\bash.exe -lc "cd '$unix' && bash scripts/build-crengine.sh"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
