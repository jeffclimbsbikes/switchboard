import { type ChildProcess, execFile, spawn, spawnSync } from "node:child_process";
import type { SpawnedProcess, SpawnOptions } from "@anthropic-ai/claude-agent-sdk";
import { type Invocation, passthroughEnv } from "./run-as.js";

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export interface SshOptions {
  host: string;
  sshPath?: string;
  /** Seconds ssh waits to connect; unset leaves ssh's own default. */
  connectTimeout?: number;
}

const ENV_KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;

const REMOTE_SCRIPT = [
  `case "$0" in "~") d=$HOME;; "~/"*) d=$HOME/\${0#"~/"};; *) d=$0;; esac`,
  'cd "$d" || { echo "switchboard: cannot cd to $d" >&2; exit 1; }',
  `case "$1" in "~/"*) c=$HOME/\${1#"~/"}; shift; exec "$c" "$@";; esac`,
  'exec "$@"',
].join("\n");

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export function shellQuote(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}

/**
 * ssh joins its arguments into one string for the remote shell, so the whole command is quoted into a single argument.
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export function sshInvocation(
  ssh: SshOptions,
  remote: string[],
  env: Record<string, string> = {},
): Invocation {
  const assignments = Object.entries(env)
    .filter(([key]) => ENV_KEY.test(key))
    .map(([key, value]) => `${key}=${shellQuote(value)}`);
  const words = [...(assignments.length ? ["env", ...assignments] : []), ...remote.map(shellQuote)];
  return {
    command: ssh.sshPath ?? "ssh",
    args: [
      "-T",
      "-o",
      "BatchMode=yes",
      "-o",
      "ServerAliveInterval=30",
      "-o",
      "ServerAliveCountMax=3",
      ...(ssh.connectTimeout ? ["-o", `ConnectTimeout=${ssh.connectTimeout}`] : []),
      ssh.host,
      "--",
      words.join(" "),
    ],
  };
}

/**
 * Runs `command args` in `cwd` (a path on the host; a leading `~` is the remote home) under the remote login shell.
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export function sshExecInvocation(
  ssh: SshOptions,
  target: { cwd: string; command: string; args: string[]; env?: Record<string, string> },
): Invocation {
  return sshInvocation(
    ssh,
    ["bash", "-lc", REMOTE_SCRIPT, target.cwd, target.command, ...target.args],
    target.env,
  );
}

/**
 * Runs a shell script on the host with positional arguments (`$0`, `$1`, ...).
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export function sshScriptInvocation(ssh: SshOptions, script: string, args: string[] = []): Invocation {
  return sshInvocation(ssh, ["bash", "-lc", script, ...args]);
}

/**
 * The environment run_as forwards, minus the local PATH: the remote login shell supplies its own.
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export function sshEnv(
  env: Record<string, string | undefined>,
  explicit: Record<string, string> = {},
): Record<string, string> {
  const { PATH: _local, ...rest } = passthroughEnv(env);
  return { ...rest, ...explicit };
}

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export function spawnClaudeOverSsh(
  ssh: SshOptions,
  cwd: string,
  explicitEnv: Record<string, string>,
): (options: SpawnOptions) => SpawnedProcess {
  return (options) => {
    const inv = sshExecInvocation(ssh, {
      cwd,
      command: options.command,
      args: options.args,
      env: sshEnv(options.env, explicitEnv),
    });
    const child: ChildProcess = spawn(inv.command, inv.args, {
      cwd: "/",
      signal: options.signal,
      stdio: ["pipe", "pipe", "inherit"],
    });
    return child as unknown as SpawnedProcess;
  };
}

const homes = new Map<string, Promise<string>>();

/**
 * The host's $HOME, asked once per host and kept; a failed lookup is retried next time.
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export function remoteHome(ssh: SshOptions): Promise<string> {
  const key = `${ssh.sshPath ?? "ssh"}\0${ssh.host}`;
  let home = homes.get(key);
  if (!home) {
    const inv = sshScriptInvocation({ connectTimeout: 10, ...ssh }, 'printf %s "$HOME"');
    home = new Promise<string>((resolve, reject) => {
      execFile(inv.command, inv.args, { timeout: PROBE_TIMEOUT_MS }, (err, stdout) => {
        const out = String(stdout).trim();
        if (err || !out.startsWith("/")) reject(new Error(`cannot read $HOME on ${ssh.host}`));
        else resolve(out);
      });
    });
    homes.set(key, home);
    home.catch(() => homes.delete(key));
  }
  return home;
}

/**
 * An absolute path on the host: a leading `~` becomes its $HOME (ACP agents require an absolute cwd).
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export async function resolveRemotePath(ssh: SshOptions, path: string): Promise<string> {
  if (path !== "~" && !path.startsWith("~/")) return path;
  const home = await remoteHome(ssh);
  return path === "~" ? home : `${home}/${path.slice(2)}`;
}

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export type HostProbe = "yes" | "no" | "unreachable";

const PROBE_TIMEOUT_MS = 20_000;

const COMMAND_EXISTS = [
  `c=$0; case "$c" in "~/"*) c=$HOME/\${c#"~/"};; esac`,
  'case "$c" in */*) [ -x "$c" ];; *) command -v "$c" >/dev/null;; esac',
].join("\n");

const IS_DIRECTORY = [
  `d=$0; case "$d" in "~") d=$HOME;; "~/"*) d=$HOME/\${d#"~/"};; esac`,
  '[ -d "$d" ]',
].join("\n");

/**
 * Runs a test script on the host; ssh's own failures (exit 255, no answer in time) are `unreachable`, not `no`.
 *
 * @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31.
 */
export function probeHost(ssh: SshOptions, script: string, args: string[] = []): HostProbe {
  const inv = sshScriptInvocation({ connectTimeout: 5, ...ssh }, script, args);
  const run = spawnSync(inv.command, inv.args, { stdio: "ignore", timeout: PROBE_TIMEOUT_MS });
  if (run.error || run.status === null || run.status === 255) return "unreachable";
  return run.status === 0 ? "yes" : "no";
}

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export const hostReachable = (ssh: SshOptions): boolean => probeHost(ssh, "true") === "yes";

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export const hostHasCommand = (ssh: SshOptions, command: string): HostProbe =>
  probeHost(ssh, COMMAND_EXISTS, [command]);

/** @deprecated The ssh `host` setting is replaced by peers (see docs/NOTES.md, "Peers"); removed in the first release after 2027-03-31. */
export const hostHasDirectory = (ssh: SshOptions, path: string): HostProbe =>
  probeHost(ssh, IS_DIRECTORY, [path]);
