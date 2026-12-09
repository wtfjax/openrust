// Port coverage: which of OpenBot's IPC channels (packages/contracts/src/ipc-endpoints.ts)
// the Rust backend answers. Run from the repository root: `bun ui/coverage.ts`.
// Writes docs/COVERAGE.md.
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const contract = readFileSync(join(root, "upstream/packages/contracts/src/ipc-endpoints.ts"), "utf8");

type Kind = "request" | "scopedRequest" | "scopedQuery" | "event";
const channels: { name: string; kind: Kind }[] = [];
for (const m of contract.matchAll(/\b(request|scopedRequest|scopedQuery|event)<[\s\S]*?>\(\)\(\s*"([a-z0-9][a-z0-9:._-]*)",?\s*\)/g)) {
  channels.push({ kind: m[1] as Kind, name: m[2] });
}

function rustSources(dir: string): string {
  let out = "";
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) out += rustSources(path);
    else if (path.endsWith(".rs")) out += readFileSync(path, "utf8");
  }
  return out;
}
const rust = rustSources(join(root, "src"));
const literals = new Set([...rust.matchAll(/"([a-z0-9][a-z0-9:._-]*)"/g)].map((m) => m[1]));
// Some IPC requests multiplex several operations. A native handler can cover only a subset.
const partial = new Map(
  [...rust.matchAll(/^\s*\/\/ coverage-partial: ([a-z0-9][a-z0-9:._-]*) — (.+)$/gm)].map((m) => [m[1], m[2]]),
);
const defaults = Object.keys(JSON.parse(readFileSync(join(root, "ui/defaults.json"), "utf8")));
for (const key of defaults) literals.add(key);
const isPorted = (name: string) => literals.has(name) && !partial.has(name);

const area = (name: string) => name.split(":")[0];
const byArea = new Map<string, { done: string[]; missing: string[] }>();
for (const { name } of channels) {
  const a = byArea.get(area(name)) ?? { done: [], missing: [] };
  (isPorted(name) ? a.done : a.missing).push(name);
  byArea.set(area(name), a);
}
const total = channels.length;
const done = channels.filter((c) => isPorted(c.name)).length;
const rows = [...byArea.entries()].sort((a, b) => b[1].missing.length - a[1].missing.length);

let md = `# Cobertura do port\n\nGerado por \`bun ui/coverage.ts\`. Conta os canais IPC do contrato do OpenBot\n`;
md += `(\`packages/contracts/src/ipc-endpoints.ts\`) que o backend em Rust responde. A contagem é estática e exclui os canais marcados como parciais no código.\n\n`;
md += `**${done} de ${total} canais (${Math.round((done / total) * 100)}%).**\n\n`;
md += `| Área | Em Rust | Faltam |\n|---|---:|---:|\n`;
for (const [name, a] of rows) md += `| \`${name}\` | ${a.done.length} | ${a.missing.length} |\n`;
md += `\n## Canais que faltam\n`;
for (const [name, a] of rows) {
  if (a.missing.length === 0) continue;
  md += `\n### ${name}\n\n${a.missing.map((c) => `- \`${c}\`${partial.has(c) ? ` · parcial: ${partial.get(c)}` : ""}`).join("\n")}\n`;
}

md += `\n## Canais completos\n\n<details>\n<summary>Mostrar os canais completos por área</summary>\n`;
for (const [name, a] of rows) {
  if (a.done.length === 0) continue;
  md += `\n**\`${name}\`**\n\n${a.done.map((c) => `- \`${c}\``).join("\n")}\n`;
}
md += `\n</details>\n`;

writeFileSync(join(root, "docs/COVERAGE.md"), md);
console.log(`${done}/${total} channels in Rust; ${rows.filter(([, a]) => a.missing.length).length} areas with gaps`);
