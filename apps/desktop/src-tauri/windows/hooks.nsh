SilentInstall silent

!macro NSIS_HOOK_POSTINSTALL
  Exec '"$INSTDIR\folio-desktop.exe"'
!macroend
