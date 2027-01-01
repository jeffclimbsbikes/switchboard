# The Claude Code driver

`crates/claude-driver` (Rust) runs Claude Code processes and turns their stream into switchboard's driver events. The
engine uses it as a library, in its own process: no program beside it and no protocol between them. Nothing from
Anthropic is included; the `claude` it runs is the one the user installed.

## The crate

| Call | What it does |
|---|---|
| `driver::start(Start, sink) -> Handle` | Starts `Start.executable` (a name is looked up on `Start.env`'s `PATH`) in `cwd` with exactly `env`, and sends every event to `sink`, in order. |
| `Handle::prompt`, `interrupt` | Never wait for Claude Code. |
| `Handle::respond` | `Ok` once the answer was passed on; an error such as `no pending request r1` or `unknown option x` leaves the session as it was. |
| `Handle::close` | Denies what is pending, ends Claude Code and returns once it is gone. Nothing is reported after it. Dropping the handle does the same without waiting. |
| `usage::probe(&Start, limit)` | Asks a Claude Code of its own for the plan windows, without a prompt, and ends it. |

`session.rs`, `wire.rs`, `subagents.rs` and `usage::parse_usage` are pure state machines; `driver.rs` and
`process.rs` are the only tasks and I/O.

The first event is `Process {pid}`. A fatal `Error` event is the last one: Claude Code could not be started, or it
ended by itself. The message carries the exit code and the end of its stderr, or else the last error it reported.

Claude Code's output is read a few lines ahead at most, so one that writes faster than it is read waits in its pipe.
A line longer than 32 MB ends the session. Writing to it has its own task, so a Claude Code that stops reading blocks
nothing.

The engine (`crates/engine/src/drivers/claude.rs`) gives it the engine's environment, plus what the session adds
(`SWITCHBOARD_SESSION`), without `SWITCHBOARD_SERVICE`.

With `Start.background`, Claude Code and everything it starts run at a lower priority. `process::give_way` does that for
any command; the ACP driver uses it too.

## What Claude Code is told (wire protocol)

Anthropic publishes no specification of this. It was recorded from Claude Code 2.1.358 on 2026-12-31 and is written down
here so a change can be noticed. Unknown message types and fields are ignored, and a line that is not a JSON object is
logged and skipped. An unknown control request is answered with an error so Claude Code never waits for it:
`{"type":"control_response","response":{"subtype":"error","request_id","error"}}`.

- Arguments: `--output-format stream-json --verbose --input-format stream-json --permission-prompt-tool=stdio
  --permission-mode=<mode>`, plus `--model=`, `--resume=` and, for `bypassPermissions`,
  `--allow-dangerously-skip-permissions`.
- Environment: exactly `env`. We do not set `CLAUDE_CODE_ENTRYPOINT` or `CLAUDE_AGENT_SDK_VERSION`, because we are not
  the SDK.
- We send no `systemPrompt`, so Claude Code keeps its own; `appendSystemPrompt` adds to it.
- We send `{"type":"control_request","request_id","request":{"subtype":"initialize","appendSystemPrompt"?}}` first, then
  `{"type":"user","message":{"role":"user","content"},"parent_tool_use_id":null}` per turn. Prompts need not wait for the
  answer to `initialize`.
- It writes `system` messages (`init` at each turn with `session_id`; `task_started`, `task_progress`, `task_updated`,
  `task_notification` for subagents), `assistant` and `user` messages (`parent_tool_use_id` set inside a subagent),
  `rate_limit_event` with `rate_limit_info`, and a `result` per turn. `result.total_cost_usd` is the total of the
  conversation, resumed ones included, so a turn costs the difference from the previous total.
- Claude Code asks with `control_request` / `can_use_tool` (`tool_name`, `input`, `tool_use_id`, `description`, `title`?,
  `permission_suggestions`?). We answer `{"type":"control_response","response":{"subtype":"success","request_id",
  "response":{"behavior":"allow","updatedInput","toolUseID","updatedPermissions"?}}}` or
  `{"behavior":"deny","message","interrupt"?,"toolUseID"}`. `AskUserQuestion` comes the same way; the answers go in
  `updatedInput.answers`. `control_cancel_request` withdraws one; we then send nothing for it.
- `interrupt` and `get_usage` (`skip_behaviors`) are control requests of ours. An interrupted turn ends with a `result`
  whose `is_error` is true. We send the
  interrupt first and then deny what is pending, with `interrupt: true`.
- The answer to `get_usage` has `rate_limits_available`, `subscription_type` and `rate_limits` (or null), whose
  `five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet` and `model_scoped[]` (with `display_name`) hold
  `utilization` in percent and `resets_at`.
- To end: close stdin, SIGTERM after 5 s, SIGKILL after 3 more. A new process for the same conversation must not start
  before the old one is gone.
