import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";
import { parse as parseToml } from "smol-toml";
import { z } from "zod";
import { PRICE_REF, type PriceLookup } from "./core/pricing.js";
import { type BenchLookup, benchFor, withRanks } from "./core/rankings.js";
import type { ModelInfo } from "./types.js";

const duration = z
  .union([z.number().int().nonnegative(), z.string().regex(/^\d+(ms|s|m|h|d)$/)])
  .transform((v) => (typeof v === "number" ? v : parseDuration(v)));

export function parseDuration(text: string): number {
  const m = /^(\d+)(ms|s|m|h|d)$/.exec(text);
  if (!m) throw new Error(`bad duration: ${text}`);
  const n = Number(m[1]);
  const unit = m[2] as "ms" | "s" | "m" | "h" | "d";
  return n * { ms: 1, s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000 }[unit];
}

const path = z.string().transform(expandHome);

const sshHost = z
  .string()
  .regex(
    /^[A-Za-z0-9._@][A-Za-z0-9._@-]*$/,
    "not a valid SSH destination (letters, digits, . _ - @; must not start with -)",
  );

const description = z.string().max(300).optional();

const unixUser = z.string().regex(/^[a-z_][a-z0-9_-]*\$?$/i, "not a valid Unix username");

const price = z.number().nonnegative();

const arenaField = z
  .union([z.string().min(1), z.array(z.string().min(1)).min(1)])
  .transform((v) => (typeof v === "string" ? [v] : v));

const modelEntry = z.object({
  id: z.string().min(1),
  label: z.string().max(100).optional(),
  description: z.string().max(300).optional(),
  input_price: price.optional(),
  output_price: price.optional(),
  price_ref: z.string().regex(PRICE_REF, 'must look like "ollama:<model>" or "anthropic:<model>"').optional(),
  arena: arenaField.optional(),
  aa: z.string().min(1).optional(),
  tbench: z.string().min(1).optional(),
  notes: z.string().max(500).optional(),
  default: z.boolean().default(false),
});

const models = z
  .array(modelEntry)
  .superRefine((list, ctx) => {
    const seen = new Set<string>();
    for (const [i, m] of list.entries()) {
      if (seen.has(m.id))
        ctx.addIssue({ code: "custom", path: [i, "id"], message: `duplicate model "${m.id}"` });
      seen.add(m.id);
    }
    if (list.filter((m) => m.default).length > 1) {
      ctx.addIssue({ code: "custom", message: "at most one model can be the default" });
    }
  })
  .optional();

const claudeAgent = z.object({
  driver: z.literal("claude"),
  executable: z.string().optional(),
  model: z.string().optional(),
  permission_mode: z
    .enum(["default", "acceptEdits", "plan", "bypassPermissions", "dontAsk", "auto"])
    .default("default"),
  append_system_prompt: z.string().optional(),
  run_as: unixUser.optional(),
  host: sshHost.optional(),
  workspace: z.string().min(1).optional(),
  models,
  description,
  default: z.boolean().default(false),
});

const acpAgent = z.object({
  driver: z.literal("acp"),
  command: z.array(z.string()).min(1),
  env: z.record(z.string(), z.string()).default({}),
  model: z.string().optional(),
  run_as: unixUser.optional(),
  host: sshHost.optional(),
  workspace: z.string().min(1).optional(),
  models,
  description,
  default: z.boolean().default(false),
});

const fakeAgent = z.object({
  driver: z.literal("fake"),
  workspace: z.string().min(1).optional(),
  models,
  description,
  default: z.boolean().default(false),
});

const agent = z.discriminatedUnion("driver", [claudeAgent, acpAgent, fakeAgent]);

const workspace = z.union([
  z.string(),
  z.object({ path: z.string(), host: sshHost.optional(), description, default: z.boolean().default(false) }),
]);

/** A workspace on a host keeps its path as written: it is a path on that machine, not this one. */
function resolveWorkspace(w: z.output<typeof workspace>): z.output<typeof workspace> {
  if (typeof w === "string") return expandHome(w);
  return w.host ? w : { ...w, path: expandHome(w.path) };
}

