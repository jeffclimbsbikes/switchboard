import { spawn } from "node:child_process";
import { lookup as dnsLookup } from "node:dns";
import { mkdir, writeFile } from "node:fs/promises";
import type { IncomingMessage } from "node:http";
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { isIP } from "node:net";
import { join } from "node:path";
import type { RunAsOptions } from "../drivers/run-as.js";
import { type SshOptions, sshScriptInvocation } from "../drivers/ssh.js";
import { SwitchboardError } from "./api.js";

export const MAX_ATTACHMENTS = 10;
export const MAX_INLINE_TOTAL_BYTES = 8 * 1024 * 1024;
export const MAX_URL_FILE_BYTES = 50 * 1024 * 1024;
export const MAX_URL_TOTAL_BYTES = 100 * 1024 * 1024;
export const DOWNLOAD_TIMEOUT_MS = 60_000;
export const MAX_REDIRECTS = 5;
export const MAX_NAME_LENGTH = 100;
export const INBOX = "inbox";

const WRITE_TIMEOUT_MS = 120_000;

/** One file a caller hands over: either `url` (downloaded here) or `data` (base64) with a `name`. */
export interface AttachmentInput {
  url?: string;
  data?: string;
  name?: string;
  media_type?: string;
}

export interface SavedAttachment {
  /** Path relative to the workspace, e.g. `inbox/20261214-223015-photo.png`. */
  path: string;
  mediaType?: string;
  size: number;
  /** The source URL without credentials, query or fragment; absent for inline uploads. */
  from?: string;
}

/** Where the session's agent runs, which decides how files reach its workspace. */
export type AttachmentTarget =
  | { kind: "local" }
  | { kind: "runAs"; run: RunAsOptions }
  | { kind: "ssh"; ssh: SshOptions };

/** Whether a resolved address may be fetched. */
export type AddressPolicy = (address: string) => boolean;

export interface Resolved {
  address: string;
  family: 4 | 6;
}

export interface AttachmentOptions {
  /** Defaults to refusing loopback, private, link-local and other non-public addresses. */
  addressPolicy?: AddressPolicy;
  /** Replaces DNS resolution (tests). */
  resolve?: (host: string) => Promise<Resolved[]>;
  now?: () => Date;
}

function ipv4Bytes(ip: string): number[] | undefined {
  const parts = ip.split(".");
  if (parts.length !== 4) return undefined;
  const bytes = parts.map((p) => (/^\d{1,3}$/.test(p) ? Number(p) : Number.NaN));
  return bytes.every((b) => b >= 0 && b <= 255) ? bytes : undefined;
}

function publicIpv4(b: number[]): boolean {
  const [a = 0, c = 0, d = 0] = b;
  if (a === 0 || a === 10 || a === 127) return false;
  if (a === 100 && c >= 64 && c <= 127) return false;
  if (a === 169 && c === 254) return false;
  if (a === 172 && c >= 16 && c <= 31) return false;
  if (a === 192 && c === 0 && d === 0) return false;
  if (a === 192 && c === 168) return false;
  if (a === 198 && (c === 18 || c === 19)) return false;
  return a < 224;
}

function ipv6Bytes(ip: string): number[] | undefined {
  let text = ip;
  const zone = text.indexOf("%");
  if (zone >= 0) text = text.slice(0, zone);
  const tail = text.lastIndexOf(":");
  const embedded = tail >= 0 && text.includes(".", tail) ? ipv4Bytes(text.slice(tail + 1)) : undefined;
  if (tail >= 0 && text.includes(".", tail)) {
    if (!embedded) return undefined;
    text = `${text.slice(0, tail + 1)}${((embedded[0] ?? 0) * 256 + (embedded[1] ?? 0)).toString(16)}:${((embedded[2] ?? 0) * 256 + (embedded[3] ?? 0)).toString(16)}`;
  }
  const halves = text.split("::");
  if (halves.length > 2) return undefined;
  const groups = (s: string) => (s === "" ? [] : s.split(":"));
  const head = groups(halves[0] ?? "");
  const rest = halves.length === 2 ? groups(halves[1] ?? "") : [];
  const fill = 8 - head.length - rest.length;
  if (halves.length === 2 ? fill < 1 : head.length !== 8) return undefined;
  const all = halves.length === 2 ? [...head, ...Array<string>(fill).fill("0"), ...rest] : head;
  const bytes: number[] = [];
  for (const g of all) {
    if (!/^[0-9a-f]{1,4}$/i.test(g)) return undefined;
    const v = Number.parseInt(g, 16);
    bytes.push(v >> 8, v & 255);
  }
  return bytes.length === 16 ? bytes : undefined;
}

