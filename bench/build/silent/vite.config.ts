import { defineConfig } from "vite";
import { silent } from "@ivlev-dev/silent-vite";

export default defineConfig({
  plugins: [silent({ view: false, hydrate: false, mvvm: "allow" })],
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
});
