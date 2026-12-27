import { defineConfig } from "vite";

// The service puts this file into the pages of agents, which cannot load anything. So it has to be one plain script.
export default defineConfig({
  build: {
    emptyOutDir: false,
    lib: { entry: "src/document.ts", formats: ["iife"], name: "hanabotti", fileName: () => "document.js" },
  },
});
