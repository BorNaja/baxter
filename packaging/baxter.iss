; The Windows installer, for the current user only, so that it needs no administrator.
; Call it as: ISCC /DVersion=0.1.0 /DBinary=C:\path\baxter.exe /O<folder> /F<name> baxter.iss

#ifndef Version
  #error Version is not set
#endif
#ifndef Binary
  #error Binary is not set
#endif

[Setup]
; Never change it: updates and the uninstaller find the app by it
AppId={{288B5DE0-49C5-4659-B1B7-DA1EE61AB656}
AppName=baxter
AppVersion={#Version}
AppPublisher=BorNaja
AppPublisherURL=https://github.com/BorNaja/baxter
VersionInfoVersion={#Version}
PrivilegesRequired=lowest
DefaultDirName={autopf}\baxter
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\baxter.ico
UninstallDisplayIcon={app}\baxter.exe
UninstallDisplayName=baxter
WizardStyle=modern
SolidCompression=yes

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "{#Binary}"; DestDir: "{app}"; DestName: "baxter.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\baxter"; Filename: "{app}\baxter.exe"
Name: "{autodesktop}\baxter"; Filename: "{app}\baxter.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\baxter.exe"; Description: "{cm:LaunchProgram,baxter}"; Flags: nowait postinstall skipifsilent
