import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { fileURLToPath } from "node:url";
import { configureMsvc } from "./with-msvc.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const tauriDir = join(root, "src-tauri");
const installerDir = join(tauriDir, "installer");
const appName = "miside-wallpaper-engine";
const uninstallName = "MiSideUninstall.exe";
const workerName = "worker.exe";

function run(command, args, { cwd = root, env = process.env, capture = false } = {}) {
  const result = spawnSync(command, args, {
    cwd, env, encoding: "utf8", stdio: capture ? ["ignore", "pipe", "inherit"] : "inherit",
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`${basename(command)} failed (${result.status ?? result.signal}).`);
  }
  return result.stdout;
}

function tauri(args, env = process.env) {
  run(process.execPath, [join(root, "node_modules", "@tauri-apps", "cli", "tauri.js"), ...args], { env });
}

// Use @{...} for NSIS preprocessor expressions in raw JavaScript strings.
const nsis = (text) => text.replaceAll("@{", "${");

function patchInstaller(source, uninstallerPath) {
  let script = source.replace(/^\uFEFF/, "").replaceAll("\r\n", "\n");
  function patch(anchor, replacement, label) {
    const first = script.indexOf(anchor);
    if (first < 0 || script.indexOf(anchor, first + anchor.length) >= 0) {
      throw new Error(`The generated Tauri NSIS script changed at ${label}. Review the native installer patch.`);
    }
    script = script.slice(0, first) + replacement + script.slice(first + anchor.length);
  }
  function before(anchor, text, label) {
    patch(anchor, `${text}\n${anchor}`, label);
  }
  function after(anchor, text, label) {
    patch(anchor, `${anchor}\n${text}`, label);
  }

  for (const define of [
    '!define INSTALLMODE "currentUser"', '!define ARCH "x64"',
    '!define ALLOWDOWNGRADES "true"', '!define DISPLAYLANGUAGESELECTOR "false"',
    '!define INSTALLWEBVIEW2MODE "embedBootstrapper"', '!define WEBVIEW2INSTALLERARGS "/silent"',
    '!define MINIMUMWEBVIEW2VERSION ""', '!define UNINSTALLERSIGNCOMMAND ""',
  ]) patch(`\n${define}\n`, `\n${define}\n`, define);
  if (/^\s*!include .*appearance\.nsh/m.test(script)) {
    throw new Error("The generated NSIS script still loads the old installer skin.");
  }
  const bootstrapper = /^!define WEBVIEW2BOOTSTRAPPERPATH "(.+)"$/m.exec(script)?.[1];
  if (!bootstrapper || !existsSync(bootstrapper)) {
    throw new Error("Tauri did not supply an embedded WebView2 bootstrapper.");
  }

  patch('!define OUTFILE "nsis-output.exe"', `!define OUTFILE "${workerName}"`, "worker output");
  after(`!define OUTFILE "${workerName}"`, `!define MISIDE_UNINSTALLER "${uninstallName}"`, "native uninstaller name");
  after('OutFile "${OUTFILE}"', "SilentInstall silent\nSilentUnInstall silent", "silent installer and uninstaller");
  after("Var OldMainBinaryName", nsis(String.raw`
Var MisideChannel
Var MisideStage

!macro MisideInit
  ; Keep the handle for the worker lifetime. Windows releases it when the worker exits.
  System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\MiSideWallpaperEngineInstaller") p .r0 ?e'
  Pop $1
  @{If} $0 P= 0
    SetErrorLevel 1603
    Abort
  @{EndIf}
  @{If} $1 = 183 ; ERROR_ALREADY_EXISTS
    SetErrorLevel 1618
    Abort
  @{EndIf}
  @{GetParameters} $0
  @{GetOptions} $0 "/MISIDEUI" $1
  @{IfNot} @{Errors}
    System::Call 'kernel32::GetModuleFileNameW(p 0, w .r0, i @{NSIS_MAX_STRLEN}) i .r1'
    @{If} $1 = 0
    @{OrIf} $1 >= @{NSIS_MAX_STRLEN}
      SetErrorLevel 1603
      Abort
    @{EndIf}
    @{GetParent} "$0" $MisideChannel
    @{If} $MisideChannel == ""
      SetErrorLevel 1603
      Abort
    @{EndIf}
  @{EndIf}
!macroend

!macro MisideReport prefix stage
  StrCpy $MisideStage "@{stage}"
  Call @{prefix}MisideReport
!macroend

!macro MisideReportFunction prefix
Function @{prefix}MisideReport
  @{If} $MisideChannel != ""
    Push $0
    ClearErrors
    FileOpen $0 "$MisideChannel\progress.txt" a
    @{If} @{Errors}
      SetErrorLevel 1603
      Abort
    @{EndIf}
    FileWrite $0 "$MisideStage$\r$\n"
    @{If} @{Errors}
      FileClose $0
      SetErrorLevel 1603
      Abort
    @{EndIf}
    FileClose $0
    Pop $0
  @{EndIf}
FunctionEnd
!macroend

!macro MisideCheckCancel
  @{If} $MisideChannel != ""
    @{If} @{FileExists} "$MisideChannel\cancel"
      SetErrorLevel 1223
      Abort
    @{EndIf}
  @{EndIf}
!macroend

!macro MisideCommit prefix stage
  @{If} $MisideChannel != ""
    !insertmacro MisideCheckCancel
    System::Call 'kernel32::CreateFileW(w "$MisideChannel\gate", i 0x40000000, i 7, p 0, i 1, i 0x80, p 0) p .r0 ?e'
    Pop $1
    @{If} $0 P= -1
      @{If} $1 = 80 ; ERROR_FILE_EXISTS: cancellation acquired the gate first
        SetErrorLevel 1223
      @{Else}
        SetErrorLevel 1603
      @{EndIf}
      Abort
    @{EndIf}
    System::Call 'kernel32::CloseHandle(p r0)'
  @{EndIf}
  !insertmacro MisideReport "@{prefix}" "@{stage}"
!macroend

!macro MisideCheckErrors
  @{If} @{Errors}
    SetErrorLevel 1603
    Abort
  @{EndIf}
!macroend
`), "progress and commit protocol");
  // The compiler needs the FileFunc macros and languages before emitting the functions.
  before("Function .onInit", '!insertmacro MisideReportFunction ""\n!insertmacro MisideReportFunction "un."', "progress functions");
  after("Function .onInit", '  !insertmacro MisideInit\n  !insertmacro MisideReport "" 10\n  !insertmacro MisideCheckCancel', "install initialization");
  after("Function un.onInit", nsis(String.raw`  !insertmacro MisideInit
  !insertmacro MisideReport "un." 10
  !insertmacro MisideCheckCancel
  @{GetParameters} $0
  @{If} $0 == ""
    ; A double-click on the legacy binary still goes through confirmation.
    ClearErrors
    Exec '"$INSTDIR\@{MISIDE_UNINSTALLER}"'
    !insertmacro MisideCheckErrors
    SetErrorLevel 0
    Quit
  @{EndIf}
  @{GetOptions} $0 "/MISIDEDELETE" $1
  @{IfNot} @{Errors}
    StrCpy $DeleteAppDataCheckboxState 1
  @{EndIf}`), "uninstall initialization");

  const webViewStart = script.indexOf("\nSection WebView2\n");
  const webViewEnd = script.indexOf("\nSection Install\n");
  if (webViewStart < 0 || webViewEnd <= webViewStart) {
    throw new Error("The generated Tauri NSIS script changed its WebView2 section layout.");
  }
  const webViewSection = script.slice(webViewStart, webViewEnd);
  for (const expected of [
    "ReadRegStr $4 HKLM", "ReadRegStr $4 HKCU", 'File "/oname=$TEMP\\MicrosoftEdgeWebview2Setup.exe"',
    'ExecWait "$6 ${WEBVIEW2INSTALLERARGS} /install" $1',
  ]) {
    if (!webViewSection.includes(expected)) throw new Error(`The generated NSIS WebView2 section changed at ${expected}.`);
  }
  patch(webViewSection, nsis(String.raw`
Function MisideFindWebView2
  @{If} @{RunningX64}
    ReadRegStr $4 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\@{WEBVIEW2APPGUID}" "pv"
  @{Else}
    ReadRegStr $4 HKLM "SOFTWARE\Microsoft\EdgeUpdate\Clients\@{WEBVIEW2APPGUID}" "pv"
  @{EndIf}
  @{If} $4 == ""
  @{OrIf} $4 == "0.0.0.0"
    ReadRegStr $4 HKCU "SOFTWARE\Microsoft\EdgeUpdate\Clients\@{WEBVIEW2APPGUID}" "pv"
  @{EndIf}
FunctionEnd

Section WebView2
  !insertmacro MisideCheckCancel
  Call MisideFindWebView2
  @{If} $4 == ""
  @{OrIf} $4 == "0.0.0.0"
    !insertmacro MisideReport "" 20
    ClearErrors
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    !insertmacro MisideCheckErrors
    File "/oname=MicrosoftEdgeWebview2Setup.exe" "@{WEBVIEW2BOOTSTRAPPERPATH}"
    !insertmacro MisideCheckErrors
    !insertmacro MisideCheckCancel
    !insertmacro MisideReport "" 30
    ClearErrors
    ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" @{WEBVIEW2INSTALLERARGS} /install' $1
    !insertmacro MisideCheckErrors
    !insertmacro MisideCheckCancel
    @{If} $1 != 0
      SetErrorLevel $1
      Abort
    @{EndIf}
    Call MisideFindWebView2
    @{If} $4 == ""
    @{OrIf} $4 == "0.0.0.0"
      SetErrorLevel 1603
      Abort
    @{EndIf}
  @{EndIf}
SectionEnd
`), "WebView2 prerequisite");

  // Restart Manager can close the app, so it belongs after the commit checkpoint.
  after("Section Install", '  !insertmacro MisideCommit "" 40\n  ClearErrors', "install commit");
  after("  SetOutPath $INSTDIR", "  !insertmacro MisideCheckErrors", "create install directory");
  before('  File "${MAINBINARYSRCPATH}"', "  ClearErrors", "prepare executable copy");
  after('  File "${MAINBINARYSRCPATH}"', "  !insertmacro MisideCheckErrors", "copy app executable");
  before("  ; Copy external binaries\n", "  !insertmacro MisideCheckErrors\n", "copy app resources");
  const uninstallerSourcePath = uninstallerPath.split("$").join("$$");
  const writeUninstaller = '  WriteUninstaller "$INSTDIR\\uninstall.exe"';
  after(writeUninstaller, [
    "  !insertmacro MisideCheckErrors",
    `  File "/oname=${uninstallName}" "${uninstallerSourcePath}"`,
    "  !insertmacro MisideCheckErrors",
  ].join("\n"), "install native uninstaller");

  before('  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR', "  ClearErrors", "save installation path");
  after('  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR', "  !insertmacro MisideCheckErrors", "installation path result");
  before('  WriteRegStr SHCTX "${UNINSTKEY}" "MainBinaryName"', "  ClearErrors", "save main binary name");
  patch(nsis(String.raw`  WriteRegStr SHCTX "@{UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""`),
    nsis(String.raw`  WriteRegStr SHCTX "@{UNINSTKEY}" "UninstallString" "$\"$INSTDIR\@{MISIDE_UNINSTALLER}$\""
  WriteRegStr SHCTX "@{UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"`), "registered uninstaller commands");
  after('  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"', "  !insertmacro MisideCheckErrors", "uninstaller registry result");
  patch(nsis(String.raw`  @{If} $PassiveMode = 1
  @{OrIf} @{Silent}
    Call CreateOrUpdateDesktopShortcut
  @{EndIf}`), nsis(String.raw`  @{If} $MisideChannel == ""
  @{OrIf} $PassiveMode = 1
    Call CreateOrUpdateDesktopShortcut
  @{EndIf}`), "desktop shortcut ownership");
  after("Function .onInstSuccess", '  !insertmacro MisideReport "" 90', "install complete");

  after("Section Uninstall\n", '  !insertmacro MisideCommit "un." 50', "uninstall commit");
  // Preserve both uninstall entry points for a retry if a core file is locked.
  const uninstallDelete = '  Delete "$INSTDIR\\uninstall.exe"';
  before(uninstallDelete, nsis(String.raw`
  @{If} @{FileExists} "$INSTDIR\@{MAINBINARYNAME}.exe"
  @{OrIf} @{FileExists} "$INSTDIR\binaries\ProcessAudioCapture.dll"
    SetErrorLevel 1603
    Abort
  @{EndIf}
  Delete "$INSTDIR\@{MISIDE_UNINSTALLER}"
  @{If} @{FileExists} "$INSTDIR\@{MISIDE_UNINSTALLER}"
    SetErrorLevel 1603
    Abort
  @{EndIf}`), "verify core files before deleting uninstall launchers");
  after(uninstallDelete, nsis(String.raw`
  @{If} @{FileExists} "$INSTDIR\uninstall.exe"
    SetErrorLevel 1603
    Abort
  @{EndIf}`), "verify worker deletion");
  before("Function RestorePreviousInstallLocation", 'Function un.onUninstSuccess\n  !insertmacro MisideReport "un." 90\nFunctionEnd\n', "uninstall complete");

  return script;
}