function publicIpv6(b: number[]): boolean {
  const zeroPrefix = (n: number) => b.slice(0, n).every((x) => x === 0);
  if (zeroPrefix(10) && b[10] === 255 && b[11] === 255) return publicIpv4(b.slice(12));
  if (zeroPrefix(12)) return false;
  if (
    b[0] === 0x00 &&
    b[1] === 0x64 &&
    b[2] === 0xff &&
    b[3] === 0x9b &&
    b.slice(4, 12).every((x) => x === 0)
  ) {
    return publicIpv4(b.slice(12));
  }
  if (b[0] === 0x20 && b[1] === 0x02) return publicIpv4(b.slice(2, 6));
  return ((b[0] ?? 0) & 0xe0) === 0x20;
}

/**
 * True only for a globally routable unicast address. Everything else (loopback, private, link-local, CGNAT,
 * unspecified, multicast, reserved, malformed) is false, including IPv4-mapped, NAT64 and 6to4 IPv6 forms of those.
 */
export function isPublicAddress(address: string): boolean {
  const ip = address.startsWith("[") && address.endsWith("]") ? address.slice(1, -1) : address;
  const v = isIP(ip.split("%")[0] ?? "");
  if (v === 4) {
    const bytes = ipv4Bytes(ip);
    return bytes !== undefined && publicIpv4(bytes);
  }
  if (v === 6) {
    const bytes = ipv6Bytes(ip);
    return bytes !== undefined && publicIpv6(bytes);
  }
  return false;
}

/** A safe basename: no directories, only [A-Za-z0-9._-], no leading dot, at most 100 characters, never empty. */
export function sanitizeFileName(name: string | undefined): string {
  const base = (name ?? "").split(/[\\/]/).pop() ?? "";
  let clean = base.replace(/[^A-Za-z0-9._-]/g, "_").replace(/^\.+/, "");
  if (clean.length > MAX_NAME_LENGTH) {
    const dot = clean.lastIndexOf(".");
    const ext = dot > 0 && clean.length - dot <= 16 ? clean.slice(dot) : "";
    clean = clean.slice(0, MAX_NAME_LENGTH - ext.length) + ext;
  }
  return clean || "attachment";
}

function stamp(at: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${at.getUTCFullYear()}${p(at.getUTCMonth() + 1)}${p(at.getUTCDate())}-${p(at.getUTCHours())}${p(at.getUTCMinutes())}${p(at.getUTCSeconds())}`;
}

/** Names each file `<UTC timestamp>-<clean name>`, adding `-2`, `-3`... before the extension when a call repeats a name. */
export function storedNames(names: string[], at: Date): string[] {
  const prefix = stamp(at);
  const seen = new Map<string, number>();
  return names.map((name) => {
    const clean = sanitizeFileName(name);
    const n = (seen.get(clean) ?? 0) + 1;
    seen.set(clean, n);
    if (n === 1) return `${prefix}-${clean}`;
    const dot = clean.lastIndexOf(".");
    return dot > 0 ? `${prefix}-${clean.slice(0, dot)}-${n}${clean.slice(dot)}` : `${prefix}-${clean}-${n}`;
  });
}

function bad(message: string): SwitchboardError {
  return new SwitchboardError(message, "bad_input");
}

function label(i: number, a: AttachmentInput): string {
  return `Attachment ${i + 1}${a.name ? ` (${a.name})` : a.url ? ` (${redact(a.url) ?? "url"})` : ""}`;
}

function redact(raw: string): string | undefined {
  try {
    const u = new URL(raw);
    return `${u.protocol}//${u.host}${u.pathname}`;
  } catch {
    return undefined;
  }
}

function decodeBase64(text: string): Buffer | undefined {
  const compact = text.replace(/\s+/g, "");
  if (compact.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(compact)) return undefined;
  return Buffer.from(compact, "base64");
}

interface Fetched {
  bytes: Buffer;
  name?: string;
  mediaType?: string;
}