/** `~` in a host agent's executable is the remote home; the remote shell expands it. */
function resolveAgent(a: z.output<typeof agent>): z.output<typeof agent> {
  return a.driver === "claude" && a.executable !== undefined && !a.host
    ? { ...a, executable: expandHome(a.executable) }
    : a;
}

const auth = z.discriminatedUnion("login", [
  z.object({ login: z.literal("none") }),
  z.object({
    login: z.literal("cloudflare-access"),
    team: z.string().min(1),
    aud: z.string().min(1),
    allow: z.array(z.string().email()).min(1),
  }),
  /** For local development only: every /authorize is approved as `email`. Refused unless listening on loopback. */
  z.object({ login: z.literal("dev"), email: z.string().email() }),
]);

const notify = z
  .object({
    telegram: z.object({ token_env: z.string().default("TELEGRAM_BOT_TOKEN"), chat: z.string() }).optional(),
    ntfy: z.object({ url: z.string().url() }).optional(),
    command: z.array(z.string()).min(1).optional(),
    nag_after: duration.default(600_000),
  })
  .default({ nag_after: 600_000 });

const usage = z
  .object({
    ollama: z.object({ api_key_env: z.string().min(1).default("OLLAMA_API_KEY") }).optional(),
    claude: z.object({ probe: z.boolean().default(false) }).optional(),
  })
  .default({});

const rankings = z
  .object({
    artificial_analysis: z
      .object({ api_key_env: z.string().min(1).default("ARTIFICIAL_ANALYSIS_API_KEY") })
      .optional(),
  })
  .default({});

const archive = z.object({
  after: duration.default(35 * 86_400_000),
  dir: path.optional(),
  summarizer: z.object({ agent: z.string().min(1), model: z.string().min(1).optional() }),
  max_per_run: z.number().int().positive().default(20),
  delete_agent_transcripts: z.boolean().default(false),
  agent_hint: z.boolean().default(true),
});

const user = z.object({
  agents: z.array(z.string()).optional(),
  workspaces: z.array(z.string()).optional(),
  notify_chat: z.string().optional(),
});

const users = z
  .record(z.string(), user)
  .default({})
  .transform((u) => Object.fromEntries(Object.entries(u).map(([email, v]) => [email.toLowerCase(), v])));

/**
 * A local program (no browser, so no OAuth) acting as one configured user. It
 * presents the token in `token_file` as a bearer token; accepted only from
 * loopback and never through the tunnel (requests carrying Cloudflare's
 * cf-ray / cf-connecting-ip headers are refused). The user must be listed in
 * `users` with both `agents` and `workspaces`, which scope it. Revoke by
 * deleting or rotating the file (read on every request).
 */
const machineClient = z.object({
  token_file: path,
  user: z
    .string()
    .email()
    .transform((e) => e.toLowerCase()),
});

/** A switchboard on another machine whose agents this one lists and drives, over mutual TLS. */
const peer = z.object({
  id: z
    .string()
    .regex(/^[A-Za-z0-9][A-Za-z0-9_-]*$/, "letters, digits, - and _ only")
    .max(40),
  url: z
    .string()
    .url()
    .refine((u) => u.startsWith("https://"), "must be an https:// URL"),
  ca: path,
  cert: path,
  key: path,
  timeout: duration.default(10_000),
});

/** Serve the peer API over mutual TLS so a front door can drive this machine's agents. */
const peerServer = z.object({
  id: z.string().min(1).optional(),
  listen: z.string().min(1),
  cert: path,
  key: path,
  client_ca: path,
  allow_import: z.boolean().default(false),
});

