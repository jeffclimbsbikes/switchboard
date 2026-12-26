import { randomUUID } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { Readable, Writable } from "node:stream";
import * as acp from "@agentclientprotocol/sdk";

const stateDir = process.env.FAKE_ACP_STATE_DIR;
const resumeMode = process.env.FAKE_ACP_RESUME_MODE ?? "resume";
const modelLog = process.env.FAKE_ACP_MODEL_LOG;
if (stateDir) mkdirSync(stateDir, { recursive: true });

if (process.env.FAKE_ENV_LOG) {
  const seen = Object.fromEntries(Object.entries(process.env).filter(([k]) => k.startsWith("SWITCHBOARD_")));
  appendFileSync(process.env.FAKE_ENV_LOG, `${JSON.stringify(seen)}\n`);
}

const openCodeDb = process.env.FAKE_OPENCODE_DB;
const agentName = process.env.FAKE_ACP_AGENT_NAME ?? "fake-acp-agent";

const memory = new Map();
const cancels = new Map();
let clientCaps = {};

const file = (id) => (stateDir ? join(stateDir, `${id}.json`) : null);
const load = (id) => {
  const f = file(id);
  if (f && existsSync(f)) return JSON.parse(readFileSync(f, "utf8"));
  return memory.get(id) ?? null;
};
const save = (id, state) => {
  memory.set(id, state);
  const f = file(id);
  if (f) writeFileSync(f, JSON.stringify(state));
};

const modelOption = {
  type: "select",
  id: "model",
  name: "Model",
  category: "model",
  currentValue: "fake-small",
  options: [
    { value: "fake-small", name: "Fake Small" },
    { value: "fake-large", name: "Fake Large" },
    { value: "fake-cloud/kimi-k3.1-pro", name: "fake-cloud/Kimi K3.1 Pro" },
  ],
};

const text = (client, sessionId, t, kind = "agent_message_chunk") =>
  client.notify(acp.methods.client.session.update, {
    sessionId,
    update: { sessionUpdate: kind, content: { type: "text", text: t } },
  });

const sleep = (ms, sessionId) =>
  new Promise((resolve) => {
    const timer = setTimeout(() => resolve(false), ms);
    cancels.set(sessionId, () => {
      clearTimeout(timer);
      resolve(true);
    });
  });

async function elicit(client, sessionId, message, properties) {
  return client.request(acp.methods.client.elicitation.create, {
    mode: "form",
    sessionId,
    message,
    requestedSchema: { type: "object", properties },
  });
}

