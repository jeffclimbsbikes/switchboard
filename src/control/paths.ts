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

function stateDirIn(text: string): unknown {
  try {
    return parseToml(text).state_dir;
  } catch {
    // A typo elsewhere in the file must not hide a running engine from the app.
    return /^\s*state_dir\s*=\s*(["'])(.*?)\1/m.exec(text)?.[2];
  }
}

/** Reads only `state_dir`, so it answers for a config that is missing, not yet valid or not even TOML. */
export function resolvePaths(configFile = defaultConfigPath()): Paths {
  const config = resolve(configFile);
  const configExists = existsSync(config);
  const set = configExists ? stateDirIn(readFileSync(config, "utf8")) : undefined;
  const stateDir = resolve(typeof set === "string" ? expandHome(set) : defaultStateDir());
  return { config, configExists, stateDir, socket: socketPath(stateDir) };
}
