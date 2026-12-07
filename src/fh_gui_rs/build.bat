@echo off
rem Builds gui.exe (Rust) and copies it next to fh_loader.exe.
rem Rust (windows-gnu) is taken from the environment: CARGO_HOME, RUSTUP_HOME and %CARGO_HOME%\bin in PATH.
rem Build files go to %TEMP%\fh_gui_build (drive F: has little free space).
setlocal
if defined CARGO_HOME set "PATH=%CARGO_HOME%\bin;%PATH%"
where cargo >nul 2>&1 || (echo cargo not found. Set CARGO_HOME / RUSTUP_HOME and add %%CARGO_HOME%%\bin to PATH. & goto :fail)
rem Clean PATH: another gcc on PATH (w64devkit, MSYS2...) would be taken as the linker and fail (no libgcc_eh).
for /f "delims=" %%C in ('where cargo') do (set "CARGO_BIN=%%~dpC" & goto :gotcargo)
:gotcargo
set "PATH=%CARGO_BIN%;%SystemRoot%\system32;%SystemRoot%"
set "T=%TEMP%\fh_gui_build"
cd /d "%~dp0"

rem windows-gnu Rust needs dlltool + as.exe (MinGW) for raw-dylib imports: dlltool\ is a pure-Rust stand-in.
echo === 1/2 dlltool helper
set "CARGO_TARGET_DIR=%T%\dlltool"
cargo build --release --manifest-path dlltool\Cargo.toml || goto :fail
if not exist "%T%\bin" mkdir "%T%\bin"
copy /y "%T%\dlltool\release\dlltool.exe" "%T%\bin\dlltool.exe" >nul
set "PATH=%T%\bin;%PATH%"

echo === 2/2 gui.exe
set "CARGO_TARGET_DIR=%T%\main"
cargo build --release || goto :fail
copy /y "%T%\main\release\gui.exe" "%~dp0..\build\gui.exe" >nul || goto :fail
echo.
echo ===== OK: %~dp0..\build\gui.exe
if /i not "%~1"=="nopause" pause
exit /b 0

:fail
echo.
echo ===== BUILD FAILED
if /i not "%~1"=="nopause" pause
exit /b 1
