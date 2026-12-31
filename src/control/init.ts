import { mkdirSync, writeFileSync } from "node:fs";
import { basename, delimiter, dirname, resolve } from "node:path";
import { stringify } from "smol-toml";
import { parseConfig, type RawConfig } from "../config.js";
import { findOnPath } from "../drivers/claude-executable.js";
import { localWorkspace } from "./checks.js";

export interface Initialized {
  config: string;
  agents: { id: string; driver: string; executable: string }[];
  workspaces: { id: string; path: string }[];
  content: string;
}

const AGENTS = [
  { id: "claude", name: "claude", driver: "claude" },
  { id: "opencode", name: "opencode", driver: "acp" },
] as const;

function workspaceIds(dirs: string[]): { id: string; path: string }[] {
  const taken = new Set<string>();
  return dirs.map((path) => {
    const base =
      basename(path)
        .replace(/[^A-Za-z0-9_-]+/g, "-")
        .replace(/^-+|-+$/g, "") || "workspace";
    let id = base;
    for (let n = 2; taken.has(id); n++) id = `${base}-${n}`;
    taken.add(id);
    return { id, path };
  });
}

/** Writes the first config; the only thing that ever writes one. */
export function initConfig(configFile: string, dirs: string[]): Initialized {
  const config = resolve(configFile);
  if (dirs.length === 0) throw new Error("Name at least one folder with --workspace <dir>.");
  const workspaces = workspaceIds([...new Set(dirs.map((d) => resolve(d)))]);
  for (const w of workspaces) {
    if (localWorkspace(w.path) === "missing")
      throw new Error(`Nothing was written: ${w.path} is not a folder.`);
  }
  const agents = AGENTS.flatMap(({ id, name, driver }) => {
    const executable = findOnPath(name);
    return executable ? [{ id, driver, executable }] : [];
  });
  if (agents.length === 0) {
    const places = process.env.PATH?.split(delimiter).join(", ");
    throw new Error(
      `Nothing was written: found neither Claude Code (claude) nor OpenCode (opencode) in ${places}.`,
    );
  }
  const settings: RawConfig = {
    listen: "127.0.0.1:8787",
    agents: Object.fromEntries(
      agents.map((a) => [
        a.id,
        a.driver === "claude"
          ? { driver: "claude" as const, executable: a.executable }
          : { driver: "acp" as const, command: [a.executable, "acp"] },
      ]),
    ),
    workspaces: Object.fromEntries(workspaces.map((w) => [w.id, w.path])),
  };
  parseConfig(settings);
  const content = `${stringify(settings)}\n`;
  mkdirSync(dirname(config), { recursive: true });
  try {
    writeFileSync(config, content, { flag: "wx", mode: 0o600 });
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code !== "EEXIST") throw err;
    throw new Error(`${config} already exists, and init only writes the first config.`);
  }
  return { config, agents, workspaces, content };
}
