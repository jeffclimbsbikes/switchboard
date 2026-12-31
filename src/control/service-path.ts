import { spawn } from "node:child_process";
import { homedir, userInfo } from "node:os";
import { basename, delimiter, join } from "node:path";

const MARK = "__SWITCHBOARD_PATH__";
const TIMEOUT_MS = 3_000;

const usualPlaces = () => [join(homedir(), ".local", "bin"), "/opt/homebrew/bin", "/usr/local/bin"];

function loginShell(): string {
  try {
    return process.env.SHELL || userInfo().shell || "/bin/sh";
  } catch {
    return "/bin/sh";
  }
}

/** `PATH` as the user's login shell sets it up, or `undefined` if it does not say in time. */
function loginShellPath(shell = loginShell()): Promise<string | undefined> {
  // csh accepts -l only on its own; `printenv` gives the colon-separated form in every shell, fish too.
  const flags = /csh$/.test(basename(shell)) ? "-ic" : "-ilc";
  return new Promise((resolve) => {
    const child = spawn(shell, [flags, `printf ${MARK}; printenv PATH; printf ${MARK}`], {
      detached: true,
      stdio: ["ignore", "pipe", "ignore"],
    });
    let out = "";
    let done = false;
    const finish = (path: string | undefined) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      if (child.pid !== undefined) {
        try {
          process.kill(-child.pid, "SIGKILL");
        } catch {}
      }
      child.stdout.destroy();
      resolve(path);
    };
    const timer = setTimeout(() => finish(undefined), TIMEOUT_MS);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      out = (out + chunk).slice(-65_536);
      const parts = out.split(MARK);
      if (parts.length >= 3) finish(parts.at(-2)?.trim() || undefined);
    });
    child.on("error", () => finish(undefined));
    child.on("close", () => finish(undefined));
  });
}

/** For launchd, systemd and Finder, which start programs with a bare `PATH`. */
export async function adoptLoginPath(log: (line: string) => void): Promise<void> {
  const found = await loginShellPath();
  if (!found) log("warning: the login shell did not report its PATH; adding only the usual places");
  const dirs = [found, process.env.PATH].flatMap((p) => p?.split(delimiter) ?? []);
  process.env.PATH = [...new Set([...dirs, ...usualPlaces()].filter(Boolean))].join(delimiter);
}
