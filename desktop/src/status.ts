import { invoke } from "@tauri-apps/api/core";

type Status = {
  version: string;
  mode: "native" | "demo";
  control: boolean;
  device: boolean;
  player: { name: string; title: string; artist: string; status: string } | null;
  volume: { name: string; target: string; level: number; muted: boolean };
  mic: { name: string; present: boolean; muted: boolean };
  audioAvailable: boolean;
  mediaAvailable: boolean;
  macros: boolean;
  enrolled: string[];
  forwarding: string[];
};

type Snapshot = { endpoint: string; status: Status };
type Failure = { endpoint: string | null; message: string; unsupported?: boolean };

export type Config = {
  knob: { volume_step: number; target: "player" | "system" };
  seek: { step_s: number; idle_s: number };
  idle: { auto_clock_s: number; dim_min: number };
  mic: { match: string };
  features: { lyrics: boolean | null };
  discord: { enabled: boolean; client_id: string; demo: boolean };
  device: { sleep_after_min: number; wake_for_s: number; auto_repair: boolean };
};

export type Patch = { [Section in keyof Config]?: Partial<Config[Section]> };

export type Saved = { changed: boolean; warnings: string[]; config: Config };

export type Input = { name: string; description: string; isDefault: boolean; muted: boolean };

export type Discord = { state: string; inCall: boolean; error: string | null };

export type Slot = { label: string; command: string };

export type Macros = { slots: Record<string, Slot>; shell: "sh" | "powershell"; path: string };

export type MacroRun = { phase: "started" } | { phase: "failed"; code: number };

export type Devices = {
  devices: { serial: string; enrolled: boolean; forwarding: boolean }[];
  enrolled: string[];
  other: { serial: string; state: string }[];
};

export type Installed = { serial: string; warnings: string[] };

export type Logs = { lines: string[]; truncated: boolean };

export type Check = { name: string; ok: boolean; detail: string; fix: string | null };

export type Controls = { switchable: boolean; stored: boolean; unit: boolean };

export type Reply<T> =
  | { ok: true; value: T }
  | { ok: false; unsupported: boolean; message: string };

const UNREACHABLE = "Desktop bridge unreachable. Reopen TuxThing.";

function isFailure(error: unknown): error is Failure {
  return !!error && typeof error === "object" && "message" in error;
}

export async function readStatus(): Promise<Snapshot | Failure> {
  try {
    return await invoke<Snapshot>("read_status");
  } catch (error) {
    if (isFailure(error) && "endpoint" in error) return error;
    return { endpoint: null, message: UNREACHABLE };
  }
}

export async function readControls(): Promise<Controls | null> {
  try {
    return await invoke<Controls>("read_controls");
  } catch {
    return null;
  }
}

export async function setControls(allow: boolean): Promise<Snapshot | Failure> {
  try {
    return await invoke<Snapshot>("set_controls", { allow });
  } catch (error) {
    if (isFailure(error)) return error;
    return { endpoint: null, message: UNREACHABLE };
  }
}

export function withoutSid(text: string) {
  return text.replace(/-S-1-[\d-]+$/i, "");
}

export function masked(serial: string) {
  return serial.length > 4 ? `…${serial.slice(-4)}` : serial;
}

export function redact(text: string, serials: Iterable<string>) {
  let out = text.replace(/-S-1-\d+(-\d+)+/gi, "");
  for (const serial of serials) if (serial.length > 4) out = out.replaceAll(serial, masked(serial));
  return out;
}

export async function desktopChecks(): Promise<Check[]> {
  try {
    return await invoke<Check[]>("desktop_checks");
  } catch {
    return [];
  }
}

async function call<T>(op: string, args?: object): Promise<Reply<T>> {
  try {
    return { ok: true, value: await invoke<T>("admin_call", { op, args }) };
  } catch (error) {
    if (isFailure(error)) return { ok: false, unsupported: !!error.unsupported, message: error.message };
    return { ok: false, unsupported: false, message: UNREACHABLE };
  }
}

export const admin = {
  config: () => call<Config>("config.get"),
  save: (patch: Patch) => call<Saved>("config.set", patch),
  mics: () => call<Input[]>("mics"),
  discord: () => call<Discord>("discord.status"),
  connect: () => call<Discord>("discord.connect"),
  disconnect: () => call<Discord>("discord.disconnect"),
  macros: () => call<Macros>("macros.get"),
  saveMacro: (slot: number, value: Slot) => call<Macros>("macros.set", { [slot]: value }),
  testMacro: (slot: number, expected: string) => call<MacroRun>("macros.test", { slot, expected }),
  devices: () => call<Devices>("device.list"),
  enroll: (serial: string) => call<unknown>("device.enroll", { serial }),
  forget: (serial: string) => call<unknown>("device.forget", { serial }),
  install: (serial: string) => call<Installed>("device.install", { serial, part: "loader" }),
  uninstall: (serial: string) => call<Installed>("device.uninstall", { serial }),
  logs: (n: number) => call<Logs>("logs", { n }),
  doctor: async (): Promise<Reply<Check[]>> => {
    const reply = await call<{ checks: Check[] }>("doctor");
    return reply.ok ? { ok: true, value: reply.value.checks } : reply;
  },
};
