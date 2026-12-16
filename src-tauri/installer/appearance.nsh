; Tauri's standard NSIS pages keep their callbacks and native controls. The
; installer plugin lays out and paints those controls using the app palette.
!addplugindir /x86-unicode "${__FILEDIR__}\build"

!define SETUP_SURFACE "181C26"
!define SETUP_BACKGROUND "101219"
!define SETUP_TEXT "F0F2F8"

!define MUI_BGCOLOR "${SETUP_SURFACE}"
!define MUI_TEXTCOLOR "${SETUP_TEXT}"
!define MUI_INSTFILESPAGE_COLORS "${SETUP_TEXT} ${SETUP_BACKGROUND}"
!define MUI_CUSTOMFUNCTION_GUIINIT SetupStyle
!define MUI_CUSTOMFUNCTION_UNGUIINIT un.SetupStyle

LangString SetupWindowTitle 1033 "MiSide Wallpaper Setup"
LangString SetupWindowTitle 2052 "安装 MiSide Wallpaper"
LangString RemoveWindowTitle 1033 "Uninstall MiSide Wallpaper"
LangString RemoveWindowTitle 2052 "卸载 MiSide Wallpaper"
LangString SetupWelcomeTitle 1033 "Install MiSide Wallpaper"
LangString SetupWelcomeTitle 2052 "安装 MiSide Wallpaper"
LangString SetupWelcomeText 1033 "Install the live wallpaper app or update your existing installation."
LangString SetupWelcomeText 2052 "安装动态壁纸控制台。已安装的版本可以直接更新。"
LangString SetupFinishTitle 1033 "Installation complete"
LangString SetupFinishTitle 2052 "安装完成"
LangString SetupFinishText 1033 "Select Finish to close the installer."
LangString SetupFinishText 2052 "点击「完成」退出安装器。"
LangString SetupRunApp 1033 "Open MiSide Wallpaper"
LangString SetupRunApp 2052 "打开 MiSide Wallpaper"

Caption "$(SetupWindowTitle)"
UninstallCaption "$(RemoveWindowTitle)"
!define MUI_WELCOMEPAGE_TITLE "$(SetupWelcomeTitle)"
!define MUI_WELCOMEPAGE_TEXT "$(SetupWelcomeText)"
!define MUI_FINISHPAGE_TITLE "$(SetupFinishTitle)"
!define MUI_FINISHPAGE_TEXT "$(SetupFinishText)"
!define MUI_FINISHPAGE_RUN_TEXT "$(SetupRunApp)"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED

!macro SetupWindowChrome
  Push $0
  InitPluginsDir
  File /oname=$PLUGINSDIR\miside-background.bmp "${__FILEDIR__}\background.bmp"
  File /oname=$PLUGINSDIR\miside-icon.bmp "${__FILEDIR__}\title-icon.bmp"
  ${GetFileVersion} "$EXEPATH" $0
  MiSideSetup::Attach /NOUNLOAD "$PLUGINSDIR\miside-background.bmp" "$PLUGINSDIR\miside-icon.bmp" "$0"
  Pop $0
!macroend

Function SetupStyle
  !insertmacro SetupWindowChrome
FunctionEnd

Function un.SetupStyle
  !insertmacro SetupWindowChrome
FunctionEnd
