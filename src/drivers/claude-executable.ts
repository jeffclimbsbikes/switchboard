import { accessSync, constants, existsSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { delimiter, join, resolve } from "node:path";

/** The first runnable file called `name` in `dirs`, as an absolute path. */
export function findOnPath(
  name: string,
  dirs = (process.env.PATH ?? "").split(delimiter),
): string | undefined {
  for (const dir of dirs) {
    const file = resolve(join(dir, name));
    try {
      accessSync(file, constants.X_OK);
      if (statSync(file).isFile()) return file;
    } catch {}
  }
  return undefined;
}

/** The Claude Code binary that comes with the Agent SDK; a packaged engine has none. */
export function libraryClaude(): string | undefined {
  const sdk = "@anthropic-ai/claude-agent-sdk";
  const builds = [`${process.platform}-${process.arch}`];
  if (process.platform === "linux") builds.push(`${process.platform}-${process.arch}-musl`);
  try {
    const fromSdk = createRequire(createRequire(import.meta.url).resolve(sdk));
    for (const build of builds) {
      try {
        const file = fromSdk.resolve(`${sdk}-${build}/claude`);
        if (existsSync(file)) return file;
      } catch {}
    }
  } catch {}
  return undefined;
}

/**
 * What to tell the SDK to run for an agent: the configured `executable`, else nothing when the SDK has its own
 * copy, else `claude` from PATH. `elsewhere` is for another user or host, whose PATH is not ours to search.
 */
export function sdkExecutable(
  configured: string | undefined,
  elsewhere = false,
  library: () => string | undefined = libraryClaude,
): string | undefined {
  if (configured) return configured;
  if (elsewhere) return library() ? undefined : "claude";
  return library() ? undefined : findOnPath("claude");
}
