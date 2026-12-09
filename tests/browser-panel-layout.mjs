// Run with Bun against the pinned upstream renderer.
import assert from "node:assert/strict";
import { resolve } from "node:path";
import { browserPanelLayout } from "../ui/browser-panel-layout.ts";

const upstream = process.env.OPENRUST_UPSTREAM ?? resolve(import.meta.dir, "../upstream");
const plugin = browserPanelLayout();
const files = [
  ["packages/ui/src/features/browser/BrowserFullView.tsx", /props\.onSurface\(shown \? \(inline \? nativePage : surfaceElement\)/],
  ["src/renderer/src/features/conversation/BrowserFullViewAdapter.tsx", /canEnterPip=\{props\.server\?\.kind === "local" && navigator\.userAgent\.includes\("Windows"\) && browserCanDetach\(\)\}[\s\S]+canOpenWindow=\{browserCanDetach\(\)\}[\s\S]+inlineNativeDock=.+kind === "local".+[\s\S]+overlay=\{!props\.runtime && props\.server\?\.kind === "local"\}/],
  ["src/renderer/src/features/conversation/BrowserFullViewAdapter.tsx", /serverSupportsCapability\(props\.server, "browser-element-notes"\) \|\|[\s\S]+!props\.runtime && props\.server\?\.kind === "local" && navigator\.userAgent\.includes\("Windows"\)/],
  ["src/renderer/src/features/browser/browser-window.tsx", /^import "@openbot-preload";/],
  ["src/renderer/src/features/browser/browser-pip.tsx", /^import "@openbot-preload";[\s\S]+<BrowserPictureInPictureControls \/>[\s\S]+class="browser-surface browser-pip-surface"/],
  ["src/renderer/src/features/browser/browser-pip-controls.tsx", /export function BrowserPictureInPictureControls\(\)[\s\S]+openrust:browser-pip-drag/],
  ["src/renderer/src/features/conversation/conversation-scope.ts", /\.openPictureInPicture[\s\S]+\.then\(saveBrowserPipBounds\)[\s\S]+agentId !== props\.agent\?\.id \|\| !browserPipOpen\(\)/],
  ["src/renderer/src/helper.tsx", /^import "@openbot-preload";[\s\S]+<DynamicIslandSurface \/>[\s\S]+<BrowserDockSurface \/>/],
  ["src/renderer/src/features/conversation/BrowserFullViewAdapter.tsx", /browserExpandedOpen\(\) && activeBrowserTab\(\)\?\.permissionRequest !== undefined,[\s\S]+if \(requesting\) setActiveRightPanel\("browser"\)/],
  ["src/renderer/src/features/conversation/ConversationBrowserLocation.tsx", /allowAlways=\{Boolean\(props\.runtime\) \|\| props\.server\?\.kind !== "local" \|\| !navigator\.userAgent\.includes\("Windows"\)\}/],
  ["packages/ui/src/features/conversation/ConversationPrompts.tsx", /<Show when=\{props\.allowAlways !== false\}>[\s\S]+onClick=\{\(\) => props\.onAnswer\(true, true\)\}[\s\S]+<\/Show>/],
];

for (const [relative, expected] of files) {
  const path = resolve(upstream, relative);
  const original = await Bun.file(path).text();
  const { code } = plugin.transform(original, path);
  assert.match(code, expected, relative);
  new Bun.Transpiler({ loader: path.endsWith(".tsx") ? "tsx" : "ts" }).transformSync(code);
}
