import { defineConfig } from "@playwright/test";

const baseURL = process.env.E2E_WEB_BASE_URL;
if (!baseURL) throw new Error("Set E2E_WEB_BASE_URL for the current test fixture");

export default defineConfig({
  testDir: "./tests/e2e",
  workers: 1,
  use: { baseURL, browserName: "chromium", trace: "retain-on-failure" },
});
