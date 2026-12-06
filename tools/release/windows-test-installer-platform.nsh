!define SETUP_UNSUPPORTED_PLATFORM_EXIT 50 ; ERROR_NOT_SUPPORTED

Function ReadSetupHostIdentity
  GetWinVer $0 Major
  GetWinVer $1 Minor
  GetWinVer $2 Build
  GetWinVer $3 Product
  ReadRegStr $4 HKLM64 "SOFTWARE\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
  ReadRegStr $5 HKLM64 "SYSTEM\CurrentControlSet\Control\Session Manager\Environment" "PROCESSOR_ARCHITECTURE"
FunctionEnd

Function RequireWindows11X64
  Push $0
  Push $1
  Push $2
  Push $3
  Push $4
  Push $5
  Call ReadSetupHostIdentity
  StrCmpS $0 "10" 0 unsupported
  StrCmpS $1 "0" 0 unsupported
  IntCmp $2 22000 supported_build unsupported supported_build
supported_build:
  ; NSIS 3.13 adds its own 0x80 WoW64 flag to the native product type.
  IntOp $3 $3 & 0x7F
  StrCmpS $3 "1" 0 unsupported ; VER_NT_WORKSTATION (not Server or DC)
  StrCmpS $2 $4 0 unsupported ; fail closed on an inconsistent native build
  StrCmpS $5 "AMD64" 0 unsupported ; native machine, not process or caller environment
  Pop $5
  Pop $4
  Pop $3
  Pop $2
  Pop $1
  Pop $0
  Return
unsupported:
  IfSilent unsupported_exit
  MessageBox MB_OK|MB_ICONSTOP "易辰 ${PAYLOAD_VERSION} 仅支持 Windows 11（x64）。请在使用 x64 处理器的 Windows 11 电脑上重新运行安装程序。$\r$\n$\r$\n没有执行安装、升级或修复，现有程序和数据未更改。"
unsupported_exit:
  SetErrorLevel ${SETUP_UNSUPPORTED_PLATFORM_EXIT}
  Quit
FunctionEnd