export const configSchema = z
  .object({
    listen: z.string().default("127.0.0.1:8787"),
    public_url: z.string().url().optional(),
    state_dir: path.default(join(homedir(), ".local", "state", "switchboard")),
    max_wait: duration.default(25_000),
    idle_park_after: duration.default(1_800_000),
    max_live_sessions: z.number().int().positive().default(10),
    agents: z
      .record(z.string(), agent)
      .refine((a) => Object.keys(a).length > 0, "configure at least one agent")
      .transform((a) => Object.fromEntries(Object.entries(a).map(([id, v]) => [id, resolveAgent(v)]))),
    workspaces: z
      .record(z.string(), workspace)
      .refine((w) => Object.keys(w).length > 0, "configure at least one workspace")
      .transform((w) => Object.fromEntries(Object.entries(w).map(([id, v]) => [id, resolveWorkspace(v)]))),
    http: z.object({ enabled: z.boolean().default(true) }).default({ enabled: true }),
    peer_server: peerServer.optional(),
    peers: z.array(peer).default([]),
    auth: auth.default({ login: "none" }),
    notify,
    usage,
    rankings,
    archive: archive.optional(),
    users,
    machine_clients: z.record(z.string(), machineClient).default({}),
  })
  .superRefine((config, ctx) => {
    if (!config.http.enabled && !config.peer_server) {
      ctx.addIssue({
        code: "custom",
        path: ["http", "enabled"],
        message: "http.enabled = false needs a [peer_server] (nothing else would be listening)",
      });
    }
    const peerIds = new Set<string>();
    for (const [i, p] of config.peers.entries()) {
      if (peerIds.has(p.id)) {
        ctx.addIssue({ code: "custom", path: ["peers", i, "id"], message: `duplicate peer "${p.id}"` });
      }
      peerIds.add(p.id);
    }
    const summarizer = config.archive?.summarizer;
    if (summarizer) {
      const agent = config.agents[summarizer.agent];
      if (!agent) {
        ctx.addIssue({
          code: "custom",
          path: ["archive", "summarizer", "agent"],
          message: `unknown agent "${summarizer.agent}"; configured: ${Object.keys(config.agents).join(", ")}`,
        });
      } else if (summarizer.model) {
        const catalog = agentModels(agent);
        if (catalog.length > 0 && !catalog.some((m) => m.id === summarizer.model)) {
          ctx.addIssue({
            code: "custom",
            path: ["archive", "summarizer", "model"],
            message: `agent "${summarizer.agent}" has no model "${summarizer.model}"; catalog: ${catalog.map((m) => m.id).join(", ")}`,
          });
        }
      }
    }
    for (const [id, a] of Object.entries(config.agents)) {
      if ("host" in a && a.host && "run_as" in a && a.run_as) {
        ctx.addIssue({
          code: "custom",
          path: ["agents", id, "host"],
          message: `agent "${id}" sets both host and run_as; choose one`,
        });
      }
    }
    for (const [id, a] of Object.entries(config.agents)) {
      if (!a.workspace) continue;
      const w = config.workspaces[a.workspace];
      if (!w) {
        ctx.addIssue({
          code: "custom",
          path: ["agents", id, "workspace"],
          message: `unknown workspace "${a.workspace}"; configured: ${Object.keys(config.workspaces).join(", ")}`,
        });
        continue;
      }
      const agentHost = "host" in a ? a.host : undefined;
      const workspaceHost = typeof w === "string" ? undefined : w.host;
      if (agentHost !== workspaceHost) {
        ctx.addIssue({
          code: "custom",
          path: ["agents", id, "workspace"],
          message: `agent "${id}" runs ${agentHost ? `on ${agentHost}` : "on this machine"}, but workspace "${a.workspace}" is ${workspaceHost ? `on ${workspaceHost}` : "on this machine"}`,
        });
      }
    }
    const defaultsByHost = new Map<string, string[]>();
    for (const [id, w] of Object.entries(config.workspaces)) {
      if (typeof w !== "string" && w.host && w.default) {
        defaultsByHost.set(w.host, [...(defaultsByHost.get(w.host) ?? []), id]);
      }
    }
    for (const [host, ids] of defaultsByHost) {
      if (ids.length > 1) {
        ctx.addIssue({
          code: "custom",
          path: ["workspaces"],
          message: `at most one default workspace per host; host "${host}" has ${ids.join(", ")}`,
        });
      }
    }
    for (const [name, m] of Object.entries(config.machine_clients)) {
      const u = config.users[m.user];
      if (!u?.agents?.length || !u?.workspaces?.length) {
        ctx.addIssue({
          code: "custom",
          path: ["machine_clients", name, "user"],
          message: `machine client "${name}" acts as "${m.user}", which needs [users."${m.user}"] with agents and workspaces`,
        });
      }
    }
    const workspaceIds = Object.keys(config.workspaces);
    for (const [email, u] of Object.entries(config.users)) {
      for (const key of ["agents", "workspaces"] as const) {
        for (const id of u[key] ?? []) {
          if (id.startsWith("peer:") && !peerIds.has(id.slice(5))) {
            ctx.addIssue({
              code: "custom",
              path: ["users", email, key],
              message: `"${id}" names no configured peer; configured: ${[...peerIds].join(", ") || "none"}`,
            });
          }
        }
      }
      for (const id of u.agents ?? []) {
        if (id.startsWith("peer:")) continue;
        if (!(id in config.agents) && config.peers.length === 0) {
          ctx.addIssue({
            code: "custom",
            path: ["users", email, "agents"],
            message: `unknown agent "${id}"; configured: ${Object.keys(config.agents).join(", ")}`,
          });
        }
      }
      for (const id of u.workspaces ?? []) {
        if (id.startsWith("peer:")) continue;
        if (!workspaceIds.includes(id) && config.peers.length === 0) {
          ctx.addIssue({
            code: "custom",
            path: ["users", email, "workspaces"],
            message: `unknown workspace "${id}"; configured: ${workspaceIds.join(", ")}`,
          });
        }
      }
    }
  });

