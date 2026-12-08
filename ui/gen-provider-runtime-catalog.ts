// Read the pinned OpenBot lock and project only the catalog fields used by OpenRust.
// Run with bun ui/gen-provider-runtime-catalog.ts [path-to-upstream].
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const upstream = resolve(process.argv[2] ?? join(import.meta.dir, "../upstream"));
const upstreamFile = (file: string) => pathToFileURL(join(upstream, file)).href;
const { parseAgentRuntimeLock } = await import(upstreamFile("scripts/agent-runtime-lock.ts"));
const { providerRuntimeDescriptor } = await import(upstreamFile("src/main/provider-runtime-descriptors.ts"));
const { MANAGED_RUNTIME_PROVIDERS, MANAGED_TOOL_RUNTIMES } = await import(upstreamFile("packages/contracts/src/agent-providers.ts"));
const lockText = (await Bun.file(join(upstream, "native-runtime.lock.json")).text()).replaceAll("\r\n", "\n");
const lock = parseAgentRuntimeLock(JSON.parse(lockText));
const upstreamCommit = execFileSync("git", ["-C", upstream, "rev-parse", "HEAD"], { encoding: "utf8" }).trim();
const targets = ["darwin-arm64", "darwin-x64", "linux-x64", "linux-arm64", "win32-x64"];
const runtimes = [...MANAGED_RUNTIME_PROVIDERS, ...MANAGED_TOOL_RUNTIMES];
const entries = Object.fromEntries(
  targets.map((target) => [
    target,
    Object.fromEntries(
      runtimes.flatMap((runtime) => {
        const { version, url, archiveDigest, downloadBytes, installedBytes } =
          providerRuntimeDescriptor(runtime).spec(target, lock);
        return archiveDigest
          ? [[runtime, { version, url, archiveDigest, downloadBytes, installedBytes }]]
          : [];
      }),
    ),
  ]),
);
const catalog = {
  upstreamCommit,
  lockSha256: createHash("sha256").update(lockText).digest("hex"),
  entries,
};
await Bun.write(new URL("./provider-runtime-catalog.json", import.meta.url), JSON.stringify(catalog, null, 2) + "\n");