function checkGuiExecutable(file, machine) {
  const bytes = readFileSync(file);
  const pe = bytes.readUInt32LE(0x3c);
  if (bytes.toString("ascii", 0, 2) !== "MZ" || bytes.readUInt32LE(pe) !== 0x4550 ||
      bytes.readUInt16LE(pe + 4) !== machine || bytes.readUInt16LE(pe + 24 + 68) !== 2) {
    throw new Error(`Unexpected executable format in ${file}.`);
  }
  return bytes;
}

function buildFrontend(staging, name, version, isUninstaller) {
  const versionFields = version.split(".").concat("0").join(",");
  const rc = [
    '101 ICON "app.ico"', '102 RCDATA "background.bmp"',
    ...(isUninstaller ? [] : [`103 RCDATA "${workerName}"`]),
    "STRINGTABLE", "BEGIN", `  104 "${version}"`, "END",
    "1 VERSIONINFO", `FILEVERSION ${versionFields}`, `PRODUCTVERSION ${versionFields}`,
    "FILEOS 0x40004L", "FILETYPE 0x1L", "BEGIN",
    '  BLOCK "StringFileInfo"', "  BEGIN", '    BLOCK "040904b0"', "    BEGIN",
    `      VALUE "FileDescription", "MiSide Wallpaper ${isUninstaller ? "Uninstall" : "Setup"}"`,
    '      VALUE "ProductName", "MiSide Wallpaper"', `      VALUE "FileVersion", "${version}"`,
    `      VALUE "ProductVersion", "${version}"`, "    END", "  END",
    '  BLOCK "VarFileInfo"', "  BEGIN", '    VALUE "Translation", 0x409, 1200', "  END", "END", "",
  ].join("\r\n");
  writeFileSync(join(staging, "frontend.rc"), rc);
  run("rc.exe", ["/nologo", "/fo", "frontend.res", "frontend.rc"], { cwd: staging });
  run("cl.exe", [
    "/nologo", "/MT", "/O2", "/EHsc", "/std:c++20", "/utf-8", "/DUNICODE", "/D_UNICODE", "/DNOMINMAX",
    ...(isUninstaller ? ["/DMISIDE_UNINSTALL"] : []),
    join(installerDir, "native-setup.cpp"), join(installerDir, "native-worker.cpp"), "frontend.res",
    "/link", "/MACHINE:X64", "/SUBSYSTEM:WINDOWS", "/MANIFESTUAC:level='asInvoker' uiAccess='false'", `/OUT:${name}`,
    "user32.lib", "gdi32.lib", "gdiplus.lib", "dwmapi.lib", "ole32.lib", "shell32.lib",
    "shlwapi.lib", "advapi32.lib", "uuid.lib", "propsys.lib", "comctl32.lib",
  ], { cwd: staging });
  return checkGuiExecutable(join(staging, name), 0x8664);
}

