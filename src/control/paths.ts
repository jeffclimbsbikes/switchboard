import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parse as parseToml } from "smol-toml";
import { defaultConfigPath, defaultStateDir, expandHome } from "../config.js";

export interface Paths {
  config: string;
  configExists: boolean;
  stateDir: string;
  socket: string;
}

export const socketPath = (stateDir: string) => join(resolve(stateDir), "control.sock");

/** Reads only `state_dir`, so it answers for a config that is missing or not yet valid. */
export function resolvePaths(configFile = defaultConfigPath()): Paths {
  const config = resolve(configFile);
  const configExists = existsSync(config);
  const set = configExists ? parseToml(readFileSync(config, "utf8")).state_dir : undefined;
  const stateDir = resolve(typeof set === "string" ? expandHome(set) : defaultStateDir());
  return { config, configExists, stateDir, socket: socketPath(stateDir) };
}
