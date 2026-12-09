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
  ["src/renderer/src/features/conversation/BrowserDockAdapter.tsx", /adapterProps\.tab\.id !== props\.activeBrowserTabId\) return null;[\s\S]+openrustTabId: adapterProps\.tab\.id,[\s\S]+action\.openrustTabId !== adapterProps\.tab\.id \|\|[\s\S]+action\.openrustAgentId !== props\.agent\?\.id/],
  ["src/renderer/src/features/browser/BrowserDockSurface.tsx", /if \(scopeChanged\) schedule\(\);[\s\S]+scopeChanged \|\| next\.draft\.revision !== revision[\s\S]+performAction\(scopedAction\)[\s\S]+const frame = \{ \.\.\.measure\(\), openrustDockScope: scope \};/],
  ["src/renderer/src/features/browser/browser-window.tsx", /^import "@openbot-preload";/],
  ["src/renderer/src/features/browser/browser-pip.tsx", /^import "@openbot-preload";[\s\S]+<BrowserPictureInPictureControls \/>[\s\S]+class="browser-surface browser-pip-surface"/],
  ["src/renderer/src/features/browser/browser-pip-controls.tsx", /export function BrowserPictureInPictureControls\(\)[\s\S]+openrust:browser-pip-drag/],
  ["src/renderer/src/features/conversation/conversation-scope.ts", /\.openPictureInPicture[\s\S]+\.then\(saveBrowserPipBounds\)[\s\S]+agentId !== props\.agent\?\.id \|\| !browserPipOpen\(\)/],
  ["src/renderer/src/helper.tsx", /^import "@openbot-preload";[\s\S]+<DynamicIslandSurface \/>[\s\S]+<BrowserDockSurface \/>/],
  ["src/renderer/src/features/conversation/BrowserFullViewAdapter.tsx", /browserExpandedOpen\(\) && activeBrowserTab\(\)\?\.permissionRequest !== undefined,[\s\S]+if \(requesting\) setActiveRightPanel\("browser"\)/],
  ["src/renderer/src/features/conversation/ConversationBrowserLocation.tsx", /allowAlways=\{Boolean\(props\.runtime\) \|\| props\.server\?\.kind !== "local" \|\| !navigator\.userAgent\.includes\("Windows"\)\}/],
  ["packages/ui/src/features/conversation/ConversationPrompts.tsx", /<Show when=\{props\.allowAlways !== false\}>[\s\S]+onClick=\{\(\) => props\.onAnswer\(true, true\)\}[\s\S]+<\/Show>/],
  ["src/renderer/src/features/conversation/stores/browser-store.ts", /!deps\.props\.runtime && deps\.props\.server\?\.kind === "local" && navigator\.userAgent\.includes\("Windows"\);[\s\S]+localWindowsTeach\(\) && !open && !current\.pending[\s\S]+localWindowsTeach\(\) \|\|[\s\S]+BROWSER_TEACH_CAPABILITY\) &&[\s\S]+BROWSER_USER_CONTROL_CAPABILITY\)[\s\S]+if \(!localWindowsTeach\(\)\) takenBrowserTabIds\.add\(tab\.id\)/],
];

for (const [relative, expected] of files) {
  const path = resolve(upstream, relative);
  const original = await Bun.file(path).text();
  const { code } = plugin.transform(original, path);
  assert.match(code, expected, relative);
  new Bun.Transpiler({ loader: path.endsWith(".tsx") ? "tsx" : "ts" }).transformSync(code);
}

const dockSurface = resolve(upstream, "src/renderer/src/features/browser/BrowserDockSurface.tsx");
const dockCode = plugin.transform(await Bun.file(dockSurface).text(), dockSurface).code;
const fixtureSource = dockCode
  .slice(dockCode.indexOf("  const [presentation"), dockCode.indexOf("  onSettled("))
  .replace(/  function portals\([\s\S]*?(?=  function report\()/, "  function measure() { return { height: 96, glass: [] }; }\n");
const buildDockFixture = new Function(
  "createSignal", "browserDockPort", "document", "requestAnimationFrame",
  new Bun.Transpiler({ loader: "ts" }).transformSync(fixtureSource + "\nreturn { apply, send, text };"),
);
const frames = [];
const actions = [];
let scheduled;
const dock = buildDockFixture(
  (initial) => {
    let value = initial;
    return [() => value, (next) => { value = next; }];
  },
  () => ({ browserDock: {
    setFrame: async (frame) => { frames.push(frame); },
    performAction: async (action) => { actions.push(action); },
  } }),
  { getAnimations: () => [] },
  (callback) => { scheduled = callback; return 1; },
);
dock.apply({ openrustDockScope: "first", draft: { revision: 1, text: "First tab" } });
scheduled();
assert.equal(dock.text(), "First tab");
await dock.send({ type: "send", text: "First tab" });
dock.apply(null);
assert.equal(await dock.send({ type: "send", text: "Hidden" }), false);
dock.apply({ openrustDockScope: "second", draft: { revision: 1, text: "Second tab" } });
scheduled();
assert.equal(dock.text(), "Second tab");
assert.deepEqual(frames.map(({ openrustDockScope }) => openrustDockScope), ["first", "second"]);
assert.deepEqual(actions, [{ type: "send", text: "First tab", openrustDockScope: "first" }]);
