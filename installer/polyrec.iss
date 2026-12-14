; Inno Setup script for PolyRec. Compiled in CI via `iscc /DMyAppVersion=X.Y.Z installer\polyrec.iss`
; (Inno Setup 6 ships preinstalled on GitHub's windows-latest runner image).
;
; This produces an alternative to the portable zip release: a normal
; double-click installer with a Start Menu shortcut and an Add/Remove
; Programs entry, for users who don't want to unzip and locate an exe
; themselves. The portable zip keeps being published too -- it's what
; winget/Scoop-style package managers expect.

#define MyAppName "PolyRec"
#define MyAppPublisher "yusukensanta"
#define MyAppURL "https://github.com/yusukensanta/polyrec"
#define MyAppExeName "polyrec.exe"
; Same line as in NOTICE (build.rs reads it from there for polyrec.exe).
#define MyAppCopyright "Copyright © 2026 yusukensanta"

#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif

; The exe to install. CI's pull-request check compiles this script against
; the debug build instead (ci.yml).
#ifndef AppExe
  #define AppExe "..\target\release\polyrec.exe"
#endif

[Setup]
; Fixed GUID -- must never change across versions, it's how Windows/Inno Setup
; recognize "this is an upgrade of the same app" rather than a separate install.
AppId={{7F2E4C9A-3B1D-4E6F-8C2A-1D9E5F7B3A6C}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppCopyright={#MyAppCopyright}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
OutputDir=..
OutputBaseFilename=polyrec-{#MyAppVersion}-windows-x64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
LicenseFile=..\LICENSE
; release.yml asks SignPath to Authenticode-sign this installer and the
; polyrec.exe it bundles, but those requests currently fail (yearly quota),
; so both ship unsigned and SmartScreen shows "Unknown Publisher" -- see
; SECURITY.md. Downloads are verified by SHA256SUMS.txt and the build
; provenance attestation instead.
; Supports the in-app self-updater (src/self_update.rs): it launches this
; installer silently while PolyRec is (about to be) still running, so the
; installer needs to be able to close it around the file replace rather than
; just failing on a locked polyrec.exe. PolyRec usually has closed itself by
; then, which RestartApplications doesn't reopen -- see RelaunchAfterUpdate.
CloseApplications=yes
RestartApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#AppExe}"; DestDir: "{app}"; DestName: "{#MyAppExeName}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.ja.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\fonts\OFL.txt"; DestDir: "{app}"; DestName: "LICENSE-IBM-Plex.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

; "Startup: ON" in PolyRec writes this value (src/autostart.rs). Nothing is
; written here; uninstalling takes it out, so that Windows isn't left
; starting an exe that's gone.
[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "PolyRec"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
; After an in-app update, as the user (not elevated), waiting for the old copy
; to be gone (--after-update, src/single_instance.rs).
Filename: "{app}\{#MyAppExeName}"; Parameters: "--after-update"; Flags: nowait runasoriginaluser; Check: RelaunchAfterUpdate

[Code]
// The in-app updater runs this installer silently with /RELAUNCH=1 after
// closing PolyRec (INSTALLER_ARGS in src/self_update.rs), to have it open
// again once its files are replaced.
function RelaunchAfterUpdate: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;
