import { beforeEach, describe, expect, it, vi } from "vitest";
import { parseConfig } from "../../src/config.js";
import { UsageService } from "../../src/core/usage.js";
import { openDb } from "../../src/db.js";

const probeClaudeUsage = vi.hoisted(() => vi.fn(async () => ({ available: true, windows: [] })));
vi.mock("../../src/drivers/claude-usage.js", () => ({ probeClaudeUsage }));

function probeWith(agents: Record<string, unknown>) {
  const config = parseConfig({
    agents,
    workspaces: { w: "/tmp" },
    usage: { claude: { probe: true } },
  });
  return new UsageService({ config, db: openDb(":memory:"), log: () => {} });
}

describe("Claude usage probe", () => {
  beforeEach(() => probeClaudeUsage.mockClear());

  it("uses a local agent, never one that runs on an SSH host or as another user", async () => {
    await probeWith({
      remote: { driver: "claude", executable: "/remote/claude", host: "build-box" },
      guest: { driver: "claude", executable: "/guest/claude", run_as: "alice" },
      mine: { driver: "claude", executable: "/local/claude" },
    }).probeClaude();
    expect(probeClaudeUsage).toHaveBeenCalledWith({ executable: "/local/claude" });
  });

  it("does not probe when only host agents exist", async () => {
    await probeWith({ remote: { driver: "claude", host: "build-box" } }).probeClaude();
    expect(probeClaudeUsage).not.toHaveBeenCalled();
  });
});
