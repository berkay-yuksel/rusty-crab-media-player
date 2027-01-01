; Rusty Crab Media Player - Windows installer script (Inno Setup 6 / 7)
; Build: run build-installer.bat (builds the app, then compiles this script),
; or open this file in Inno Setup and choose Build > Compile after "cargo build --release".
; Output: installer\RustyCrab-<version>-Windows-x64-Setup.exe

#define AppName "Rusty Crab Media Player"
; The version is read from Cargo.toml by build-installer.bat and passed as /DAppVer
#ifndef AppVer
  #define AppVer "1.0.0"
#endif
#define AppExe "RustyCrab.exe"

[Setup]
; Keep AppId unchanged so new versions install over the old one
AppId={{FE016769-E962-4369-AC5B-581E7B02B00E}
AppName={#AppName}
AppVersion={#AppVer}
AppVerName={#AppName} {#AppVer}
AppPublisher=Rusty Crab
DefaultDirName={autopf}\Rusty Crab
DefaultGroupName=Rusty Crab
DisableProgramGroupPage=yes
; Per-user install, no admin rights needed
; (the app also writes its file associations to the per-user registry)
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=installer
OutputBaseFilename=RustyCrab-{#AppVer}-Windows-x64-Setup
SetupIconFile=assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
; Close the app if it is running before installing/uninstalling
CloseApplications=yes
RestartApplications=no
; Language selection at startup; the chosen language also becomes the app language
ShowLanguageDialog=yes
LanguageDetectionMethod=uilanguage

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"

[CustomMessages]
en.DesktopIcon=Create a desktop shortcut
tr.DesktopIcon=Masaüstüne kısayol oluştur
en.Shortcuts=Shortcuts:
tr.Shortcuts=Kısayollar:
en.Registering=Registering file types...
tr.Registering=Dosya türleri kaydediliyor...

[Tasks]
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:Shortcuts}"

[Files]
Source: "target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "target\release\libmpv-2.dll"; DestDir: "{app}"; Flags: ignoreversion
; Vulkan loader: libmpv-2.dll needs it. It normally comes with the graphics
; driver, but is missing on PCs without one (VMs, old GPUs). Bundled so the app
; always starts; mpv falls back to Direct3D 11 if Vulkan is not supported.
Source: "target\release\vulkan-1.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
; Register file types and the "Default apps" entry (always; hidden)
Filename: "{app}\{#AppExe}"; Parameters: "--register"; StatusMsg: "{cm:Registering}"; Flags: runhidden waituntilterminated
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
; In-app updates run this setup silently; start the app again when done
Filename: "{app}\{#AppExe}"; Flags: nowait; Check: WizardSilent

[UninstallRun]
; Removes the "Open with" entries and file icon associations
Filename: "{app}\{#AppExe}"; Parameters: "--unregister"; Flags: runhidden waituntilterminated; RunOnceId: "RustyCrabUnregister"

[Code]
// Pass the selected setup language to the app: on first start the app reads
// this file, saves the language to its settings and deletes the file.
// Settings and resume positions (%APPDATA%\rust-player) are kept on uninstall.
procedure CurStepChanged(CurStep: TSetupStep);
var
  Dir: String;
begin
  if CurStep = ssPostInstall then
  begin
    Dir := ExpandConstant('{userappdata}\rust-player');
    ForceDirectories(Dir);
    SaveStringToFile(Dir + '\install_lang.txt', ActiveLanguage, False);
  end;
end;
