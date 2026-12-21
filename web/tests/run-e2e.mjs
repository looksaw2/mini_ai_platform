import { spawn } from "node:child_process";
import { once } from "node:events";
import { fileURLToPath } from "node:url";
import { apiTarget, startProxy, webDirectory } from "./fixture.mjs";

const proxy = await startProxy(apiTarget());
try {
  const playwright = fileURLToPath(new URL("../node_modules/@playwright/test/cli.js", import.meta.url));
  const suite = process.env.E2E_SUITE === "policies" ? "policies" : "lifecycle";
  const child = spawn(process.execPath, [playwright, "test", `tests/e2e/${suite}.spec.ts`], {
    cwd: webDirectory,
    env: { ...process.env, E2E_WEB_BASE_URL: proxy.url },
    stdio: "inherit",
  });
  const [code] = await once(child, "exit");
  process.exitCode = code ?? 1;
} finally {
  await proxy.stop();
}
