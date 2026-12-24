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
  working: string[];
};

type Snapshot = { endpoint: string; status: Status };
type Failure = { endpoint: string | null; message: string; unsupported?: boolean; offline?: boolean };

export type Help = { start: string | null; restarts: boolean; logs: string[] };

export type Config = {
  knob: { volume_step: number; target: "player" | "system" };
  seek: { step_s: number; idle_s: number };
  idle: { auto_clock_s: number; dim_min: number };
  mic: { match: string };
  features: { lyrics: boolean | null; sports?: boolean | null };
  sports?: { teams: string };
  discord: { enabled: boolean; client_id: string; demo: boolean };
  device: { sleep_after_min: number; wake_for_s: number; auto_repair: boolean; brightness?: number };
};

export type Patch = { [Section in keyof Config]?: Partial<Config[Section]> };

export type Saved = { changed: boolean; warnings: string[]; config: Config };

export type Input = { name: string; description: string; isDefault: boolean; muted: boolean };

export type Discord = { state: string; inCall: boolean; error: string | null; };

export type Team = { key: string; abbr: string; name: string };

export type Teams = { league: string; teams: Team[] };

export type Slot = { label: string; command: string };

export type Macros = { slots: Record<string, Slot>; shell: "sh" | "powershell"; path: string; error?: string; warnings?: string[] };

export type MacroRun = { phase: "started" } | { phase: "failed"; code: number };

export type Devices = {
  devices: { serial: string; enrolled: boolean; forwarding: boolean }[];
  enrolled: string[];
  other: { serial: string; state: string }[];
};

export type Installed = { serial: string; warnings: string[] };

export type Job = {
  action: "install" | "uninstall";
  serial: string;
  started: number;
  reply: { ok: true; value: Installed } | { ok: false; message: string } | null;
};

export type Step = "start" | "firmware" | "flash" | "plug" | "install" | "done";

export type Flow = {
  step: Step;
  flashing: boolean;
  serial: string | null;
  refused: string | null;
  known: string[] | null;
  used: string[];
  prior: "found" | "asked" | null;
};

export type Brightness = { percent: number; raw: number; max: number; auto: boolean; dimmed?: boolean };

export type DeviceInfo = {
  serial: string;
  firmware: string | null;
  usid: string | null;
  btMac: string | null;
  slot: string | null;
  brightness: Brightness;
};

export type Power = "reboot" | "poweroff";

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
  let out = text.replace(/-S-1-\d+(-\d+)+/gi, "").replace(/\b[0-9a-f]{2}(?::[0-9a-f]{2}){5}\b/gi, (mac) => masked(mac));
  for (const serial of serials) if (serial.length > 4) out = out.replaceAll(serial, masked(serial));
  return out;
}

export async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const focused = document.activeElement;
    const area = document.createElement("textarea");
    area.value = text;
    area.readOnly = true;
    area.className = "visually-hidden";
    document.body.append(area);
    area.select();
    const copied = document.execCommand("copy");
    area.remove();
    if (focused instanceof HTMLElement) focused.focus();
    return copied;
  }
}

export async function takeDevicePrompt(): Promise<Power | null> {
  try {
    return await invoke<Power | null>("take_device_prompt");
  } catch {
    return null;
  }
}

export async function takeDeviceJob(setup: string | null = null): Promise<Job | null> {
  try {
    return await invoke<Job | null>("take_device_job", { setup });
  } catch {
    return null;
  }
}

export async function serviceHelp(): Promise<Help | null> {
  try {
    return await invoke<Help | null>("service_help");
  } catch {
    return null;
  }
}

export const PAGES = {
  firmware: "https://thingify.tools/firmware/P3QZbZIDWnp5m_azQFQqP/Sn_vBLpPfJjic6DZtCj6k",
  terbium: "https://terbium.app",
};

export async function openPage(page: keyof typeof PAGES): Promise<string | null> {
  try {
    await invoke("open_page", { page });
    return null;
  } catch (error) {
    return isFailure(error) ? error.message : UNREACHABLE;
  }
}

export async function readSetup(): Promise<{ flow: Flow | null; dismissed: boolean }> {
  try {
    return await invoke<{ flow: Flow | null; dismissed: boolean }>("read_setup");
  } catch {
    return { flow: null, dismissed: true };
  }
}

export async function keepSetup(flow: Flow | null) {
  try {
    await (flow ? invoke("keep_setup", { flow }) : invoke("leave_setup"));
  } catch {
    return;
  }
}

export async function neverOffer() {
  try {
    await invoke("skip_setup");
  } catch {
    return;
  }
}

export function elapsed(started: number, now: number) {
  const seconds = Math.max(0, Math.floor((now - started) / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

export async function desktopChecks(): Promise<Check[]> {
  try {
    return await invoke<Check[]>("desktop_checks");
  } catch {
    return [];
  }
}

const page = `${Date.now()}-${Math.random()}`;

type Turn = { page: string; number: number };

export type FailedSave = { turn: Turn; message: string };

export async function lastFailedSave(): Promise<FailedSave | null> {
  try {
    return await invoke<FailedSave | null>("last_failed_save");
  } catch {
    return null;
  }
}

export async function failedSaveShown(turn: Turn) {
  try {
    await invoke("failed_save_shown", { turn });
  } catch {
    return;
  }
}

export function saveTurn(number: number): Turn {
  return { page, number };
}

async function call<T>(op: string, args?: object, turn?: Turn): Promise<Reply<T>> {
  try {
    return { ok: true, value: await invoke<T>("admin_call", { op, args, turn }) };
  } catch (error) {
    if (isFailure(error)) return { ok: false, unsupported: !!error.unsupported, message: error.message };
    return { ok: false, unsupported: false, message: UNREACHABLE };
  }
}

export const admin = {
  config: () => call<Config>("config.get"),
  save: (patch: Patch, turn: Turn) => call<Saved>("config.set", patch, turn),
  mics: () => call<Input[]>("mics"),
  discord: () => call<Discord>("discord.status"),
  connect: () => call<Discord>("discord.connect"),
  disconnect: () => call<Discord>("discord.disconnect"),
  teams: (league: string) => call<Teams>("sports.teams", { league }),
  macros: () => call<Macros>("macros.get"),
  saveMacro: (slot: number, value: Slot) => call<Macros>("macros.set", { [slot]: value }),
  testMacro: (slot: number, expected: string) => call<MacroRun>("macros.test", { slot, expected }),
  devices: () => call<Devices>("device.list"),
  forget: (serial: string) => call<unknown>("device.forget", { serial }),
  install: (serial: string) => call<Installed>("device.install", { serial, part: "loader" }),
  uninstall: (serial: string) => call<Installed>("device.uninstall", { serial }),
  deviceInfo: (serial: string) => call<DeviceInfo>("device.info", { serial }),
  reboot: (serial: string) => call<{ serial: string }>("device.reboot", { serial }),
  poweroff: (serial: string) => call<{ serial: string }>("device.poweroff", { serial }),
  logs: (n: number) => call<Logs>("logs", { n }),
  doctor: async (): Promise<Reply<Check[]>> => {
    const reply = await call<{ checks: Check[] }>("doctor");
    return reply.ok ? { ok: true, value: reply.value.checks } : reply;
  },
};
