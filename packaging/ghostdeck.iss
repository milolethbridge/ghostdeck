; GhostDeck Windows Installer (Inno Setup 6)
; Supports both system-wide Admin install (Program Files) and per-user install (%LOCALAPPDATA%\Programs)

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

#ifndef BinaryPath
  #define BinaryPath "..\target\release\ghostdeck.exe"
#endif

[Setup]
AppId={{9A7D5F2E-6E8B-4B94-9C4D-1E7C8F6A2B11}
AppName=GhostDeck
AppVersion={#AppVersion}
AppVerName=GhostDeck {#AppVersion}
AppPublisher=Milo Sheppard
AppPublisherURL=https://github.com/milolethbridge/ghostdeck
AppSupportURL=https://github.com/milolethbridge/ghostdeck/issues
AppUpdatesURL=https://github.com/milolethbridge/ghostdeck/releases
DefaultDirName={autopf}\GhostDeck
DefaultGroupName=GhostDeck
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=GhostDeck-Setup-{#AppVersion}-x64
SetupIconFile=ghostdeck.ico
UninstallDisplayIcon={app}\ghostdeck.exe
UninstallDisplayName=GhostDeck
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Default to Admin install (Program Files) with built-in dialog offering "Install for me only" (%LOCALAPPDATA%\Programs)
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog commandline
CloseApplications=yes
RestartApplications=no
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "Add GhostDeck to PATH"; GroupDescription: "System integration:"; Flags: unchecked

[Files]
Source: "{#BinaryPath}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "ghostdeck.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\GhostDeck"; Filename: "{app}\ghostdeck.exe"; IconFilename: "{app}\ghostdeck.ico"
Name: "{autodesktop}\GhostDeck"; Filename: "{app}\ghostdeck.exe"; IconFilename: "{app}\ghostdeck.ico"; Tasks: desktopicon

[Registry]
; Optional PATH registration: HKLM\SYSTEM\...\Environment in admin mode, HKCU\Environment in per-user mode
Root: HKLM; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: IsAdminInstallMode and NeedsAddPath(ExpandConstant('{app}'))
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: (not IsAdminInstallMode) and NeedsAddPath(ExpandConstant('{app}'))

[Run]
Filename: "{app}\ghostdeck.exe"; Description: "{cm:LaunchProgram,GhostDeck}"; Flags: nowait postinstall skipifsilent

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
  RootKey: Integer;
  SubKey: string;
begin
  if IsAdminInstallMode then
  begin
    RootKey := HKEY_LOCAL_MACHINE;
    SubKey := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end
  else
  begin
    RootKey := HKEY_CURRENT_USER;
    SubKey := 'Environment';
  end;

  if not RegQueryStringValue(RootKey, SubKey, 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + UpperCase(Param) + ';', ';' + UpperCase(OrigPath) + ';') = 0;
end;
