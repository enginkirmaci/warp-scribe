; Inno Setup 6 script - per-user installer for Warp Scribe.
;
; scripts\stage-release.ps1 passes /DMyAppVersion=<version from version.toml>,
; /DMySourceDir=<staged folder> and /DMyOutputDir=<dist>; the suite's
; scripts\build\build.ps1 passes the same three defines. A manual
; `iscc /DMyAppVersion=<version> packaging\windows\warp-scribe.iss` uses the
; out fallback for source/output. There is deliberately no stale version
; fallback.

#ifndef MyAppVersion
  #error MyAppVersion is required: pass /DMyAppVersion=<version from version.toml>
#endif

#define MyAppName "Warp Scribe"
#define MyAppExeName "warp-scribe.exe"
#define MyCliExeName "warp-scribe-cli.exe"

#ifndef MySourceDir
#define MySourceDir "out"
#endif
#ifndef MyOutputDir
#define MyOutputDir "out"
#endif

[Setup]
AppId={{38C4E2B5-E78B-47BE-8243-65CB710D75AA}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher=Engin Kirmaci
; Per-user install: no elevation, no administrator rights. {localappdata}
; resolves to the current user's LocalAppData, so the default directory is
; %LOCALAPPDATA%\Programs\Warp Scribe.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Warp Scribe
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
AllowNoIcons=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#MyOutputDir}
OutputBaseFilename=warp-scribe-{#MyAppVersion}-setup-x64
SetupIconFile=warp-scribe.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2
SolidCompression=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; \
    GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; Both executables are required. The GUI is the tray app; the console client
; is installed beside it and is not given a Start Menu shortcut.
Source: "{#MySourceDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\{#MyCliExeName}"; DestDir: "{app}"; Flags: ignoreversion

; Both the app release stage and the suite's local Windows build put LICENSE,
; NOTICE, the icon and README.txt beside the exes. They are required payload,
; not optional: a packaged copy without its MIT notices must fail to build.
Source: "{#MySourceDir}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\warp-scribe.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#MySourceDir}\README.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; {userprograms} is the current user's Start Menu Programs folder, matching
; the per-user install directory.
Name: "{userprograms}\{#MyAppName}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; \
Flags: nowait postinstall skipifsilent

[Code]
// Autostart is owned by the running app (HKCU Run\WarpScribe, quoted installed
// GUI + --background). A [Registry] uninsdeletevalue entry would also create
// the value at install time, so remove it only during uninstall instead. This
// deletes no other value and needs no elevation.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'WarpScribe');
end;