function main() {
  const args = process.argv.slice(2);
  if (args.length && (args.length !== 1 || args[0] !== "--bundle-only")) {
    throw new Error("Usage: node scripts/build-native-installer.mjs [--bundle-only]");
  }
  if (process.platform !== "win32" || process.arch !== "x64" || !configureMsvc("x64") ||
      process.env.VSCMD_ARG_TGT_ARCH !== "x64") {
    throw new Error("The native installer requires x64 Windows, Visual Studio C++ build tools and a Windows SDK.");
  }
  const { version } = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  const config = JSON.parse(readFileSync(join(tauriDir, "tauri.conf.json"), "utf8"));
  if (!/^\d+\.\d+\.\d+$/.test(version) || config.version !== version || config.productName !== appName) {
    throw new Error("The app and installer must use a matching numeric package and Tauri version and product name.");
  }

  const cargoMetadata = JSON.parse(run("cargo.exe", ["metadata", "--no-deps", "--format-version", "1"], { cwd: tauriDir, capture: true }));
  const target = cargoMetadata.target_directory;
  if (!args.length) tauri(["build", "--no-bundle", "--ci"]);
  const release = join(target, "release");
  const appBinary = join(release, `${appName}.exe`);
  if (!existsSync(appBinary)) throw new Error(`Build the release app first. Expected ${appBinary}.`);
  checkGuiExecutable(appBinary, 0x8664);

  const staging = mkdtempSync(join(target, "native-installer-"));
  try {
    const bundleTarget = join(staging, "target");
    const bundleRelease = join(bundleTarget, "release");
    mkdirSync(bundleRelease, { recursive: true });
    copyFileSync(appBinary, join(bundleRelease, basename(appBinary)));
    // Tauri writes the source and a stock setup executable. Keep both out of the distribution directory.
    tauri(["bundle", "--bundles", "nsis", "--ci"], { ...process.env, CARGO_TARGET_DIR: bundleTarget });
    const generated = join(bundleRelease, "nsis", "x64");
    const stock = join(bundleRelease, "bundle", "nsis");
    const filename = `${appName}_${version}_x64-setup.exe`;
    if (!readdirSync(stock).includes(filename)) {
      throw new Error(`The Tauri bundle did not produce ${filename}.`);
    }
    const nsisSource = readFileSync(join(generated, "installer.nsi"), "utf8");
    const workerSource = patchInstaller(nsisSource, join(staging, uninstallName));
    const plugins = /^!define ADDITIONALPLUGINSPATH "(.+)"\r?$/m.exec(nsisSource)?.[1];
    const makensis = plugins && join(plugins, "..", "..", "..", "makensis.exe");
    if (!makensis || !existsSync(makensis)) throw new Error("The generated Tauri bundle did not identify its NSIS compiler.");

    copyFileSync(join(tauriDir, "icons", "icon.ico"), join(staging, "app.ico"));
    copyFileSync(join(installerDir, "background.bmp"), join(staging, "background.bmp"));
    buildFrontend(staging, uninstallName, version, true);
    writeFileSync(join(generated, "worker.nsi"), workerSource, "utf8");
    run(makensis, ["/V3", "/WX", "/INPUTCHARSET", "UTF8", "worker.nsi"], { cwd: generated });
    const compiledWorker = join(generated, workerName);
    const worker = checkGuiExecutable(compiledWorker, 0x14c);
    copyFileSync(compiledWorker, join(staging, workerName));
    const setup = buildFrontend(staging, filename, version, false);
    if (!setup.includes(worker)) {
      throw new Error("The native setup resources do not match the compiled installer worker.");
    }

    const distribution = join(release, "bundle", "nsis");
    mkdirSync(distribution, { recursive: true });
    const output = join(distribution, filename);
    renameSync(join(staging, filename), output);
    console.log(`[installer] Built and verified ${output}`);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

main();
