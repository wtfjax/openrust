// Builds (or serves) OpenBot's original interface for OpenRust.
//   bun ui/build.mjs build   -> ui/dist (embedded into the Rust binary)
//   bun ui/build.mjs dev     -> Vite dev server on :5173 (used by debug builds)
import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const ui = dirname(fileURLToPath(import.meta.url));
const upstream = join(ui, "..", "upstream");
const mode = process.argv[2] === "dev" ? "dev" : "build";
// OpenBot commit this version of OpenRust was built and tested against.
const OPENBOT_COMMIT = "a071978b72729da4a15416314dd9b7665d141b92";

if (!existsSync(join(upstream, "package.json"))) {
  run("git", ["-c", "core.longpaths=true", "clone", "https://github.com/nightly-labs/openbot.git", upstream], join(ui, ".."));
  run("git", ["-c", "core.longpaths=true", "checkout", OPENBOT_COMMIT], upstream);
}
if (!existsSync(join(upstream, "node_modules"))) {
  run("bun", ["install", "--ignore-scripts"], upstream);
}
if (!existsSync(join(ui, "node_modules", "@tauri-apps", "api"))) {
  run("bun", ["install"], ui);
}
// OpenBot's default values for the channels the Rust backend serves at startup.
run("bun", [join(ui, "gen-defaults.ts")], upstream);
// OpenBot's Store catalog (agents and skills), built offline from OpenBot's own files.
run("bun", [join(ui, "gen-catalog.ts")], upstream, { TZ: "UTC" });
// The pieces of OpenBot's chat visual document, for the openbot-visual protocol.
run("bun", [join(ui, "gen-visual.ts")], upstream);
copyFileSync(join(ui, "vite.openrust.config.ts"), join(upstream, "vite.openrust.config.ts"));
const vite = join(upstream, "node_modules", ".bin", process.platform === "win32" ? "vite.exe" : "vite");
const args = mode === "dev" ? ["--config", "vite.openrust.config.ts"] : ["build", "--config", "vite.openrust.config.ts"];
run(vite, args, upstream);

function run(cmd, args, cwd, env = {}) {
  const r = spawnSync(cmd, args, { cwd, stdio: "inherit", env: { ...process.env, ...env } });
  if (r.status !== 0) process.exit(r.status ?? 1);
}
