import { describe, expect } from "vitest";
import {
  authorize,
  CALLBACK,
  call,
  codeGrant,
  EMAIL,
  mcpStatus,
  pkce,
  refreshGrant,
  register,
  signIn,
  test,
  token,
} from "./harness.js";

describe.concurrent("sign-in", () => {
  test("a client with no token finds its way to a working MCP connection", async ({ box }) => {
    const server = await box.signInServer();

    const unauth = await fetch(`${server.url}/mcp`, { method: "POST" });
    expect(unauth.status).toBe(401);
    const metadataUrl = /^Bearer resource_metadata="([^"]+)"$/.exec(
      unauth.headers.get("www-authenticate") ?? "",
    )?.[1];
    expect(metadataUrl).toBe(`${server.url}/.well-known/oauth-protected-resource/mcp`);
    const resource = (await (await fetch(metadataUrl as string)).json()) as {
      resource: string;
      authorization_servers: string[];
    };
    expect(resource).toMatchObject({ resource: `${server.url}/mcp`, authorization_servers: [server.url] });

    const issuer = resource.authorization_servers[0];
    const metadata = await (await fetch(`${issuer}/.well-known/oauth-authorization-server`)).json();
    expect(metadata).toMatchObject({
      issuer,
      authorization_endpoint: `${issuer}/authorize`,
      token_endpoint: `${issuer}/token`,
      registration_endpoint: `${issuer}/register`,
      code_challenge_methods_supported: ["S256"],
      grant_types_supported: ["authorization_code", "refresh_token"],
      token_endpoint_auth_methods_supported: ["none"],
    });

    const clientId = await register(server.url);
    const { verifier, challenge } = pkce();
    const location = await authorize(server.url, clientId, challenge, "xyz");
    expect(`${location.origin}${location.pathname}`).toBe(CALLBACK);
    expect(location.searchParams.get("state")).toBe("xyz");

    const code = location.searchParams.get("code") as string;
    const issued = await token(server.url, codeGrant(clientId, code, verifier));
    expect(issued.status).toBe(200);
    expect(issued.body).toMatchObject({ token_type: "Bearer", expires_in: 3600 });

    const client = await server.client(issued.body.access_token);
    expect((await call(client, "sessions")).structuredContent).toEqual({ sessions: [] });
  });

  test("a made-up token is refused and told why", async ({ box }) => {
    const server = await box.signInServer();
    const res = await fetch(`${server.url}/mcp`, {
      method: "POST",
      headers: { authorization: "Bearer made-up" },
    });
    expect(res.status).toBe(401);
    expect(res.headers.get("www-authenticate")).toContain('error="invalid_token"');
  });

  test("a malformed request is refused without a stack trace", async ({ box }) => {
    const server = await box.signInServer();
    const res = await fetch(`${server.url}/register`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{",
    });
    expect(res.status).toBe(400);
    expect(((await res.json()) as { error: string }).error).toBe("invalid_request");
  });

  test("the wrong PKCE verifier gets no token", async ({ box }) => {
    const server = await box.signInServer();
    const clientId = await register(server.url);
    const code = (await authorize(server.url, clientId, pkce().challenge)).searchParams.get("code") as string;
    const res = await token(server.url, codeGrant(clientId, code, pkce().verifier));
    expect(res.status).toBe(400);
    expect(res.body.error).toBe("invalid_grant");
    expect(res.body.access_token).toBeUndefined();
  });

  test("a code used twice fails and takes the first tokens with it", async ({ box }) => {
    const server = await box.signInServer();
    const clientId = await register(server.url);
    const { verifier, challenge } = pkce();
    const code = (await authorize(server.url, clientId, challenge)).searchParams.get("code") as string;
    const first = await token(server.url, codeGrant(clientId, code, verifier));
    expect(await mcpStatus(server.url, first.body.access_token)).toBe(200);
    const second = await token(server.url, codeGrant(clientId, code, verifier));
    expect(second.status).toBe(400);
    expect(second.body.error).toBe("invalid_grant");
    expect(await mcpStatus(server.url, first.body.access_token)).toBe(401);
  });

  test("refresh rotates the tokens, and replaying an old refresh token ends the grant", async ({ box }) => {
    const server = await box.signInServer();
    const { clientId, refresh } = await signIn(server.url);
    const next = await token(server.url, refreshGrant(clientId, refresh));
    expect(next.status).toBe(200);
    expect(next.body.refresh_token).not.toBe(refresh);
    expect(await mcpStatus(server.url, next.body.access_token)).toBe(200);

    const replay = await token(server.url, refreshGrant(clientId, refresh));
    expect(replay.status).toBe(400);
    expect(replay.body.error).toBe("invalid_grant");
    expect(await mcpStatus(server.url, next.body.access_token)).toBe(401);
    const after = await token(server.url, refreshGrant(clientId, next.body.refresh_token as string));
    expect(after.status).toBe(400);
  });

  test("a sign-in survives kill -9 and a restart", async ({ box }) => {
    const server = await box.signInServer();
    const { clientId, access, refresh } = await signIn(server.url);
    await server.restart("SIGKILL");
    expect(await mcpStatus(server.url, access)).toBe(200);
    const next = await token(server.url, refreshGrant(clientId, refresh));
    expect(next.status).toBe(200);
  });

  test("grants lists who is connected and --revoke signs everyone out of the running server", async ({
    box,
  }) => {
    const server = await box.signInServer();
    const people = [await signIn(server.url), await signIn(server.url)];

    const list = await box.cli(["grants", "--config", server.config]);
    expect(list.code).toBe(0);
    const grants = list.stdout
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as { clientId: string; email: string });
    expect(grants.map((g) => g.clientId).sort()).toEqual(people.map((p) => p.clientId).sort());
    expect(grants.every((g) => g.email === EMAIL)).toBe(true);

    const revoke = await box.cli(["grants", "--revoke", "--config", server.config]);
    expect(revoke).toMatchObject({ code: 0, stdout: "revoked 4 token(s)\n" });
    for (const p of people) {
      expect(await mcpStatus(server.url, p.access)).toBe(401);
      expect((await token(server.url, refreshGrant(p.clientId, p.refresh))).status).toBe(400);
    }
    expect((await box.cli(["grants", "--config", server.config])).stdout).toBe("no active grants\n");
  });
});
