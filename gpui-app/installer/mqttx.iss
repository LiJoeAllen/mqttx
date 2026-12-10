#define MyAppName "MQTTX-GPUI"
#ifndef MyAppVersion
#define MyAppVersion "0.0.0"
#endif
#ifndef BinaryPath
#define BinaryPath "..\target\release\mqttx.exe"
#endif
#ifndef CliBinaryPath
#define CliBinaryPath "..\target\release\mqttx-cli.exe"
#endif
#ifndef SetupOutputDir
#define SetupOutputDir "dist-setup"
#endif

[Setup]
AppId={{6F2A9C41-3D7B-4E58-9A1C-B8E4D5F60721}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher=LiJoeAllen
AppPublisherURL=https://github.com/LiJoeAllen/mqttx
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#SetupOutputDir}
OutputBaseFilename=mqttx-v{#MyAppVersion}-x86_64-pc-windows-msvc-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\resources\icon.ico
UninstallDisplayIcon={app}\mqttx.exe
UsePreviousAppDir=yes
CloseApplications=yes
RestartApplications=no
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "chinesesimplified"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
DeleteDataPrompt=Also delete connections and settings data?
chinesesimplified.DeleteDataPrompt=是否同时删除连接与设置数据？

[Files]
Source: "{#BinaryPath}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#CliBinaryPath}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\mqttx.exe"

[Run]
Filename: "{app}\mqttx.exe"; Description: "{cm:LaunchProgram,MQTTX}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\mqttx.exe"; Flags: nowait; Check: RelaunchAfterSilent

[UninstallDelete]
Type: files; Name: "{app}\mqttx.exe.old"
Type: dirifempty; Name: "{app}"
Type: filesandordirs; Name: "{userappdata}\MQTTX-GPUI\updates"
Type: files; Name: "{userappdata}\MQTTX-GPUI\.last-update-check"

[Code]
function CmdLineParamExists(const Value: string): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Value) = 0 then
    begin
      Result := True;
      Exit;
    end;
end;

function RelaunchAfterSilent: Boolean;
begin
  Result := WizardSilent and CmdLineParamExists('/RELAUNCH=1');
end;

// MCP 客户端（OpenCode 等）会常驻 mqttx-cli.exe mcp。它是无窗口控制台进程，
// RestartManager 只能发送 WM_CLOSE 关不掉，且它占着 CLI 二进制，会让 Setup
// 在复制文件前选择 Abort，导致应用退出但 GUI/CLI 没升级。复制前强制结束 CLI，
// 保证安装包内的 mqttx.exe 与 mqttx-cli.exe 一起替换。
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Log('Terminating mqttx-cli.exe before replacing files');
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM mqttx-cli.exe /T', '',
       SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;

var
  RemoveData: Boolean;

function InitializeUninstall(): Boolean;
begin
  RemoveData := CmdLineParamExists('/REMOVEDATA');
  if (not UninstallSilent) and (not RemoveData) then
    RemoveData := SuppressibleMsgBox(CustomMessage('DeleteDataPrompt'),
      'MQTTX-GPUI', MB_YESNO, IDNO) = IDYES;
  Result := True;
end;

procedure CurUninstallStepChanged(CurStep: TUninstallStep);
begin
  if (CurStep = usPostUninstall) and RemoveData then
    DelTree(ExpandConstant('{userappdata}\MQTTX-GPUI'), True, True, True);
end;
