import { defineConfig } from "vitest/config";

if (!process.env.BLACKBOX_MODEL_URL?.trim() || !process.env.BLACKBOX_MODEL?.trim()) {
  console.warn(
    "Agent tests skipped: set BLACKBOX_MODEL_URL (an Ollama server) and BLACKBOX_MODEL (a model it serves).",
  );
}

export default defineConfig({
  test: {
    include: ["test/blackbox/agents/**/*.test.ts"],
    testTimeout: 420_000,
    hookTimeout: 30_000,
    pool: "forks",
    maxWorkers: 2,
  },
});
