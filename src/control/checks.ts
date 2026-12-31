import { closeSync, existsSync, openSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { type AgentConfig, type Config, deprecations, workspaces } from "../config.js";
import { AccountsService, SELF } from "../core/accounts.js";
import { findOnPath, libraryClaude } from "../drivers/claude-executable.js";
import { certWarnings } from "../peer/check.js";

export type WorkspaceState = "ok" | "missing" | "unreadable";

export interface Checks {
  config: { path: string; warnings: string[] };
  agents: { id: string; driver: string; executable: string | null; signedIn: boolean | null }[];
  workspaces: { id: string; path: string; state: WorkspaceState }[];
  fullDiskAccess: "granted" | "missing" | null;
}

const SIGN_IN_TIMEOUT_MS = 8_000;

/** The command an agent is started with, as configured; `null` for an agent that runs none. */
export function agentCommand(agent: AgentConfig): string | null {
  if (agent.driver === "claude") return agent.executable ?? "claude";
  if (agent.driver === "acp") return agent.command[0] ?? null;
  return null;
}

/** Where this machine would find that command, or `null`. */
export function localExecutable(agent: AgentConfig): string | null {
  const cmd = agentCommand(agent);
  if (cmd === null) return null;
  if (agent.driver === "claude" && !agent.executable) return libraryClaude() ?? findOnPath(cmd) ?? null;
  if (cmd.includes("/")) return existsSync(cmd) ? resolve(cmd) : null;
  return findOnPath(cmd) ?? null;
}

export function localWorkspace(path: string): WorkspaceState {
  try {
    return statSync(path).isDirectory() ? "ok" : "missing";
  } catch (err) {
    return (err as NodeJS.ErrnoException).code === "EACCES" ? "unreadable" : "missing";
  }
}

/** Opens macOS's privacy database, which only Full Disk Access allows, and reads nothing from it. */
function fullDiskAccess(): Checks["fullDiskAccess"] {
  if (process.platform !== "darwin") return null;
  try {
    closeSync(openSync(join(homedir(), "Library/Application Support/com.apple.TCC/TCC.db"), "r"));
    return "granted";
  } catch (err) {
    const { code } = err as NodeJS.ErrnoException;
    return code === "EPERM" || code === "EACCES" ? "missing" : null;
  }
}

export async function runChecks(config: Config, configPath: string): Promise<Checks> {
  const accounts = new AccountsService({ config, statusTimeoutMs: SIGN_IN_TIMEOUT_MS });
  const logins = new Map<string, Promise<boolean | null>>();
  const signedIn = (executable: string) => {
    let known = logins.get(executable);
    if (!known) {
      known = accounts.status({ id: SELF, executable, agents: [] }).then(({ status }) => {
        // Claude Code usually renews an expired login by itself, so that one is not a "no".
        if (status === "unknown" || status === "expired_refreshable") return null;
        return status === "logged_in" || status === "expiring";
      });
      logins.set(executable, known);
    }
    return known;
  };
  const agents = Object.entries(config.agents).map(async ([id, agent]) => {
    const elsewhere = ("host" in agent && !!agent.host) || ("run_as" in agent && !!agent.run_as);
    const executable = elsewhere ? null : localExecutable(agent);
    return {
      id,
      driver: agent.driver,
      executable,
      signedIn: agent.driver === "claude" && executable ? await signedIn(executable) : null,
    };
  });
  return {
    config: { path: configPath, warnings: [...deprecations(config), ...certWarnings(config)] },
    agents: await Promise.all(agents),
    workspaces: workspaces(config).map((w) => ({
      id: w.id,
      path: w.path,
      state: w.host ? "unreadable" : localWorkspace(w.path),
    })),
    fullDiskAccess: fullDiskAccess(),
  };
}
