// Collects the npm licences, then fixes modes and times so the same input gives the same folder.
import {
  chmodSync,
  copyFileSync,
  existsSync,
  lutimesSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { join, relative } from "node:path";

const [out, epoch] = process.argv.slice(2);
const notices = [];

function packages(modules) {
  if (!existsSync(modules)) return;
  for (const entry of readdirSync(modules).sort()) {
    const path = join(modules, entry);
    if (entry.startsWith("@")) packages(path);
    else {
      collect(path);
      packages(join(path, "node_modules"));
    }
  }
}

function collect(path) {
  const { name, version, license } = JSON.parse(readFileSync(join(path, "package.json"), "utf8"));
  const files = readdirSync(path).filter((f) => /^(licen[cs]e|copying|notice)/i.test(f));
  const to = join(out, "licences/npm", `${name.replace("/", "+")}@${version}`);
  if (files.length) mkdirSync(to, { recursive: true });
  for (const f of files) copyFileSync(join(path, f), join(to, f));
  const where = relative(join(out, "engine"), path);
  notices.push(`${name}@${version}\t${license ?? "unstated"}\t${files.length ? "" : "no licence file in the package\t"}${where}`);
}

function fix(path, directory) {
  if (directory) for (const e of readdirSync(path, { withFileTypes: true })) fix(join(path, e.name), e.isDirectory());
  chmodSync(path, directory || path === join(out, "node") ? 0o755 : 0o644);
  lutimesSync(path, Number(epoch), Number(epoch));
}

packages(join(out, "engine/node_modules"));
writeFileSync(join(out, "licences/npm.txt"), `${notices.join("\n")}\n`);
fix(out, true);
