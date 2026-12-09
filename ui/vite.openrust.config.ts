// OpenRust build of OpenBot's renderer. Copied into the OpenBot checkout
// (`upstream/`) by ui/build.mjs, so plugins resolve from its node_modules.
import { resolve } from "node:path";
import solidPlugin from "@solidjs/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";
import { lazyLanguageCatalogs } from "./packages/i18n/src/vite-plugin";
import { browserPanelLayout } from "../ui/browser-panel-layout";
import { dynamicIslandShape } from "../ui/dynamic-island-shape";
import { addInstalledCliLabels, patchInstalledCliSettings } from "../ui/installed-cli-settings";
import { patchRemovableRuntimes } from "../ui/removable-runtimes";

const ui = resolve(__dirname, "../ui");

const installedCliSettings = {
  name: "openrust-installed-cli-settings",
  enforce: "pre" as const,
  transform(code: string, id: string) {
    if (!id.replaceAll("\\", "/").endsWith("/features/settings/ProviderSettingsPage.tsx")) return null;
    return { code: patchInstalledCliSettings(code), map: null };
  },
};

const removableRuntimes = {
  name: "openrust-removable-runtimes",
  enforce: "pre" as const,
  transform(code: string, id: string) {
    if (!id.replaceAll("\\", "/").endsWith("/features/files/ServerStoragePanel.tsx")) return null;
    return { code: patchRemovableRuntimes(code), map: null };
  },
};

// The local editor uses the identity channels even before hosting is configured.
function localServerIdentity() {
  return {
    name: "openrust-local-server-identity",
    enforce: "pre" as const,
    transform(code: string, id: string) {
      const path = id.replaceAll("\\", "/");
      const replace = (original: RegExp, replacement: string) => {
        if (!original.test(code)) throw new Error(`OpenRust's local identity editor does not match ${path}`);
        code = code.replace(original, replacement);
      };
      if (path.endsWith("/features/servers/server-settings.tsx")) {
        replace(
          /hostStatus\(\)\.configured\s*\? await serversPort\(\)\.host\.updateIdentity\(input\)\s*:\s*await serversPort\(\)\.host\.configure\(input\)/,
          "await serversPort().host.updateIdentity(input)",
        );
        return { code, map: null };
      }
      if (path.endsWith("/features/servers/ServerGeneralSection.tsx")) {
        replace(/\blocal, configured, published\b/, "local, published");
        replace(/actionsAvailable\(\) &&\s*\(!local\(\) \|\| configured\(\)\);/, "actionsAvailable();");
        return { code, map: null };
      }
      if (path.endsWith("/features/servers/ServerSettingsModal.tsx")) {
        replace(
          /props\.server\.kind === "local" && !props\.hostStatus\?\.configured \? "" : props\.server\.name/,
          'props.server.kind === "local" ? (props.hostStatus?.serverName ?? "") : props.server.name',
        );
        return { code, map: null };
      }
      return null;
    },
  };
}

