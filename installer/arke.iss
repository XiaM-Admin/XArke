; Xarke's installer (Inno Setup 6.7.4 or later; 6.6 brought dark mode).
;
;   iscc /DAppVersion=0.4.0 /DArch=x64 /DSourceExe=..\dist\xarke-0.4.0.exe /O..\dist installer\arke.iss
;
; `cargo xtask build` runs this when Inno Setup is installed. It installs for the current user by
; default (%LOCALAPPDATA%\Programs\Xarke, no administrator approval); the first dialog also offers
; "all users" (Program Files). Besides the files it only writes the uninstall entry Windows lists
; under Settings > Apps.
;
; Xarke's own updater runs a newer setup with /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
; /NOREDIRECTIONGUARD, and /LAUNCH to start Arke again when it is done (with /BACKGROUND: in the
; background, no window). Without /LAUNCH (Arke was quit) nothing starts; the next start is the new
; version.
;
; RedirectionGuard (#406): Inno Setup 6.7.0 and later turn on this Windows mitigation for Setup,
; and a process with it can't follow junctions a standard user made (Scoop's `current`: os error
; 448). 6.7.0 to 6.7.3 pass it on to the Arke started by [Run], and so does 6.7.4 when Setup didn't
; have to ask for elevation, as in a per-user install; Arke then starts itself again through the
; desktop shell (redirection_guard.rs). An update is per-user and silent, so the updater turns the
; mitigation off for it (/NOREDIRECTIONGUARD); an install started by hand keeps it.
; Uninstalling runs `arke.exe --uninstall --quiet` first, which undoes what Arke changed itself
; (the search service, "Open folders in Arke", saved passwords, its data folders). Settings are
; kept or removed as asked; /KEEPSETTINGS or /REMOVESETTINGS answer for the in-app "Remove Arke".

; 6.7.0 to 6.7.3 pass RedirectionGuard on to the programs [Run] starts (see above).
#if Ver < EncodeVer(6,7,4)
  #error Inno Setup 6.7.4 or later is needed (6.7.0 to 6.7.3 pass RedirectionGuard on to Arke, #406)
#endif

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
; Previews only: /DWizardMode=light or dark; releases follow Windows (dynamic).
#ifndef WizardMode
  #define WizardMode "dynamic"
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=<path to arke.exe>
#endif
#if Arch == "arm64"
  #define ArchSuffix "-arm64"
  #define ArchAllowed "arm64"
#else
  #define ArchSuffix ""
  #define ArchAllowed "x64compatible"
#endif

