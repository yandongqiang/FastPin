; FastPin installer — build with Inno Setup 6's ISCC.exe (on PATH, or found under
; "C:\Program Files (x86)\Inno Setup 6" / "%LOCALAPPDATA%\Programs\Inno Setup 6"):
;   ISCC.exe installer\fastpin.iss
; Payload mirrors the portable layout: FastPin.exe + DirectML.dll + models\ocr\
; plus LICENSE / NOTICE / COPYRIGHT.snow-shot for GPL attribution, README.md for
; the source/build instructions, and LICENSE-APACHE for the vendored GPUI code.
; The models are exactly what ocr::models_dir expects next to the exe. The
; themes\ directory is loaded at runtime by gpui-kit's ThemeRegistry, so it
; ships next to the exe.
; FastPin.exe（以及按需下载的 llama.cpp）动态链接 Microsoft Visual C++ v14 运行库，
; 它不在 [Files] 里：[Code] 段在安装前检测，缺失或低于 14.40 时从微软官方地址下载
; vc_redist.x64.exe（写死 SHA-256）并运行，需要时弹 UAC。失败不中止安装，只提示。

// release.yml injects /DAppVersion=<tag>; the fallback matches Cargo.toml.
#ifndef AppVersion
#define AppVersion "0.3.0"
#endif

