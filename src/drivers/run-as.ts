export interface RunAsOptions {
  user: string;
  sudoPath?: string;
}

export interface Invocation {
  command: string;
  args: string[];
}

const PASSTHROUGH = /^(CLAUDE_|ANTHROPIC_|SWITCHBOARD_)/;

export function passthroughEnv(
  env: Record<string, string | undefined>,
  explicit: Record<string, string> = {},
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [key, value] of Object.entries(env)) {
    if (value !== undefined && (key === "PATH" || PASSTHROUGH.test(key))) out[key] = value;
  }
  return { ...out, ...explicit };
}

/** sudo drops the environment, so it is re-injected through `env`; HOME comes from `-H`. */
export function runAsInvocation(
  run: RunAsOptions,
  target: { cwd: string; command: string; args: string[]; env: Record<string, string> },
): Invocation {
  return {
    command: run.sudoPath ?? "sudo",
    args: [
      "-n",
      "-u",
      run.user,
      "-H",
      "--",
      "env",
      ...Object.entries(target.env).map(([k, v]) => `${k}=${v}`),
      "bash",
      "-c",
      'cd "$0" && exec "$@"',
      target.cwd,
      target.command,
      ...target.args,
    ],
  };
}
