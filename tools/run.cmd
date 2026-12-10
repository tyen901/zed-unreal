@echo off
setlocal
set "TOOL=%~dp0target\release\zed-unreal.exe"
if not exist "%TOOL%" (
  echo Rebuild Unreal Engine Workspace in Zed to build its native tool. 1>&2
  exit /b 1
)
"%TOOL%" "%ZED_UNREAL_ACTION%"
exit /b %errorlevel%
