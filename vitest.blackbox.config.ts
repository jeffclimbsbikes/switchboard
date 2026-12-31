import { configDefaults, defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    include: ["test/blackbox/**/*.test.ts"],
    exclude: [...configDefaults.exclude, "test/blackbox/agents/**"],
    testTimeout: 30_000,
    pool: "forks",
  },
});
