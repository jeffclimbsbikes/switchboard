import { execFile } from "node:child_process";
import { tmpdir } from "node:os";
import { driverBinary } from "./claude-executable.js";

export interface ClaudeProbeResult {
  subscriptionType?: string;
  /** False for API-key, Bedrock and Vertex sessions, where plan limits do not apply. */
  available: boolean;
  /** utilization is 0..1. */
  windows: { window: string; utilization?: number; resetsAt?: string }[];
}

export interface ClaudeProbeOptions {
  executable?: string;
  env?: Record<string, string>;
  timeoutMs?: number;
}

const EXIT_MARGIN_MS = 10_000;

/**
 * EXPERIMENTAL: reads the plan windows with Claude Code's unstable `get_usage` control request, without
 * ever sending a prompt, so no tokens are spent. Callers must treat any rejection as "unknown".
 */
export function probeClaudeUsage(options: ClaudeProbeOptions = {}): Promise<ClaudeProbeResult> {
  const timeoutMs = options.timeoutMs ?? 30_000;
  return new Promise((resolve, reject) => {
    const child = execFile(
      driverBinary(),
      ["usage"],
      { cwd: "/", timeout: timeoutMs + EXIT_MARGIN_MS },
      (err, stdout) => {
        try {
          const reply = JSON.parse(stdout) as ClaudeProbeResult | { error: string };
          if ("error" in reply) reject(new Error(reply.error));
          else resolve(reply);
        } catch {
          reject(err ?? new Error("usage probe returned nothing"));
        }
      },
    );
    child.stdin?.on("error", () => {});
    child.stdin?.end(
      `${JSON.stringify({
        type: "start",
        executable: options.executable ?? "claude",
        cwd: tmpdir(),
        env: { ...process.env, ...options.env },
        permissionMode: "default",
        timeoutMs,
      })}\n`,
    );
  });
}
