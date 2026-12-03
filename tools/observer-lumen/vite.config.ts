import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [tailwindcss(), react()],
  build: {
    target: "esnext",
    outDir: "dist",
    sourcemap: false,
  },
  server: {
    port: 7391,
    proxy: {
      "/v1": "http://127.0.0.1:9908",
      "/api": "http://127.0.0.1:7390",
    },
  },
});
