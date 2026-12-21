import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vite";
import { readWebDevConfig } from "./runtime-config.ts";

export default defineConfig(({ command, isPreview }) => {
  const base = { plugins: [react(), tailwindcss()], envDir: false as const, envPrefix: [], cacheDir: ".vite-cache" };
  if (command === "build" || isPreview) return base;

  const { host, port, apiTarget } = readWebDevConfig(process.env);
  return {
    ...base,
    server: {
      host,
      port,
      strictPort: true,
      proxy: { "/api": { target: apiTarget.href, changeOrigin: true } },
    },
  };
});
