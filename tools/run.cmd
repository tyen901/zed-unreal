@echo off
setlocal
set "ZED_UNREAL_CACHE=%~1\extensions\work\unreal-engine-workspace\native"
set "RUST_BIN=%CARGO_HOME%"
if not defined RUST_BIN set "RUST_BIN=%USERPROFILE%\.cargo"
set "RUST_BIN=%RUST_BIN%\bin\cargo.exe"
if exist "%RUST_BIN%" goto run
set "RUST_BIN=cargo.exe"
where cargo.exe >nul 2>nul
if errorlevel 1 (
  echo Install Rust using rustup to use Unreal tasks in Zed. 1>&2
  exit /b 1
)
:run
if not exist "%ZED_UNREAL_CACHE%\release\zed-unreal.exe" echo Preparing the Unreal tools for this Zed profile...
"%RUST_BIN%" run --quiet --release --locked --manifest-path "%~dp0Cargo.toml" --target-dir "%ZED_UNREAL_CACHE%" -- "%ZED_UNREAL_ACTION%"
exit /b %errorlevel%