function dispositionName(header: string | undefined): string | undefined {
  if (!header) return undefined;
  const star = /filename\*\s*=\s*[^']*'[^']*'([^;]+)/i.exec(header);
  const plain = /filename\s*=\s*(?:"([^"]*)"|([^;]+))/i.exec(header);
  const raw = star?.[1] ?? plain?.[1] ?? plain?.[2];
  if (!raw) return undefined;
  try {
    return decodeURIComponent(raw.trim());
  } catch {
    return raw.trim();
  }
}

function urlName(url: URL): string | undefined {
  const last = url.pathname.split("/").filter(Boolean).pop();
  if (!last) return undefined;
  try {
    return decodeURIComponent(last);
  } catch {
    return last;
  }
}

function defaultResolve(host: string): Promise<Resolved[]> {
  return new Promise((resolve, reject) => {
    dnsLookup(host, { all: true }, (err, addresses) =>
      err
        ? reject(err)
        : resolve(addresses.map((a) => ({ address: a.address, family: a.family === 6 ? 6 : 4 }))),
    );
  });
}

/** A `lookup` for http.request that resolves the name and refuses it when any address is disallowed. */
function guardedLookup(policy: AddressPolicy, resolve: (host: string) => Promise<Resolved[]>) {
  return (
    host: string,
    options: { all?: boolean },
    callback: (err: Error | null, address?: string | Resolved[], family?: number) => void,
  ) => {
    resolve(host).then(
      (found) => {
        const blocked = found.find((r) => !policy(r.address));
        if (found.length === 0) return callback(new Error(`${host} did not resolve`));
        if (blocked) return callback(new Error(`${host} resolves to a non-public address`));
        if (options.all) return callback(null, found);
        const first = found[0] as Resolved;
        callback(null, first.address, first.family);
      },
      (err: unknown) => callback(err instanceof Error ? err : new Error(String(err))),
    );
  };
}

function fetchOnce(
  url: URL,
  deadline: AbortSignal,
  policy: AddressPolicy,
  resolve: (host: string) => Promise<Resolved[]>,
): Promise<IncomingMessage> {
  const host = url.hostname.startsWith("[") ? url.hostname.slice(1, -1) : url.hostname;
  if (isIP(host) && !policy(host)) return Promise.reject(bad("the address is not public"));
  const send = url.protocol === "https:" ? httpsRequest : httpRequest;
  return new Promise((resolveResponse, reject) => {
    const req = send(
      url,
      {
        method: "GET",
        agent: false,
        signal: deadline,
        headers: { "user-agent": "switchboard", accept: "*/*" },
        lookup: guardedLookup(policy, resolve) as never,
      },
      resolveResponse,
    );
    req.on("error", reject);
    req.end();
  });
}

async function readLimited(res: IncomingMessage, limit: number): Promise<Buffer> {
  const declared = Number(res.headers["content-length"]);
  if (Number.isFinite(declared) && declared > limit) {
    res.destroy();
    throw bad(`it is larger than the ${mb(limit)} limit`);
  }
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of res) {
    size += (chunk as Buffer).length;
    if (size > limit) {
      res.destroy();
      throw bad(`it is larger than the ${mb(limit)} limit`);
    }
    chunks.push(chunk as Buffer);
  }
  return Buffer.concat(chunks);
}

const mb = (n: number) => `${Math.round(n / (1024 * 1024))} MiB`;

async function download(raw: string, limit: number, options: AttachmentOptions): Promise<Fetched> {
  const policy = options.addressPolicy ?? isPublicAddress;
  const resolve = options.resolve ?? defaultResolve;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw bad("the url is not valid");
  }
  const timeout = AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS);
  try {
    for (let hop = 0; hop <= MAX_REDIRECTS; hop++) {
      if (url.protocol !== "http:" && url.protocol !== "https:") throw bad("only http and https urls work");
      const res = await fetchOnce(url, timeout, policy, resolve);
      const status = res.statusCode ?? 0;
      if (status >= 300 && status < 400 && res.headers.location) {
        res.resume();
        try {
          url = new URL(res.headers.location, url);
        } catch {
          throw bad("it redirects to an invalid url");
        }
        continue;
      }
      if (status < 200 || status >= 300) {
        res.resume();
        throw bad(`the server answered HTTP ${status}`);
      }
      const bytes = await readLimited(res, limit);
      const type = res.headers["content-type"]?.split(";")[0]?.trim();
      const name = dispositionName(res.headers["content-disposition"]) ?? urlName(url);
      return { bytes, ...(name && { name }), ...(type && { mediaType: type }) };
    }
    throw bad(`it redirects more than ${MAX_REDIRECTS} times`);
  } catch (err) {
    if (err instanceof SwitchboardError) throw err;
    if (timeout.aborted) throw bad(`the download took longer than ${DOWNLOAD_TIMEOUT_MS / 1000} s`);
    throw bad(`the download failed: ${err instanceof Error ? err.message : String(err)}`);
  }
}

const LOCAL_FAILURE = "could not be saved";

const RUN_AS_SCRIPT = 'mkdir -p "$0/inbox" && cat > "$0/inbox/$1"';

const SSH_SCRIPT = [
  `case "$0" in "~") d=$HOME;; "~/"*) d=$HOME/\${0#"~/"};; *) d=$0;; esac`,
  'mkdir -p "$d/inbox" && cat > "$d/inbox/$1"',
].join("\n");

function pipeToCommand(command: string, args: string[], bytes: Buffer): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, {
      cwd: "/",
      stdio: ["pipe", "ignore", "pipe"],
      timeout: WRITE_TIMEOUT_MS,
    });
    let stderr = "";
    child.stderr.on("data", (d: Buffer) => {
      if (stderr.length < 400) stderr += d.toString("utf8");
    });
    child.on("error", (err) => reject(new Error(err.message)));
    child.on("close", (code) =>
      code === 0 ? resolve() : reject(new Error(stderr.trim() || `the command exited with ${code}`)),
    );
    child.stdin.on("error", () => {});
    child.stdin.end(bytes);
  });
}

