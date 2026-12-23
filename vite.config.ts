import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ["**/src-tauri/**", "**/target/**"] } },
  build: { target: ["safari15", "chrome105"] },
  test: { environment: "jsdom", globals: true, setupFiles: "src/test-setup.ts", include: ["src/**/*.test.{ts,tsx}"] },
});
