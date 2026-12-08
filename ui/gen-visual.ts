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
import { chatVisualUnavailableResponse, STATIC_PREVIEW_POLICY } from "../upstream/src/main/chat-visual-protocol.ts";
import { messages as en } from "../upstream/packages/i18n/src/messages/en/chat.ts";
import { messages as pt } from "../upstream/packages/i18n/src/messages/pt/chat.ts";

const page = chatVisualDocument("x");
const between = (open: string, close: string) => {
  const start = page.indexOf(open);
  const end = page.indexOf(close, start);
  if (start < 0 || end < 0) throw new Error(`chat visual piece not found: ${open}`);
  return page.slice(start + open.length, end);
};
// The "This page did not load" page (chatVisualUnavailableResponse), per language, reason and look.
const megabytes = CHAT_VISUAL_PAGE_LIMIT / (1_024 * 1_024);
const say = (table: Record<string, string>, key: string) =>
  (table[key] ?? (en as Record<string, string>)[key] ?? "").replaceAll("{megabytes}", String(megabytes));
const unavailable: Record<string, Record<string, Record<string, string>>> = {};
for (const [lang, table] of [["en", en], ["pt", pt]] as const) {
  unavailable[lang] = {};
  for (const reason of ["missing", "tooLarge", "unreadable"] as const) {
    const t = (key: string) => say(table as Record<string, string>, key);
    const text = {
      title: t("chat.visual.pageUnavailable"),
      reason: t(reason === "missing" ? "chat.visual.pageMissing" : reason === "tooLarge" ? "chat.visual.pageTooLarge" : "chat.visual.pageUnreadable"),
      step: t(reason === "tooLarge" ? "chat.visual.pageMakeSmaller" : "chat.visual.pageMakeAgain"),
    };
    unavailable[lang][reason] = {};
    for (const look of ["plain", "dark", "light"] as const) {
      const url = new URL(look === "plain" ? "openbot-visual://file/x" : `openbot-visual://file/x?static=1&appearance=${look}`);
      unavailable[lang][reason][look] = await chatVisualUnavailableResponse(url, text).text();
    }
  }
}
const out = {
  unavailable,
  baseStyle: between('<style id="openbot-visual-base">', "</style>"),
  bootstrap: between('<script id="openbot-visual-bootstrap">', "</script>"),
  themes: { dark: chatVisualAppTheme("dark"), light: chatVisualAppTheme("light") },
  frameSandbox: CHAT_VISUAL_FRAME_SANDBOX,
  noDnsPrefetch: CHAT_VISUAL_NO_DNS_PREFETCH,
  pageLimit: CHAT_VISUAL_PAGE_LIMIT,
  staticPreviewPolicy: STATIC_PREVIEW_POLICY,
};
writeFileSync(join(import.meta.dir, "chat-visual.json"), JSON.stringify(out, null, 1));
