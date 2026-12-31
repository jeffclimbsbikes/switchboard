import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { type Box, freePort, type Settings } from "./harness.js";

const openssl = (...args: string[]) => execFileSync("openssl", args, { stdio: "pipe" });
const EC = [
  "-newkey",
  "ec",
  "-pkeyopt",
  "ec_paramgen_curve:prime256v1",
  "-pkeyopt",
  "ec_param_enc:named_curve",
  "-nodes",
];

function authority(dir: string, name: string) {
  const ca = { cert: join(dir, `${name}.crt`), key: join(dir, `${name}.key`) };
  openssl("req", "-x509", "-sha256", ...EC, "-keyout", ca.key, "-out", ca.cert, "-subj", `/CN=${name}`);
  return ca;
}

function issue(dir: string, name: string, ca: { cert: string; key: string }, usage: string) {
  const file = (ext: string) => join(dir, `${name}.${ext}`);
  writeFileSync(
    file("ext"),
    `subjectAltName=IP:127.0.0.1\nextendedKeyUsage=${usage}\nbasicConstraints=CA:FALSE\n`,
  );
  openssl("req", "-new", ...EC, "-keyout", file("key"), "-out", file("csr"), "-subj", `/CN=${name}`);
  openssl(
    ...["x509", "-req", "-sha256", "-days", "3", "-in", file("csr"), "-CA", ca.cert, "-CAkey", ca.key],
    ...["-CAcreateserial", "-out", file("crt"), "-extfile", file("ext")],
  );
  return { cert: file("crt"), key: file("key") };
}

export function pki(box: Box) {
  const dir = box.dir("pki");
  const ca = authority(dir, "peer-ca");
  return {
    ca: ca.cert,
    server: issue(dir, "server", ca, "serverAuth"),
    client: issue(dir, "client", ca, "clientAuth"),
    rogue: issue(dir, "rogue", authority(dir, "other-ca"), "clientAuth"),
  };
}

export type Pki = ReturnType<typeof pki>;

export async function startPeer(box: Box, certs: Pki, id: string, over: Settings = {}) {
  const port = await freePort();
  const server = await box.server({
    state_dir: box.dir(`${id}-state`),
    http: { enabled: false },
    agents: { [`${id}-agent`]: { driver: "claude", description: `runs on ${id}`, default: true } },
    workspaces: { [`${id}-ws`]: box.dir(`${id}-ws`) },
    peer_server: {
      listen: `127.0.0.1:${port}`,
      cert: certs.server.cert,
      key: certs.server.key,
      client_ca: certs.ca,
    },
    ...over,
  });
  return { id, port, server };
}

export const frontSettings = (
  certs: Pki,
  peers: { id: string; port: number }[],
  identity = certs.client,
) => ({
  peers: peers.map((p) => ({
    id: p.id,
    url: `https://127.0.0.1:${p.port}`,
    ca: certs.ca,
    cert: identity.cert,
    key: identity.key,
    timeout: "2s",
  })),
});
