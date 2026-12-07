// OpenBot's Store catalog for OpenRust, built offline from OpenBot's own
// marketplace/production-catalog with OpenBot's own build script
// (scripts/build-production-catalog.ts), then shaped the way OpenBot's account
// service answers it (apps/auth-api/src/server/{skill,agent}-marketplace.ts).
// Run from the OpenBot checkout (`upstream/`) with TZ=UTC; writes ui/catalog.json.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// Modules resolve from OpenBot's checkout and its node_modules.
const { unzipSync } = await import("../upstream/node_modules/fflate/esm/index.mjs");
const { parse: parseYaml } = await import("../upstream/node_modules/yaml/dist/index.js");
const { buildProductionCatalog } = await import("../upstream/scripts/build-production-catalog.ts");
const { pluginCatalogResponse } = await import("../upstream/apps/auth-api/src/lib/plugin-catalog-response.ts");
const { decodePluginCatalog } = await import("../upstream/packages/contracts/src/plugin-catalog.ts");

const ui = join(import.meta.dir);
const out = mkdtempSync(join(tmpdir(), "openrust-catalog-"));
try {
  await buildProductionCatalog(join(out, "catalog"));
  const dir = join(out, "catalog");
  const built = JSON.parse(readFileSync(join(dir, "catalog.json"), "utf8"));
  const agents = JSON.parse(readFileSync(join(dir, "agents.json"), "utf8"));
  // The catalog is published all at once: every entry shares the commit date.
  const updatedAt = new Date(
    Number(Bun.spawnSync(["git", "log", "-1", "--format=%ct"], { cwd: "." }).stdout.toString().trim()) * 1000,
  ).toISOString();

  const skills = built.skills.map((skill: Record<string, any>) => {
    const entries = unzipSync(new Uint8Array(readFileSync(join(dir, skill.bundle))));
    const markdown = new TextDecoder().decode(entries["SKILL.md"]);
    const match = markdown.match(/^---\s*\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/u);
    const meta = match ? (parseYaml(match[1] ?? "") as Record<string, unknown>) : {};
    const example = typeof meta["example-prompt"] === "string" ? meta["example-prompt"].trim() : "";
    const icon = readFileSync(join(dir, skill.icon));
    return {
      id: skill.id,
      slug: skill.slug,
      name: skill.name,
      description: skill.description,
      category: skill.category,
      creatorName: "OpenBot",
      creatorAvatarUrl: null,
      version: skill.version,
      installs: 0,
      featured: skill.featured,
      verified: false,
      iconUrl: `data:image/svg+xml;base64,${icon.toString("base64")}`,
      updatedAt,
      versionId: skill.versionId,
      bundleSha256: skill.bundleSha256,
      files: skill.files,
      instructions: match ? markdown.slice(match[0].length).trim() : markdown.trim(),
      ...(example && example.length <= 1_000 ? { examplePrompt: example } : {}),
      cardUrl: null,
      // Files of the skill bundle, installed into an agent's workspace.
      bundle: Object.fromEntries(
        Object.entries(entries).map(([path, bytes]) => [path, Buffer.from(bytes).toString("base64")]),
      ),
    };
  });

  const agentList = agents.agents.map((agent: Record<string, any>) => ({
    id: agent.id,
    name: agent.name,
    title: agent.title,
    description: agent.description,
    creatorName: "OpenBot",
    category: agent.category,
    creatorAvatarUrl: null,
    version: agent.version,
    installs: 0,
    featured: agent.featured,
    verified: false,
    avatarSeed: agent.avatarSeed,
    avatarHue: agent.avatarHue ?? null,
    avatarUrl: null,
    skillCount: agent.skills.length,
    routineCount: agent.routines.length,
    activeRoutineCount: agent.routines.filter((routine: { active: boolean }) => routine.active).length,
    updatedAt,
    versionId: agent.versionId,
    cardUrl: null,
    skills: agent.skills,
    routines: agent.routines,
  }));

  // The Apps catalog (OpenBot's /v1/plugins/catalog answer), decoded as OpenBot's app decodes it.
  const plugins = decodePluginCatalog(await pluginCatalogResponse(new Request("http://localhost/")).json());

  writeFileSync(
    join(ui, "catalog.json"),
    JSON.stringify({ catalogVersion: built.catalogVersion, skills, agents: agentList, plugins }),
  );
  console.log(`catalog: ${skills.length} skills, ${agentList.length} agents, ${plugins.plugins.length} apps`);
} finally {
  rmSync(out, { recursive: true, force: true });
}
