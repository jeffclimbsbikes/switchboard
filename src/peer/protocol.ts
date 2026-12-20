/** Where the peer API lives. Nothing else is served on a peer's listener. */
export const PEER_PREFIX = "/peer/v1";

/** Bumped when a change is not backwards compatible; a front door refuses a peer with another number. */
export const PEER_PROTOCOL = 1;

export interface PeerHello {
  protocol: number;
  version: string;
  boot: string;
  id?: string;
  capabilities: string[];
}