[Setup]
AppId={{8F3A5C2E-9B7D-4E1F-A6C3-2D5E8F0B1A47}
AppName=FastPin
AppVersion={#AppVersion}
AppPublisher=yandongqiang
AppPublisherURL=https://github.com/yandongqiang/FastPin
AppSupportURL=https://github.com/yandongqiang/FastPin/issues
AppUpdatesURL=https://github.com/yandongqiang/FastPin/releases/latest
; Default to a per-user install (no UAC prompt). The updater asks which scope
; the user wants and passes /CURRENTUSER or /ALLUSERS. UsePreviousPrivileges=no
; makes a manually launched setup ask as well instead of silently reusing the
; old per-user mode. Both install scopes are supported.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
UsePreviousPrivileges=no
DefaultDirName={autopf}\FastPin
DefaultGroupName=FastPin
OutputDir=..\dist
OutputBaseFilename=FastPin-v{#AppVersion}-x64-setup
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\FastPin.exe
SetupIconFile=..\assets\logo\fastpin.ico
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
; 开机启动由应用自身在设置页管理（HKCU，当前用户）。安装器在 /ALLUSERS
; 提权上下文里写 HKCU 会落到管理员账户，因此不再提供这个选项。
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\FastPin.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\DirectML.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\COPYRIGHT.snow-shot"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\third_party\gpui-pre\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
; OCR 模型放在 {app}\models\ocr；不要递归，避免把本地开发时的翻译模型打进安装包。
Source: "..\models\ocr\*.onnx"; DestDir: "{app}\models\ocr"; Flags: ignoreversion
Source: "..\models\ocr\*.txt"; DestDir: "{app}\models\ocr"; Flags: ignoreversion
Source: "..\themes\*"; DestDir: "{app}\themes"; Flags: ignoreversion recursesubdirs createallSubdirs

[Icons]
Name: "{group}\FastPin"; Filename: "{app}\FastPin.exe"
Name: "{group}\卸载 FastPin"; Filename: "{uninstallexe}"
Name: "{autodesktop}\FastPin"; Filename: "{app}\FastPin.exe"; Tasks: desktopicon

; 没有 [Registry] 段：开机启动由应用自身写当前用户 HKCU，旧值由
; migrate_legacy_run_value() 迁移。提权的 /ALLUSERS 安装不能在这里写 HKCU。

[InstallDelete]
; 旧版本把 OCR 模型装在 models\v6（更早）或 models\（0.8.0）；新版从 models\ocr
; 读取，删掉旧布局避免同一份模型留两份。
Type: filesandordirs; Name: "{app}\models\v6"
Type: files; Name: "{app}\models\*.onnx"
Type: files; Name: "{app}\models\*.txt"

[UninstallDelete]
; 本地翻译按需下载的模型与 OCR 模型都在 {app}\models 下（models\translate\<档位>
; 与 models\ocr），前者不在 [Files] 里，必须整棵删除，避免留下数百 MB 到 2 GB 的残留。
; llama.cpp 运行时（runtime\llama-<版本>）、录屏组件 FFmpeg
; （runtime\ffmpeg-<版本>，含编码器探测缓存）仍在 %LOCALAPPDATA%\FastPin。
; settings.json 与日志不动。注意 /ALLUSERS 卸载时 {localappdata} 是执行卸载的账户。
Type: filesandordirs; Name: "{app}\models"
Type: filesandordirs; Name: "{localappdata}\FastPin\models"
Type: filesandordirs; Name: "{localappdata}\FastPin\runtime"
; 录屏的临时分段（正常结束会删掉；异常中断时留着供以后恢复）。
Type: filesandordirs; Name: "{localappdata}\FastPin\record-tmp"

[Run]
Filename: "{app}\FastPin.exe"; Description: "{cm:LaunchProgram,FastPin}"; Flags: nowait postinstall skipifsilent

[CustomMessages]
chinesesimplified.VCRedistTitle=Microsoft Visual C++ 运行库
chinesesimplified.VCRedistDesc=本机缺少 FastPin 需要的 Microsoft Visual C++ 运行库（x64），正在从微软官网下载…
chinesesimplified.VCRedistFailed=Microsoft Visual C++ 运行库（x64）没有装上：%1%n%nFastPin 需要它才能启动。安装会继续，之后请从 https://aka.ms/vc14/vc_redist.x64.exe 下载安装 x64 版。
chinesesimplified.VCRedistDeclined=已取消管理员授权
chinesesimplified.VCRedistExit=运行库安装程序已结束，但仍检测不到（可能被取消或需要重启）
english.VCRedistTitle=Microsoft Visual C++ Runtime
english.VCRedistDesc=FastPin needs the Microsoft Visual C++ Runtime (x64), which is missing on this PC. Downloading it from Microsoft...
english.VCRedistFailed=The Microsoft Visual C++ Runtime (x64) was not installed: %1%n%nFastPin needs it to start. Setup will continue; please install the x64 runtime from https://aka.ms/vc14/vc_redist.x64.exe afterwards.
english.VCRedistDeclined=administrator approval was cancelled
english.VCRedistExit=the runtime installer finished but the runtime is still not detected (cancelled, or a restart is needed)

[Code]
const
  // Microsoft Visual C++ v14 Redistributable x64 14.52.37029.0 的带版本官方直链
  // （2026-12-07 https://aka.ms/vc14/vc_redist.x64.exe 重定向到这里；18,863,624 字节，
  // Authenticode 签名者 Microsoft Corporation）。路径里的十六进制串就是文件的 SHA-256，
  // Inno 下载后按 VCRedistSHA256 校验，不符即视为下载失败。
  VCRedistURL = 'https://download.visualstudio.microsoft.com/download/pr/78d061c5-9ef3-42ab-98ed-3309d1095dc4/9C02C9ED120F671B900E6B9471D890E3B2414117A7E53F4AE2E855466FA2B7C9/VC_redist.x64.exe';
  VCRedistSHA256 = '9c02c9ed120f671b900e6b9471d890e3b2414117a7e53f4ae2e855466fa2b7c9';
  VCRedistFile = 'vc_redist.x64.exe';
  VCRuntimeKey = 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64';
  // 最低版本 14.40：用 VS 17.10 及以后的工具集（FastPin 用 14.5x）编译的程序在更老的
  // 运行库上会在 std::mutex 里崩溃。再老就装上面这个版本。
  VCMinMajor = 14;
  VCMinMinor = 40;

var
  DownloadPage: TDownloadWizardPage;
  VCRedistDownloaded: Boolean;

function RegVCVersion(const RootKey: Integer; var Ver: Int64): Boolean;
var
  Installed, Major, Minor, Bld: Cardinal;
begin
  Result := RegQueryDWordValue(RootKey, VCRuntimeKey, 'Installed', Installed) and (Installed = 1)
    and RegQueryDWordValue(RootKey, VCRuntimeKey, 'Major', Major)
    and RegQueryDWordValue(RootKey, VCRuntimeKey, 'Minor', Minor)
    and RegQueryDWordValue(RootKey, VCRuntimeKey, 'Bld', Bld);
  if Result then
    Ver := PackVersionComponents(Word(Major), Word(Minor), Word(Bld), 0);
end;

function SysDllExists(const Name: String): Boolean;
begin
  Result := FileExists(ExpandConstant('{sys}\') + Name);
end;

// 64 位安装模式下 sys 常量指 64 位的 System32。四个 DLL 都在、且版本 >= 14.40 才算有。
function VCRedistNeeded: Boolean;
var
  Ver, MinVer: Int64;
begin
  MinVer := PackVersionComponents(VCMinMajor, VCMinMinor, 0, 0);
  if not (SysDllExists('msvcp140.dll') and SysDllExists('msvcp140_1.dll')
      and SysDllExists('vcruntime140.dll') and SysDllExists('vcruntime140_1.dll')) then
    Result := True
  else if RegVCVersion(HKLM64, Ver) or RegVCVersion(HKLM32, Ver) then
    Result := ComparePackedVersion(Ver, MinVer) < 0
  else if GetPackedVersion(ExpandConstant('{sys}\msvcp140.dll'), Ver) then
    Result := ComparePackedVersion(Ver, MinVer) < 0
  else
    Result := True;
end;

procedure InitializeWizard;
begin
  DownloadPage := CreateDownloadPage(CustomMessage('VCRedistTitle'), CustomMessage('VCRedistDesc'), nil);
end;

// 交互安装：在「准备安装」页点安装时下载，带进度条。
function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = wpReady) and not VCRedistDownloaded and VCRedistNeeded then
  begin
    DownloadPage.Clear;
    DownloadPage.Add(VCRedistURL, VCRedistFile, VCRedistSHA256);
    DownloadPage.Show;
    try
      try
        DownloadPage.Download;
        VCRedistDownloaded := True;
      except
        // 下载失败不拦安装；PrepareToInstall 会再试一次，仍失败就提示。
        Log('VC++ redist download failed: ' + GetExceptionMessage);
      end;
    finally
      DownloadPage.Hide;
    end;
  end;
end;

// 只负责把 vc_redist 跑起来；装没装上由调用方重新检测决定（ShellExec 不保证返回退出码）。
function RunVCRedist(var Reason: String): Boolean;
var
  F, Params: String;
  Code: Integer;
begin
  F := ExpandConstant('{tmp}\') + VCRedistFile;
  if WizardSilent then
    Params := '/install /quiet /norestart'
  else
    Params := '/install /passive /norestart';
  // 默认是不提权的当前用户安装，运行库需要管理员：用 runas 弹 UAC。
  if IsAdmin then
    Result := Exec(F, Params, '', SW_SHOW, ewWaitUntilTerminated, Code)
  else
    Result := ShellExec('runas', F, Params, '', SW_SHOW, ewWaitUntilTerminated, Code);
  if Result then
    Log(Format('VC++ redist finished (code %d)', [Code]))
  else if Code = 1223 then
    Reason := CustomMessage('VCRedistDeclined')
  else
    Reason := SysErrorMessage(Code);
end;

// 静默安装（含应用内更新）不经过 NextButtonClick 的下载页，在这里补下载。
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Reason: String;
  Ok: Boolean;
begin
  Result := '';
  NeedsRestart := False;
  if not VCRedistNeeded then
    Exit;
  Reason := '';
  Ok := False;
  if not VCRedistDownloaded then
  begin
    try
      DownloadTemporaryFile(VCRedistURL, VCRedistFile, VCRedistSHA256, nil);
      VCRedistDownloaded := True;
    except
      Reason := GetExceptionMessage;
    end;
  end;
  if VCRedistDownloaded then
    Ok := RunVCRedist(Reason);
  // 以重新检测为准：跑完了但仍检测不到（用户在 vc_redist 里点了取消、需要重启等）。
  if Ok and VCRedistNeeded then
  begin
    Ok := False;
    Reason := CustomMessage('VCRedistExit');
  end;
  if not Ok then
  begin
    Log('VC++ redist not installed: ' + Reason);
    SuppressibleMsgBox(FmtMessage(CustomMessage('VCRedistFailed'), [Reason]), mbError, MB_OK, IDOK);
  end;
  // 不中止安装：返回空串。
end;
