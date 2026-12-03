@echo off
setlocal
pushd "%~dp0"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0uninstall.ps1"
set "result=%ERRORLEVEL%"
popd
echo.
if not "%result%"=="0" (
    echo QuickTools uninstallation failed. Exit code: %result%.
) else (
    echo QuickTools uninstallation completed.
)
pause
exit /b %result%
