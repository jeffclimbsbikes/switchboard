import { join } from "node:path";
import { type Box, freePort, type Server, type Settings, until } from "./harness.js";

/** The settings of the switchboard that controls others. */
export async function frontSettings(): Promise<Settings> {
  return { link: { name: "main", listen: `127.0.0.1:${await freePort()}` } };
}

export interface Machine {
  name: string;
  port: number;
  server: Server;
  socket: string;
}

/** A second switchboard on this computer with its own state, listening for a main one. */
export async function startMachine(box: Box, name: string, over: Settings = {}): Promise<Machine> {
  const port = await freePort();
  const state = box.dir(`${name}-state`);
  const server = await box.server({
    state_dir: state,
    http: { enabled: false },
    link: { name, listen: `127.0.0.1:${port}` },
    agents: { claude: { driver: "claude", description: `runs on ${name}` } },
    workspaces: { ws: box.dir(`${name}-ws`) },
    ...over,
  });
  return { name, port, server, socket: join(state, "control.sock") };
}

export async function openCode(box: Box, machine: Machine): Promise<string> {
  const res = await box.cli(["control", "open", "--config", machine.server.config]);
  const code = /\b[0-9A-Z]{4}-[0-9A-Z]{4}-[0-9A-Z]{4}\b/.exec(res.stdout)?.[0];
  if (!code) throw new Error(`control open showed no code (${res.code}):\n${res.stdout}${res.stderr}`);
  return code;
}

export const add = (box: Box, main: Server, machine: Machine, code: string) =>
  box.spawn(["add", `127.0.0.1:${machine.port}`, "--config", main.config], {}, `${code}\n`);

/** Pairs through the command line, as a person at two terminals would. */
export async function pair(box: Box, main: Server, machine: Machine): Promise<void> {
  const adding = add(box, main, machine, await openCode(box, machine));
  await until("the request to show on the machine", async () => {
    if (adding.result) throw new Error(`add ended early:\n${adding.output}`);
    const res = await box.cli(["control", "--json", "--config", machine.server.config]);
    return (JSON.parse(res.stdout) as { request?: object }).request;
  });
  const allowed = await box.cli(["control", "allow", "--config", machine.server.config]);
  if (allowed.code !== 0) throw new Error(`control allow: ${allowed.stderr}`);
  const { code } = await adding.exited();
  if (code !== 0) throw new Error(`add exited ${code}:\n${adding.output}`);
}
