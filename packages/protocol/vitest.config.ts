import { defineConfig } from "vitest/config";
import { silent } from "@ivlev-dev/silent-vite";

export default defineConfig({
  plugins: [silent({ hmr: false, include: /tests[\\/].*\.test\.ts$/, mvvm: "allow" })],
  test: {
    environment: "node",
    include: ["tests/**/*.test.ts"],
  },
});
