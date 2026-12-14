import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import {
  type AttachmentOptions,
  attachmentNote,
  isPublicAddress,
  MAX_INLINE_TOTAL_BYTES,
  MAX_URL_FILE_BYTES,
  type SavedAttachment,
  sanitizeFileName,
  saveAttachments,
  storedNames,
} from "../../src/core/attachments.js";
import { FAKE_SSH, fakeRemote } from "../fixtures/fake-remote.js";

const FAKE_SUDO = resolve(import.meta.dirname, "../fixtures/fake-sudo.sh");
const b64 = (text: string) => Buffer.from(text).toString("base64");
const AT = new Date("2026-12-14T22:30:15Z");

describe("address policy", () => {
  it.each([
    "8.8.8.8",
    "93.184.216.34",
    "172.15.0.1",
    "172.32.0.1",
    "100.63.255.255",
    "100.128.0.1",
    "169.253.1.1",
    "192.169.0.1",
    "198.20.0.1",
    "223.255.255.255",
    "2606:4700:4700::1111",
    "2a00:1450:4001::200e",
    "::ffff:8.8.8.8",
    "[2606:4700:4700::1111]",
  ])("allows the public address %s", (ip) => {
    expect(isPublicAddress(ip)).toBe(true);
  });

  it.each([
    "127.0.0.1",
    "127.255.255.254",
    "0.0.0.0",
    "0.1.2.3",
    "10.0.0.1",
    "10.255.255.255",
    "172.16.0.1",
    "172.31.255.255",
    "192.168.0.1",
    "192.168.255.255",
    "169.254.169.254",
    "100.64.0.1",
    "100.127.255.255",
    "192.0.0.1",
    "198.18.0.1",
    "198.19.255.255",
    "224.0.0.1",
    "239.255.255.255",
    "240.0.0.1",
    "255.255.255.255",
  ])("refuses the non-public IPv4 address %s", (ip) => {
    expect(isPublicAddress(ip)).toBe(false);
  });

  it.each([
    "::1",
    "::",
    "[::1]",
    "fc00::1",
    "fd12:3456:789a::1",
    "fe80::1",
    "fe80::1%eth0",
    "febf::1",
    "fec0::1",
    "ff02::1",
    "::ffff:127.0.0.1",
    "::ffff:7f00:1",
    "::ffff:10.1.2.3",
    "::ffff:192.168.1.1",
    "::ffff:169.254.169.254",
    "::ffff:0.0.0.0",
    "::127.0.0.1",
    "::10.0.0.1",
    "64:ff9b::7f00:1",
    "64:ff9b::10.0.0.1",
    "2002:7f00:1::",
    "2002:c0a8:101::1",
    "0:0:0:0:0:ffff:7f00:1",
  ])("refuses the non-public IPv6 address %s", (ip) => {
    expect(isPublicAddress(ip)).toBe(false);
  });

  it.each(["", "localhost", "example.com", "1.2.3", "256.1.1.1", "1.2.3.4.5", "::g", "1::2::3", "12345::1"])(
    "refuses %j, which is not an address",
    (value) => {
      expect(isPublicAddress(value)).toBe(false);
    },
  );
});

