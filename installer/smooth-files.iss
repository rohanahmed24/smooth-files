; Smooth Files per-user installer (Inno Setup 6)
; Build with scripts/build-installer.ps1. All outputs stay under target/installer.

#ifndef AppVersion
  #define AppVersion "0.4.0"
#endif
#ifndef AppVersionNumeric
  #define AppVersionNumeric "0.4.0.0"
#endif

#define AppName "Smooth Files"
#define AppPublisher "Smooth Files contributors"
#define AppExe "smooth-files.exe"
#define AppIcon "smooth-files.ico"

[Setup]
AppId={{7E2B6D3A-4C1F-4B8E-9A6D-2F5C1E8B7A90}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
VersionInfoVersion={#AppVersionNumeric}
VersionInfoCompany={#AppPublisher}
VersionInfoDescription={#AppName} Setup
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersionNumeric}
DefaultDirName={localappdata}\SmoothFiles
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
OutputDir=..\target\installer
OutputBaseFilename=SmoothFiles-Setup-v{#AppVersion}-x64
SetupIconFile=..\crates\smooth-files\res\smooth-files.ico
UninstallDisplayIcon={app}\{#AppIcon}
UninstallDisplayName={#AppName} {#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "background"; Description: "Start in background for instant Win+E"; GroupDescription: "Startup"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\crates\smooth-files\res\{#AppIcon}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; IconFilename: "{app}\{#AppIcon}"; Comment: "{#AppName}"
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; IconFilename: "{app}\{#AppIcon}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "SmoothFiles"; ValueData: """{app}\{#AppExe}"" --background"; Flags: uninsdeletevalue; Tasks: background

[Run]
Filename: "{app}\{#AppExe}"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

[Code]
procedure QuitSmoothFiles();
var
  ExePath: String;
  ResultCode: Integer;
begin
  ExePath := ExpandConstant('{app}\smooth-files.exe');
  if FileExists(ExePath) then
    Exec(ExePath, '--quit', ExpandConstant('{app}'), 0, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  QuitSmoothFiles();
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    QuitSmoothFiles();
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'SmoothFiles');
  end;
end;
