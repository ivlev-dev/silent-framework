import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const args = process.argv.slice(2);
const skipBuild = args.includes("--no-build");
const passthrough = args.filter((arg) => arg !== "--no-build");
const targetDir = process.env.CARGO_TARGET_DIR ?? join(root, "target");
const binaryName = process.platform === "win32" ? "bench_ssr.exe" : "bench_ssr";
const binary = join(targetDir, "release", "examples", binaryName);

if (!skipBuild) {
  const build = spawnSync(
    "cargo",
    [
      "build",
      "--release",
      "-p",
      "silent-ssr",
      "--features",
      "tsx",
      "--example",
      "bench_ssr",
    ],
    { cwd: root, stdio: "inherit" },
  );
  if (build.status !== 0) {
    process.exit(build.status ?? 1);
  }
}

if (!existsSync(binary)) {
  console.error(`release binary not found: ${binary}`);
  process.exit(1);
}

const run = spawnSync(binary, passthrough, { cwd: root, stdio: "inherit" });
if (run.error) {
  console.error(run.error.message);
  process.exit(1);
}
process.exit(run.status ?? 1);
