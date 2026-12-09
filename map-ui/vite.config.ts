import { defineConfig } from "vite";

// The build is embedded in the `lemma` binary, which serves exactly
// `index.html` and `map.js`, so everything goes into one script.
export default defineConfig({
  build: {
    // One script holding PixiJS: served locally, never split.
    chunkSizeWarningLimit: 4096,
    outDir: "../crates/lemma-cli/assets/map",
    emptyOutDir: true,
    assetsInlineLimit: Number.MAX_SAFE_INTEGER,
    modulePreload: false,
    rolldownOptions: {
      output: {
        entryFileNames: "map.js",
        codeSplitting: false,
      },
    },
  },
  server: {
    // `bun run dev` against a running `lemma map`.
    proxy: { "/api": "http://127.0.0.1:7700" },
  },
});
