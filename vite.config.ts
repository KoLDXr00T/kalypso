/// <reference types="vitest/config" />
import { defineConfig, configDefaults } from "vitest/config";
import react from "@vitejs/plugin-react";

// Tauri expects a fixed port and no screen clearing so Rust logs stay visible.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  envPrefix: ["VITE_", "TAURI_"],
  // The runner's own tests use node:test: run them with `node --test runner/agent-sdk/`.
  test: { exclude: [...configDefaults.exclude, "runner/**"] },
});
