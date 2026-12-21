import { test } from "node:test";
import assert from "node:assert/strict";
import { writeFile, readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import { apiTarget, copyProject, launchVite, reservePort, startProxy } from "./fixture.mjs";

async function projectCopy(t) {
  const { root, remove } = await copyProject();
  t.after(remove);
  return root;
}

test("T12a uses the injected Web listener and proxies the fixture API", { timeout: 15_000 }, async (t) => {
  const target = apiTarget();
  const proxy = await startProxy(target);
  t.after(proxy.stop);
  const direct = await fetch(`${target}/api/v1/overview`);
  const forwarded = await fetch(`${proxy.url}/api/v1/overview`);
  assert.equal(forwarded.status, 200);
  const expected = await direct.json();
  assert.ok(expected.tasks.some((task) => task.name === "runtime-env-fixture"));
  assert.deepEqual(await forwarded.json(), expected);
});

test("T12a rejects missing, invalid and occupied settings without .env fallback", { timeout: 25_000 }, async (t) => {
  const root = await projectCopy(t);
  const target = apiTarget();
  const bound = await reservePort("127.0.0.1");
  t.after(bound.release);
  const valid = { WEB_HOST: "127.0.0.1", WEB_PORT: String(bound.port), API_TARGET: target };
  await writeFile(join(root, ".env"), Object.entries(valid).map(([key, value]) => `${key}=${value}`).join("\n"));
  for (const [variable, malformed] of Object.entries({
    WEB_HOST: "http://localhost",
    WEB_PORT: "not-a-port",
    API_TARGET: "invalid-target",
  })) {
    for (const value of [undefined, "", malformed]) {
      const env = { ...valid };
      if (value === undefined) delete env[variable];
      else env[variable] = value;
      const vite = launchVite([], env, root);
      t.after(vite.stop);
      const result = await vite.exit;
      assert.notEqual(result.code, 0);
      assert.match(result.log, new RegExp(variable));
    }
  }
  const vite = launchVite([], valid, root);
  t.after(vite.stop);
  const occupied = await vite.exit;
  assert.notEqual(occupied.code, 0);
  assert.match(occupied.log, /already in use|EADDRINUSE/i);
});

test("T12a static build needs no host, port or API target and embeds no deployment values", { timeout: 15_000 }, async (t) => {
  const root = await projectCopy(t);
  const marker = "UNIQUE_BUILD_DEPLOYMENT_MARKER";
  await writeFile(join(root, ".env"), `VITE_LEAK=${marker}\nAPI_TARGET=http://${marker}.invalid\n`);
  for (const env of [{}, { API_TARGET: `http://${marker}.invalid`, VITE_LEAK: marker, DATABASE_URL: marker }]) {
    const build = launchVite(["build"], env, root);
    t.after(build.stop);
    const result = await build.exit;
    assert.equal(result.code, 0, result.log);
    const assets = await readdir(join(root, "dist/assets"));
    const contents = (await Promise.all(assets.map((asset) => readFile(join(root, "dist/assets", asset), "utf8")))).join("");
    assert.ok(contents.includes("/api/v1"));
    assert.ok(!contents.includes(marker));
  }
});

test("Vite preview uses the injected listener and API origin", { timeout: 15_000 }, async (t) => {
  const target = apiTarget();
  const proxy = await startProxy(target, true);
  t.after(proxy.stop);
  const [direct, forwarded] = await Promise.all([
    fetch(`${target}/api/v1/overview`),
    fetch(`${proxy.url}/api/v1/overview`),
  ]);
  assert.equal(forwarded.status, 200);
  assert.deepEqual(await forwarded.json(), await direct.json());
});
