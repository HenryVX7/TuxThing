import { homedir } from "node:os";
import { join, resolve } from "node:path";

export function releaseEnv(root, env = process.env) {
  const home = homedir();
  const remaps = [
    [home, "~"],
    [resolve(env.CARGO_HOME || join(home, ".cargo")), "/cargo"],
    [resolve(env.RUSTUP_HOME || join(home, ".rustup")), "/rustup"],
    [resolve(root), "/build"],
  ];
  const inherited =
    env.CARGO_ENCODED_RUSTFLAGS !== undefined
      ? env.CARGO_ENCODED_RUSTFLAGS.split("\x1f")
      : (env.RUSTFLAGS ?? "").trim().split(/\s+/);
  const flags = [
    ...inherited.filter(Boolean),
    ...remaps.map(([from, to]) => `--remap-path-prefix=${from}=${to}`),
  ];
  return { ...env, CARGO_ENCODED_RUSTFLAGS: flags.join("\x1f") };
}
