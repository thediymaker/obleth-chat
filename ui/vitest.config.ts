import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

// jsdom gives components a DOM; Vite resolves the `@/*` alias from tsconfig.
export default defineConfig({
  plugins: [react()],
  resolve: { tsconfigPaths: true },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./vitest.setup.ts"],
    include: ["{app,lib,components,hooks}/**/*.{test,spec}.{ts,tsx}"],
    // A file's first test also pays for loading what it renders, which on a machine
    // running every file at once can pass the default 5 seconds.
    testTimeout: 20_000,
  },
});
