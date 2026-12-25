; Taskpill Zero-UAC Per-User Installer (Inno Setup 6)
; Installs to %LOCALAPPDATA%\Taskpill without administrator privileges.

#define MyAppName "Taskpill"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "Taskpill"
#define MyAppURL "https://github.com/Gilpendrago/taskpill"
#define MyAppExeName "taskpill.exe"

[Setup]
AppId={{8F4C2A91-6D3B-4E75-9A1C-3B7E5F0D82A4}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} v{#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
DefaultDirName={localappdata}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=Output
OutputBaseFilename=Taskpill-Setup-v{#MyAppVersion}
SetupIconFile=..\assets\taskpill.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
CloseApplications=force
CloseApplicationsFilter={#MyAppExeName}
RestartApplications=no
LicenseFile=..\LICENSE

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start Taskpill automatically when Windows starts"; Flags: checkedonce

[Files]
Source: "..\target\release\taskpill.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\taskpill_tb_tap.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"

[Registry]
; Matches HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Taskpill used by Taskpill's in-app toggle
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Taskpill"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart
; Remove legacy pre-rebrand Run entry if present
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "notchrs"; Flags: deletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Launch Taskpill"; Flags: nowait postinstall skipifsilent

[Code]
procedure CloseRunningTaskpill;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM taskpill.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(350);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM taskpill.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  CloseRunningTaskpill;
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  CloseRunningTaskpill;
  Result := True;
end;