async function writeOne(target: AttachmentTarget, cwd: string, name: string, bytes: Buffer): Promise<void> {
  switch (target.kind) {
    case "local": {
      const dir = join(cwd, INBOX);
      await mkdir(dir, { recursive: true });
      await writeFile(join(dir, name), bytes, { flag: "wx" });
      return;
    }
    case "runAs":
      return pipeToCommand(
        target.run.sudoPath ?? "sudo",
        ["-n", "-u", target.run.user, "-H", "--", "bash", "-c", RUN_AS_SCRIPT, cwd, name],
        bytes,
      );
    case "ssh": {
      const inv = sshScriptInvocation({ connectTimeout: 10, ...target.ssh }, SSH_SCRIPT, [cwd, name]);
      return pipeToCommand(inv.command, inv.args, bytes);
    }
  }
}

/**
 * Collects every attachment (inline or downloaded) and writes them to `<cwd>/inbox/` where the agent runs.
 * Nothing is written unless all of them were collected. Throws `bad_input` naming the failing attachment.
 */
export async function saveAttachments(
  target: AttachmentTarget,
  cwd: string,
  inputs: AttachmentInput[],
  options: AttachmentOptions = {},
): Promise<SavedAttachment[]> {
  if (inputs.length > MAX_ATTACHMENTS) throw bad(`At most ${MAX_ATTACHMENTS} attachments per call.`);
  const collected: { bytes: Buffer; name: string; mediaType?: string; from?: string }[] = [];
  let inline = 0;
  let downloaded = 0;
  for (const [i, input] of inputs.entries()) {
    const who = label(i, input);
    const fail = (why: string) => bad(`${who}: ${why}`);
    if (Boolean(input.url) === Boolean(input.data)) throw fail("give exactly one of url or data.");
    if (input.data !== undefined) {
      if (!input.name?.trim()) throw fail("name is required with data.");
      if (inline + Math.floor((input.data.length * 3) / 4) - 2 > MAX_INLINE_TOTAL_BYTES) {
        throw fail(
          `inline data is limited to ${mb(MAX_INLINE_TOTAL_BYTES)} per call; pass a url for larger files.`,
        );
      }
      const bytes = decodeBase64(input.data);
      if (!bytes) throw fail("data is not valid base64.");
      inline += bytes.length;
      if (inline > MAX_INLINE_TOTAL_BYTES) {
        throw fail(
          `inline data is limited to ${mb(MAX_INLINE_TOTAL_BYTES)} per call; pass a url for larger files.`,
        );
      }
      collected.push({
        bytes,
        name: input.name,
        ...(input.media_type && { mediaType: input.media_type }),
      });
    } else {
      const limit = Math.min(MAX_URL_FILE_BYTES, MAX_URL_TOTAL_BYTES - downloaded);
      if (limit <= 0) throw fail(`downloads are limited to ${mb(MAX_URL_TOTAL_BYTES)} per call.`);
      const url = input.url as string;
      const got = await download(url, limit, options).catch((err: unknown) => {
        throw fail(err instanceof Error ? err.message : String(err));
      });
      downloaded += got.bytes.length;
      const mediaType = input.media_type ?? got.mediaType;
      collected.push({
        bytes: got.bytes,
        name: input.name?.trim() || got.name || "attachment",
        ...(mediaType && { mediaType }),
        ...(redact(url) && { from: redact(url) as string }),
      });
    }
  }
  const names = storedNames(
    collected.map((c) => c.name),
    (options.now ?? (() => new Date()))(),
  );
  const saved: SavedAttachment[] = [];
  for (const [i, file] of collected.entries()) {
    const name = names[i] as string;
    try {
      await writeOne(target, cwd, name, file.bytes);
    } catch (err) {
      throw bad(
        `Attachment ${i + 1} (${file.name}) ${LOCAL_FAILURE}: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
    saved.push({
      path: `${INBOX}/${name}`,
      size: file.bytes.length,
      ...(file.mediaType && { mediaType: file.mediaType }),
      ...(file.from && { from: file.from }),
    });
  }
  return saved;
}

function humanSize(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

/** The note appended to the turn text so the agent knows where the files are (paths are relative to its workspace). */
export function attachmentNote(saved: SavedAttachment[]): string {
  if (saved.length === 0) return "";
  const lines = saved.map(
    (s) =>
      `- ${s.path} (${s.mediaType ?? "unknown type"}, ${humanSize(s.size)}, ${s.from ? `from ${s.from}` : "uploaded"})`,
  );
  return `\n\nAttached files (saved in ${INBOX}/ in your workspace):\n${lines.join("\n")}`;
}
