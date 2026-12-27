# Сборка release-версии ymusic.
# dlltool.exe + as.exe (MinGW binutils) нужны rustc для raw-dylib (windows-sys).
$mingw = Join-Path $env:USERPROFILE ".cargo\tools\mingw64\bin"
if (Test-Path $mingw) {
    $env:PATH = "$mingw;$env:PATH"
} else {
    Write-Warning "Не найден $mingw — если сборка упадёт на dlltool, установите MinGW-w64 binutils и добавьте его в PATH."
}
cargo build --release --manifest-path (Join-Path $PSScriptRoot "Cargo.toml")
if ($LASTEXITCODE -eq 0) {
    Write-Host "Готово: $(Join-Path $PSScriptRoot 'target\release\ymusic.exe')"
}
exit $LASTEXITCODE
