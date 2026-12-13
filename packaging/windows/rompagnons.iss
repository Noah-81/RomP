; Installer for the Windows build of Rompagnons. `make dist-windows` runs iscc on the CI's
; Windows runner, on the same staged folder the zip is made from.
;
; Per-user install, no admin rights: into %LOCALAPPDATA%\Programs\Rompagnons. That folder is
; writable by the user, which is all the built-in updater needs (self_update.rs swaps the files
; in the folder of the running exe), so an installed Rompagnons keeps updating itself in place.
;
; The uninstaller only removes what this installer put in {app}. The data folder
; %LOCALAPPDATA%\Romp is a sibling of {app}, never inside it, so it survives uninstallation.
;
; To test by hand: `make dist-windows` on a Windows machine (or run iscc on
; packaging/windows/rompagnons.iss with the payload staged), then run
; dist\Rompagnons-Setup-x86_64.exe on a Windows machine or VM as a standard user. Check: no
; elevation prompt, files in %LOCALAPPDATA%\Programs\Rompagnons, shortcuts in the Start Menu
; (and on the desktop when ticked), an entry in Settings > Apps > Installed apps, LICENSE shown
; during install. Uninstall from there: the program files go, and %LOCALAPPDATA%\Romp stays.

#define MyAppName "Rompagnons"
#define MyAppPublisher "Hucflix"
#define MyAppURL "https://github.com/Noah-81/Rompagnons"
#define MyAppExeName "rompagnons.exe"

; Overridden on the iscc command line by the Makefile.
#ifndef AppVersion
#define AppVersion "0.0.0"
#endif
#ifndef PayloadDir
#define PayloadDir "dist"
#endif
#ifndef IconFile
#define IconFile "crates\romp-app\assets\icon.ico"
#endif
#ifndef LicenseFile
#define LicenseFile "LICENSE"
#endif
#ifndef NoticeFile
#define NoticeFile "NOTICE"
#endif
#ifndef SetupOutputDir
#define SetupOutputDir "dist"
#endif

[Setup]
AppId={{7E5A2C41-9B3D-4F0E-A6C1-2D8F5B9E0A73}
AppName={#MyAppName}
AppVersion={#AppVersion}
AppVerName={#MyAppName} {#AppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
PrivilegesRequired=lowest
MinVersion=10.0
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
OutputDir={#SetupOutputDir}
OutputBaseFileName=Rompagnons-Setup-x86_64
SetupIconFile={#IconFile}
LicenseFile={#LicenseFile}
InfoBeforeFile={#NoticeFile}
DisableProgramGroupPage=yes
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "{#PayloadDir}\rompagnons.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\romp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\romp-runner.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\shaders\*"; DestDir: "{app}\shaders"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#PayloadDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#IconFile}"; DestDir: "{app}"; DestName: "icon.ico"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\icon.ico"
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"
Name: "{userdesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\icon.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
