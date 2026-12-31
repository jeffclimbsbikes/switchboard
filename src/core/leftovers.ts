import { execFile } from "node:child_process";

/** An agent process as it was launched: enough to recognise it after the server that started it died. */
export interface AgentProcess {
  session: string;
  pid: number;
  server: number;
  startedAt: string;
}

interface Running {
  pid: number;
  ppid: number;
  startedMs: number;
}

const START_TOLERANCE_MS = 5_000;
const GRACE_MS = 3_000;
const KILL_WAIT_MS = 2_000;
const POLL_MS = 50;

function etimeMs(etime: string): number {
  const [clock = "", days = "0"] = etime.split("-").reverse();
  const seconds = clock.split(":").reduce((sum, part) => sum * 60 + Number(part), 0);
  return (Number(days) * 86_400 + seconds) * 1000;
}

function running(): Promise<Running[]> {
  return new Promise((resolve) => {
    execFile("ps", ["-A", "-o", "pid=,ppid=,etime="], { maxBuffer: 16 * 1024 * 1024 }, (err, stdout) => {
      if (err) return resolve([]);
      const now = Date.now();
      resolve(
        stdout.split("\n").flatMap((line) => {
          const [pid, ppid, etime] = line.trim().split(/\s+/);
          if (!pid || !ppid || !etime) return [];
          return [{ pid: Number(pid), ppid: Number(ppid), startedMs: now - etimeMs(etime) }];
        }),
      );
    });
  });
}

function tree(root: Running, all: Running[]): Running[] {
  const found = [root];
  for (const parent of found) found.push(...all.filter((p) => p.ppid === parent.pid && !found.includes(p)));
  return found;
}

function signal(pid: number, name: NodeJS.Signals): boolean {
  try {
    process.kill(pid, name);
    return true;
  } catch {
    return false;
  }
}

const same = (a: Running, b: Running) =>
  a.pid === b.pid && Math.abs(a.startedMs - b.startedMs) <= START_TOLERANCE_MS;

async function survivors(of: Running[], ms: number): Promise<Running[]> {
  const deadline = Date.now() + ms;
  for (;;) {
    const now = await running();
    const left = of.filter((p) => now.some((q) => same(p, q)));
    if (left.length === 0 || Date.now() >= deadline) return left;
    await new Promise((resolve) => setTimeout(resolve, POLL_MS));
  }
}

/**
 * Ends agents that outlived the server that launched them, with everything they started. A process counts only
 * if its pid and start time match and its parent is no longer that server. Returns the sessions whose agent
 * could not be ended (another user's process, for example).
 */
export async function endLeftovers(launched: AgentProcess[]): Promise<string[]> {
  if (launched.length === 0) return [];
  const all = await running();
  const orphans = launched.flatMap((agent) => {
    const root = all.find((p) =>
      same(p, { pid: agent.pid, ppid: 0, startedMs: Date.parse(agent.startedAt) }),
    );
    return root && root.ppid !== agent.server
      ? [{ session: agent.session, root, tree: tree(root, all) }]
      : [];
  });
  if (orphans.length === 0) return [];
  for (const { root } of orphans) signal(root.pid, "SIGTERM");
  const everything = orphans.flatMap((o) => o.tree);
  for (const p of await survivors(everything, GRACE_MS)) signal(p.pid, "SIGKILL");
  const left = await survivors(everything, KILL_WAIT_MS);
  return orphans.filter((o) => o.tree.some((p) => left.includes(p))).map((o) => o.session);
}
