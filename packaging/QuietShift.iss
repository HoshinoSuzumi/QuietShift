#ifndef AppVersion
  #define AppVersion "0.1.0+4"
#endif
#ifndef ArtifactVersion
  #define ArtifactVersion "0.1.0.4"
#endif
#ifndef AppNumericVersion
  #define AppNumericVersion "0.1.0.4"
#endif
#ifndef SourceDir
  #define SourceDir "..\dist\QuietShift"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

[Setup]
AppId={{7E4B6C91-3D28-4F9E-9A57-4C2B7D92D8E1}
AppName=QuietShift
AppVersion={#AppVersion}
AppVerName=QuietShift {#AppVersion}
AppPublisher=QuietShift
DefaultDirName={localappdata}\Programs\QuietShift
DefaultGroupName=QuietShift
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=QuietShift-win64-v{#ArtifactVersion}-setup
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\QuietShift.exe
UninstallDisplayName=QuietShift
VersionInfoVersion={#AppNumericVersion}
VersionInfoTextVersion={#AppVersion}
VersionInfoProductName=QuietShift
VersionInfoProductVersion={#AppNumericVersion}
VersionInfoProductTextVersion={#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\QuietShift.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\qs.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\publisher.pub"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\MCP.md"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\default-feed.txt"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\versions\{#AppVersion}\*"; DestDir: "{app}\versions\{#AppVersion}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#SourceDir}\skills\*"; DestDir: "{app}\skills"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\QuietShift"; Filename: "{app}\QuietShift.exe"
Name: "{autodesktop}\QuietShift"; Filename: "{app}\QuietShift.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\qs.exe"; Parameters: "activate {#AppVersion}"; Flags: runhidden waituntilterminated; StatusMsg: "Verifying and activating QuietShift {#AppVersion}..."
Filename: "{app}\QuietShift.exe"; Description: "{cm:LaunchProgram,QuietShift}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: filesandordirs; Name: "{app}\versions"
Type: files; Name: "{app}\default-feed.txt"
Type: files; Name: "{app}\state\versions.json"
Type: files; Name: "{app}\state\pending.json"
Type: files; Name: "{app}\state\notice.txt"
Type: files; Name: "{app}\state\last-error.txt"
Type: files; Name: "{app}\state\panel-error.txt"
Type: files; Name: "{app}\state\power.json"
Type: files; Name: "{app}\state\managed.json"
Type: files; Name: "{app}\state\history.json"
Type: files; Name: "{app}\state\stats.json"
Type: dirifempty; Name: "{app}\state"
Type: dirifempty; Name: "{app}"

[Code]
procedure StopRunningApp(const AppDir: string);
var
  QsExe: string;
  ResultCode: Integer;
begin
  if AppDir = '' then
    Exit;
  QsExe := AddBackslash(AppDir) + 'qs.exe';
  if FileExists(QsExe) then
  begin
    if Exec(QsExe, 'quit', AppDir, SW_HIDE, ewWaitUntilTerminated, ResultCode) then
      Sleep(600);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningApp(WizardDirValue);
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningApp(ExpandConstant('{app}'));
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  RunVal: string;
  AppExe: string;
  SettingsPath: string;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    AppExe := Lowercase(ExpandConstant('{app}\QuietShift.exe'));
    if RegQueryStringValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'QuietShift', RunVal) then
    begin
      if Pos(AppExe, Lowercase(RunVal)) > 0 then
        RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'QuietShift');
    end;

    SettingsPath := ExpandConstant('{app}\state\settings.json');
    if FileExists(SettingsPath) and (not UninstallSilent()) then
    begin
      if MsgBox('Do you want to remove your saved QuietShift settings (settings.json)?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DeleteFile(SettingsPath);
        RemoveDir(ExpandConstant('{app}\state'));
        RemoveDir(ExpandConstant('{app}'));
      end;
    end;
  end;
end;