async function runScript(client, sessionId, line) {
  const [cmd, ...rest] = line.trim().split(/\s+/);
  const arg = line.trim().slice(cmd.length).trim();
  switch (cmd) {
    case "reply": {
      const mid = Math.ceil(arg.length / 2);
      await text(client, sessionId, arg.slice(0, mid));
      await text(client, sessionId, arg.slice(mid));
      return "end_turn";
    }
    case "count": {
      const state = load(sessionId);
      state.turns += 1;
      save(sessionId, state);
      await text(client, sessionId, `turn ${state.turns}`);
      return "end_turn";
    }
    case "ask": {
      const [question, ...labels] = arg.split("|").map((s) => s.trim());
      const res = await elicit(client, sessionId, question, {
        choice: {
          type: "string",
          title: "Choice",
          oneOf: labels.map((l) => ({ const: `v-${l}`, title: l })),
        },
      });
      if (res.action !== "accept") await text(client, sessionId, `no answer: ${res.action}`);
      else await text(client, sessionId, `answered: ${String(res.content?.choice).replace(/^v-/, "")}`);
      return "end_turn";
    }
    case "askform": {
      const res = await elicit(client, sessionId, "details please", {
        proceed: { type: "boolean", title: "Proceed?" },
        name: { type: "string", title: "Name" },
        count: { type: "integer", title: "Count" },
      });
      await text(
        client,
        sessionId,
        `form: ${JSON.stringify(res.action === "accept" ? res.content : res.action)}`,
      );
      return "end_turn";
    }
    case "approve": {
      const res = await client.request(acp.methods.client.session.requestPermission, {
        sessionId,
        toolCall: {
          toolCallId: `perm-${randomUUID()}`,
          title: `run ${rest[0]}`,
          kind: "execute",
          status: "pending",
        },
        options: [
          { optionId: "allow_once", name: "Allow once", kind: "allow_once" },
          { optionId: "allow_always", name: "Always allow", kind: "allow_always" },
          { optionId: "reject_once", name: "Reject", kind: "reject_once" },
          { optionId: "reject_always", name: "Always reject", kind: "reject_always" },
        ],
      });
      const allowed = res.outcome.outcome === "selected" && res.outcome.optionId.startsWith("allow");
      if (res.outcome.outcome === "cancelled") return "cancelled";
      await text(client, sessionId, `${allowed ? "approved" : "denied"} ${rest[0]}`);
      return "end_turn";
    }
    case "tools": {
      await text(client, sessionId, "before");
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: {
          sessionUpdate: "tool_call",
          toolCallId: "t1",
          title: "read file",
          kind: "read",
          status: "pending",
        },
      });
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: { sessionUpdate: "tool_call_update", toolCallId: "t1", status: "in_progress" },
      });
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: { sessionUpdate: "tool_call_update", toolCallId: "t1", status: "completed" },
      });
      await text(client, sessionId, "after");
      return "end_turn";
    }
    case "slow": {
      const napping = sleep(Number(rest[0] ?? 1000), sessionId);
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: {
          sessionUpdate: "tool_call",
          toolCallId: "slow",
          title: "sleeping",
          kind: "other",
          status: "in_progress",
        },
      });
      if (await napping) return "cancelled";
      await text(client, sessionId, "slept");
      return "end_turn";
    }
    case "subagent": {
      const ms = Number(rest[0] ?? 100);
      const outcome = rest[1] === "failed" ? "failed" : "completed";
      const toolCallId = `task-${randomUUID()}`;
      const update = (u) =>
        client.notify(acp.methods.client.session.update, {
          sessionId,
          update: { sessionUpdate: "tool_call_update", toolCallId, ...u },
        });
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: {
          sessionUpdate: "tool_call",
          toolCallId,
          title: "task",
          kind: "other",
          status: "pending",
          rawInput: { description: "survey the repo", subagent_type: "explore" },
        },
      });
      await update({ status: "in_progress" });
      if (await sleep(ms, sessionId)) return "cancelled";
      await update({ status: outcome });
      await text(client, sessionId, "subagent done");
      return "end_turn";
    }
    case "bg-subagent":
      return backgroundSubagent(client, sessionId, rest);
    case "failed-then-bg-subagent":
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: {
          sessionUpdate: "tool_call",
          toolCallId: `task-${randomUUID()}`,
          title: "subagent",
          kind: "other",
          status: "failed",
          rawInput: { description: "bad launch", subagent_type: "general" },
        },
      });
      return backgroundSubagent(client, sessionId, rest);
    case "instant-subagent": {
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: {
          sessionUpdate: "tool_call",
          toolCallId: `task-${randomUUID()}`,
          title: "subagent",
          kind: "other",
          status: "completed",
          rawInput: { description: "check the docs", subagentType: "general" },
        },
      });
      await text(client, sessionId, "subagent done");
      return "end_turn";
    }
    case "spend": {
      const state = load(sessionId);
      state.spent = (state.spent ?? 0) + Number(rest[0] ?? 0);
      save(sessionId, state);
      await client.notify(acp.methods.client.session.update, {
        sessionId,
        update: {
          sessionUpdate: "usage_update",
          used: 10,
          size: 1000,
          cost: { amount: state.spent, currency: "USD" },
        },
      });
      await text(client, sessionId, `spent ${rest[0]}`);
      return "end_turn";
    }
    case "crash":
      process.exit(1);
      return "end_turn";
    default:
      await text(client, sessionId, `unknown command: ${cmd}`);
      return "end_turn";
  }
}

const SESSION_COLUMNS = `id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, agent TEXT, model TEXT,
  time_created INTEGER NOT NULL, time_busy INTEGER, time_idle INTEGER, idle_outcome TEXT, time_archived INTEGER`;

function withDb(fn) {
  const db = new DatabaseSync(openCodeDb);
  try {
    db.exec("PRAGMA busy_timeout = 1000");
    return fn(db);
  } finally {
    db.close();
  }
}

function initOpenCodeDb() {
  withDb((db) => {
    if (process.env.FAKE_OPENCODE_SCHEMA === "old")
      db.exec("CREATE TABLE IF NOT EXISTS session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, title TEXT)");
    else db.exec(`CREATE TABLE IF NOT EXISTS session_v2 (${SESSION_COLUMNS})`);
  });
}

function insertChild(id, parent, title, agent) {
  const now = Date.now();
  withDb((db) => {
    if (process.env.FAKE_OPENCODE_SCHEMA === "old")
      db.prepare("INSERT INTO session_v2 (id, parent_id, title) VALUES (?, ?, ?)").run(id, parent, title);
    else
      db.prepare(
        "INSERT INTO session_v2 (id, parent_id, title, agent, model, time_created, time_busy) VALUES (?, ?, ?, ?, ?, ?, ?)",
      ).run(
        id,
        parent,
        title,
        agent,
        JSON.stringify({ id: "fake-bg-model", providerID: "fake" }),
        now,
        now + 1,
      );
  });
}

