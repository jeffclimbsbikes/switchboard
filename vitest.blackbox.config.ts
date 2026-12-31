import { configDefaults, defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: ["test/blackbox/**/*.test.ts"],
    exclude: [...configDefaults.exclude, "test/blackbox/agents/**"],
    testTimeout: 30_000,
    pool: "forks",
    // Every test starts whole servers; more at once than this and a small CI machine misses its deadlines.
    maxWorkers: "50%",
    maxConcurrency: 3,
  },
});
