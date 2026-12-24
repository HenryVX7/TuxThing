export const SERIAL = "8550TESTA1B2";

export function refused(message, more = {}) {
  return { endpoint: null, message, unsupported: false, offline: false, ...more };
}

export const OFFLINE = refused("The service is not running.", { offline: true });

function merge(config, patch) {
  for (const [section, fields] of Object.entries(patch)) Object.assign(config[section], fields);
}

const LEAGUES = {
  nfl: [["buf", "Buffalo Bills"], ["kc", "Kansas City Chiefs"], ["ne", "New England Patriots"]],
  nba: [["bos", "Boston Celtics"], ["lal", "Los Angeles Lakers"]],
};

export function teamList(league, teams = LEAGUES[league] ?? []) {
  return { league, teams: teams.map(([abbr, name]) => ({ key: `${league}/${abbr}`, abbr: abbr.toUpperCase(), name })) };
}

export class Backend {
  calls = [];
  on = {};
  down = false;
  prompt = null;
  job = null;
  setup = { flow: null, dismissed: true };
  saves = Promise.resolve();
  failed = [];
  help = { start: "systemctl --user enable --now tuxthing", restarts: false, logs: ["journalctl --user -u tuxthing"] };
  controls = { switchable: false, stored: false, unit: true };
  status = {
    version: "1.0.0",
    mode: "native",
    control: true,
    device: true,
    player: { name: "Spotify", title: "Song", artist: "Band", status: "Playing" },
    volume: { name: "Spotify", target: "player", level: 40, muted: false },
    mic: { name: "Desk mic", present: true, muted: false },
    audioAvailable: true,
    mediaAvailable: true,
    macros: true,
    enrolled: [SERIAL],
    forwarding: [SERIAL],
    installing: [],
    working: [],
  };
  config = {
    knob: { volume_step: 5, target: "player" },
    seek: { step_s: 5, idle_s: 5 },
    idle: { auto_clock_s: 300, dim_min: 10 },
    mic: { match: "" },
    features: { lyrics: true, sports: false },
    sports: { teams: "" },
    discord: { enabled: false, client_id: "", demo: false },
    device: { sleep_after_min: 30, wake_for_s: 30, auto_repair: true, brightness: 50 },
  };
  discord = { state: "off", inCall: false, error: null };
  macros = { slots: { 1: { label: "One", command: "true" }, 3: { label: "Three", command: "date" } }, shell: "sh", path: "macros.toml" };
  devices = { devices: [{ serial: SERIAL, enrolled: true, forwarding: true }], enrolled: [SERIAL], other: [] };

  constructor(changes = {}) {
    Object.assign(this, changes);
  }

  sent(op) {
    return this.calls.filter((call) => call.op === op).map((call) => call.args);
  }

  async answer(command, args) {
    if (command !== "admin_call") {
      this.calls.push({ op: command, args });
      if (command === "last_failed_save") {
        await this.saves;
        return structuredClone(this.failed.at(-1) ?? null);
      }
      if (command === "failed_save_shown") {
        await this.saves;
        const at = this.failed.findIndex(({ turn }) => turn.page === args.turn.page && turn.number === args.turn.number);
        this.failed.splice(0, at + 1);
        return null;
      }
      if (command === "keep_setup") this.setup.flow = structuredClone(args.flow);
      if (command === "skip_setup") this.setup.dismissed = true;
      if (command === "leave_setup") this.setup = { flow: null, dismissed: true };
      if (this.on[command]) return structuredClone(await this.on[command](args));
      return structuredClone(await this.desktop(command, args));
    }
    const { op } = args;
    this.calls.push({ op, args: args.args });
    if (op === "device.install" || op === "device.uninstall") return this.runJob(op, args.args);
    if (op === "config.set") {
      const reply = this.saves.then(() => this.save(args.args, args.turn));
      this.saves = reply.then(() => {}, () => {});
      return structuredClone(await reply);
    }
    if (op === "config.get") await this.saves;
    return structuredClone(await this.service(op, args.args));
  }

  async save(patch, turn) {
    const keys = Object.entries(patch).flatMap(([section, fields]) => Object.keys(fields).map((key) => `${section}.${key}`));
    try {
      const reply = await this.service("config.set", patch);
      if (reply.warnings.length) this.failed.push({ turn, keys, message: reply.warnings.join(" ") });
      else this.failed = this.failed.filter((failed) => !failed.keys.every((key) => keys.includes(key)));
      return reply;
    } catch (error) {
      this.failed.push({ turn, keys, message: error.message });
      throw error;
    }
  }

  async runJob(op, args) {
    const job = { action: op.slice("device.".length), serial: args.serial, started: Date.now(), reply: null };
    this.job = job;
    try {
      const value = await this.service(op, args);
      job.reply = { ok: true, value, message: null, unsupported: false };
      return value;
    } catch (error) {
      job.reply = { ok: false, value: null, message: error.message, unsupported: false };
      throw error;
    }
  }

  desktop(command, args) {
    switch (command) {
      case "read_status":
        if (this.down) throw OFFLINE;
        return { endpoint: "/run/user/1000/tuxthing/admin.sock", status: this.status };
      case "read_controls":
        return this.controls;
      case "service_help":
        return this.help;
      case "read_setup":
        return this.setup;
      case "take_device_prompt": {
        const { prompt } = this;
        this.prompt = null;
        return prompt;
      }
      case "take_device_job": {
        const { job } = this;
        if (args?.setup && (job?.action !== "install" || job.serial !== args.setup)) return null;
        if (job?.reply) this.job = null;
        return job;
      }
      case "desktop_checks":
        return [];
      default:
        return null;
    }
  }

  service(op, args) {
    if (this.down) throw OFFLINE;
    if (this.on[op]) return this.on[op](args);
    switch (op) {
      case "config.get":
        return this.config;
      case "config.set":
        merge(this.config, args);
        return { changed: true, warnings: [], config: this.config };
      case "mics":
        return [{ name: "mic0", description: "Desk mic", isDefault: true, muted: false }];
      case "discord.status":
        return this.discord;
      case "discord.disconnect":
        return this.discord;
      case "sports.teams":
        if (this.config.features.sports !== true) throw refused("Service error: Sports is off");
        return teamList(args.league);
      case "macros.get":
        return this.macros;
      case "macros.set":
        Object.assign(this.macros.slots, args);
        return this.macros;
      case "macros.test":
        return { phase: "started" };
      case "device.list":
        return this.devices;
      case "device.info":
        return { serial: SERIAL, firmware: "8.9.2", usid: SERIAL, btMac: "AA:BB:CC:00:11:22", slot: "_a", brightness: { percent: 50, raw: 128, max: 255, auto: false } };
      case "device.install":
      case "device.uninstall":
        return { serial: args.serial, warnings: [] };
      case "device.enroll":
      case "device.forget":
      case "device.reboot":
      case "device.poweroff":
        return { serial: args.serial };
      case "logs":
        return { lines: [], truncated: false };
      case "doctor":
        return { checks: [] };
      default:
        throw refused(`Unknown operation ${op}`, { unsupported: true });
    }
  }
}

export function held() {
  let release;
  let refuse;
  const reply = new Promise((done, failed) => {
    release = done;
    refuse = failed;
  });
  reply.catch(() => {});
  return { reply, release, refuse };
}