describe("file names", () => {
  it("keeps a safe basename and replaces everything else", () => {
    expect(sanitizeFileName("photo.png")).toBe("photo.png");
    expect(sanitizeFileName("../../etc/passwd")).toBe("passwd");
    expect(sanitizeFileName("C:\\Users\\me\\a b.txt")).toBe("a_b.txt");
    expect(sanitizeFileName("dir/sub/..")).toBe("attachment");
    expect(sanitizeFileName(".bashrc")).toBe("bashrc");
    expect(sanitizeFileName("...hidden.txt")).toBe("hidden.txt");
    expect(sanitizeFileName("naïve file (1).pdf")).toBe("na_ve_file__1_.pdf");
    expect(sanitizeFileName("a\nb`$(id)")).toBe("a_b___id_");
  });

  it("never returns an empty name", () => {
    for (const name of [undefined, "", "/", "...", ".."])
      expect(sanitizeFileName(name)).toMatch(/^[A-Za-z0-9._-]+$/);
    expect(sanitizeFileName(undefined)).toBe("attachment");
    expect(sanitizeFileName("...")).toBe("attachment");
  });

  it("caps the length at 100 and keeps a short extension", () => {
    const long = `${"x".repeat(300)}.png`;
    const out = sanitizeFileName(long);
    expect(out).toHaveLength(100);
    expect(out.endsWith(".png")).toBe(true);
    expect(sanitizeFileName("y".repeat(300))).toHaveLength(100);
  });

  it("prefixes a UTC timestamp and numbers repeats within a call", () => {
    expect(storedNames(["a.png", "b.txt", "a.png", "a.png", "noext", "noext"], AT)).toEqual([
      "20261214-223015-a.png",
      "20261214-223015-b.txt",
      "20261214-223015-a-2.png",
      "20261214-223015-a-3.png",
      "20261214-223015-noext",
      "20261214-223015-noext-2",
    ]);
  });
});

describe("attachment note", () => {
  it("lists relative paths with type, size and source", () => {
    const saved: SavedAttachment[] = [
      { path: "inbox/a.png", mediaType: "image/png", size: 2048, from: "https://files.example/a.png" },
      { path: "inbox/b.bin", size: 12 },
    ];
    expect(attachmentNote(saved)).toBe(
      "\n\nAttached files (saved in inbox/ in your workspace):\n- inbox/a.png (image/png, 2.0 KB, from https://files.example/a.png)\n- inbox/b.bin (unknown type, 12 B, uploaded)",
    );
    expect(attachmentNote([])).toBe("");
  });
});

const dirs: string[] = [];
function temp(): string {
  const dir = mkdtempSync(join(tmpdir(), "attach-"));
  dirs.push(dir);
  return dir;
}
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

const local = { kind: "local" as const };
const options: AttachmentOptions = { now: () => AT };

describe("inline attachments", () => {
  it("writes decoded files under inbox/ with stamped, sanitized names", async () => {
    const cwd = temp();
    const saved = await saveAttachments(
      local,
      cwd,
      [
        { data: b64("hello"), name: "../notes one.txt", media_type: "text/plain" },
        { data: b64("again"), name: "notes one.txt" },
      ],
      options,
    );
    expect(saved.map((s) => s.path)).toEqual([
      "inbox/20261214-223015-notes_one.txt",
      "inbox/20261214-223015-notes_one-2.txt",
    ]);
    expect(saved[0]).toMatchObject({ size: 5, mediaType: "text/plain" });
    expect(readFileSync(join(cwd, saved[0]?.path as string), "utf8")).toBe("hello");
    expect(readFileSync(join(cwd, saved[1]?.path as string), "utf8")).toBe("again");
  });

  it("rejects invalid base64, a missing name, both or neither of url and data, and too many files", async () => {
    const cwd = temp();
    const bad = (a: object[]) => saveAttachments(local, cwd, a, options).catch((e: Error) => e);
    expect(((await bad([{ data: "not base64!!", name: "a" }])) as Error).message).toMatch(
      /Attachment 1 \(a\): data is not valid base64/,
    );
    expect(((await bad([{ data: "abc", name: "a" }])) as Error).message).toMatch(/not valid base64/);
    expect(((await bad([{ data: b64("x") }])) as Error).message).toMatch(/name is required with data/);
    expect(
      ((await bad([{ data: b64("x"), url: "http://a.example/x", name: "a" }])) as Error).message,
    ).toMatch(/exactly one of url or data/);
    expect(((await bad([{ name: "a" }])) as Error).message).toMatch(/exactly one of url or data/);
    expect(
      ((await bad(Array.from({ length: 11 }, () => ({ data: b64("x"), name: "a" })))) as Error).message,
    ).toMatch(/At most 10/);
    expect(existsSync(join(cwd, "inbox"))).toBe(false);
  });

  it("rejects more than 8 MiB of inline data in total and writes nothing", async () => {
    const cwd = temp();
    const half = Buffer.alloc(MAX_INLINE_TOTAL_BYTES / 2 + 1, 1).toString("base64");
    const err = (await saveAttachments(
      local,
      cwd,
      [
        { data: half, name: "a" },
        { data: half, name: "b" },
      ],
      options,
    ).catch((e: Error) => e)) as Error;
    expect(err.message).toMatch(/Attachment 2 \(b\): inline data is limited to 8 MiB/);
    expect(existsSync(join(cwd, "inbox"))).toBe(false);
    const exact = Buffer.alloc(MAX_INLINE_TOTAL_BYTES, 1).toString("base64");
    expect(await saveAttachments(local, cwd, [{ data: exact, name: "ok" }], options)).toHaveLength(1);
  });
});

