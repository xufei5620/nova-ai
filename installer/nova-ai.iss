; 安装到当前用户目录，不需要管理员权限。
; 用法：ISCC /DAppVersion=0.1.0 installer\nova-ai.iss

[Setup]
AppId={{6C2B0B7E-3C0B-4D7B-9B0E-5E1F6A0D9A51}
AppName=Nova AI
AppVersion={#AppVersion}
DefaultDirName={autopf}\Nova AI
DefaultGroupName=Nova AI
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\target\installer
OutputBaseFilename=nova-ai-setup
SetupIconFile=..\crates\nova-app\assets\nova.ico
UninstallDisplayIcon={app}\nova-app.exe
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Languages]
Name: "chinese"; MessagesFile: "ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\target\release\nova-app.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Nova AI"; Filename: "{app}\nova-app.exe"
Name: "{autodesktop}\Nova AI"; Filename: "{app}\nova-app.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\nova-app.exe"; Description: "{cm:LaunchProgram,Nova AI}"; Flags: nowait postinstall skipifsilent
