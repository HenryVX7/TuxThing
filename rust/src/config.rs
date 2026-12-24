use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{logs::one_line, model::AudioPrefs};

pub const APP_DIR_NAME: &str = "tuxthing";
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LONG_PRESS_MS: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum KnobTarget {
    Player,
    System,
}

impl KnobTarget {
    pub fn as_str(self) -> &'static str {
        match self {
            KnobTarget::Player => "player",
            KnobTarget::System => "system",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Knob {
    pub volume_step: u32,
    pub target: KnobTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Seek {
    pub step_s: u32,
    pub idle_s: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Idle {
    pub auto_clock_s: u32,
    pub dim_min: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Device {
    pub sleep_after_min: u32,
    pub wake_for_s: u32,
    pub auto_repair: bool,
    pub brightness: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarThing {
    pub dim_min: u32,
    pub sleep_after_min: u32,
    pub wake_for_s: u32,
    pub auto_repair: bool,
    pub brightness: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Mic {
    #[serde(rename = "match")]
    pub match_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Features {
    pub lyrics: Option<bool>,
    pub sports: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sports {
    pub teams: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Discord {
    pub enabled: bool,
    pub client_id: String,
    pub demo: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Values {
    pub knob: Knob,
    pub seek: Seek,
    pub idle: Idle,
    pub device: Device,
    pub mic: Mic,
    pub features: Features,
    pub sports: Sports,
    pub discord: Discord,
}

impl Default for Values {
    fn default() -> Self {
        Values {
            knob: Knob {
                volume_step: 2,
                target: KnobTarget::Player,
            },
            seek: Seek {
                step_s: 5,
                idle_s: 5,
            },
            idle: Idle {
                auto_clock_s: 30,
                dim_min: 10,
            },
            device: Device {
                sleep_after_min: 30,
                wake_for_s: 30,
                auto_repair: true,
                brightness: 0,
            },
            mic: Mic {
                match_name: String::new(),
            },
            features: Features {
                lyrics: None,
                sports: None,
            },
            sports: Sports {
                teams: String::new(),
            },
            discord: Discord {
                enabled: false,
                client_id: String::new(),
                demo: false,
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Spec {
    Int(u32, u32),
    Enum(&'static [&'static str]),
    Bool,
    Str(usize),
    Digits(usize),
}

enum Scalar {
    Int(u32),
    Bool(bool),
    Str(String),
}

struct Field {
    section: &'static str,
    key: &'static str,
    spec: Spec,
    note: &'static str,
}

const SECTIONS: [&str; 8] = [
    "knob", "seek", "idle", "device", "mic", "features", "sports", "discord",
];

const FIELDS: [Field; 17] = [
    Field {
        section: "knob",
        key: "volume_step",
        spec: Spec::Int(1, 10),
        note: "% per detent (1..10)",
    },
    Field {
        section: "knob",
        key: "target",
        spec: Spec::Enum(&["player", "system"]),
        note: "\"player\" (current player's stream, falls back to system) | \"system\"",
    },
    Field {
        section: "seek",
        key: "step_s",
        spec: Spec::Int(1, 30),
        note: "knob seek-mode step in seconds (1..30)",
    },
    Field {
        section: "seek",
        key: "idle_s",
        spec: Spec::Int(1, 60),
        note: "leave seek mode after this many idle seconds (1..60)",
    },
    Field {
        section: "idle",
        key: "auto_clock_s",
        spec: Spec::Int(0, 3600),
        note: "show the clock after this long paused (0 = never)",
    },
    Field {
        section: "idle",
        key: "dim_min",
        spec: Spec::Int(0, 240),
        note: "dim the screen after this many idle minutes (0 = never)",
    },
    Field {
        section: "device",
        key: "sleep_after_min",
        spec: Spec::Int(1, 1440),
        note: "PC unreachable -> backlight off after this many minutes",
    },
    Field {
        section: "device",
        key: "wake_for_s",
        spec: Spec::Int(5, 600),
        note: "touch/button wakes the sleeping screen for this many seconds",
    },
    Field {
        section: "device",
        key: "auto_repair",
        spec: Spec::Bool,
        note: "true = reinstall TuxThing when a set-up Car Thing is back on stock software",
    },
    Field {
        section: "device",
        key: "brightness",
        spec: Spec::Int(0, 100),
        note: "screen brightness in % (0 = automatic, from the ambient light sensor)",
    },
    Field {
        section: "mic",
        key: "match",
        spec: Spec::Str(200),
        note: "\"\" = system default input; else a substring of the mic's name",
    },
    Field {
        section: "features",
        key: "lyrics",
        spec: Spec::Bool,
        note: "false = lyrics page hidden, lrclib.net is never contacted",
    },
    Field {
        section: "features",
        key: "sports",
        spec: Spec::Bool,
        note: "false = sports page hidden, ESPN is never contacted",
    },
    Field {
        section: "sports",
        key: "teams",
        spec: Spec::Str(1000),
        note: "followed teams, most important first, like \"nfl/kc, nba/lal\" (30 at most)",
    },
    Field {
        section: "discord",
        key: "enabled",
        spec: Spec::Bool,
        note: "true = show who is speaking in your Discord call (local RPC only)",
    },
    Field {
        section: "discord",
        key: "client_id",
        spec: Spec::Digits(32),
        note: "\"\" or your Discord application's client id (digits)",
    },
    Field {
        section: "discord",
        key: "demo",
        spec: Spec::Bool,
        note: "true = fake call with fictional people instead of Discord (to try the page)",
    },
];

const IGNORED_KEYS: [(&str, &str); 1] = [("features", "stats")];

fn field(section: &str, key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.section == section && f.key == key)
}

fn coerce(spec: Spec, value: &Value) -> Result<Scalar, String> {
    match spec {
        Spec::Int(min, max) => {
            let number = match value {
                Value::Bool(_) => return Err("bool is not a number".into()),
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
            .ok_or_else(|| format!("not a number: {value}"))?;
            if !number.is_finite() {
                return Err("not finite".into());
            }
            let rounded = number
                .round_ties_even()
                .clamp(f64::from(min), f64::from(max));
            Ok(Scalar::Int(rounded as u32))
        }
        Spec::Enum(allowed) => {
            let chosen = value
                .as_str()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| allowed.contains(&s.as_str()));
            chosen
                .map(Scalar::Str)
                .ok_or_else(|| format!("must be one of {}", allowed.join(", ")))
        }
        Spec::Bool => match value {
            Value::Bool(b) => Ok(Scalar::Bool(*b)),
            Value::String(s) => match s.trim().to_lowercase().as_str() {
                "true" => Ok(Scalar::Bool(true)),
                "false" => Ok(Scalar::Bool(false)),
                _ => Err("must be true or false".into()),
            },
            Value::Number(n) => match n.as_i64() {
                Some(0) => Ok(Scalar::Bool(false)),
                Some(1) => Ok(Scalar::Bool(true)),
                _ => Err("must be true or false".into()),
            },
            _ => Err("must be true or false".into()),
        },
        Spec::Str(max) => value
            .as_str()
            .map(|s| Scalar::Str(s.trim().chars().take(max).collect()))
            .ok_or_else(|| "must be a string".into()),
        Spec::Digits(max) => {
            let text = match value {
                Value::Number(n) if n.is_u64() => n.to_string(),
                Value::String(s) => s.trim().to_owned(),
                _ => return Err("must be a string of digits".into()),
            };
            if !text.chars().all(|c| c.is_ascii_digit()) {
                return Err("must contain only digits".into());
            }
            if text.chars().count() > max {
                return Err(format!("must be at most {max} digits"));
            }
            Ok(Scalar::Str(text))
        }
    }
}

impl Values {
    pub fn car_thing(&self) -> CarThing {
        CarThing {
            dim_min: self.idle.dim_min,
            sleep_after_min: self.device.sleep_after_min,
            wake_for_s: self.device.wake_for_s,
            auto_repair: self.device.auto_repair,
            brightness: self.device.brightness,
        }
    }

    fn get(&self, section: &str, key: &str) -> Option<Scalar> {
        Some(match (section, key) {
            ("knob", "volume_step") => Scalar::Int(self.knob.volume_step),
            ("knob", "target") => Scalar::Str(self.knob.target.as_str().into()),
            ("seek", "step_s") => Scalar::Int(self.seek.step_s),
            ("seek", "idle_s") => Scalar::Int(self.seek.idle_s),
            ("idle", "auto_clock_s") => Scalar::Int(self.idle.auto_clock_s),
            ("idle", "dim_min") => Scalar::Int(self.idle.dim_min),
            ("device", "sleep_after_min") => Scalar::Int(self.device.sleep_after_min),
            ("device", "wake_for_s") => Scalar::Int(self.device.wake_for_s),
            ("device", "auto_repair") => Scalar::Bool(self.device.auto_repair),
            ("device", "brightness") => Scalar::Int(self.device.brightness),
            ("mic", "match") => Scalar::Str(self.mic.match_name.clone()),
            ("features", "lyrics") => Scalar::Bool(self.features.lyrics?),
            ("features", "sports") => Scalar::Bool(self.features.sports?),
            ("sports", "teams") => Scalar::Str(self.sports.teams.clone()),
            ("discord", "enabled") => Scalar::Bool(self.discord.enabled),
            ("discord", "client_id") => Scalar::Str(self.discord.client_id.clone()),
            ("discord", "demo") => Scalar::Bool(self.discord.demo),
            _ => unreachable!("no settings field {section}.{key}"),
        })
    }

    fn set(&mut self, section: &str, key: &str, value: Scalar) {
        match (section, key, value) {
            ("knob", "volume_step", Scalar::Int(v)) => self.knob.volume_step = v,
            ("knob", "target", Scalar::Str(v)) => {
                self.knob.target = if v == "system" {
                    KnobTarget::System
                } else {
                    KnobTarget::Player
                }
            }
            ("seek", "step_s", Scalar::Int(v)) => self.seek.step_s = v,
            ("seek", "idle_s", Scalar::Int(v)) => self.seek.idle_s = v,
            ("idle", "auto_clock_s", Scalar::Int(v)) => self.idle.auto_clock_s = v,
            ("idle", "dim_min", Scalar::Int(v)) => self.idle.dim_min = v,
            ("device", "sleep_after_min", Scalar::Int(v)) => self.device.sleep_after_min = v,
            ("device", "wake_for_s", Scalar::Int(v)) => self.device.wake_for_s = v,
            ("device", "auto_repair", Scalar::Bool(v)) => self.device.auto_repair = v,
            ("device", "brightness", Scalar::Int(v)) => self.device.brightness = v,
            ("mic", "match", Scalar::Str(v)) => self.mic.match_name = v,
            ("features", "lyrics", Scalar::Bool(v)) => self.features.lyrics = Some(v),
            ("features", "sports", Scalar::Bool(v)) => self.features.sports = Some(v),
            ("sports", "teams", Scalar::Str(v)) => self.sports.teams = v,
            ("discord", "enabled", Scalar::Bool(v)) => self.discord.enabled = v,
            ("discord", "client_id", Scalar::Str(v)) => self.discord.client_id = v,
            ("discord", "demo", Scalar::Bool(v)) => self.discord.demo = v,
            _ => unreachable!("type mismatch for settings field {section}.{key}"),
        }
    }

    pub fn merged(&self, data: &Value) -> (Values, Vec<String>) {
        let mut out = self.clone();
        let mut warnings = Vec::new();
        let tables = match data {
            Value::Object(tables) => tables,
            Value::Null => return (out, warnings),
            _ => {
                warnings.push("config must be a table/object".into());
                return (out, warnings);
            }
        };
        for (section, table) in tables {
            if !SECTIONS.contains(&section.as_str()) {
                warnings.push(format!("unknown section [{}]", one_line(section)));
                continue;
            }
            let Value::Object(table) = table else {
                warnings.push(format!("[{section}] must be a table"));
                continue;
            };
            for (key, value) in table {
                if IGNORED_KEYS.contains(&(section.as_str(), key.as_str())) {
                    continue;
                }
                let Some(field) = field(section, key) else {
                    warnings.push(format!("unknown key {section}.{}", one_line(key)));
                    continue;
                };
                match coerce(field.spec, value) {
                    Ok(scalar) => out.set(field.section, field.key, scalar),
                    Err(e) => warnings.push(format!("{section}.{key}: {e}")),
                }
            }
        }
        (out, warnings)
    }

    pub fn to_toml(&self) -> String {
        let mut lines = vec![
            "# TuxThing settings. Edited by the settings page (http://127.0.0.1:8780/settings)"
                .to_owned(),
            "# and safe to edit by hand; changes apply within a few seconds.".to_owned(),
        ];
        for section in SECTIONS {
            lines.push(String::new());
            lines.push(format!("[{section}]"));
            for field in FIELDS.iter().filter(|f| f.section == section) {
                let (value, unset) = match self.get(field.section, field.key) {
                    Some(value) => (value, ""),
                    None => (Scalar::Bool(false), "# "),
                };
                let entry = format!("{unset}{} = {}", field.key, toml_scalar(&value));
                lines.push(format!("{entry:<24} # {}", field.note));
            }
        }
        lines.join("\n") + "\n"
    }

    pub fn lyrics_enabled(&self) -> bool {
        self.features.lyrics == Some(true)
    }

    pub fn audio_prefs(&self) -> AudioPrefs {
        AudioPrefs {
            system_only: self.knob.target == KnobTarget::System,
            mic_match: self.mic.match_name.clone(),
        }
    }

    pub fn lyrics_chosen(&self) -> bool {
        self.features.lyrics.is_some()
    }

    pub fn pages(&self) -> Vec<&'static str> {
        let mut pages = vec!["nowplaying"];
        if self.lyrics_enabled() {
            pages.push("lyrics");
        }
        pages
    }

    pub fn client_config(&self) -> Value {
        json!({
            "volumeStep": self.knob.volume_step,
            "seekStepMs": u64::from(self.seek.step_s) * 1000,
            "longPressMs": LONG_PRESS_MS,
            "autoClockMs": u64::from(self.idle.auto_clock_s) * 1000,
            "dimMs": u64::from(self.idle.dim_min) * 60_000,
            "seekIdleMs": u64::from(self.seek.idle_s) * 1000,
            "pages": self.pages(),
        })
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn toml_scalar(value: &Scalar) -> String {
    match value {
        Scalar::Int(v) => v.to_string(),
        Scalar::Bool(v) => v.to_string(),
        Scalar::Str(v) => toml_string(v),
    }
}

fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' || c == '\u{7f}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub changed: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Settings {
    values: Values,
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
    missing: bool,
    load_warnings: Vec<String>,
}

impl Settings {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Settings {
            path: Some(path.into()),
            ..Settings::default()
        }
    }

    pub fn load(path: impl Into<PathBuf>) -> Result<Self> {
        let mut settings = Settings::new(path);
        settings.reload()?;
        Ok(settings)
    }

    pub fn values(&self) -> &Values {
        &self.values
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load_warnings(&self) -> &[String] {
        &self.load_warnings
    }

    pub fn reload(&mut self) -> Result<bool> {
        let Some(path) = self.path.clone() else {
            return Ok(self.replace(Values::default(), Vec::new()));
        };
        self.mtime = modified(&path);
        let file = read(&path)?.unwrap_or_default();
        Ok(self.replace(file.values, file.warnings))
    }

    pub fn reload_if_changed(&mut self) -> Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        let mtime = modified(path);
        let vanished = mtime.is_none() && self.mtime.is_some();
        let first_miss = vanished && !self.missing;
        self.missing = vanished;
        if mtime == self.mtime || first_miss {
            return Ok(false);
        }
        self.reload()
    }

    fn replace(&mut self, values: Values, warnings: Vec<String>) -> bool {
        let changed = values != self.values;
        self.values = values;
        self.load_warnings = warnings;
        changed
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_atomic(path, &self.values.to_toml())
    }

    pub fn ensure_file(&mut self) -> Result<bool> {
        let Some(path) = &self.path else {
            return Ok(false);
        };
        if fs::symlink_metadata(path).is_ok() {
            return Ok(false);
        }
        self.save()?;
        self.mtime = self.path.as_deref().and_then(modified);
        Ok(true)
    }

    pub fn apply_patch(&mut self, patch: Value) -> Result<Changed> {
        let previous = self.values.clone();
        let mut current = previous.clone();
        let mut on_disk = None;
        let read_at = self.path.as_deref().and_then(modified);
        if let Some(path) = &self.path {
            match read(path) {
                Ok(Some(file)) => {
                    for warning in file.warnings {
                        log::warn!("Settings: {warning}");
                    }
                    on_disk = file.exact.then(|| file.values.clone());
                    current = file.values;
                }
                Ok(None) => {}
                Err(e) => {
                    let copy = keep_copy(path)?;
                    log::warn!(
                        "Settings unreadable, keeping your version as {}: {e:#}",
                        copy.display()
                    );
                }
            }
        }
        let (values, warnings) = current.merged(&patch);
        self.values = values;
        if on_disk.as_ref() == Some(&self.values) {
            self.mtime = read_at;
        } else {
            if let Err(e) = self.save() {
                self.values = previous;
                return Err(e);
            }
            self.mtime = self.path.as_deref().and_then(modified);
        }
        Ok(Changed {
            changed: self.values != previous,
            warnings,
        })
    }

    pub fn pages(&self) -> Vec<&'static str> {
        self.values.pages()
    }

    pub fn client_config(&self) -> Value {
        self.values.client_config()
    }

    pub fn to_json(&self) -> Value {
        self.values.to_json()
    }
}

#[derive(Default)]
struct OnDisk {
    values: Values,
    warnings: Vec<String>,
    exact: bool,
}

fn says_only(raw: &Value, values: &Value) -> bool {
    match (raw, values) {
        (Value::Object(raw), Value::Object(values)) => raw.iter().all(|(key, value)| {
            values
                .get(key)
                .is_some_and(|expected| says_only(value, expected))
        }),
        _ => raw == values,
    }
}

fn read(path: &Path) -> Result<Option<OnDisk>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let table: toml::Table = toml::from_str(&String::from_utf8_lossy(&bytes))
        .with_context(|| format!("cannot parse {}", path.display()))?;
    let raw = serde_json::to_value(table)
        .with_context(|| format!("cannot convert {}", path.display()))?;
    let (values, warnings) = Values::default().merged(&raw);
    Ok(Some(OnDisk {
        exact: says_only(&raw, &values.to_json()),
        values,
        warnings,
    }))
}

pub(crate) fn keep_copy(path: &Path) -> Result<PathBuf> {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(".bak");
    let copy = path.with_file_name(name);
    fs::copy(path, &copy).with_context(|| format!("cannot keep a copy of {}", path.display()))?;
    Ok(copy)
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    create_private_dir(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let tmp = temp_path(path);
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("cannot remove {}", tmp.display()));
        }
        _ => {}
    }
    let written = create_private_file(&tmp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot save {}", path.display()));
    }
    sync_dir(dir);
    Ok(())
}

#[cfg(unix)]
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
pub(crate) fn create_private_file(path: &Path) -> std::io::Result<File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    let _ = File::open(dir).and_then(|d| d.sync_all());
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

fn non_empty_env(var: Option<OsString>) -> Option<PathBuf> {
    var.filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn resolve_config_dir(
    env: impl Fn(&str) -> Option<OsString>,
    home: PathBuf,
    windows: bool,
) -> PathBuf {
    if let Some(dir) = non_empty_env(env("TUXTHING_CONFIG_DIR")) {
        return dir;
    }
    let base = if windows {
        non_empty_env(env("APPDATA")).unwrap_or_else(|| home.join("AppData").join("Roaming"))
    } else {
        non_empty_env(env("XDG_CONFIG_HOME")).unwrap_or_else(|| home.join(".config"))
    };
    base.join(APP_DIR_NAME)
}

#[cfg(test)]
pub fn refuse_in_tests(what: &str) {
    panic!("a test reached the user's {what}; give it a scratch path or a fake instead");
}

#[cfg(not(test))]
pub fn refuse_in_tests(_: &str) {}

pub fn config_dir() -> PathBuf {
    refuse_in_tests("config directory");
    resolve_config_dir(
        |name| std::env::var_os(name),
        dirs::home_dir().unwrap_or_default(),
        cfg!(windows),
    )
}

pub fn config_path() -> PathBuf {
    config_dir().join(CONFIG_FILE_NAME)
}

fn resolve_state_dir(
    env: impl Fn(&str) -> Option<OsString>,
    home: PathBuf,
    windows: bool,
) -> PathBuf {
    let base = if windows {
        non_empty_env(env("LOCALAPPDATA")).unwrap_or_else(|| home.join("AppData").join("Local"))
    } else {
        non_empty_env(env("XDG_STATE_HOME")).unwrap_or_else(|| home.join(".local").join("state"))
    };
    base.join(APP_DIR_NAME)
}

pub fn state_dir() -> PathBuf {
    refuse_in_tests("state directory");
    resolve_state_dir(
        |name| std::env::var_os(name),
        dirs::home_dir().unwrap_or_default(),
        cfg!(windows),
    )
}

pub fn write_private(path: &Path, text: &str) -> Result<()> {
    write_atomic(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "tuxthing-config-{name}-{}-{:?}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn validate(data: Value) -> (Values, Vec<String>) {
        Values::default().merged(&data)
    }

    fn parse(text: &str) -> Value {
        serde_json::to_value(toml::from_str::<toml::Table>(text).unwrap()).unwrap()
    }

    #[test]
    fn defaults_match_python_except_lyrics_off() {
        assert_eq!(
            Values::default().to_json(),
            json!({
                "knob": {"volume_step": 2, "target": "player"},
                "seek": {"step_s": 5, "idle_s": 5},
                "idle": {"auto_clock_s": 30, "dim_min": 10},
                "device": {"sleep_after_min": 30, "wake_for_s": 30, "auto_repair": true, "brightness": 0},
                "mic": {"match": ""},
                "features": {"lyrics": null, "sports": null},
                "sports": {"teams": ""},
                "discord": {"enabled": false, "client_id": "", "demo": false},
            })
        );
        assert!(!Values::default().lyrics_chosen());
        assert!(!Values::default().lyrics_enabled());
    }

    #[test]
    fn discord_settings_validation() {
        let (cfg, warnings) =
            validate(json!({"discord": {"enabled": "true", "client_id": " 1234567890123456789 "}}));
        assert_eq!(
            cfg.discord,
            Discord {
                enabled: true,
                client_id: "1234567890123456789".into(),
                demo: false
            }
        );
        assert!(warnings.is_empty());
        let (cfg, warnings) = validate(json!({"discord": {"client_id": 1234}}));
        assert_eq!(cfg.discord.client_id, "1234");
        assert!(warnings.is_empty());
        let base = validate(json!({"discord": {"client_id": "42"}})).0;
        for bad in [
            json!("12a4"),
            json!("-1"),
            json!("1 2"),
            json!("١٢٣"),
            json!("1".repeat(33)),
            json!(true),
            json!(1.5),
            json!(["1"]),
            json!(-5),
        ] {
            let (cfg, warnings) = base.merged(&json!({"discord": {"client_id": bad}}));
            assert_eq!(cfg.discord.client_id, "42", "{bad}");
            assert_eq!(warnings.len(), 1, "{bad}");
            assert!(warnings[0].starts_with("discord.client_id"), "{bad}");
        }
        let (cfg, warnings) = base.merged(&json!({"discord": {"client_id": ""}}));
        assert_eq!(cfg.discord.client_id, "");
        assert!(warnings.is_empty());
        let (cfg, warnings) = validate(json!({"discord": {"client_id": "1".repeat(32)}}));
        assert_eq!(cfg.discord.client_id, "1".repeat(32));
        assert!(warnings.is_empty());
    }

    #[test]
    fn discord_never_a_page_and_roundtrips() {
        let scratch = Scratch::new("discord");
        let mut s = Settings::default();
        s.apply_patch(json!({"discord": {"enabled": true, "client_id": "77"}}))
            .unwrap();
        assert!(!s.pages().contains(&"discord"));
        assert!(
            !s.client_config()["pages"]
                .as_array()
                .unwrap()
                .contains(&json!("discord"))
        );
        let mut s = Settings {
            path: Some(scratch.join("config.toml")),
            ..s
        };
        s.save().unwrap();
        let text = fs::read_to_string(scratch.join("config.toml")).unwrap();
        assert!(text.contains("[discord]") && text.contains("client_id = \"77\""));
        assert_eq!(
            parse(&text)["discord"],
            json!({"enabled": true, "client_id": "77", "demo": false})
        );
        assert!(!s.reload().unwrap());
    }

    #[test]
    fn validate_clamps_and_coerces() {
        let (cfg, warnings) = validate(json!({
            "knob": {"volume_step": 50, "target": "SYSTEM"},
            "seek": {"step_s": "7", "idle_s": 0},
            "idle": {"auto_clock_s": -5, "dim_min": 2.6},
            "mic": {"match": "  Yeti  "},
            "features": {"lyrics": "true"},
        }));
        assert_eq!(
            cfg.knob,
            Knob {
                volume_step: 10,
                target: KnobTarget::System
            }
        );
        assert_eq!(
            cfg.seek,
            Seek {
                step_s: 7,
                idle_s: 1
            }
        );
        assert_eq!(
            cfg.idle,
            Idle {
                auto_clock_s: 0,
                dim_min: 3
            }
        );
        assert_eq!(cfg.mic.match_name, "Yeti");
        assert_eq!(cfg.features.lyrics, Some(true));
        assert!(warnings.is_empty());
    }

    #[test]
    fn ints_round_half_to_even_like_python() {
        let step = |v: Value| validate(json!({"seek": {"step_s": v}})).0.seek.step_s;
        assert_eq!(step(json!(2.5)), 2);
        assert_eq!(step(json!(3.5)), 4);
        assert_eq!(step(json!(" 1e1 ")), 10);
        assert_eq!(step(json!(1e300)), 30);
        assert_eq!(step(json!("inf")), 5);
        assert_eq!(step(json!("nan")), 5);
    }

    #[test]
    fn bools_accept_zero_and_one_only() {
        let lyrics = |v: Value| validate(json!({"features": {"lyrics": v}}));
        assert_eq!(lyrics(json!(1)).0.features.lyrics, Some(true));
        assert!(
            !validate(json!({"device": {"auto_repair": 0}}))
                .0
                .device
                .auto_repair
        );
        assert_eq!(lyrics(json!(2)).0.features.lyrics, None);
        assert_eq!(lyrics(json!(2)).1.len(), 1);
        assert_eq!(lyrics(json!(1.0)).1.len(), 1);
        assert_eq!(lyrics(json!(" TRUE ")).0.features.lyrics, Some(true));
    }

    #[test]
    fn mic_match_truncated_to_200_chars() {
        let (cfg, _) = validate(json!({"mic": {"match": "ü".repeat(250)}}));
        assert_eq!(cfg.mic.match_name.chars().count(), 200);
    }

    #[test]
    fn validate_rejects_bad_types_keeps_base_and_drops_unknown() {
        let mut base = Values::default();
        base.knob.volume_step = 4;
        base.features.lyrics = Some(true);
        let (cfg, warnings) = base.merged(&json!({
            "knob": {"volume_step": "lots", "target": "speaker", "extra": 1},
            "seek": "nope",
            "bogus": {"x": 1},
            "features": {"lyrics": []},
            "mic": {"match": 5},
        }));
        assert_eq!(
            cfg.knob,
            Knob {
                volume_step: 4,
                target: KnobTarget::Player
            }
        );
        assert_eq!(cfg.features.lyrics, Some(true));
        assert_eq!(cfg.mic.match_name, "");
        assert!(cfg.to_json()["knob"].get("extra").is_none());
        assert!(cfg.to_json().get("bogus").is_none());
        assert_eq!(warnings.len(), 7);
        let step = |v: Value| {
            validate(json!({"knob": {"volume_step": v}}))
                .0
                .knob
                .volume_step
        };
        assert_eq!(step(json!(true)), 2);
        assert_eq!(step(Value::Null), 2);
        assert_eq!(validate(json!("garbage")).0, Values::default());
        assert_eq!(validate(json!("garbage")).1.len(), 1);
        assert!(validate(Value::Null).1.is_empty());
    }

    #[test]
    fn partial_merge_keeps_other_values() {
        let base = validate(json!({"knob": {"volume_step": 5}})).0;
        let (cfg, _) = base.merged(&json!({"features": {"lyrics": true}}));
        assert_eq!(cfg.knob.volume_step, 5);
        assert!(cfg.lyrics_enabled());
    }

    #[test]
    fn round_trip_and_toml_escaping() {
        let scratch = Scratch::new("roundtrip");
        let path = scratch.join("config.toml");
        let mut s = Settings::load(&path).unwrap();
        assert_eq!(s.values(), &Values::default());
        assert!(!path.exists());
        let odd = "odd \"name\" \\ ünï\tcode\u{1b}\u{7f}";
        let changed = s
            .apply_patch(json!({"mic": {"match": odd}, "knob": {"volume_step": 3}}))
            .unwrap();
        assert!(changed.changed && changed.warnings.is_empty());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(parse(&text)["mic"]["match"], json!(odd));
        let s2 = Settings::load(&path).unwrap();
        assert_eq!(s2.values(), s.values());
        let mut unchosen = Values::default().to_json();
        unchosen["features"] = json!({});
        assert_eq!(parse(&Values::default().to_toml()), unchosen);
        let mut chosen = Values::default();
        chosen.features.lyrics = Some(false);
        chosen.features.sports = Some(true);
        chosen.sports.teams = "nfl/kc, nba/lal".into();
        assert_eq!(parse(&chosen.to_toml()), chosen.to_json());
    }

    #[test]
    fn written_file_layout_matches_python() {
        let text = Values::default().to_toml();
        assert!(text.starts_with(
            "# TuxThing settings. Edited by the settings page (http://127.0.0.1:8780/settings)\n\
             # and safe to edit by hand; changes apply within a few seconds.\n\n[knob]\n\
             volume_step = 2          # % per detent (1..10)\n"
        ));
        assert!(text.contains(
            "\n[features]\n# lyrics = false         # false = lyrics page hidden, lrclib.net is never contacted\n"
        ));
        assert!(text.ends_with("(to try the page)\n"));
    }

    #[test]
    fn legacy_stats_setting_is_ignored_and_removed_on_save() {
        let scratch = Scratch::new("stats");
        let path = scratch.join("config.toml");
        fs::write(&path, "[features]\nlyrics = false\nstats = true\n").unwrap();
        let mut s = Settings::load(&path).unwrap();
        assert_eq!(s.pages(), vec!["nowplaying"]);
        assert!(s.load_warnings().is_empty());
        s.apply_patch(json!({"knob": {"volume_step": 4}})).unwrap();
        assert_eq!(
            parse(&fs::read_to_string(&path).unwrap())["features"],
            json!({"lyrics": false})
        );
    }

    #[test]
    fn unknown_keys_warn_and_are_dropped_on_save() {
        let scratch = Scratch::new("unknown");
        let path = scratch.join("config.toml");
        fs::write(
            &path,
            "top = 1\n[knob]\nvolume_step = 6\nwheel = 2\n[extra]\na = 1\n",
        )
        .unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.values().knob.volume_step, 6);
        assert_eq!(s.load_warnings().len(), 3);
        s.save().unwrap();
        let saved = parse(&fs::read_to_string(&path).unwrap());
        assert!(saved.get("extra").is_none() && saved.get("top").is_none());
        assert!(saved["knob"].get("wheel").is_none());
    }

    #[test]
    fn explicit_lyrics_value_is_kept_and_missing_means_off() {
        let scratch = Scratch::new("lyrics");
        let path = scratch.join("config.toml");
        fs::write(&path, "[features]\nlyrics = true\n").unwrap();
        assert_eq!(
            Settings::load(&path).unwrap().pages(),
            vec!["nowplaying", "lyrics"]
        );
        fs::write(&path, "[knob]\nvolume_step = 6\n").unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(
            s.values().knob,
            Knob {
                volume_step: 6,
                target: KnobTarget::Player
            }
        );
        assert!(!s.values().lyrics_enabled());
        assert!(!s.values().lyrics_chosen());
        fs::write(&path, "[features]\nlyrics = false\n").unwrap();
        let mut s = Settings::load(&path).unwrap();
        assert!(s.values().lyrics_chosen() && !s.values().lyrics_enabled());
        s.apply_patch(json!({"knob": {"volume_step": 3}})).unwrap();
        assert_eq!(
            parse(&fs::read_to_string(&path).unwrap())["features"],
            json!({"lyrics": false})
        );
    }

    #[test]
    fn unchosen_lyrics_stays_unchosen_until_patched() {
        let scratch = Scratch::new("consent");
        let path = scratch.join("config.toml");
        let mut s = Settings::new(&path);
        s.ensure_file().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(parse(&text)["features"].get("lyrics").is_none());
        let mut s2 = Settings::load(&path).unwrap();
        assert!(!s2.values().lyrics_chosen());
        s2.apply_patch(json!({"knob": {"volume_step": 3}})).unwrap();
        assert!(!Settings::load(&path).unwrap().values().lyrics_chosen());
        s.reload().unwrap();
        s.apply_patch(json!({"features": {"lyrics": false}}))
            .unwrap();
        let s3 = Settings::load(&path).unwrap();
        assert!(s3.values().lyrics_chosen() && !s3.values().lyrics_enabled());
        assert_eq!(s3.pages(), vec!["nowplaying"]);
    }

    #[test]
    fn sports_stays_unchosen_until_patched_and_is_never_a_page() {
        let scratch = Scratch::new("sports");
        let path = scratch.join("config.toml");
        let mut s = Settings::new(&path);
        s.ensure_file().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(
            "\n# sports = false         # false = sports page hidden, ESPN is never contacted\n"
        ));
        assert!(text.contains("\n[sports]\nteams = \"\""));
        let mut s = Settings::load(&path).unwrap();
        s.apply_patch(json!({"knob": {"volume_step": 3}})).unwrap();
        assert_eq!(
            Settings::load(&path).unwrap().values().features.sports,
            None
        );
        for on in [false, true] {
            s.apply_patch(json!({"features": {"sports": on}})).unwrap();
            let loaded = Settings::load(&path).unwrap();
            assert_eq!(loaded.values().features.sports, Some(on));
            assert_eq!(loaded.pages(), vec!["nowplaying"]);
        }
        assert_eq!(s.values().features.lyrics, None);
    }

    #[test]
    fn followed_teams_are_kept_as_written_without_warnings() {
        let scratch = Scratch::new("teams");
        let path = scratch.join("config.toml");
        let mut s = Settings::new(&path);
        let most = vec!["wnba/abcdef"; 30].join(", ");
        for teams in ["nfl/kc, nba/lal", "nfl/kc,junk, epl/ars ,NFL/KC", &most, ""] {
            let saved = s.apply_patch(json!({"sports": {"teams": teams}})).unwrap();
            assert!(saved.changed && saved.warnings.is_empty(), "{teams}");
            assert_eq!(s.to_json()["sports"], json!({"teams": teams}));
            let loaded = Settings::load(&path).unwrap();
            assert_eq!(loaded.values().sports.teams, teams);
            assert!(loaded.load_warnings().is_empty());
        }
        let wrong = s.apply_patch(json!({"sports": {"teams": ["nfl/kc"]}}));
        assert_eq!(wrong.unwrap().warnings, ["sports.teams: must be a string"]);
    }

    #[test]
    fn unknown_names_with_line_breaks_stay_on_one_line() {
        let (_, warnings) = validate(json!({
            "sports": {"tea\nms": ""},
            "spo\r\nrts\u{1b}[2J\u{2028}é": {},
        }));
        assert_eq!(
            warnings,
            [
                r"unknown section [spo\r\nrts\u{1b}[2J\u{2028}é]",
                r"unknown key sports.tea\nms",
            ]
        );
    }

    #[test]
    fn broken_file_is_an_error_and_reload_keeps_current() {
        let scratch = Scratch::new("broken");
        let path = scratch.join("config.toml");
        fs::write(&path, "[knob]\nvolume_step = 6\n").unwrap();
        let mut s = Settings::load(&path).unwrap();
        fs::write(&path, "[knob\nbroken").unwrap();
        assert!(s.reload().is_err());
        assert_eq!(s.values().knob.volume_step, 6);
        assert!(Settings::load(&path).is_err());
    }

    #[test]
    fn invalid_utf8_is_replaced_not_fatal() {
        let scratch = Scratch::new("utf8");
        let path = scratch.join("config.toml");
        fs::write(&path, b"[mic]\nmatch = \"a\xffb\"\n").unwrap();
        let s = Settings::load(&path).unwrap();
        assert_eq!(s.values().mic.match_name, "a\u{fffd}b");
    }

    #[test]
    fn hand_edit_detected_by_mtime() {
        let scratch = Scratch::new("mtime");
        let path = scratch.join("config.toml");
        let mut s = Settings::load(&path).unwrap();
        assert!(!s.reload_if_changed().unwrap());
        fs::write(&path, "[knob]\nvolume_step = 9\n").unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000))
            .unwrap();
        assert!(s.reload_if_changed().unwrap());
        assert_eq!(s.values().knob.volume_step, 9);
        assert!(!s.reload_if_changed().unwrap());
        let changed = s.apply_patch(json!({"knob": {"volume_step": 9}})).unwrap();
        assert!(!changed.changed);
        assert!(!s.reload_if_changed().unwrap());
    }

    fn dated(path: &Path, text: &str, seconds: u64) {
        fs::write(path, text).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn saving_keeps_a_hand_edit_that_was_not_read_yet() {
        let scratch = Scratch::new("unread");
        let path = scratch.join("config.toml");
        dated(&path, "[knob]\nvolume_step = 4\n", 1_000);
        let mut s = Settings::load(&path).unwrap();
        dated(&path, "[knob]\nvolume_step = 9\n", 2_000);
        let saved = s.apply_patch(json!({"seek": {"step_s": 7}})).unwrap();
        assert!(saved.changed && saved.warnings.is_empty());
        let file = parse(&fs::read_to_string(&path).unwrap());
        assert_eq!(
            (&file["knob"]["volume_step"], &file["seek"]["step_s"]),
            (&json!(9), &json!(7))
        );
        dated(
            &path,
            "[knob]\nvolume_step = 3\n[seek]\nstep_s = 7\n",
            3_000,
        );
        let saved = s.apply_patch(json!({"seek": {"step_s": 7}})).unwrap();
        assert!(saved.changed);
        assert_eq!(s.values().knob.volume_step, 3);
    }

    #[test]
    fn saving_over_a_broken_file_keeps_a_copy() {
        let scratch = Scratch::new("broken-save");
        let path = scratch.join("config.toml");
        let backup = scratch.join("config.toml.bak");
        dated(&path, "[knob]\nvolume_step = 6\n", 1_000);
        let mut s = Settings::load(&path).unwrap();
        for (seen, broken) in [(false, "[knob\nmine = 1"), (true, "[knob\nmine = 2")] {
            dated(&path, broken, 2_000);
            if seen {
                assert!(s.reload_if_changed().is_err());
            }
            s.apply_patch(json!({"seek": {"step_s": 8}})).unwrap();
            assert_eq!(fs::read_to_string(&backup).unwrap(), broken);
            let file = parse(&fs::read_to_string(&path).unwrap());
            assert_eq!(file["knob"]["volume_step"], json!(6));
            assert_eq!(file["seek"]["step_s"], json!(8));
        }
        fs::remove_file(&backup).unwrap();
        fs::create_dir(&backup).unwrap();
        fs::write(&path, "[knob\nmine = 3").unwrap();
        assert!(s.apply_patch(json!({"seek": {"step_s": 9}})).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[knob\nmine = 3");
        assert_eq!(s.values().seek.step_s, 8);
    }

    #[test]
    fn a_save_that_changes_nothing_leaves_the_file_alone() {
        let scratch = Scratch::new("same");
        let path = scratch.join("config.toml");
        let mine = "# mine\n[knob]\nvolume_step = 6\n";
        dated(&path, mine, 1_000);
        let written = modified(&path);
        let mut s = Settings::load(&path).unwrap();
        for patch in [json!({"knob": {"volume_step": 6}}), json!({})] {
            assert!(!s.apply_patch(patch).unwrap().changed);
            assert_eq!(fs::read_to_string(&path).unwrap(), mine);
            assert_eq!(modified(&path), written);
        }
        dated(&path, "# mine\n[knob]\nvolume_step = 7\n", 2_000);
        let saved = s.apply_patch(json!({"knob": {"volume_step": 7}}));
        assert!(saved.unwrap().changed);
        assert_eq!(s.values().knob.volume_step, 7);
        assert!(fs::read_to_string(&path).unwrap().starts_with("# mine"));
        assert!(!s.reload_if_changed().unwrap());
        dated(&path, "[knob]\nvolume_step = 8\n", 3_000);
        assert!(s.reload_if_changed().unwrap());
    }

    #[test]
    fn a_save_replaces_what_the_file_says_wrongly() {
        let scratch = Scratch::new("wrong");
        let path = scratch.join("config.toml");
        for (wrong, step) in [
            ("[knob]\nvolume_step = \"lots\"\n", 2),
            ("[knob]\nvolume_step = 50\n", 10),
            ("[knob]\nvolume_step = 4\nwheel = 1\n", 4),
            ("knob = 1\n", 2),
        ] {
            dated(&path, wrong, 1_000);
            let mut s = Settings::load(&path).unwrap();
            assert_eq!(s.values().knob.volume_step, step, "{wrong}");
            let saved = s.apply_patch(json!({"knob": {"volume_step": step}}));
            assert!(!saved.unwrap().changed);
            let text = fs::read_to_string(&path).unwrap();
            assert_eq!(text, s.values().to_toml(), "{wrong}");
            assert!(Settings::load(&path).unwrap().load_warnings().is_empty());
            assert!(!s.reload_if_changed().unwrap());
        }
    }

    #[test]
    fn a_briefly_missing_file_keeps_the_settings() {
        let scratch = Scratch::new("missing");
        let path = scratch.join("config.toml");
        dated(&path, "[knob]\nvolume_step = 6\n", 1_000);
        let mut s = Settings::load(&path).unwrap();
        for seconds in [2_000, 3_000] {
            fs::remove_file(&path).unwrap();
            assert!(!s.reload_if_changed().unwrap());
            assert_eq!(s.values().knob.volume_step, 6);
            dated(&path, "[knob]\nvolume_step = 6\n", seconds);
            assert!(!s.reload_if_changed().unwrap());
        }
        fs::remove_file(&path).unwrap();
        s.apply_patch(json!({"seek": {"step_s": 8}})).unwrap();
        let file = parse(&fs::read_to_string(&path).unwrap());
        assert_eq!(file["knob"]["volume_step"], json!(6));
        fs::remove_file(&path).unwrap();
        assert!(!s.reload_if_changed().unwrap());
        assert!(s.reload_if_changed().unwrap());
        assert_eq!(s.values(), &Values::default());
        assert!(!s.reload_if_changed().unwrap());
    }

    #[test]
    fn failed_save_rolls_back() {
        let scratch = Scratch::new("rollback");
        let blocker = scratch.join("file");
        fs::write(&blocker, "").unwrap();
        let mut s = Settings::new(blocker.join("config.toml"));
        assert!(s.apply_patch(json!({"knob": {"volume_step": 7}})).is_err());
        assert_eq!(s.values().knob.volume_step, 2);
    }

    #[test]
    fn client_config_and_pages() {
        let mut s = Settings::default();
        s.apply_patch(json!({
            "seek": {"step_s": 10, "idle_s": 3},
            "idle": {"auto_clock_s": 0, "dim_min": 2},
            "knob": {"volume_step": 5},
            "features": {"lyrics": false},
        }))
        .unwrap();
        assert_eq!(
            s.client_config(),
            json!({
                "volumeStep": 5, "seekStepMs": 10000, "longPressMs": 600, "autoClockMs": 0,
                "dimMs": 120000, "seekIdleMs": 3000, "pages": ["nowplaying"],
            })
        );
        s.apply_patch(json!({"features": {"lyrics": true}}))
            .unwrap();
        assert_eq!(s.pages(), vec!["nowplaying", "lyrics"]);
        assert_eq!(s.client_config()["pages"], json!(["nowplaying", "lyrics"]));
    }

    #[test]
    fn first_start_writes_defaults_privately() {
        let scratch = Scratch::new("first");
        let path = scratch.join("a").join("b").join("config.toml");
        let mut s = Settings::new(&path);
        assert!(s.ensure_file().unwrap());
        let saved = parse(&fs::read_to_string(&path).unwrap());
        assert_eq!(saved["mic"]["match"], json!(""));
        assert!(saved["features"].get("lyrics").is_none());
        assert!(!temp_path(&path).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            assert_eq!(mode(&scratch.join("a")), 0o700);
        }
    }

    #[test]
    fn first_start_never_touches_existing_file() {
        let scratch = Scratch::new("existing");
        let path = scratch.join("config.toml");
        fs::write(&path, "[knob]\nvolume_step = 4\n").unwrap();
        assert!(!Settings::new(&path).ensure_file().unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[knob]\nvolume_step = 4\n"
        );
    }

    #[test]
    fn save_replaces_stale_temp_and_tightens_mode() {
        let scratch = Scratch::new("stale");
        let path = scratch.join("config.toml");
        fs::write(temp_path(&path), "junk").unwrap();
        fs::write(&path, "[knob]\nvolume_step = 4\n").unwrap();
        let s = Settings::load(&path).unwrap();
        s.save().unwrap();
        assert!(!temp_path(&path).exists());
        assert_eq!(Settings::load(&path).unwrap().values().knob.volume_step, 4);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn in_memory_settings_never_write() {
        let mut s = Settings::default();
        assert!(s.path().is_none());
        assert!(!s.ensure_file().unwrap());
        s.save().unwrap();
        assert!(!s.reload_if_changed().unwrap());
    }

    #[test]
    fn config_dir_rules() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| OsString::from(v))
            }
        };
        let home = PathBuf::from("/home/u");
        assert_eq!(
            resolve_config_dir(env(&[]), home.clone(), false),
            PathBuf::from("/home/u/.config/tuxthing")
        );
        assert_eq!(
            resolve_config_dir(env(&[("XDG_CONFIG_HOME", "/x")]), home.clone(), false),
            PathBuf::from("/x/tuxthing")
        );
        assert_eq!(
            resolve_config_dir(env(&[("XDG_CONFIG_HOME", "")]), home.clone(), false),
            PathBuf::from("/home/u/.config/tuxthing")
        );
        assert_eq!(
            resolve_config_dir(
                env(&[("XDG_CONFIG_HOME", "/x"), ("TUXTHING_CONFIG_DIR", "/t")]),
                home.clone(),
                false
            ),
            PathBuf::from("/t")
        );
        assert_eq!(
            resolve_config_dir(env(&[("APPDATA", "/appdata")]), home.clone(), true),
            PathBuf::from("/appdata/tuxthing")
        );
        assert_eq!(
            resolve_config_dir(env(&[("XDG_CONFIG_HOME", "/x")]), home.clone(), true),
            home.join("AppData").join("Roaming").join("tuxthing")
        );
        assert_eq!(
            resolve_config_dir(env(&[("TUXTHING_CONFIG_DIR", "/t")]), home, true),
            PathBuf::from("/t")
        );
    }

    #[test]
    #[should_panic(expected = "a test reached the user's state directory")]
    fn tests_never_resolve_the_real_state_dir() {
        state_dir();
    }

    #[test]
    #[should_panic(expected = "a test reached the user's config directory")]
    fn tests_never_resolve_the_real_config_dir() {
        config_path();
    }

    #[test]
    fn state_dir_rules() {
        let home = PathBuf::from("/home/u");
        let none = |_: &str| None;
        assert_eq!(
            resolve_state_dir(none, home.clone(), false),
            PathBuf::from("/home/u/.local/state/tuxthing")
        );
        assert_eq!(
            resolve_state_dir(
                |name: &str| (name == "XDG_STATE_HOME").then(|| OsString::from("/s")),
                home.clone(),
                false
            ),
            PathBuf::from("/s/tuxthing")
        );
        assert_eq!(
            resolve_state_dir(
                |name: &str| (name == "LOCALAPPDATA").then(|| OsString::from("/l")),
                home.clone(),
                true
            ),
            PathBuf::from("/l/tuxthing")
        );
        assert_eq!(
            resolve_state_dir(none, home.clone(), true),
            home.join("AppData").join("Local").join("tuxthing")
        );
    }
}
