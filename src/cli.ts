#!/usr/bin/env node
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import {
  aaRefs,
  archiveDir,
  arenaRefs,
  type Config,
  defaultConfigPath,
  deprecations,
  loadConfig,
  priceRefs,
  tbenchRefs,
  workspaces,
} from "./config.js";
import { agentCommand, localExecutable, localWorkspace, runChecks } from "./control/checks.js";
import { fetchStatus } from "./control/client.js";
import { initConfig } from "./control/init.js";
import { resolvePaths, socketPath } from "./control/paths.js";
import { type Control, openControl } from "./control/server.js";
import { adoptLoginPath } from "./control/service-path.js";
import { describeStatus, statusReader } from "./control/status.js";
import { AccountsService } from "./core/accounts.js";
import { ArchiveService } from "./core/archive.js";
import { createNotifier } from "./core/notifier.js";
import { PriceBook } from "./core/pricing.js";
import { ArenaBoards, ArtificialAnalysisBoard, BenchBoards } from "./core/rankings.js";
import { DRAIN_LIMIT_MS, SessionManager } from "./core/sessions.js";
import { TerminalBenchBoard } from "./core/terminal-bench.js";
import { claimState, type Db, openDb, StateTaken } from "./db.js";
import { createDrivers } from "./drivers/index.js";
import { hostHasCommand, hostHasDirectory, hostReachable, type SshOptions } from "./drivers/ssh.js";
import { listGrants, revokeAll } from "./http/server.js";
import { createMcpServer, VERSION } from "./mcp/server.js";
import { certWarnings, checkPeers } from "./peer/check.js";
import { Federation } from "./peer/federation.js";
import { importSessions } from "./peer/import.js";
import { openListeners } from "./serve.js";

const USAGE = `switchboard ${VERSION} — MCP control plane for coding-agent sessions

usage: switchboard <command> [--config <file>]

  serve    HTTP server (Streamable HTTP at /mcp, OAuth when configured)
  stdio    MCP over stdin/stdout, for local clients (Claude Code, Desktop)
  check    validate the config and look for the agent executables
  status   what the running serve is doing; --json. Exits 3 when none is running
  init     write a first config: --workspace <dir>..., once; --json
  paths    where the config, state and control socket are (--json)
  grants   list connected clients; --revoke signs them all out
  archive  summarize old sessions into the archive and remove them; --dry-run lists them
  peers import <peer>  move this machine's sessions of agents <peer> now serves to it; --dry-run lists them

config: --config, $SWITCHBOARD_CONFIG, or ~/.config/switchboard/config.toml`;

process.removeAllListeners("warning");
process.on("warning", (w: Error & { code?: string }) => {
  if (w.code !== "CLAUDE_SDK_CAN_USE_TOOL_SHADOWED" && w.name !== "ExperimentalWarning") console.error(w);
});

function log(...args: unknown[]) {
  console.error("[switchboard]", ...args);
}

function artificialAnalysis(config: Config, db: Db): ArtificialAnalysisBoard | undefined {
  const section = config.rankings.artificial_analysis;
  const key = section ? process.env[section.api_key_env]?.trim() : undefined;
  return key && aaRefs(config).length > 0 ? new ArtificialAnalysisBoard(key, db) : undefined;
}

function boot(config: Config) {
  const db = openDb(join(config.state_dir, "switchboard.db"));
  const manager = new SessionManager({
    config,
    db,
    drivers: createDrivers(config),
    notifier: createNotifier(config.notify),
    prices: new PriceBook(priceRefs(config)),
    bench: new BenchBoards(
      new ArenaBoards(arenaRefs(config), db),
      artificialAnalysis(config, db),
      new TerminalBenchBoard(tbenchRefs(config), db),
    ),
  });
  manager.usage.start();
  manager.prices?.start();
  manager.bench?.start();
  manager.archive?.start();
  return { db, manager };
}

async function frontDoor(config: Config, manager: SessionManager): Promise<Federation | undefined> {
  if (config.peers.length === 0) return undefined;
  const federation = new Federation({
    config,
    local: manager,
    notifier: createNotifier(config.notify),
    cacheDir: join(config.state_dir, "peers"),
  });
  await federation.connectPeers();
  for (const problem of federation.problems()) log(`warning: ${problem}`);
  for (const peer of federation.status()) {
    log(`peer ${peer.id}: ${peer.reachable ? "answering" : `not answering (${peer.reason ?? "unknown"})`}`);
  }
  return federation;
}