describe("run_as target", () => {
  it("pipes the bytes through sudo as the user into inbox/", async () => {
    const cwd = temp();
    const log = join(temp(), "sudo.log");
    process.env.FAKE_SUDO_LOG = log;
    try {
      const saved = await saveAttachments(
        { kind: "runAs", run: { user: "alice", sudoPath: FAKE_SUDO } },
        cwd,
        [{ data: b64("as alice"), name: "a b.txt" }],
        options,
      );
      expect(readFileSync(join(cwd, saved[0]?.path as string), "utf8")).toBe("as alice");
      const line = readFileSync(log, "utf8");
      expect(line).toContain("-n -u alice -H -- bash -c");
      expect(line).toContain(`${cwd} 20261214-223015-a_b.txt`);
    } finally {
      delete process.env.FAKE_SUDO_LOG;
    }
  });

  it("reports a failing command", async () => {
    const err = (await saveAttachments(
      { kind: "runAs", run: { user: "alice", sudoPath: "/nonexistent/sudo" } },
      "/tmp",
      [{ data: b64("x"), name: "a" }],
      options,
    ).catch((e: Error) => e)) as Error;
    expect(err.message).toMatch(/Attachment 1 \(a\) could not be saved/);
  });
});

describe("ssh target", () => {
  const remote = fakeRemote();
  afterAll(() => remote.cleanup());

  it("expands ~ on the host, creates inbox/ and writes the bytes from stdin", async () => {
    const saved = await saveAttachments(
      { kind: "ssh", ssh: { host: "build-box", sshPath: FAKE_SSH } },
      "~/work/app",
      [{ data: b64("remote bytes"), name: "r.txt" }],
      options,
    );
    expect(saved[0]?.path).toBe("inbox/20261214-223015-r.txt");
    expect(readFileSync(join(remote.home, "work/app/inbox/20261214-223015-r.txt"), "utf8")).toBe(
      "remote bytes",
    );
    const call = remote.calls().at(-1);
    expect(call?.host).toBe("build-box");
    expect(call?.opts.join(" ")).toContain("BatchMode=yes");
    expect(call?.cmd).toContain("'bash' '-lc'");
  });

  it("writes to an absolute path as is", async () => {
    const abs = temp();
    await saveAttachments(
      { kind: "ssh", ssh: { host: "build-box", sshPath: FAKE_SSH } },
      abs,
      [{ data: b64("abs"), name: "s.txt" }],
      options,
    );
    expect(readdirSync(join(abs, "inbox"))).toEqual(["20261214-223015-s.txt"]);
  });

  it("fails clearly when the host is unreachable", async () => {
    const err = (await saveAttachments(
      { kind: "ssh", ssh: { host: "down-host", sshPath: FAKE_SSH } },
      "~/x",
      [{ data: b64("x"), name: "a" }],
      options,
    ).catch((e: Error) => e)) as Error;
    expect(err.message).toMatch(/Attachment 1 \(a\) could not be saved/);
  });
});