export type RawConfig = z.input<typeof configSchema>;
export type Config = z.output<typeof configSchema>;
export type AgentConfig = z.output<typeof agent>;
export type AuthConfig = z.output<typeof auth>;
export type NotifyConfig = z.output<typeof notify>;
export type RankingsConfig = z.output<typeof rankings>;
export type UsageConfig = z.output<typeof usage>;
export type ArchiveConfig = z.output<typeof archive>;

export function expandHome(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/")) return join(homedir(), p.slice(2));
  return p;
}

export function parseConfig(raw: unknown): Config {
  const result = configSchema.safeParse(raw);
  if (!result.success) {
    const lines = result.error.issues.map((i) => `  ${i.path.join(".") || "(root)"}: ${i.message}`);
    throw new Error(`invalid switchboard config:\n${lines.join("\n")}`);
  }
  return result.data;
}

export const HOST_REMOVAL = "2027-03-31";

/** One line per deprecated setting in use. */
export function deprecations(config: Config): string[] {
  const usesHost =
    Object.values(config.agents).some((a) => "host" in a && a.host) ||
    Object.values(config.workspaces).some((w) => typeof w !== "string" && w.host);
  return usesHost
    ? [
        `the ssh \`host\` setting on agents and workspaces is deprecated and will be removed in the first release after ${HOST_REMOVAL}; run a switchboard on that machine and add it as a [[peers]] entry instead (docs/NOTES.md, "Peers")`,
      ]
    : [];
}

export function loadConfig(file: string): Config {
  const config = parseConfig(parseToml(readFileSync(resolve(file), "utf8")));
  for (const line of deprecations(config)) console.error(`switchboard: warning: ${line}`);
  return config;
}

export function archiveDir(config: Config): string {
  return config.archive?.dir ?? join(config.state_dir, "archive");
}

export function defaultConfigPath(): string {
  return process.env.SWITCHBOARD_CONFIG ?? join(homedir(), ".config", "switchboard", "config.toml");
}

export function defaultAgentId(config: Config): string {
  const entries = Object.entries(config.agents);
  return (entries.find(([, a]) => a.default) ?? entries[0])?.[0] as string;
}

