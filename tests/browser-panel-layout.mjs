// Run with Bun against the pinned upstream renderer.
import assert from "node:assert/strict";
import { resolve } from "node:path";
import { browserPanelLayout } from "../ui/browser-panel-layout.ts";

const upstream = resolve(import.meta.dir, "../upstream");
const plugin = browserPanelLayout();
const files = [
  ["packages/ui/src/features/browser/BrowserFullView.tsx", /props\.onSurface\(shown \? \(inline \? nativePage : surfaceElement\)/],
  ["src/renderer/src/features/conversation/BrowserFullViewAdapter.tsx", /inlineNativeDock=.+kind === "local".+[\s\S]+overlay=\{false\}/],
  ["src/renderer/src/features/conversation/conversation-scope.ts", /const browserCanDetach = \(\) =>\s*!props\.runtime && props\.server\?\.kind === "remote"/],
];

for (const [relative, expected] of files) {
  const path = resolve(upstream, relative);
  const original = await Bun.file(path).text();
  const { code } = plugin.transform(original, path);
  assert.match(code, expected, relative);
  new Bun.Transpiler({ loader: path.endsWith(".tsx") ? "tsx" : "ts" }).transformSync(code);
}
