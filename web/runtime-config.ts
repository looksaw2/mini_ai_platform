import { isIP } from "node:net";

export type WebDevConfig = { host: string; port: number; apiTarget: URL };

export function readWebDevConfig(env: Record<string, string | undefined>): WebDevConfig {
  function required(name: "WEB_HOST" | "WEB_PORT" | "API_TARGET"): string {
    const value = env[name]?.trim();
    if (!value) {
      throw new Error(`${name}: required environment value is missing or empty`);
    }
    return value;
  }

  const host = required("WEB_HOST");
  const hostname = /^[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?\.?$/i;
  if (!isIP(host) && !hostname.test(host)) {
    throw new Error("WEB_HOST: expected a hostname or IP address");
  }

  const rawPort = required("WEB_PORT");
  const port = Number(rawPort);
  if (!/^\d+$/.test(rawPort) || port < 1 || port > 65535) {
    throw new Error("WEB_PORT: expected a port between 1 and 65535");
  }

  const target = required("API_TARGET");
  let apiTarget: URL;
  try {
    apiTarget = new URL(target);
  } catch {
    throw new Error("API_TARGET: expected an HTTP or HTTPS URL");
  }
  if (
    (apiTarget.protocol !== "http:" && apiTarget.protocol !== "https:") ||
    apiTarget.pathname !== "/" || apiTarget.username || apiTarget.password || apiTarget.search || apiTarget.hash
  ) {
    throw new Error("API_TARGET: expected an HTTP or HTTPS origin");
  }
  return { host, port, apiTarget };
}
