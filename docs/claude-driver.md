# The Claude Code driver

`switchboard-claude` (`crates/claude-driver`, Rust) runs one Claude Code process and turns its stream into
switchboard's driver events. The engine starts one per session and talks to it in JSON lines: commands on stdin, events
on stdout. Nothing from Anthropic is included; the `claude` it runs is the one the user installed.

It exists so that a release contains no Anthropic code, and it is the first piece of the Rust engine, which will use the
same crate as a library.

The engine looks for the binary beside the `node` that runs it (where packages put it), then in the source tree's
`target/release` and `target/debug`. `cargo build --release` builds it; `switchboard-claude --version` prints the
version.

## Commands (engine to driver)

The first line is `start`. Everything secret (`env`) travels here, never in arguments.

| Command | Fields |
|---|---|
| `start` | `executable` (a name is looked up on `env`'s `PATH`), `cwd`, `env` (the whole environment for Claude Code), `explicitEnv` (the part set by config, for `runAs` and `ssh`), `permissionMode`, optional `model`, `resume`, `priorCostUsd`, `appendSystemPrompt`, `runAs {user, sudoPath?}`, `ssh {host, sshPath?}`, `timeoutMs` (`usage` only, default 30000) |
| `prompt` | `text` |
| `respond` | `requestId`, `answer` (`Answer` in `src/types.ts`) |
| `interrupt` | |
| `close` | |

Losing stdin means the engine is gone: same as `close`. So do SIGTERM, SIGINT, SIGHUP and a stdout nobody reads.
`close` denies what is still pending, ends Claude Code and exits 0 once it is gone; nothing is reported after it.
A line that is not a command is logged and ignored.

`switchboard-claude usage` reads one `start` line, asks for the plan windows without sending a prompt, prints one JSON
line and exits: `{"subscriptionType"?, "available", "windows": [{"window", "utilization"?, "resetsAt"?}]}`, or
`{"error"}` with exit status 1.

## Events (driver to engine)

The `DriverEvent` union in `src/drivers/driver.ts`, one JSON object per line, plus:

| Event | Meaning |
|---|---|
| `{"type":"process","pid":n}` | Claude Code (or the sudo or ssh in front of it) was started. |
| `{"type":"accepted","requestId"}` | A `respond` was passed on to Claude Code. |
| `{"type":"refused","command","requestId"?,"message"}` | A command that could not be carried out, such as an answer to a request that is gone. The session goes on. |

Every `respond` gets exactly one `accepted` or `refused`, unless the session ends first. A pending request's `id` is
Claude Code's own `request_id`.

A fatal `error` event is the last one, and the driver then exits: Claude Code could not be started, or it exited by
itself. The message carries the exit code and the end of its stderr, or else the last error it reported. Logs go to
stderr, and so does Claude Code's own stderr under `runAs` and `ssh`. If the driver itself dies, the engine ends the
Claude Code it named in `process` before reporting the session as failed.

## What Claude Code is told (wire protocol)

Anthropic publishes no specification of this. It was recorded from Claude Code 2.1.358 on 2026-12-31 and is written down
here so a change can be noticed. Unknown message types and fields are ignored, and a line that is not a JSON object is
logged and skipped. An unknown control request is answered with an error so Claude Code never waits for it:
`{"type":"control_response","response":{"subtype":"error","request_id","error"}}`.

- Arguments: `--output-format stream-json --verbose --input-format stream-json --permission-prompt-tool=stdio
  --permission-mode=<mode>`, plus `--model=`, `--resume=` and, for `bypassPermissions`,
  `--allow-dangerously-skip-permissions`.
- Environment: exactly `env`. We do not set `CLAUDE_CODE_ENTRYPOINT` or `CLAUDE_AGENT_SDK_VERSION`, because we are not
  the SDK. Under `runAs`, `PATH`, `CLAUDE_*`, `ANTHROPIC_*`, `SWITCHBOARD_*` and `explicitEnv` are re-added through
  `sudo ... env`; under `ssh` the same without the local `PATH`.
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
