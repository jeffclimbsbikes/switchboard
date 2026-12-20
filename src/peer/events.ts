import { randomUUID } from "node:crypto";
import type { SessionChange } from "../core/sessions.js";

export const RING_SIZE = 500;
const TOUCH_EVERY_MS = 2_000;

export interface PeerEvent {
  n: number;
  change: SessionChange;
}

/** "<boot>.<n>": the boot part changes when the peer restarts, so a stale cursor is told apart from a current one. */
export function formatEventId(boot: string, n: number): string {
  return `${boot}.${n}`;
}

export function parseEventId(id: string): { boot: string; n: number } | undefined {
  const m = /^([A-Za-z0-9-]+)\.(\d+)$/.exec(id);
  return m ? { boot: m[1] as string, n: Number(m[2]) } : undefined;
}

/**
 * Session changes with increasing ids, kept in a bounded ring for `Last-Event-ID` replay. Chatty updates
 * (the same state again) are thinned to one every couple of seconds per session; attention is never dropped.
 */
export class PeerEvents {
  readonly boot = randomUUID();
  private readonly ring: PeerEvent[] = [];
  private readonly listeners = new Set<(e: PeerEvent) => void>();
  private readonly last = new Map<string, { state: string; at: number }>();
  private n = 0;

  constructor(
    private readonly size = RING_SIZE,
    private readonly clock: () => number = Date.now,
  ) {}

  push(change: SessionChange): void {
    const now = this.clock();
    const before = this.last.get(change.name);
    if (!change.attention && before && before.state === change.state && now - before.at < TOUCH_EVERY_MS)
      return;
    this.last.set(change.name, { state: change.state, at: now });
    const event = { n: ++this.n, change };
    this.ring.push(event);
    if (this.ring.length > this.size) this.ring.shift();
    for (const listener of [...this.listeners]) listener(event);
  }

  subscribe(listener: (e: PeerEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Events after `lastId`, or "gap" when that id is from another boot or has fallen out of the ring. */
  replay(lastId: string): PeerEvent[] | "gap" {
    const parsed = parseEventId(lastId);
    if (!parsed || parsed.boot !== this.boot || parsed.n > this.n) return "gap";
    const oldest = this.ring[0]?.n ?? this.n + 1;
    if (parsed.n + 1 < oldest) return "gap";
    return this.ring.filter((e) => e.n > parsed.n);
  }
}
