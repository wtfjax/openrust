import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const root = new URL("../", import.meta.url);
const windows = JSON.parse(readFileSync(new URL("tauri.windows.conf.json", root), "utf8"));
const nsis = windows.bundle.windows.nsis;
const hooks = readFileSync(new URL(nsis.installerHooks, root), "utf8");
const compiler = Bun.which(process.env.OPENRUST_MAKENSIS || "makensis");

test("Windows packages both link schemes for the current user", () => {
  expect(windows.bundle.active).toBe(true);
  expect(windows.bundle.targets).toEqual(["nsis"]);
  expect(nsis.installMode).toBe("currentUser");
  for (const [hook, macro] of [
    ["NSIS_HOOK_POSTINSTALL", "OpenRustRegisterLink"],
    ["NSIS_HOOK_POSTUNINSTALL", "OpenRustUnregisterLink"],
  ]) {
    const body = hooks.split(`!macro ${hook}`)[1]?.split("!macroend")[0];
    expect(body?.match(new RegExp(`!insertmacro ${macro} "(\\w+)"`, "g"))).toEqual([
      `!insertmacro ${macro} "openrust"`,
      `!insertmacro ${macro} "openbot"`,
    ]);
  }
  expect(hooks).toContain('$\\"$INSTDIR\\${MAINBINARYNAME}.exe$\\" $\\"%1$\\"');
});

test.skipIf(process.platform !== "win32" || !compiler)("NSIS compiles the install and uninstall hooks", () => {
  const scratch = mkdtempSync(join(tmpdir(), "openrust-nsis-links-"));
  try {
    writeFileSync(join(scratch, "windows-links.nsh"), hooks);
    writeFileSync(join(scratch, "fixture.nsi"), [
      'Name "OpenRust installer fixture"',
      'OutFile "fixture.exe"',
      'RequestExecutionLevel user',
      '!define MAINBINARYNAME "OpenRust fixture"',
      '!include "windows-links.nsh"',
      'Section',
      '  !insertmacro NSIS_HOOK_POSTINSTALL',
      '  WriteUninstaller "$INSTDIR\\fixture-uninstall.exe"',
      'SectionEnd',
      'Section "Uninstall"',
      '  !insertmacro NSIS_HOOK_POSTUNINSTALL',
      'SectionEnd',
    ].join("\n"));
    const result = spawnSync(compiler!, ["/V2", "fixture.nsi"], { cwd: scratch, encoding: "utf8" });
    expect(result.status, `${result.error ?? ""}${result.stdout}${result.stderr}`).toBe(0);
    expect(existsSync(join(scratch, "fixture.exe"))).toBe(true);
  } finally {
    rmSync(scratch, { recursive: true, force: true });
  }
});
