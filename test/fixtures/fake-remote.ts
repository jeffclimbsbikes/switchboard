import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

export const FAKE_SSH = resolve(import.meta.dirname, "fake-ssh.sh");

export interface FakeCall {
  host: string;
  opts: string[];
  cmd: string;
}

/** A pretend remote machine for fake-ssh.sh: its own HOME, and a log of every ssh call. */
export function fakeRemote() {
  const root = mkdtempSync(join(tmpdir(), "fake-remote-"));
  const home = join(root, "home");
  mkdirSync(join(home, "bin"), { recursive: true });
  const log = join(root, "ssh.log");
  process.env.FAKE_SSH_HOME = home;
  process.env.FAKE_SSH_LOG = log;
  return {
    root,
    home,
    /** Makes `~/bin/<name>` on the remote a link to a fixture, so the path exists only there. */
    install(name: string, target: string) {
      symlinkSync(target, join(home, "bin", name));
    },
    calls(): FakeCall[] {
      let text = "";
      try {
        text = readFileSync(log, "utf8");
      } catch {}
      return text
        .split("--END--\n")
        .filter(Boolean)
        .map((rec) => {
          const [host = "", opts = "", ...cmd] = rec.split("\n");
          return {
            host: host.slice(5),
            opts: opts.slice(4).trim().split(" "),
            cmd: cmd.join("\n").slice(4).replace(/\n$/, ""),
          };
        });
    },
    cleanup() {
      delete process.env.FAKE_SSH_HOME;
      delete process.env.FAKE_SSH_LOG;
      rmSync(root, { recursive: true, force: true });
    },
  };
}
