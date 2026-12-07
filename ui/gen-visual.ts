// Build step: the pieces of OpenBot's chat visual document (its base style, bootstrap script and
// app themes), taken from OpenBot's own contracts, so the Rust `openbot-visual` protocol serves
// file preview pages exactly as OpenBot does. Output: ui/chat-visual.json (embedded into Rust).
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  CHAT_VISUAL_FRAME_SANDBOX,
  CHAT_VISUAL_NO_DNS_PREFETCH,
  CHAT_VISUAL_PAGE_LIMIT,
  chatVisualAppTheme,
  chatVisualDocument,
} from "../upstream/packages/contracts/src/chat-visual.ts";
import { STATIC_PREVIEW_POLICY } from "../upstream/src/main/chat-visual-protocol.ts";

const page = chatVisualDocument("x");
const between = (open: string, close: string) => {
  const start = page.indexOf(open);
  const end = page.indexOf(close, start);
  if (start < 0 || end < 0) throw new Error(`chat visual piece not found: ${open}`);
  return page.slice(start + open.length, end);
};
const out = {
  baseStyle: between('<style id="openbot-visual-base">', "</style>"),
  bootstrap: between('<script id="openbot-visual-bootstrap">', "</script>"),
  themes: { dark: chatVisualAppTheme("dark"), light: chatVisualAppTheme("light") },
  frameSandbox: CHAT_VISUAL_FRAME_SANDBOX,
  noDnsPrefetch: CHAT_VISUAL_NO_DNS_PREFETCH,
  pageLimit: CHAT_VISUAL_PAGE_LIMIT,
  staticPreviewPolicy: STATIC_PREVIEW_POLICY,
};
writeFileSync(join(import.meta.dir, "chat-visual.json"), JSON.stringify(out, null, 1));
