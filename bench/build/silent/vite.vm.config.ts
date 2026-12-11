import { defineConfig } from "vite";
import { silent } from "@ivlev-dev/silent-vite";

export default defineConfig({
  plugins: [silent({ mvvm: "allow" })],
  build: {
    outDir: "dist-vm",
    emptyOutDir: true,
  },
});
