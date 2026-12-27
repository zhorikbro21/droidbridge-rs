; Inno Setup script for DroidBridge (droidbridge-rs)
; First run stage-call-operator.ps1 with full Windows Python 3.13, JDK and Android SDK.
; Then run ISCC.exe droidbridge.iss. /DOperatorDir overrides the staged sidecar.
; Bundles: droidbridge_rs.exe + adb + scrcpy (all runtime deps)

#define MyAppName "DroidBridge"
; Release CI passes /DMyAppVersion from the tag (v-prefixed stripped).
; Local manual builds default below — bump before tagging a release.
#ifndef MyAppVersion
#define MyAppVersion "0.1.2"
#endif
#define MyAppExe "droidbridge_rs.exe"

; paths are overridable from the command line: ISCC /DSrcExe=... etc.
#ifndef SrcExe
#define SrcExe "C:\Users\MasterXP\Documents\droidbridge-rs\target\release"
#endif
#ifndef SrcScrcpy
#define SrcScrcpy "C:\Soft\android\scrcpy-win64-v5.2"
#endif
#ifndef DocsDir
#define DocsDir "C:\Users\MasterXP\Documents\droidbridge-rs"
#endif
#ifndef OutputDir
#define OutputDir "C:\Soft\android\PC_bridge"
#endif
#ifndef OperatorDir
#define OperatorDir DocsDir + "\target\operator-package\call_operator"
#endif

[Setup]
AppId={{7E1C4B2A-9D33-4F58-8A21-C6B5E0D4A7F9}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher=DroidBridge contributors
DefaultDirName={autopf}\DroidBridge
DefaultGroupName=DroidBridge
UninstallDisplayIcon={app}\{#MyAppExe}
OutputDir={#OutputDir}
OutputBaseFilename=droidbridge-setup-{#MyAppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=admin
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start DroidBridge tray when Windows starts"; GroupDescription: "Autostart:"
Name: "desktopicon"; Description: "Desktop shortcut"; GroupDescription: "Additional icons:"; Flags: unchecked

[Files]
Source: "{#SrcExe}\{#MyAppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#OperatorDir}\*"; DestDir: "{app}\call_operator"; Flags: ignoreversion recursesubdirs
Source: "{#SrcScrcpy}\scrcpy.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\adb.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\SDL3.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\AdbWinApi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\AdbWinUsbApi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\avcodec-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\avformat-63.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\avutil-61.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\swresample-7.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\libusb-1.0.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SrcScrcpy}\scrcpy-server"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DocsDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DocsDir}\config.example.json"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DocsDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Registry]
; tray autostart on Windows login (removed on uninstall)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; \
    ValueName: "DroidBridgeRs"; ValueData: """{app}\{#MyAppExe}"""; \
    Tasks: autostart; Flags: uninsdeletevalue

[Icons]
Name: "{group}\DroidBridge"; Filename: "{app}\{#MyAppExe}"
Name: "{group}\DroidBridge Settings"; Filename: "{app}\{#MyAppExe}"; Parameters: "--settings"
Name: "{group}\DroidBridge — Голосовой оператор"; Filename: "{app}\{#MyAppExe}"; Parameters: "--call-operator"
Name: "{autodesktop}\DroidBridge"; Filename: "{app}\{#MyAppExe}"; Tasks: desktopicon

[Run]
; register the Bluetooth auto-connect scheduled task (always, hidden)
Filename: "{app}\{#MyAppExe}"; Parameters: "--install"; Flags: runhidden
; optional desktop shortcut file creation is handled by [Icons]/[Tasks]
Filename: "{app}\{#MyAppExe}"; Description: "Launch DroidBridge now"; \
    Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\{#MyAppExe}"; Parameters: "--uninstall"; Flags: runhidden; RunOnceId: "DelBtTask"
