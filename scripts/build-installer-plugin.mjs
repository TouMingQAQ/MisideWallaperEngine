import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { configureMsvc } from "./with-msvc.mjs";

if (process.platform !== "win32") {
  throw new Error("Building MiSideSetup.dll requires a Windows host with Visual Studio C++ build tools.");
}

// The bundled app can be x64 or ARM64. Unicode NSIS loads x86 plugins.
if (!configureMsvc("x86") || process.env.VSCMD_ARG_TGT_ARCH !== "x86") {
  throw new Error("Building MiSideSetup.dll requires Visual Studio C++ x86 build tools and a Windows SDK.");
}

const { VCToolsInstallDir, UniversalCRTSdkDir, UCRTVersion, WindowsSdkDir, WindowsSDKLibVersion } = process.env;
if (!VCToolsInstallDir || !UniversalCRTSdkDir || !UCRTVersion || !WindowsSdkDir || !WindowsSDKLibVersion) {
  throw new Error("The Visual Studio environment has no Windows SDK or Universal CRT installation.");
}

// vcvarsall can append inherited x64 library paths when npm run app:build is used.
const libraries = [
  join(VCToolsInstallDir, "lib", "x86"),
  join(UniversalCRTSdkDir, "Lib", UCRTVersion, "ucrt", "x86"),
  join(WindowsSdkDir, "Lib", WindowsSDKLibVersion, "um", "x86"),
];

const sourceDir = fileURLToPath(new URL("../src-tauri/installer/", import.meta.url));
const buildDir = join(sourceDir, "build");
const dllName = "MiSideSetup.dll";

mkdirSync(buildDir, { recursive: true });
const stagingDir = mkdtempSync(join(buildDir, "compile-"));
try {
  const result = spawnSync("cl.exe", [
    "/nologo", "/LD", "/MT", "/O2", "/EHsc", "/std:c++17", "/utf-8",
    "/DUNICODE", "/D_UNICODE",
    join(sourceDir, "skin.cpp"),
    join(sourceDir, "pages.cpp"),
    "/link", "/MACHINE:X86", `/OUT:${dllName}`,
    "user32.lib", "gdi32.lib", "gdiplus.lib", "comctl32.lib", "uxtheme.lib", "dwmapi.lib", "msimg32.lib",
  ], { cwd: stagingDir, env: { ...process.env, LIB: libraries.join(";") }, stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`Building ${dllName} failed with exit code ${result.status}.`);

  renameSync(join(stagingDir, dllName), join(buildDir, dllName));
  console.log(`[installer] Built x86 Unicode plugin ${join(buildDir, dllName)}`);
} finally {
  rmSync(stagingDir, { recursive: true, force: true });
}
