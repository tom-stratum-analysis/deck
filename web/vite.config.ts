/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

// Dev server: same-origin app + API/WS proxied to a local deck binary.
// In production the Rust binary serves dist/ itself (same origin, no proxy).
export default defineConfig({
  plugins: [react(), tailwindcss()],
  build: {
    rollupOptions: {
      output: {
        // C11: livekit-client is a large WebRTC dependency imported
        // DYNAMICALLY only by the huddle modal (HuddleModal.tsx awaits
        // import("livekit-client") on join). Pin it to its own chunk so
        // the main bundle never grows by its weight.
        manualChunks: {
          livekit: ["livekit-client"],
        },
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      "/auth": "http://127.0.0.1:8080",
      "/channels": "http://127.0.0.1:8080",
      "/me": "http://127.0.0.1:8080",
      "/users": "http://127.0.0.1:8080",
      "/admin": "http://127.0.0.1:8080",
      "/files": "http://127.0.0.1:8080",
      "/ws": { target: "ws://127.0.0.1:8080", ws: true },
    },
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts"],
  },
});