function finishChild(id, outcome) {
  if (process.env.FAKE_OPENCODE_SCHEMA === "old") return;
  withDb((db) =>
    db
      .prepare("UPDATE session_v2 SET time_idle = ?, idle_outcome = ? WHERE id = ?")
      .run(Date.now() + 5, outcome, id),
  );
}

/** OpenCode style: the task tool call completes at once; the child session lives on in the database. */
async function backgroundSubagent(client, sessionId, rest) {
  const ms = Number(rest[0] ?? 300);
  const outcome = rest[1] === "failed" ? "failed" : "succeeded";
  const nested = rest.includes("nested");
  const child = `ses_${randomUUID()}`;
  const grandchild = `ses_${randomUUID()}`;
  initOpenCodeDb();
  await client.notify(acp.methods.client.session.update, {
    sessionId,
    update: {
      sessionUpdate: "tool_call",
      toolCallId: `task-${randomUUID()}`,
      title: "subagent",
      kind: "other",
      status: "completed",
      rawInput: { description: "background job", subagent_type: "general" },
    },
  });
  setTimeout(() => insertChild(child, sessionId, "Background job", "general"), 20);
  if (nested) setTimeout(() => insertChild(grandchild, child, "Nested job", "explore"), 20 + ms / 3);
  if (nested) setTimeout(() => finishChild(grandchild, "succeeded"), 20 + ms);
  setTimeout(() => finishChild(child, outcome), 20 + ms + (nested ? ms / 3 : 0));
  await text(client, sessionId, "launched");
  return "end_turn";
}

async function replay(client, sessionId) {
  await text(client, sessionId, "replayed question", "user_message_chunk");
  await text(client, sessionId, "REPLAYED ANSWER");
}

const app = acp
  .agent({ name: "fake-acp-agent" })
  .onRequest(acp.methods.agent.initialize, ({ params }) => {
    clientCaps = params.clientCapabilities ?? {};
    return {
      protocolVersion: acp.PROTOCOL_VERSION,
      agentInfo: { name: agentName, version: "0.0.0" },
      agentCapabilities: {
        loadSession: resumeMode === "load",
        sessionCapabilities: resumeMode === "resume" ? { resume: {} } : {},
      },
    };
  })
  .onRequest(acp.methods.agent.session.new, ({ params }) => {
    if (!params.cwd?.startsWith("/"))
      throw acp.RequestError.invalidParams(undefined, `cwd must be an absolute path: ${params.cwd}`);
    const sessionId = `fake-${randomUUID()}`;
    save(sessionId, { turns: 0 });
    return { sessionId, configOptions: [modelOption] };
  })
  .onRequest(acp.methods.agent.session.resume, ({ params }) => {
    if (resumeMode !== "resume") throw acp.RequestError.methodNotFound("session/resume");
    if (!load(params.sessionId)) throw acp.RequestError.resourceNotFound(params.sessionId);
    return { configOptions: [modelOption] };
  })
  .onRequest(acp.methods.agent.session.load, async ({ params, client }) => {
    if (resumeMode !== "load") throw acp.RequestError.methodNotFound("session/load");
    if (!load(params.sessionId)) throw acp.RequestError.resourceNotFound(params.sessionId);
    await replay(client, params.sessionId);
    return { configOptions: [modelOption] };
  })
  .onRequest(acp.methods.agent.session.setConfigOption, ({ params }) => {
    if (modelLog)
      appendFileSync(modelLog, `${JSON.stringify({ configId: params.configId, value: params.value })}\n`);
    return { configOptions: [{ ...modelOption, currentValue: params.value }] };
  })
  .onRequest(acp.methods.agent.session.prompt, async ({ params, client }) => {
    const line = params.prompt.map((b) => (b.type === "text" ? b.text : "")).join("");
    if (/^ask/.test(line) && !clientCaps.elicitation?.form) {
      await text(client, params.sessionId, "client lacks elicitation");
      return { stopReason: "end_turn" };
    }
    const stopReason = await runScript(client, params.sessionId, line);
    return { stopReason };
  })
  .onNotification(acp.methods.agent.session.cancel, ({ params }) => {
    cancels.get(params.sessionId)?.();
  });

if (openCodeDb) initOpenCodeDb();

app.connect(acp.ndJsonStream(Writable.toWeb(process.stdout), Readable.toWeb(process.stdin)));