export interface ModelOptions {
  /** A stored default-model override; ignored unless it is in the agent's catalog. */
  override?: string;
  prices?: PriceLookup;
  bench?: BenchLookup;
}

/** Every `price_ref` in the config, for the price book. */
export function priceRefs(config: Config): string[] {
  return Object.values(config.agents).flatMap((a) =>
    (a.models ?? []).flatMap((m) => (m.price_ref ? [m.price_ref] : [])),
  );
}

/** Every `arena` reference in the config, for the benchmark boards. */
export function arenaRefs(config: Config): string[] {
  return Object.values(config.agents).flatMap((a) => (a.models ?? []).flatMap((m) => m.arena ?? []));
}

/** Every `aa` slug in the config, for the Artificial Analysis board. */
export function aaRefs(config: Config): string[] {
  return Object.values(config.agents).flatMap((a) => (a.models ?? []).flatMap((m) => (m.aa ? [m.aa] : [])));
}

/** Every `tbench` name in the config, for the Terminal-Bench board. */
export function tbenchRefs(config: Config): string[] {
  return Object.values(config.agents).flatMap((a) =>
    (a.models ?? []).flatMap((m) => (m.tbench ? [m.tbench] : [])),
  );
}

/** Live list price when found, else the configured one. */
export function agentModels(agent: AgentConfig, options: ModelOptions = {}): ModelInfo[] {
  const catalog = agent.models ?? [];
  const effective = agentDefaultModel(agent, options.override);
  const flagged = catalog.some((m) => m.id === effective);
  const infos = catalog.map((m) => {
    const live = m.price_ref ? options.prices?.lookup(m.price_ref) : undefined;
    const useLive = live !== undefined && (live.input !== undefined || live.output !== undefined);
    const input = useLive ? live.input : m.input_price;
    const output = useLive ? live.output : m.output_price;
    const priced = input !== undefined || output !== undefined;
    const bench = options.bench ? benchFor(options.bench, m.arena ?? [], m.aa, m.tbench) : undefined;
    return {
      id: m.id,
      ...(m.label && { label: m.label }),
      ...(m.description && { description: m.description }),
      ...(input !== undefined && { inputPrice: input }),
      ...(output !== undefined && { outputPrice: output }),
      ...(priced && { priceSource: useLive ? live.source : "config" }),
      ...(useLive && { pricedAt: live.fetchedAt }),
      ...(m.notes && { notes: m.notes }),
      ...(bench && { bench }),
      default: flagged ? m.id === effective : m.default,
    };
  });
  return options.bench ? withRanks(infos) : infos;
}

/**
 * A stored override (when still in the catalog) wins, then the agent's own `model`, then the catalog default.
 */
export function agentDefaultModel(agent: AgentConfig, override?: string): string | undefined {
  if (override && agent.models?.some((m) => m.id === override)) return override;
  return ("model" in agent ? agent.model : undefined) ?? agent.models?.find((m) => m.default)?.id;
}

export interface ConfiguredWorkspace {
  id: string;
  path: string;
  host?: string;
  description?: string;
  default: boolean;
}

/** `default` is per host: the flagged workspace of that host, else its first (local workspaces are one host). */
export function workspaces(config: Config): ConfiguredWorkspace[] {
  const list: ConfiguredWorkspace[] = Object.entries(config.workspaces).map(([id, w]) =>
    typeof w === "string"
      ? { id, path: w, default: false }
      : {
          id,
          path: w.path,
          ...(w.host ? { host: w.host } : {}),
          ...(w.description ? { description: w.description } : {}),
          default: w.default,
        },
  );
  return withHostDefaults(list);
}

/** Exactly one default per host among `list`: the first one flagged, else the first listed. */
export function withHostDefaults<T extends { host?: string; default: boolean }>(list: T[]): T[] {
  const chosen = new Map<string | undefined, T>();
  for (const w of list) {
    const current = chosen.get(w.host);
    if (!current || (w.default && !current.default)) chosen.set(w.host, w);
  }
  return list.map((w) => ({ ...w, default: chosen.get(w.host) === w }));
}