// Interface texts say "OpenRust" instead of "OpenBot" (translation catalogs only;
// identifiers, storage keys and links are untouched).
function openRustName() {
  return {
    name: "openrust-name",
    enforce: "pre" as const,
    resolveId(source: string, importer: string | undefined) {
      // OpenBot's logo -> OpenRust's mark.
      if (source === "./AppLogo" && importer?.replaceAll("\\", "/").includes("/packages/brand/src/")) {
        return resolve(ui, "brand/AppLogo.tsx");
      }
      return null;
    },
    transform(code: string, id: string) {
      const path = id.replaceAll("\\", "/");
      if (path.endsWith("/src/preload/provider-runtime.ts")) {
        const revision = "    revision: value.revision,";
        if (!code.includes(revision)) throw new Error("OpenBot's provider runtime decoder changed");
        return {
          code: code.replace(
            revision,
            revision + '\n    ...(isDynamicRecord(value.catalog) ? { catalog: value.catalog } : {}),',
          ),
          map: null,
        };
      }
      if (path.endsWith("/src/preload/app-decoding.ts")) {
        const updateField = "    ...(requiredVersion === undefined ? {} : { requiredVersion }),";
        if (!code.includes(updateField)) throw new Error("OpenBot's update status decoder changed");
        return {
          code: code.replace(
            updateField,
            updateField +
              '\n    ...(typeof status.latestReleaseVersion === "string" ? { latestReleaseVersion: status.latestReleaseVersion } : {}),',
          ),
          map: null,
        };
      }
      if (path.endsWith("/packages/ui/src/features/settings/stores/updates-store.ts")) {
        const idleMessage = 'case "idle":\n        return earlyAccess()';
        if (!code.includes(idleMessage)) throw new Error("OpenBot's update status renderer changed");
        // Keep the existing check action available for published releases that OpenRust can only report.
        const releaseMessage = `case "idle":
        if (props.updateStatus.checkedAt) {
          const status = props.updateStatus as UpdateStatus & { latestReleaseVersion?: string | null };
          const portuguese = currentText().locale().startsWith("pt");
          if (status.latestReleaseVersion) {
            return portuguese
              ? \`OpenRust v\${status.latestReleaseVersion} foi publicado. A instalação pelo app está indisponível.\`
              : \`OpenRust v\${status.latestReleaseVersion} was published. Installation in the app is unavailable.\`;
          }
          return portuguese
            ? "Nenhuma versão estável do OpenRust foi publicada."
            : "No stable OpenRust release has been published.";
        }
        return earlyAccess()`;
        return { code: code.replace(idleMessage, releaseMessage), map: null };
      }
      if (!path.includes("/packages/i18n/src/messages/")) return null;
      // OpenRust has no analytics service: say so where OpenBot describes its own.
      const noAnalytics = path.includes("/messages/pt/")
        ? "O OpenRust não envia dados de uso para nenhum serviço. Esta opção não tem efeito."
        : "OpenRust sends no usage data to any service. This option has no effect.";
      const locale = path.match(/\/messages\/(en|pt)\/provider\.ts$/)?.[1];
      const localized = locale ? addInstalledCliLabels(code, locale === "pt") : code;
      const renamed = localized
        .replace(
          /("settings\.analytics\.(?:description|webDescription)":\s*)"(?:[^"\\]|\\.)*"/g,
          `$1${JSON.stringify(noAnalytics)}`,
        )
        .replace(/\bOpenBot\b(?![.-]run)/g, "OpenRust");
      return { code: renamed, map: null };
    },
  };
}

export default defineConfig({
  root: resolve(__dirname, "src/renderer"),
  base: "./",
  define: { __OPENBOT_PERF_PROBES__: "false" },
  plugins: [
    localServerIdentity(),
    browserPanelLayout(),
    dynamicIslandShape(),
    installedCliSettings,
    removableRuntimes,
    solidPlugin({ performanceTracks: false, observe: false }),
    tailwindcss({ optimize: false }),
    lazyLanguageCatalogs(),
    openRustName(),
  ],
  optimizeDeps: {
    exclude: ["@norbert_bodziony/bloub", "@norbert_bodziony/bloub/plush"],
  },
  resolve: {
    dedupe: ["solid-js", "@solidjs/web"],
    alias: [
      { find: /^electron$/, replacement: resolve(ui, "electron-shim.ts") },
      { find: /^@openbot-preload$/, replacement: resolve(__dirname, "src/preload/index.ts") },
      { find: /^@openrust-browser-pip-style$/, replacement: resolve(ui, "browser-pip.css") },
      { find: /^@openbot-browser-dock-contract$/, replacement: resolve(__dirname, "packages/contracts/src/ipc-browser-dock.ts") },
      { find: /^@openbot-mock$/, replacement: resolve(__dirname, "src/renderer/src/preview/mock-openbot.ts") },
      { find: /^@openbot-renderer$/, replacement: resolve(__dirname, "src/renderer/src/index.tsx") },
      // No analytics: OpenBot's OpenPanel client is replaced by a no-op.
      { find: /^@openpanel\/web$/, replacement: resolve(ui, "stubs/openpanel.ts") },
      { find: /^@tauri-apps\/api\/(.*)$/, replacement: resolve(ui, "node_modules/@tauri-apps/api/$1.js") },
      // index.html loads /src/index.tsx; boot through OpenRust's entry instead.
      { find: /^\/src\/index\.tsx$/, replacement: resolve(ui, "entry.ts") },
    ],
  },
  server: { port: 5173, strictPort: true, fs: { allow: [__dirname, ui] } },
  build: {
    outDir: resolve(ui, "dist"),
    emptyOutDir: true,
    target: "es2022",
    chunkSizeWarningLimit: 10_000,
    rolldownOptions: {
      input: {
        index: resolve(__dirname, "src/renderer/index.html"),
        browserWindow: resolve(__dirname, "src/renderer/browser-window.html"),
        browserPip: resolve(__dirname, "src/renderer/browser-pip.html"),
        helper: resolve(__dirname, "src/renderer/helper.html"),
      },
      // Keep main, detached browser and compositor entries isolated at startup.
      output: { codeSplitting: { groups: [{ name: "app", tags: ["$initial"], entriesAware: true }] } },
    },
  },
});
