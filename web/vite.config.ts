import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// The service embeds these three files and the one of `vite.document.config.ts`, so their names must not change between builds.
export default defineConfig({
  plugins: [react()],
  build: {
    modulePreload: false,
    rolldownOptions: { output: { entryFileNames: "app.js", assetFileNames: "style.css", codeSplitting: false } },
  },
});
