import {
  type Account,
  AccountError,
  type AccountInfo,
  type AccountsApi,
  type AccountsService,
  type LoginOutcome,
  type LoginStart,
} from "../core/accounts.js";
import { SwitchboardError } from "../core/api.js";
import type { Federation } from "./federation.js";

/** This machine's login accounts plus each peer's, the latter as `<peer>:<id>` and driven through the peer API. */
export class FederatedAccounts implements AccountsApi {
  constructor(
    private readonly local: AccountsService,
    private readonly federation: Federation,
  ) {}

  accounts(): Account[] {
    return [...this.local.accounts(), ...this.federation.peerAccounts()];
  }

  private remote(account: Account): { peer: string; id: string } | undefined {
    if (!account.peer) return undefined;
    return { peer: account.peer, id: account.id.slice(account.peer.length + 1) };
  }

  private async onPeer<T>(account: Account, peer: string, call: (id: string) => Promise<T>): Promise<T> {
    try {
      return await this.federation.onPeer(peer, () => call(account.id.slice(peer.length + 1)));
    } catch (err) {
      if (err instanceof SwitchboardError) throw new AccountError("unreachable", err.message);
      throw err;
    }
  }

  async status(account: Account): Promise<AccountInfo> {
    const r = this.remote(account);
    if (!r) return this.local.status(account);
    const base = { account: account.id, agents: account.agents };
    try {
      const info = await this.onPeer(account, r.peer, (id) =>
        this.federation.client(r.peer).call<AccountInfo>("GET", `accounts/${encodeURIComponent(id)}`),
      );
      return { ...info, ...base };
    } catch {
      return { ...base, status: "unknown" };
    }
  }

  startLogin(account: Account): Promise<LoginStart> {
    const r = this.remote(account);
    if (!r) return this.local.startLogin(account);
    return this.onPeer(account, r.peer, (id) =>
      this.federation.client(r.peer).call<LoginStart>("POST", `accounts/${encodeURIComponent(id)}/login`, {
        body: {},
        timeoutMs: 30_000,
      }),
    );
  }

  async submitCode(account: Account, loginId: string, code: string): Promise<LoginOutcome> {
    const r = this.remote(account);
    if (!r) return this.local.submitCode(account, loginId, code);
    const outcome = await this.onPeer(account, r.peer, (id) =>
      this.federation.client(r.peer).call<LoginOutcome>("POST", `accounts/${encodeURIComponent(id)}/code`, {
        body: { login_id: loginId, code },
        timeoutMs: 60_000,
      }),
    );
    return outcome.ok
      ? { ok: true, info: { ...outcome.info, account: account.id, agents: account.agents } }
      : outcome;
  }

  close(): void {
    this.local.close();
  }
}
