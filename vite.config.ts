import { build, defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import path from "path";

const clientDir = path.resolve(__dirname, "./src/client");
const outDir = path.resolve(__dirname, "./build/client");

const buildServiceWorker = (): Plugin => {
  let mode = "production";
  return {
    name: "build-service-worker",
    apply: "build",
    configResolved(config) {
      mode = config.mode;
    },
    async writeBundle() {
      await build({
        configFile: false,
        mode,
        root: clientDir,
        publicDir: false,
        resolve: {
          alias: {
            client: clientDir,
          },
        },
        build: {
          outDir,
          emptyOutDir: false,
          rollupOptions: {
            input: path.resolve(clientDir, "sw.ts"),
            output: {
              format: "iife",
              entryFileNames: "sw.js",
              inlineDynamicImports: true,
            },
          },
        },
      });
    },
  };
};

export default defineConfig({
  plugins: [react(), buildServiceWorker()],
  resolve: {
    alias: {
      client: clientDir,
    },
  },
  root: "src/client",
  build: {
    outDir,
    emptyOutDir: true,
    rollupOptions: {
      input: {
        main: "src/client/index.html",
      },
    },
  },
  server: {
    port: 3000,
    proxy: {
      "/api": {
        target: "http://localhost:3005",
        changeOrigin: true,
        // Skip the proxy for /api-anything (e.g. the /api-key-detail SPA
        // route, #391) — let Vite serve the SPA shell instead. Only true
        // /api or /api/... requests should reach the backend.
        bypass: (req) => {
          const url = req.url ?? "";
          if (url === "/api" || url.startsWith("/api/") || url.startsWith("/api?"))
            return undefined; // proxy as usual
          return req.url; // fall through to Vite's static / SPA handling
        },
      },
    },
  },
});