describe("url attachments", () => {
  let server: Server;
  let base: string;
  let hits = 0;
  const allowLoopback: AttachmentOptions = { ...options, addressPolicy: () => true };

  beforeAll(async () => {
    server = createServer((req, res) => {
      hits++;
      const url = new URL(req.url ?? "/", "http://x");
      switch (url.pathname) {
        case "/pic.png":
          res.writeHead(200, { "content-type": "image/png; charset=binary" }).end("PNGDATA");
          return;
        case "/download":
          res
            .writeHead(200, { "content-disposition": 'attachment; filename="Quarterly Report.pdf"' })
            .end("PDF");
          return;
        case "/redirect":
          res.writeHead(302, { location: "/pic.png?token=secret" }).end();
          return;
        case "/loop":
          res.writeHead(302, { location: "/loop" }).end();
          return;
        case "/to-private":
          res.writeHead(302, { location: "http://10.0.0.5/secret" }).end();
          return;
        case "/to-file":
          res.writeHead(302, { location: "file:///etc/passwd" }).end();
          return;
        case "/missing":
          res.writeHead(404).end("nope");
          return;
        case "/declared-big":
          res.writeHead(200, { "content-length": String(MAX_URL_FILE_BYTES + 1) });
          res.end();
          return;
        case "/streamed-big": {
          const chunk = Buffer.alloc(1024 * 1024, 7);
          let sent = 0;
          const pump = () => {
            while (sent <= MAX_URL_FILE_BYTES / chunk.length + 1) {
              sent++;
              if (!res.write(chunk)) return void res.once("drain", pump);
            }
            res.end();
          };
          res.writeHead(200);
          pump();
          return;
        }
        default:
          res.writeHead(200).end("plain");
      }
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });
  afterAll(() => new Promise<void>((r) => server.close(() => r())));

  const fetchOne = (cwd: string, path: string, over: object = {}, opts = allowLoopback) =>
    saveAttachments(local, cwd, [{ url: `${base}${path}`, ...over }], opts);

  it("downloads a file, naming it from the url and typing it from the response", async () => {
    const cwd = temp();
    const [saved] = await fetchOne(cwd, "/pic.png");
    expect(saved).toMatchObject({
      path: "inbox/20261214-223015-pic.png",
      mediaType: "image/png",
      size: 7,
      from: `${base}/pic.png`,
    });
    expect(readFileSync(join(cwd, saved?.path as string), "utf8")).toBe("PNGDATA");
  });

  it("prefers a given name and type, then Content-Disposition, then the url", async () => {
    const cwd = temp();
    expect((await fetchOne(cwd, "/download"))[0]?.path).toBe("inbox/20261214-223015-Quarterly_Report.pdf");
    const named = (await fetchOne(cwd, "/pic.png", { name: "mine.png", media_type: "image/x" }))[0];
    expect(named).toMatchObject({ path: "inbox/20261214-223015-mine.png", mediaType: "image/x" });
    expect((await fetchOne(cwd, ""))[0]?.path).toBe("inbox/20261214-223015-attachment");
  });

  it("follows redirects and never records the query string", async () => {
    const cwd = temp();
    const [saved] = await fetchOne(cwd, "/redirect");
    expect(saved?.from).toBe(`${base}/redirect`);
    expect(readFileSync(join(cwd, saved?.path as string), "utf8")).toBe("PNGDATA");
  });

  it("stops after 5 redirects", async () => {
    const err = (await fetchOne(temp(), "/loop").catch((e: Error) => e)) as Error;
    expect(err.message).toMatch(/redirects more than 5 times/);
  });

  it("rejects a non-2xx answer and names the attachment", async () => {
    const err = (await fetchOne(temp(), "/missing").catch((e: Error) => e)) as Error;
    expect(err.message).toMatch(/Attachment 1 \(.*\/missing\): the server answered HTTP 404/);
  });

  it("aborts when a download is larger than 50 MiB, declared or streamed", async () => {
    const cwd = temp();
    for (const path of ["/declared-big", "/streamed-big"]) {
      const err = (await fetchOne(cwd, path).catch((e: Error) => e)) as Error;
      expect(err.message).toMatch(/larger than the 50 MiB limit/);
    }
    expect(existsSync(join(cwd, "inbox"))).toBe(false);
  });

  it("revalidates every redirect hop and refuses other schemes", async () => {
    const policy: AttachmentOptions = { ...options, addressPolicy: (a) => a === "127.0.0.1" };
    const priv = (await fetchOne(temp(), "/to-private", {}, policy).catch((e: Error) => e)) as Error;
    expect(priv.message).toMatch(/not public/);
    const scheme = (await fetchOne(temp(), "/to-file", {}, policy).catch((e: Error) => e)) as Error;
    expect(scheme.message).toMatch(/only http and https/);
    const direct = (await saveAttachments(local, temp(), [{ url: "ftp://files.example/a" }], options).catch(
      (e: Error) => e,
    )) as Error;
    expect(direct.message).toMatch(/only http and https/);
    const garbage = (await saveAttachments(local, temp(), [{ url: "not a url" }], options).catch(
      (e: Error) => e,
    )) as Error;
    expect(garbage.message).toMatch(/url is not valid/);
  });

  it("refuses loopback under the default policy without contacting the server", async () => {
    hits = 0;
    const err = (await saveAttachments(local, temp(), [{ url: `${base}/pic.png` }], { now: () => AT }).catch(
      (e: Error) => e,
    )) as Error;
    expect(err.message).toMatch(/not public/);
    expect(hits).toBe(0);
    for (const literal of [
      "http://[::1]:1/",
      "http://[::ffff:7f00:1]:1/",
      "http://169.254.169.254/latest",
      "http://0.0.0.0:1/",
      "http://2130706433/",
      "http://192.168.1.1/",
    ]) {
      const e = (await saveAttachments(local, temp(), [{ url: literal }], { now: () => AT }).catch(
        (x: Error) => x,
      )) as Error;
      expect(e.message, literal).toMatch(/not public/);
    }
  });

  it("refuses a hostname that resolves to a private address, even if another answer is public", async () => {
    hits = 0;
    const resolveTo = (addresses: string[]) => async () =>
      addresses.map((address) => ({ address, family: (address.includes(":") ? 6 : 4) as 4 | 6 }));
    for (const addresses of [["10.1.2.3"], ["93.184.216.34", "192.168.0.9"], ["::1"], ["::ffff:10.0.0.1"]]) {
      const err = (await saveAttachments(
        local,
        temp(),
        [{ url: `http://files.example:${new URL(base).port}/pic.png` }],
        {
          now: () => AT,
          resolve: resolveTo(addresses),
        },
      ).catch((e: Error) => e)) as Error;
      expect(err.message, addresses.join()).toMatch(/non-public address/);
    }
    expect(hits).toBe(0);
  });

  it("connects to the address the injected resolver returns when the policy allows it", async () => {
    const cwd = temp();
    const [saved] = await saveAttachments(
      local,
      cwd,
      [{ url: `http://files.example:${new URL(base).port}/pic.png` }],
      { ...allowLoopback, resolve: async () => [{ address: "127.0.0.1", family: 4 }] },
    );
    expect(saved?.size).toBe(7);
  });

  it("mixes inline and url files in one call", async () => {
    const cwd = temp();
    const saved = await saveAttachments(
      local,
      cwd,
      [{ data: b64("inline"), name: "i.txt" }, { url: `${base}/pic.png` }],
      allowLoopback,
    );
    expect(saved.map((s) => s.from)).toEqual([undefined, `${base}/pic.png`]);
  });
});
