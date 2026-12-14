@chcp 65001 >nul
@echo off
cd /d "%~dp0"
where node >nul 2>nul
if errorlevel 1 goto :no_node
node login-helper.mjs %*
echo.
echo [exited]
pause
exit /b 0
:no_node
echo Node.js 18+ not found. Install from https://nodejs.org and add it to PATH.
pause
exit /b 1
