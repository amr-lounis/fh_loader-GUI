@echo off
rem Builds fh_loader.exe and QSaharaServer.exe from the C sources with w64devkit (gcc).
rem The new exes go to src\build\ (the Qualcomm exes in fh_loader\ are not touched).
rem   build_c_tools.bat [nopause]       gcc is taken from PATH: add <w64devkit>\bin to the PATH environment variable.
setlocal
where gcc >nul 2>&1 || (echo gcc not found. Add the w64devkit\bin folder to the PATH environment variable. & goto :fail)
set "OUT=%~dp0build"
if not exist "%OUT%" mkdir "%OUT%"
set "CFLAGS=-O2 -std=gnu11 -fcommon -w -s -static"

echo === 1/2 QSaharaServer.exe
cd /d "%~dp0QSaharaServer\src" || goto :fail
gcc %CFLAGS% -DWINDOWSPC comm.c external_utils.c kickstart.c kickstart_log.c kickstart_utils.c sahara_protocol.c windows_utils.c -o "%OUT%\QSaharaServer.exe" || goto :fail

echo === 2/2 fh_loader.exe
cd /d "%~dp0fh_loader" || goto :fail
gcc %CFLAGS% fh_loader.c -o "%OUT%\fh_loader.exe" || goto :fail

echo.
echo ===== OK: %OUT%\QSaharaServer.exe and fh_loader.exe
if /i not "%~1"=="nopause" pause
exit /b 0

:fail
echo.
echo ===== BUILD FAILED
if /i not "%~1"=="nopause" pause
exit /b 1
