import { execFileSync, spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { releaseEnv } from "./release-env.mjs";

const root = resolve(import.meta.dirname, "..", "..");
const desktop = join(root, "desktop");
const env = releaseEnv(root);
const tauri = join(desktop, "node_modules", "@tauri-apps", "cli", "tauri.js");
const packageConfig = ["--config", "src-tauri/tauri.package.conf.json"];
const crossTarget = "x86_64-pc-windows-msvc";

const run = (command, args) => {
  const { status, error } = spawnSync(command, args, { cwd: desktop, env, stdio: "inherit" });
  if (error) throw error;
  if (status !== 0) process.exit(status ?? 1);
};

const buildService = (cargo, target, options, releaseDir) => {
  const targetDir = join(root, "rust", "target", "package");
  run(cargo, ["build", "--release", "--locked", ...options, "--manifest-path", join(root, "rust", "Cargo.toml"), "--target-dir", targetDir]);
  const binaries = join(desktop, "src-tauri", "binaries");
  mkdirSync(binaries, { recursive: true });
  copyFileSync(join(targetDir, releaseDir, "tuxthing.exe"), join(binaries, `tuxthing-${target}.exe`));
};

const packageOnWindows = (options) => {
  const target = execFileSync("rustc", ["--print", "host-tuple"], { encoding: "utf8" }).trim();
  buildService("cargo", target, [], "release");
  run(process.execPath, [tauri, "build", ...packageConfig, ...options]);
};

const crossBuild = (options) => {
  env.CARGO_ENCODED_RUSTFLAGS += "\x1f-Clink-arg=/ignore:4099";
  buildService("cargo-xwin", crossTarget, ["--target", crossTarget], join(crossTarget, "release"));
  run(process.execPath, [tauri, "build", "--no-bundle", ...packageConfig, "--runner", "cargo-xwin", "--target", crossTarget, ...options]);
};

const crossBundle = (options) => {
  const signCommand = { cmd: join(desktop, "scripts", "sign-windows.sh"), args: ["%1"] };
  const signing = JSON.stringify({ bundle: { windows: { signCommand } } });
  run(process.execPath, [tauri, "bundle", ...packageConfig, "--config", signing, "--target", crossTarget, ...options]);
};

const [step, ...rest] = process.argv.slice(2);
if (process.platform === "win32") packageOnWindows(process.argv.slice(2));
else if (step === "build") crossBuild(rest);
else if (step === "bundle") crossBundle(rest);
else {
  console.error("Outside Windows: npm run package -- build, then npm run package -- bundle [--no-sign] (ci/windows-build.sh, ci/windows-installer.sh)");
  process.exit(2);
}
