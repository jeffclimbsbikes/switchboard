export function splitListen(listen: string): { host: string; port: number } {
  const m = /^(?:\[(.+)\]|([^:]+)):(\d+)$/.exec(listen);
  if (!m) throw new Error(`listen must be host:port, got ${listen}`);
  return { host: (m[1] ?? m[2]) as string, port: Number(m[3]) };
}