async function check(config: Config): Promise<boolean> {
  let ok = true;
  for (const line of deprecations(config)) console.log(`warning: ${line}`);
  const ssh = (host: string): SshOptions => ({ host });
  const reachable = new Map<string, boolean>();
  const isUp = (host: string) => {
    if (!reachable.has(host)) reachable.set(host, hostReachable(ssh(host)));
    return reachable.get(host) as boolean;
  };
  for (const [id, agent] of Object.entries(config.agents)) {
    const cmd = agentCommand(agent);
    if (cmd === null) {
      console.log(`agent ${id}: ${agent.driver}`);
      continue;
    }
    const host = "host" in agent ? agent.host : undefined;
    if (host) {
      const found = isUp(host) ? hostHasCommand(ssh(host), cmd) : "unreachable";
      ok &&= found === "yes";
      const mark = { yes: "✓", no: "✗ not found", unreachable: "✗ host unreachable" };
      console.log(`agent ${id}: ${agent.driver} → ${cmd} on ${host} ${mark[found]}`);
      continue;
    }
    const found = localExecutable(agent) !== null;
    ok &&= found;
    console.log(`agent ${id}: ${agent.driver} → ${cmd} ${found ? "✓" : "✗ not found"}`);
  }
  for (const w of workspaces(config)) {
    if (w.host) {
      const found = isUp(w.host) ? hostHasDirectory(ssh(w.host), w.path) : "unreachable";
      ok &&= found === "yes";
      const mark = { yes: "✓", no: "✗ missing", unreachable: "✗ host unreachable" };
      console.log(`workspace ${w.id}: ${w.path} on ${w.host} ${mark[found]}`);
      continue;
    }
    const status = localWorkspace(w.path);
    ok &&= status !== "missing";
    const mark = {
      ok: "✓",
      missing: "✗ missing",
      unreadable: "? not readable by this user (fine for run_as agents)",
    };
    console.log(`workspace ${w.id}: ${w.path} ${mark[status]}`);
  }
  if (config.archive) {
    console.log(
      `archive: after ${Math.round(config.archive.after / 86_400_000)}d → ${archiveDir(config)} (summarizer ${config.archive.summarizer.agent})`,
    );
  }
  const peers = await checkPeers(config);
  ok &&= peers.ok;
  for (const line of peers.lines) console.log(line);
  if (config.peer_server) {
    console.log(
      `peer_server: ${config.peer_server.listen}${config.peer_server.allow_import ? " (imports allowed)" : ""}${config.http.enabled ? "" : " · http disabled"}`,
    );
  }
  for (const line of certWarnings(config)) console.log(`warning: ${line}`);
  console.log(
    `auth: ${config.auth.login} · listen ${config.listen}${config.public_url ? ` · ${config.public_url}` : ""}`,
  );
  return ok;
}

