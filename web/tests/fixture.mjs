import { spawn } from "node:child_process";
import { cp, mkdtemp, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createServer } from "node:net";
import { once } from "node:events";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

export const webDirectory = fileURLToPath(new URL("..", import.meta.url));
const viteBin = fileURLToPath(new URL("../node_modules/vite/bin/vite.js", import.meta.url));

export function apiTarget() {
  const value = process.env.E2E_API_BASE_URL;
  if (!value) throw new Error("Set E2E_API_BASE_URL to the API for the current test fixture");
  return new URL(value).origin;
}

export async function reservePort(host) {
  const server = createServer();
  server.listen(0, host);
  await once(server, "listening");
  return { port: server.address().port, release: () => new Promise((resolve, reject) => {
    server.close((error) => error ? reject(error) : resolve());
  }) };
}

export function launchVite(args, env, cwd = webDirectory) {
  const child = spawn(process.execPath, [viteBin, ...args], {
    cwd, env, stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  for (const stream of [child.stdout, child.stderr]) {
    stream.setEncoding("utf8").on("data", (chunk) => { log += chunk; });
  }
  const exit = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", (code, signal) => resolve({ code, signal, log }));
  });
  const stop = async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    return exit;
  };
  return { child, exit, stop, log: () => log };
}

export async function copyProject(directory = tmpdir()) {
  const root = await mkdtemp(join(directory, "mini-ai-web-test-"));
  const remove = () => rm(root, { recursive: true, force: true });
  try {
    for (const name of ["vite.config.ts", "runtime-config.ts", "index.html", "src", "public", "package.json"]) {
      await cp(join(webDirectory, name), join(root, name), { recursive: true });
    }
    await symlink(join(webDirectory, "node_modules"), join(root, "node_modules"), "dir");
    return { root, remove };
  } catch (error) {
    await remove();
    throw error;
  }
}

export async function startProxy(target, preview = false) {
  const host = "127.0.0.1";
  const reservation = await reservePort(host);
  const port = reservation.port;
  const url = `http://${host}:${port}`;
  await reservation.release();
  const project = await copyProject();
  if (preview) {
    const build = await launchVite(["build"], {}, project.root).exit;
    if (build.code !== 0) {
      await project.remove();
      throw new Error(build.log);
    }
  }
  const vite = launchVite(preview ? ["preview"] : [], {
    WEB_HOST: host, WEB_PORT: String(port), API_TARGET: target,
  }, project.root);
  async function stop() {
    try {
      return await vite.stop();
    } finally {
      await project.remove();
    }
  }
  try {
    for (let attempt = 0; attempt < 100; attempt++) {
      if (vite.child.exitCode !== null) throw new Error(vite.log());
      try {
        const response = await fetch(url, { signal: AbortSignal.timeout(250) });
        if (response.ok) return { ...vite, url, stop };
      } catch {
        // Retry while Vite is still starting.
      }
      await delay(25);
    }
    throw new Error(`Vite did not start: ${vite.log()}`);
  } catch (error) {
    await stop();
    throw error;
  }
}
