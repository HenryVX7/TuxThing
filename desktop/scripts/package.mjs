import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { releaseEnv } from "./release-env.mjs";

const root = resolve(import.meta.dirname, "..", "..");
const desktop = join(root, "desktop");
const env = releaseEnv(root);

const run = (command, args) => {
  const { status, error } = spawnSync(command, args, { cwd: desktop, env, stdio: "inherit" });
  if (error) throw error;
  if (status !== 0) process.exit(status ?? 1);
};

const targetDir = join(root, "rust", "target", "package");
run("cargo", ["build", "--release", "--locked", "--manifest-path", join(root, "rust", "Cargo.toml"), "--target-dir", targetDir]);
const target = execFileSync("rustc", ["--print", "host-tuple"], { encoding: "utf8" }).trim();
const suffix = process.platform === "win32" ? ".exe" : "";
const binaries = join(desktop, "src-tauri", "binaries");
mkdirSync(binaries, { recursive: true });
copyFileSync(join(targetDir, "release", `tuxthing${suffix}`), join(binaries, `tuxthing-${target}${suffix}`));

const tauri = join(desktop, "node_modules", "@tauri-apps", "cli", "tauri.js");
run(process.execPath, [tauri, "build", "--config", "src-tauri/tauri.package.conf.json", ...process.argv.slice(2)]);
