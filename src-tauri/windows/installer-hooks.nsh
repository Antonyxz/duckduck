; 安装完成后立即写入资源管理器右键菜单，并注册为压缩包的候选/默认打开应用；
; 卸载前清理对应注册表项。

!macro NSIS_HOOK_POSTINSTALL
  ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --register-shell'
!macroend

; 完成页默认勾选：运行 DuckDuck，同时在 Windows 允许的范围内设为默认解压应用；
; 若系统已有 UserChoice，会打开系统默认应用确认界面让用户确认。
!macro NSIS_HOOK_PREFINISHPAGE
  !undef MUI_FINISHPAGE_RUN_FUNCTION
  !define MUI_FINISHPAGE_RUN_FUNCTION RunMainWithDefaultApps
  !define MUI_FINISHPAGE_RUN_TEXT "运行 DuckDuck（并设为默认解压应用）"
!macroend

Function RunMainWithDefaultApps
  ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --set-default-ui'
  nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
FunctionEnd

!macro NSIS_HOOK_PREUNINSTALL
  ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --unregister-shell'
!macroend