async function main() {
  const service = process.env.SWITCHBOARD_SERVICE === "1";
  // Ours alone: agents must not inherit it.
  delete process.env.SWITCHBOARD_SERVICE;
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      config: { type: "string", short: "c" },
      help: { type: "boolean", short: "h" },
      version: { type: "boolean" },
      revoke: { type: "boolean" },
      "dry-run": { type: "boolean" },
      json: { type: "boolean" },
      workspace: { type: "string", multiple: true },
    },
  });
  if (values.version) return console.log(VERSION);
  const command = positionals[0];
  if (values.help || !command) return console.log(USAGE);
  const configPath = resolve(values.config ?? defaultConfigPath());

  if (command === "paths") return console.log(JSON.stringify(resolvePaths(configPath)));

  if (command === "status") {
    const status = await fetchStatus(resolvePaths(configPath).socket);
    if (!status) {
      console.error("switchboard is not running");
      process.exitCode = 3;
      return;
    }
    return console.log(values.json ? JSON.stringify(status) : describeStatus(status));
  }

  if (command === "init") {
    const dirs = [...(values.workspace ?? []), ...positionals.slice(1)];
    await adoptLoginPath(() => {});
    try {
      const { content, ...written } = initConfig(configPath, dirs);
      console.log(values.json ? JSON.stringify(written) : `wrote ${written.config}\n\n${content.trim()}`);
    } catch (err) {
      console.error(err instanceof Error ? err.message : err);
      process.exitCode = 1;
    }
    return;
  }

  const config = loadConfig(configPath);

  if (command === "check") {
    process.exitCode = (await check(config)) ? 0 : 1;
    return;
  }

  if (command === "grants") {
    const db = openDb(join(config.state_dir, "switchboard.db"));
    if (values.revoke) return console.log(`revoked ${revokeAll(db)} token(s)`);
    for (const [name, m] of Object.entries(config.machine_clients))
      console.log(
        JSON.stringify({
          machine_client: name,
          user: m.user,
          token_file: m.token_file,
          revoke: "delete or rotate the token file",
        }),
      );
    const grants = listGrants(db);
    if (!grants.length) return console.log("no active grants");
    for (const g of grants) console.log(JSON.stringify(g));
    return;
  }

  if (command === "archive") {
    if (!config.archive) {
      console.error("no [archive] section in the config");
      process.exitCode = 1;
      return;
    }
    const service = new ArchiveService({
      config,
      db: openDb(join(config.state_dir, "switchboard.db")),
      drivers: createDrivers(config),
      notifier: createNotifier(config.notify),
    });
    const dryRun = values["dry-run"] === true;
    const run = await service.run({ dryRun });
    const verb = dryRun ? "would archive" : "archived";
    console.log(`${verb} ${run.sessions.length} session(s)${run.sessions.length ? ":" : ""}`);
    for (const s of run.sessions) {
      console.log(
        `  ${s.name}  ${s.agent}  ${s.updatedAt.slice(0, 10)}  ${s.title}${s.file ? `  → ${s.file}` : ""}`,
      );
    }
    for (const f of run.failed) console.error(`  failed ${f.name}: ${f.error}`);
    process.exitCode = run.failed.length ? 1 : 0;
    setTimeout(() => process.exit(), 2_000).unref();
    return;
  }

  if (command === "peers") {
    if (positionals[1] !== "import" || !positionals[2]) {
      console.error(USAGE);
      process.exitCode = 2;
      return;
    }
    const dryRun = values["dry-run"] === true;
    const report = await importSessions({
      config,
      db: openDb(join(config.state_dir, "switchboard.db")),
      peerId: positionals[2],
      dryRun,
    });
    console.log(
      `${dryRun ? "would move" : "moved"} ${report.moved.length} session(s)${report.moved.length ? `: ${report.moved.join(", ")}` : ""}`,
    );
    for (const s of report.skipped) console.log(`  skipped ${s.name} (${s.state}): ${s.reason}`);
    for (const f of report.failed) console.error(`  failed ${f.name}: ${f.error}`);
    process.exitCode = report.failed.length ? 1 : 0;
    return;
  }

  if (command === "stdio") {
    const { manager } = boot(config);
    const federation = await frontDoor(config, manager);
    const server = createMcpServer(federation ?? manager, { maxWaitMs: config.max_wait });
    await server.connect(new StdioServerTransport());
    const stop = async () => {
      federation?.halt();
      await manager.shutdown();
      process.exit(0);
    };
    process.stdin.on("end", stop);
    process.on("SIGTERM", stop);
    process.on("SIGINT", stop);
    return;
  }

  if (command === "serve") {
    if (service) await adoptLoginPath(log);
    try {
      claimState(config.state_dir);
    } catch (err) {
      if (!(err instanceof StateTaken)) throw err;
      log(err.message);
      process.exit(4);
    }
    const { db, manager } = boot(config);
    const federation = await frontDoor(config, manager);
    const listeners = await openListeners({
      config,
      db,
      manager,
      federation,
      accounts: new AccountsService({ config }),
      log,
    });
    let control: Control | undefined;
    let finishing = false;
    let signalled = false;
    const drainAndExit = async () => {
      log(`draining: letting running turns finish (up to ${DRAIN_LIMIT_MS / 60_000} min)`);
      const drained = manager.drain();
      control?.publish();
      const interrupted = await drained;
      if (interrupted.length) log(`interrupted ${interrupted.join(", ")}; they continue after the restart`);
      log("shutting down");
      await listeners.close();
      federation?.halt();
      await manager.shutdown();
      await control?.close();
      process.exit(0);
    };
    const finish = () => {
      if (finishing) return;
      finishing = true;
      void drainAndExit();
    };
    const onSignal = () => {
      if (signalled) {
        log("second signal, exiting now; running turns continue after the next start");
        process.exit(1);
      }
      signalled = true;
      finish();
    };
    process.on("SIGTERM", onSignal);
    process.on("SIGINT", onSignal);
    try {
      control = await openControl({
        socket: socketPath(config.state_dir),
        status: statusReader(config, {
          service,
          rows: () => (federation ?? manager).statusRows(),
          peers: () => federation?.status() ?? [],
          draining: () => manager.isDraining,
        }),
        checks: () => runChecks(config, configPath),
        restart: finish,
        watch: (changed) => {
          const unwatch = [manager.onChange(changed), federation?.onChange(changed)];
          return () => {
            for (const stop of unwatch) stop?.();
          };
        },
      });
    } catch (err) {
      log(`warning: no control socket: ${err instanceof Error ? err.message : err}`);
    }
    return;
  }

  console.error(USAGE);
  process.exitCode = 2;
}

main().catch((err) => {
  log(err instanceof Error ? err.message : err);
  process.exit(1);
});
