; Setup program for Windows (#961, ADR 0111), compiled with Inno Setup 6 by build.yml:
;   ISCC /DVersion=0.13.0 /DArch=amd64 /DBinary=C:\path\teams.exe /O<folder> rusty-teams.iss
; The file name must not end like the bare binary, which the update looks for: `-windows-amd64.exe`.
; `crates/ui/base/src/installed_app.rs` knows the AppId.

#define Numbers Version
#if Pos("-", Version) > 0
  #define Numbers Copy(Version, 1, Pos("-", Version) - 1)
#endif

[Setup]
AppId={{5F0B7C0E-6B0B-4B7E-9C39-8E1D2B6A7C41}
AppName=Rusty Teams
AppVersion={#Version}
AppVerName=Rusty Teams
AppPublisher=Rusty Teams
AppPublisherURL=https://rusty-teams.app
VersionInfoVersion={#Numbers}
OutputBaseFilename=rusty-teams-{#Version}-windows-{#Arch}-setup
PrivilegesRequired=lowest
DefaultDirName={autopf}\Rusty Teams
DisableProgramGroupPage=yes
DisableDirPage=auto
MinVersion=10.0
#if Arch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif
CloseApplications=force
RestartApplications=no
SetupIconFile=..\..\crates\app\assets\icon\teams-fast.ico
UninstallDisplayIcon={app}\teams.exe
UninstallDisplayName=Rusty Teams
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes

[Languages]
; Inno Setup has no Vietnamese, and Chinese only in newer versions.
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ar"; MessagesFile: "compiler:Languages\Arabic.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
Name: "pl"; MessagesFile: "compiler:Languages\Polish.isl"
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "sk"; MessagesFile: "compiler:Languages\Slovak.isl"
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"
Name: "uk"; MessagesFile: "compiler:Languages\Ukrainian.isl"
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseTraditional.isl")
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif

[CustomMessages]
en.AppRunning=Rusty Teams is running. Close it and remove it?
en.DeleteData=Also delete your messages, settings and sign-in on this PC?%n%nThis cannot be undone. Your data in Microsoft Teams stays.
ar.AppRunning=Rusty Teams قيد التشغيل. هل تريد إغلاقه وإزالته؟
ar.DeleteData=هل تريد أيضًا حذف رسائلك وإعداداتك وتسجيل دخولك على هذا الكمبيوتر؟%n%nلا يمكن التراجع عن ذلك. تبقى بياناتك في Microsoft Teams.
de.AppRunning=Rusty Teams läuft gerade. Beenden und entfernen?
de.DeleteData=Auch Ihre Nachrichten, Einstellungen und die Anmeldung auf diesem PC löschen?%n%nDas lässt sich nicht rückgängig machen. Ihre Daten in Microsoft Teams bleiben.
fr.AppRunning=Rusty Teams est en cours d’exécution. Le fermer et le supprimer ?
fr.DeleteData=Supprimer aussi vos messages, vos paramètres et votre connexion sur ce PC ?%n%nCette action est irréversible. Vos données dans Microsoft Teams sont conservées.
it.AppRunning=Rusty Teams è in esecuzione. Chiuderlo e rimuoverlo?
it.DeleteData=Eliminare anche i messaggi, le impostazioni e l’accesso su questo PC?%n%nL’operazione non può essere annullata. I dati in Microsoft Teams restano.
ko.AppRunning=Rusty Teams가 실행 중입니다. 종료하고 제거할까요?
ko.DeleteData=이 PC의 메시지, 설정, 로그인 정보도 삭제할까요?%n%n이 작업은 되돌릴 수 없습니다. Microsoft Teams의 데이터는 유지됩니다.
pl.AppRunning=Aplikacja Rusty Teams jest uruchomiona. Zamknąć ją i usunąć?
pl.DeleteData=Usunąć także wiadomości, ustawienia i logowanie na tym komputerze?%n%nTej operacji nie można cofnąć. Dane w Microsoft Teams pozostaną.
ptbr.AppRunning=O Rusty Teams está em execução. Fechar e remover?
ptbr.DeleteData=Excluir também suas mensagens, configurações e o login neste PC?%n%nIsso não pode ser desfeito. Seus dados no Microsoft Teams permanecem.
ru.AppRunning=Rusty Teams запущен. Закрыть и удалить его?
ru.DeleteData=Удалить также сообщения, настройки и данные входа на этом компьютере?%n%nЭто действие нельзя отменить. Ваши данные в Microsoft Teams останутся.
sk.AppRunning=Aplikácia Rusty Teams je spustená. Zavrieť ju a odstrániť?
sk.DeleteData=Odstrániť aj vaše správy, nastavenia a prihlásenie v tomto počítači?%n%nTúto akciu nemožno vrátiť späť. Vaše údaje v Microsoft Teams zostanú.
tr.AppRunning=Rusty Teams çalışıyor. Kapatılıp kaldırılsın mı?
tr.DeleteData=Bu bilgisayardaki iletileriniz, ayarlarınız ve oturumunuz da silinsin mi?%n%nBu işlem geri alınamaz. Microsoft Teams’deki verileriniz kalır.
uk.AppRunning=Rusty Teams запущено. Закрити й видалити його?
uk.DeleteData=Видалити також повідомлення, налаштування та дані входу на цьому комп’ютері?%n%nЦю дію не можна скасувати. Ваші дані в Microsoft Teams залишаться.
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseSimplified.isl")
zhcn.AppRunning=Rusty Teams 正在运行。要关闭并卸载吗？
zhcn.DeleteData=是否同时删除此电脑上的消息、设置和登录信息？%n%n此操作无法撤消。您在 Microsoft Teams 中的数据会保留。
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\ChineseTraditional.isl")
zhtw.AppRunning=Rusty Teams 正在執行。要關閉並移除嗎？
zhtw.DeleteData=是否也刪除這部電腦上的訊息、設定和登入資訊？%n%n此動作無法復原。您在 Microsoft Teams 中的資料會保留。
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[InstallDelete]
; An update that waits here could be older than what is installed now.
Type: files; Name: "{app}\update\teams.exe"
Type: files; Name: "{app}\update\version.txt"

[Files]
Source: "{#Binary}"; DestDir: "{app}"; DestName: "teams.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Rusty Teams"; Filename: "{app}\teams.exe"
Name: "{autodesktop}\Rusty Teams"; Filename: "{app}\teams.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\teams.exe"; Description: "{cm:LaunchProgram,Rusty Teams}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; What the app and its update put beside the binary.
Type: files; Name: "{app}\teams.com"
Type: files; Name: "{app}\teams.com.partial"
Type: files; Name: "{app}\teams.old.exe"
Type: files; Name: "{app}\teams.pdb"
Type: filesandordirs; Name: "{app}\update"
Type: dirifempty; Name: "{app}"

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  RegisteredApps = 'Software\RegisteredApplications';
  CredTypeGeneric = 1;

var
  DeleteData: Boolean;

function AppExe: String;
begin
  Result := ExpandConstant('{app}\teams.exe');
end;

{ By path: Microsoft's classic client is called teams.exe too. }
function RunningApps: Variant;
var
  Path: String;
  Locator, Service: Variant;
begin
  Path := AppExe;
  StringChangeEx(Path, '\', '\\', True);
  StringChangeEx(Path, '''', '\''', True);
  Locator := CreateOleObject('WbemScripting.SWbemLocator');
  Service := Locator.ConnectServer('.', 'root\CIMV2');
  Result := Service.ExecQuery('SELECT * FROM Win32_Process WHERE ExecutablePath = ''' + Path + '''');
end;

function IsAppRunning: Boolean;
var
  Apps: Variant;
begin
  try
    Apps := RunningApps;
    Result := Apps.Count > 0;
  except
    Result := False;
  end;
end;

procedure StopApp;
var
  Apps, App: Variant;
  Index: Integer;
begin
  try
    Apps := RunningApps;
    for Index := 0 to Apps.Count - 1 do
    begin
      App := Apps.ItemIndex(Index);
      App.Terminate(0);
    end;
  except
    Log('The app was not stopped: ' + GetExceptionMessage);
  end;
  for Index := 1 to 20 do
  begin
    if not IsAppRunning then
      Break;
    Sleep(250);
  end;
end;

function HasFlag(Flag: String): Boolean;
var
  Index: Integer;
begin
  Result := False;
  for Index := 1 to ParamCount do
    if CompareText(ParamStr(Index), Flag) = 0 then
      Result := True;
end;

function InitializeUninstall: Boolean;
begin
  Result := UninstallSilent or not IsAppRunning
    or (MsgBox(CustomMessage('AppRunning'), mbConfirmation, MB_OKCANCEL) = IDOK);
end;

{ Entries of other copies of the app, for example the bare binary, stay. }
function StartsThisApp(Command: String): Boolean;
begin
  Result := Pos(Lowercase(AppExe), Lowercase(Command)) > 0;
end;

procedure RemoveAutostart;
var
  Names: TArrayOfString;
  Index: Integer;
  Command: String;
begin
  if RegGetValueNames(HKCU, RunKey, Names) then
    for Index := 0 to GetArrayLength(Names) - 1 do
      if RegQueryStringValue(HKCU, RunKey, Names[Index], Command) and StartsThisApp(Command) then
        RegDeleteValue(HKCU, RunKey, Names[Index]);
end;

{ The entries of `link_handler.rs`, one set for each account. }
procedure RemoveLinkHandlers;
var
  Names: TArrayOfString;
  Index: Integer;
  Capabilities, Id, LinkType, Command: String;
begin
  if not RegGetValueNames(HKCU, RegisteredApps, Names) then
    Exit;
  for Index := 0 to GetArrayLength(Names) - 1 do
    if RegQueryStringValue(HKCU, RegisteredApps, Names[Index], Capabilities)
      and (Pos('Software\RustyTeams', Capabilities) = 1) then
    begin
      Id := Copy(Capabilities, Length('Software\') + 1, Length(Capabilities));
      Id := Copy(Id, 1, Pos('\', Id) - 1);
      LinkType := 'Software\Classes\' + Id + '.link';
      if (Id <> '') and RegQueryStringValue(HKCU, LinkType + '\shell\open\command', '', Command)
        and StartsThisApp(Command) then
      begin
        RegDeleteValue(HKCU, RegisteredApps, Names[Index]);
        RegDeleteKeyIncludingSubkeys(HKCU, LinkType);
        RegDeleteKeyIncludingSubkeys(HKCU, 'Software\' + Id);
      end;
    end;
end;

{ The browser of the sign-in ends a moment after the app and holds its files until then. }
procedure DeleteFolder(Path: String);
var
  Attempt: Integer;
begin
  for Attempt := 1 to 20 do
  begin
    if DelTree(Path, True, True, True) or not DirExists(Path) then
      Break;
    Sleep(500);
  end;
end;

procedure DeleteDataBelow(Folder: String);
var
  Found: TFindRec;
  Names: TStringList;
  Index: Integer;
begin
  Names := TStringList.Create;
  try
    if FindFirst(Folder + '\RustyTeams*', Found) then
    try
      repeat
        if (Found.Attributes and FILE_ATTRIBUTE_DIRECTORY <> 0)
          and ((CompareText(Found.Name, 'RustyTeams') = 0)
            or (CompareText(Copy(Found.Name, 1, 11), 'RustyTeams-') = 0)) then
          Names.Add(Found.Name);
      until not FindNext(Found);
    finally
      FindClose(Found);
    end;
    for Index := 0 to Names.Count - 1 do
      DeleteFolder(Folder + '\' + Names[Index]);
  finally
    Names.Free;
  end;
end;

function CredDelete(TargetName: String; Kind, Flags: Cardinal): Boolean;
  external 'CredDeleteW@advapi32.dll stdcall uninstallonly';

{ Calendar passwords in the Credential Manager: `account.rusty-teams.kind`. }
procedure DeleteCredentials;
var
  ListFile, Target: String;
  Lines: TArrayOfString;
  Index, Start, Code: Integer;
begin
  ListFile := ExpandConstant('{tmp}\credentials.txt');
  if not Exec(ExpandConstant('{cmd}'), '/c cmdkey /list > "' + ListFile + '"', '', SW_HIDE,
    ewWaitUntilTerminated, Code) or not LoadStringsFromFile(ListFile, Lines) then
    Exit;
  for Index := 0 to GetArrayLength(Lines) - 1 do
  begin
    Start := Pos('target=', Lines[Index]);
    Target := Trim(Copy(Lines[Index], Start + Length('target='), Length(Lines[Index])));
    if (Start > 0) and (Pos('.rusty-teams.', Target) > 0) then
      if not CredDelete(Target, CredTypeGeneric, 0) then
        Log('A credential was not deleted.');
  end;
  DeleteFile(ListFile);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
  begin
    { `/DELETEDATA` is the answer for an uninstall without windows. }
    if UninstallSilent then
      DeleteData := HasFlag('/DELETEDATA')
    else
      DeleteData := MsgBox(CustomMessage('DeleteData'), mbConfirmation,
        MB_YESNO or MB_DEFBUTTON2) = IDYES;
    StopApp;
    RemoveAutostart;
    RemoveLinkHandlers;
  end;
  if (CurUninstallStep = usPostUninstall) and DeleteData then
  begin
    DeleteDataBelow(ExpandConstant('{localappdata}'));
    DeleteDataBelow(ExpandConstant('{userappdata}'));
    DeleteCredentials;
  end;
end;
