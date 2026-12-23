import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// The screens of the app with sample data, as a page: npm run prototype
export default defineConfig({
  root: "prototype",
  base: "./",
  plugins: [react()],
  build: { outDir: "../dist-prototype", emptyOutDir: true, target: ["safari16", "chrome111"], minify: false },
});
