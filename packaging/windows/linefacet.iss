; LineFacet Desktop — Windows installer (Inno Setup 6.5+ / 7)
;
; Built by the GitHub workflow, once per architecture:
;   ISCC /DAppVersion=0.8.0 /DArch=x64   /DSourceExe=..\..\dist\x64\linefacet.exe   linefacet.iss
;   ISCC /DAppVersion=0.8.0 /DArch=x86   /DSourceExe=...                             linefacet.iss
;   ISCC /DAppVersion=0.8.0 /DArch=arm64 /DSourceExe=...                             linefacet.iss
; Output: LineFacet-Desktop_<version>_windows-<arch>-setup.exe in ..\..\dist
;
; The wizard follows the app's colours (blue -> violet artwork, white "modern" pages), speaks
; Simplified Chinese, Traditional Chinese or English (picked from Windows' language), and lets
; the user install for themselves (no admin) or for everyone. Settings, call history and
; recordings live in %APPDATA%\LineFacet and are kept on uninstall unless the user asks.

#ifndef AppVersion
  #error "Pass /DAppVersion=x.y.z"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef SourceExe
  #error "Pass /DSourceExe=<path to linefacet.exe>"
#endif

#define AppName "LineFacet"
#define AppExe "linefacet.exe"
#define Publisher "戴戴的Linux"

[Setup]
; Never change AppId: it is how upgrades find the installed copy.
AppId={{5B6EF58A-5CF6-4C1E-9E3A-6D3E9805F1A2}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#Publisher}
AppPublisherURL=https://github.com/StephenJose-Dai
AppCopyright=© 2026 {#Publisher}
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName} Desktop
VersionInfoDescription={#AppName} Desktop Setup
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableWelcomePage=no
DisableReadyPage=no
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExe}
SetupIconFile=linefacet.ico
WizardStyle=modern
WizardSizePercent=110
WizardImageFile=wizard-164.bmp,wizard-240.bmp,wizard-410.bmp
WizardSmallImageFile=wizard-small-58.bmp,wizard-small-87.bmp,wizard-small-147.bmp
; Ask "only for me" (no admin prompt) or "for all users".
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ShowLanguageDialog=auto
LanguageDetectionMethod=uilanguage
CloseApplications=yes
RestartApplications=no
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\..\dist
OutputBaseFilename=LineFacet-Desktop_{#AppVersion}_windows-{#Arch}-setup
MinVersion=10.0
#if Arch == "x64"
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#elif Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
; The 32-bit build installs everywhere, but 64-bit Windows users are steered to their own build.
ArchitecturesAllowed=x86compatible
#endif

[Languages]
Name: "chs"; MessagesFile: "lang\ChineseSimplified.isl"
Name: "cht"; MessagesFile: "lang\ChineseTraditional.isl"
Name: "en";  MessagesFile: "compiler:Default.isl"

[CustomMessages]
chs.Tagline=SIP 软电话：语音、视频通话、多方会议、短信与录音
cht.Tagline=SIP 軟電話：語音、視訊通話、多方會議、簡訊與錄音
en.Tagline=SIP softphone: voice and video calls, conferences, SMS and recording
chs.DesktopIcon=在桌面创建快捷方式
cht.DesktopIcon=在桌面建立捷徑
en.DesktopIcon=Create a desktop shortcut
chs.Shortcuts=快捷方式：
cht.Shortcuts=捷徑：
en.Shortcuts=Shortcuts:
chs.Firewall=允许 LineFacet 通过 Windows 防火墙（接听来电和视频需要）
cht.Firewall=允許 LineFacet 通過 Windows 防火牆（接聽來電和視訊需要）
en.Firewall=Allow LineFacet through Windows Firewall (needed for incoming calls and video)
chs.Network=网络：
cht.Network=網路：
en.Network=Network:
chs.Launch=立即打开 LineFacet
cht.Launch=立即開啟 LineFacet
en.Launch=Open LineFacet now
chs.KeepData=是否同时删除 LineFacet 的设置、通话记录、短信、联系人和录音？%n%n选“否”可以保留，重新安装后继续使用。
cht.KeepData=是否同時刪除 LineFacet 的設定、通話記錄、簡訊、聯絡人和錄音？%n%n選「否」可以保留，重新安裝後繼續使用。
en.KeepData=Also delete LineFacet's settings, call history, messages, contacts and recordings?%n%nChoose No to keep them for a later reinstall.
chs.WrongArch=这台电脑是 64 位 Windows，请下载 %1 版本的安装包，运行会更流畅。%n%n仍然继续安装 32 位版本吗？
cht.WrongArch=這台電腦是 64 位元 Windows，請下載 %1 版本的安裝檔，執行會更流暢。%n%n仍然繼續安裝 32 位元版本嗎？
en.WrongArch=This PC runs 64-bit Windows. The %1 installer runs better here.%n%nInstall the 32-bit version anyway?

[Messages]
chs.WelcomeLabel2=即将在你的电脑上安装 [name/ver]。%n%n[name] 是一款 SIP 软电话：语音和视频通话、多方会议、短信、文件与录音，界面和手机版一致。%n%n建议先关闭其他程序，再继续。
cht.WelcomeLabel2=即將在你的電腦上安裝 [name/ver]。%n%n[name] 是一款 SIP 軟電話：語音和視訊通話、多方會議、簡訊、檔案與錄音，介面和手機版一致。%n%n建議先關閉其他程式，再繼續。
en.WelcomeLabel2=This will install [name/ver] on your computer.%n%n[name] is a SIP softphone with voice and video calls, conferences, SMS, file sharing and recording, looking just like the mobile app.%n%nIt is recommended that you close other applications before continuing.

[Tasks]
Name: "desktopicon"; Description: "{cm:DesktopIcon}"; GroupDescription: "{cm:Shortcuts}"
Name: "firewall"; Description: "{cm:Firewall}"; GroupDescription: "{cm:Network}"; Check: IsAdminInstallMode

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "{#AppExe}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{cm:Tagline}"; AppUserModelID: "LineFacet.Desktop"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Comment: "{cm:Tagline}"; Tasks: desktopicon; AppUserModelID: "LineFacet.Desktop"

[Run]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""LineFacet"" dir=in action=allow program=""{app}\{#AppExe}"" enable=yes profile=any"; Flags: runhidden; Tasks: firewall
Filename: "{app}\{#AppExe}"; Description: "{cm:Launch}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""LineFacet"" program=""{app}\{#AppExe}"""; Flags: runhidden; RunOnceId: "DelFirewall"; Check: IsAdminInstallMode

[Code]
// First start in the installer's language: the app reads %APPDATA%\LineFacet\settings\lang.
// An existing choice is never overwritten (upgrades keep what the user picked in the app).
procedure SaveLanguage();
var
  Dir, Path, Value: String;
begin
  Dir := ExpandConstant('{userappdata}\LineFacet\settings');
  Path := Dir + '\lang';
  if FileExists(Path) then
    Exit;
  if ActiveLanguage = 'chs' then
    Value := 'simp'
  else if ActiveLanguage = 'cht' then
    Value := 'trad'
  else
    Value := 'en';
  ForceDirectories(Dir);
  SaveStringToFile(Path, Value, False);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    SaveLanguage();
end;

#if Arch == "x86"
function InitializeSetup(): Boolean;
var
  Better: String;
begin
  Result := True;
  if IsWin64 and not WizardSilent then
  begin
    if IsArm64 then
      Better := 'ARM64'
    else
      Better := 'x64';
    Result := MsgBox(FmtMessage(CustomMessage('WrongArch'), [Better]), mbConfirmation, MB_YESNO) = IDYES;
  end;
end;
#endif

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    Data := ExpandConstant('{userappdata}\LineFacet');
    if DirExists(Data) and not UninstallSilent then
      if MsgBox(CustomMessage('KeepData'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(Data, True, True, True);
  end;
end;
