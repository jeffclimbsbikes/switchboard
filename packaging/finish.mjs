// Collects the npm and crate licences, then fixes modes and times so the same input gives the same folder.
import {
  chmodSync,
  cpSync,
  existsSync,
  lutimesSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, relative } from "node:path";

const [out, epoch, cargo] = process.argv.slice(2);
const notices = [];
const programs = [join(out, "node"), join(out, "switchboard-claude")];
const isLicence = (file) => /^(licen[cs]e|unlicense|copying|copyright|notice)/i.test(file);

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
  const files = copyLicences(path, join(out, "licences/npm", `${name.replace("/", "+")}@${version}`));
  const where = relative(join(out, "engine"), path);
  notices.push(`${name}@${version}\t${license ?? "unstated"}\t${files.length ? "" : "no licence file in the package\t"}${where}`);
}

function copyLicences(from, to) {
  const files = readdirSync(from, { withFileTypes: true }).filter((e) => isLicence(e.name));
  if (files.length) mkdirSync(to, { recursive: true });
  // Some packages keep them in a directory, such as LICENSES/.
  for (const f of files) cpSync(join(from, f.name), join(to, f.name), { recursive: true, dereference: true });
  return files;
}

// What ends up in the binary: normal dependencies, not build or dev ones. Procedural macros only run in the compiler.
function crates(metadata) {
  const { packages, resolve, workspace_members } = JSON.parse(readFileSync(metadata, "utf8"));
  const byId = new Map(packages.map((p) => [p.id, p]));
  const nodes = new Map(resolve.nodes.map((n) => [n.id, n]));
  const macro = (id) => byId.get(id).targets.some((t) => t.kind.includes("proc-macro"));
  const linked = new Set([packages.find((p) => p.name === "claude-driver").id]);
  for (const id of linked) {
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some((k) => k.kind === null) && !macro(dep.pkg)) linked.add(dep.pkg);
    }
  }
  const lines = [];
  for (const id of linked) {
    if (workspace_members.includes(id)) continue;
    const { name, version, license, manifest_path } = byId.get(id);
    const files = copyLicences(dirname(manifest_path), join(out, "licences/rust", `${name}@${version}`));
    lines.push(`${name}@${version}\t${license ?? "unstated"}${files.length ? "" : "\tno licence file in the crate"}`);
  }
  writeFileSync(join(out, "licences/rust.txt"), lines.sort().map((l) => `${l}\n`).join(""));
}

function fix(path, directory) {
  if (directory) for (const e of readdirSync(path, { withFileTypes: true })) fix(join(path, e.name), e.isDirectory());
  chmodSync(path, directory || programs.includes(path) ? 0o755 : 0o644);
  lutimesSync(path, Number(epoch), Number(epoch));
}

packages(join(out, "engine/node_modules"));
crates(cargo);
writeFileSync(join(out, "licences/npm.txt"), `${notices.join("\n")}\n`);
fix(out, true);
