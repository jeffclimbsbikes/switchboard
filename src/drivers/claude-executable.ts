import { accessSync, constants, statSync } from "node:fs";
import { delimiter, dirname, join, resolve } from "node:path";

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

const SOURCE = resolve(import.meta.dirname, "../..");

/** `switchboard-claude`: beside node, where packages put it, else built in this source tree. */
export function driverBinary(
  dirs = [dirname(process.execPath), join(SOURCE, "target/release"), join(SOURCE, "target/debug")],
): string {
  const found = findOnPath("switchboard-claude", dirs);
  if (found) return found;
  throw new Error(
    `switchboard-claude not found: build it with \`cargo build --release\` in the switchboard source (looked in ${dirs.join(", ")})`,
  );
}
