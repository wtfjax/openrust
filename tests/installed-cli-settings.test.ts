import { resolve } from "node:path";
import { expect, test } from "bun:test";
import { addInstalledCliLabels, patchInstalledCliSettings } from "../ui/installed-cli-settings";

const upstream = process.env.OPENRUST_UPSTREAM ?? "upstream";

test("the original settings route uses both sides of the installed CLI contract", async () => {
  const original = await Bun.file(resolve(
    upstream, "packages/ui/src/features/settings/ProviderSettingsPage.tsx",
  )).text();
  const patched = patchInstalledCliSettings(original);
  expect(patched).toContain("if (!props.onChooseInstalledCli || !isManagedRuntimeProvider(provider))");
  expect(patched).toContain('provider === "grok" || provider === "pi" || provider === "muse"');
  expect(patched).toContain("props.onChooseInstalledCli?.(provider(), true)");
  expect(patched).toContain("props.onChooseInstalledCli?.(provider(), false)");
  expect(patched).toContain('props.option.id === "codex" && runtime()?.phase === "ready"');
  expect(patched).toContain('t("provider.settings.useDownloadedVersion")');
  expect(patched).toContain('props.option.cliSource !== "managed" && !(managedCodexAvailable() && otherCli())');
  expect(new Bun.Transpiler({ loader: "tsx" }).transformSync(patched)).toContain("chooseLocalCli");
});

test("the picker and reset labels are added to both catalogs", async () => {
  for (const [locale, choose, reset] of [
    ["en", "Choose executable…", "Detect automatically"],
    ["pt", "Escolher executável…", "Detectar automaticamente"],
  ]) {
    const original = await Bun.file(resolve(upstream, `packages/i18n/src/messages/${locale}/provider.ts`)).text();
    const patched = addInstalledCliLabels(original, locale === "pt");
    expect(patched).toContain(`"provider.settings.chooseLocalCli": "${choose}"`);
    expect(patched).toContain(`"provider.settings.detectLocalCli": "${reset}"`);
    expect(patched).toContain('"provider.settings.useInstalledVersion":');
  }
});
