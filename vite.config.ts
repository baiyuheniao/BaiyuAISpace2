/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

const env = (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {};
const tauriDebug = !!env.TAURI_DEBUG;

export default defineConfig(() => ({
  plugins: [vue()],
  resolve: {
    alias: {
      "@": decodeURIComponent(new URL("./src", import.meta.url).pathname).replace(/^\/([A-Za-z]:)/, "$1"),
    },
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
    hmr: {
      protocol: "ws",
      host: "127.0.0.1",
      port: 1421,
    },
  },
  css: {
    preprocessorOptions: {
      scss: {
        additionalData: `@use "@/styles/variables.scss" as *;`,
      },
    },
  },
  envPrefix: ["VITE_", "TAURI_"],
  build: {
    // Let Terser target ES2020 directly instead of Vite's esbuild chunk transform.
    // On Windows, esbuild can fail deleting its temporary input for large chunks.
    target: "esnext",
    minify: !tauriDebug ? ("terser" as const) : false,
    terserOptions: {
      ecma: 2020 as const,
    },
    sourcemap: tauriDebug,
  },
}));