[Setup]
AppId={{3593FF9D-559F-4CAF-98F5-21A310C846D4}
AppName=Xarke
AppVersion={#AppVersion}
AppVerName=Xarke {#AppVersion}
AppPublisher=Xarke contributors
AppPublisherURL=https://github.com/XiaM-Admin/XArke
AppSupportURL=https://github.com/XiaM-Admin/XArke/issues
AppUpdatesURL=https://github.com/XiaM-Admin/XArke/releases
VersionInfoVersion={#Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)}
VersionInfoProductName=Xarke
VersionInfoDescription=Xarke setup
DefaultDirName={autopf}\Xarke
; A copy installed before the rename lives in ...\Arke; install this one in its own folder and
; remove the old shortcuts below.
UsePreviousAppDir=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed={#ArchAllowed}
ArchitecturesInstallIn64BitMode={#ArchAllowed}
MinVersion=10.0.17763
OutputBaseFilename=xarke-{#AppVersion}{#ArchSuffix}-setup
SetupIconFile=..\crates\app\assets\brand\arke.ico
UninstallDisplayIcon={app}\xarke.exe
UninstallDisplayName=Xarke
WizardStyle=modern {#WizardMode}
WizardSizePercent=100
WizardImageFile=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
; Dynamic mode takes separate images for dark; the transparent ones work on both backgrounds.
WizardImageFileDynamicDark=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFileDynamicDark=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageAlphaFormat=defined
WizardImageStretch=no
WizardImageBackColor=$fbfbfb
WizardImageBackColorDynamicDark=$272727
Compression=lzma2/max
SolidCompression=yes
; Arke is asked to quit first (PrepareToInstall); whatever is left is closed by Windows.
CloseApplications=force
CloseApplicationsFilter=arke.exe,xarke.exe
RestartApplications=no

; Traditional and Simplified Chinese when this Inno Setup has them (they ship as unofficial
; translations in some versions).
#define ZhTw FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
#define ZhCn FileExists(CompilerPath + "Languages\ChineseSimplified.isl")

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if ZhTw
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif
#if ZhCn
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif

[Messages]
; The tasks page starts the install (no Ready page), and its button says so.
en.SelectTasksLabel2=Select the additional tasks you would like Setup to perform while installing [name], then click Install.

[CustomMessages]
en.KeepSettings=Keep your Xarke settings, pinned folders and workspaces for next time?
#if ZhTw
zhtw.KeepSettings=要保留 Xarke 的設定、釘選的資料夾和工作區，下次安裝時繼續使用嗎？
#endif
#if ZhCn
zhcn.KeepSettings=要保留 Xarke 的设置、固定的文件夹和工作区，下次安装时继续使用吗？
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "xarke.exe"; Flags: ignoreversion

[InstallDelete]
; A copy installed before the rename: its exe and shortcuts point at the old name.
Type: files; Name: "{app}\arke.exe"
Type: files; Name: "{autoprograms}\Arke.lnk"
Type: files; Name: "{autodesktop}\Arke.lnk"
Type: files; Name: "{userstartup}\Arke.lnk"

[Icons]
Name: "{autoprograms}\Xarke"; Filename: "{app}\xarke.exe"
Name: "{autodesktop}\Xarke"; Filename: "{app}\xarke.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\xarke.exe"; Description: "{cm:LaunchProgram,Xarke}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; After an update Xarke reopens the tabs that were open (`--after-update`; 0: the old process is
; already gone, there is nothing to wait for).
Filename: "{app}\xarke.exe"; Parameters: "--after-update 0"; Check: LaunchAfterUpdate; Flags: nowait runasoriginaluser
; Updated while Xarke ran in the background with no window open: back in the background.
Filename: "{app}\xarke.exe"; Parameters: "--background"; Check: LaunchInBackground; Flags: nowait runasoriginaluser

[Code]
var
  KeepSettings: Boolean;

{ The exe this install manages: xarke.exe, or arke.exe in a copy installed before the rename. }
function AppExe(): String;
begin
  Result := ExpandConstant('{app}\xarke.exe');
  if not FileExists(Result) then
    Result := ExpandConstant('{app}\arke.exe');
end;

function HasParam(Name: String): Boolean;
begin
  Result := Pos(Uppercase(Name), Uppercase(GetCmdTail)) > 0;
end;

{ Arke's updater passes /LAUNCH so the new version starts when the silent update is done. }
function LaunchAfterUpdate: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and not HasParam('/BACKGROUND');
end;

{ /LAUNCH /BACKGROUND: Arke ran in the background with no window, and goes back to that. }
function LaunchInBackground: Boolean;
begin
  Result := WizardSilent and HasParam('/LAUNCH') and HasParam('/BACKGROUND');
end;

{ Without the Ready page, the page before it starts the install: say so on its button. }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

{ Ask a running Xarke to quit before its exe is replaced. Nothing happens when none is running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(AppExe()) then
  begin
    { Returns once Xarke is gone (up to 10 s); whatever is left is closed by Windows. }
    Exec(AppExe(), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Params: String;
  Code, I: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if HasParam('/KEEPSETTINGS') then
      KeepSettings := True
    else if HasParam('/REMOVESETTINGS') then
      KeepSettings := False
    else if UninstallSilent then
      KeepSettings := True
    else
      KeepSettings := MsgBox(CustomMessage('KeepSettings'), mbConfirmation, MB_YESNO) = IDYES;
    Params := '--uninstall --quiet';
    if KeepSettings then
      Params := Params + ' --keep-settings';
    Exec(AppExe(), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);
    { Xarke has quit, but Windows may hold its exe a moment longer: wait until it can go. }
    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\xarke.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\xarke.exe')) then
        Break;
      Sleep(500);
    end;
    { The pre-rename exe, when this was an upgrade. }
    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\arke.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\arke.exe')) then
        Break;
      Sleep(500);
    end;
  end;
end;
