// OpenRust renderer entry. Static imports run in order: first the boot
// (preload bridge + fallback), then OpenBot's interface.
// Being static, the whole startup graph is bundled into one file.
import "./boot";
import "@openbot-renderer";
import "./browser-panel.css";
