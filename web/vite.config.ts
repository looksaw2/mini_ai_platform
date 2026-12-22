import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";
import { readWebDevConfig } from "./runtime-config.ts";

export default defineConfig(({ command, isPreview }) => {
  const base = { plugins: [react(), tailwindcss()], envDir: false as const, envPrefix: [], cacheDir: ".vite-cache" };
  if (command === "build") return base;

  const { host, port, apiTarget } = readWebDevConfig(process.env);
  const listener = {
    host,
    port,
    strictPort: true,
    proxy: { "/api": { target: apiTarget.href, changeOrigin: true, ws: true } },
  };
  return isPreview ? { ...base, preview: listener } : { ...base, server: listener };
});
