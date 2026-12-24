use std::{fmt, fs, path::PathBuf, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use tokio::sync::watch;
use tuxthing::config;

use super::{
    DEVICE_PORT,
    adb::{Adb, COMMAND_TIMEOUT, Listing},
    key::{Secret, fingerprint},
    store::{InstallLock, Mount, Pending, Phase, Store},
};

const LOADER_HTML: &str = include_str!("../../../device/loader/index.html");
const SLEEPD_SCRIPT: &str = include_str!("../../../device/sleepd/tuxthing-sleepd.sh");
const SLEEPD_CONF: &str = include_str!("../../../device/sleepd/tuxthing-sleepd.conf");

const SPOTIFY_APP: &str = "/usr/share/qt-superbird-app";
const WEBAPP: &str = "/usr/share/qt-superbird-app/webapp";
const STAGE: &str = "/usr/share/qt-superbird-app/tuxthing-stage";
const BACKUP: &str = "/usr/share/qt-superbird-app/tuxthing-backup";
pub const SLEEPD_NAME: &str = "tuxthing-sleepd";
pub(super) const SLEEPD_REMOTE: &str = "/etc/tuxthing-sleepd.sh";
const SUPERVISOR_DIR: &str = "/etc/supervisor.d";
const SLEEPD_CONF_REMOTE: &str = "/etc/supervisor.d/tuxthing-sleepd.conf";
const SUPERVISORD_CONF: &str = "/etc/supervisord.conf";
const PROC_MOUNTS: &str = "/proc/mounts";
pub(super) const PROC_CMDLINE: &str = "/proc/cmdline";
const SLOT_MARK: &str = "slot=";
const OTHER_FIRMWARE: &str = "firmware=other";
pub(super) const BACKLIGHT_DIR: &str = "/sys/class/backlight/aml-bl";
pub(super) const BACKLIGHT_PROGRAM: &str = "backlight";
pub(super) const BACKLIGHT_DIM: u32 = 243;
const SLEEPD_LOGS: [&str; 2] = [
    "/var/log/tuxthing-sleepd.log",
    "/var/log/tuxthing-sleepd.log.1",
];
const LEGACY_FILES: [&str; 4] = [
    "/etc/ctp-sleepd.sh",
    "/etc/supervisor.d/ctp-sleepd.conf",
    "/var/log/ctp-sleepd.log",
    "/var/log/ctp-sleepd.log.1",
];
const LEGACY_STATE: [&str; 2] = ["/tmp/ctp-sleepd.input", "/tmp/ctp-sleepd.dark"];
const SLEEPD_STATE: [&str; 2] = ["/tmp/tuxthing-sleepd.input", "/tmp/tuxthing-sleepd.dark"];
pub const STOCK_DAEMONS: [&str; 3] = ["superbird", "swupdate", "bluetoothd"];
const PROTECTED_PROGRAMS: [&str; 5] = [
    "backlight",
    "chromium",
    "earlyoom",
    SLEEPD_NAME,
    "ctp-sleepd",
];
const LOADER_MARK: &str = "tuxthing loader";
const LOADER_KEY: &str = "var KEY = '';";
const LOADER_KEY_ID: &str = "<meta name=\"tuxthing-key\" content=\"\">";
const SLEEPD_BUILD: &str = "SLEEPD_BUILD=''";
const SUPERVISOR_TIMEOUT: Duration = Duration::from_secs(30);
const READ_WRITE: &str = "mount -o remount,rw /";
const READ_ONLY: &str = "mount -o remount,ro /";
const REMOUNT_RETRIES: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

const LOCK_POLL: Duration = Duration::from_millis(250);
const LOCK_WAIT: Duration = Duration::from_secs(180);

pub const SLEEP_AFTER_S: u32 = 1800;
pub const DIM_AFTER_S: u32 = 600;
pub const WAKE_FOR_S: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timings {
    pub sleep_after_s: u32,
    pub dim_after_s: u32,
    pub wake_for_s: u32,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            sleep_after_s: SLEEP_AFTER_S,
            dim_after_s: DIM_AFTER_S,
            wake_for_s: WAKE_FOR_S,
        }
    }
}

impl Timings {
    pub fn from_settings(device: &config::CarThing) -> Self {
        Self {
            sleep_after_s: device.sleep_after_min.saturating_mul(60),
            dim_after_s: device.dim_min.saturating_mul(60),
            wake_for_s: device.wake_for_s.max(1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Loader(Timings),
    Sleepd(Timings),
    Uninstall,
}

impl Kind {
    fn files(self, secret: Option<&Secret>) -> Result<Vec<(&'static str, String)>> {
        let sleepd = |timings| -> Result<_> {
            Ok([
                ("tuxthing-sleepd.sh", render_sleepd(timings)?),
                ("tuxthing-sleepd.conf", lf(SLEEPD_CONF)),
            ])
        };
        Ok(match self {
            Kind::Loader(timings) => {
                let secret = secret.context("a loader install needs a device key")?;
                let mut files = vec![("webapp/index.html", render_loader(secret)?)];
                files.extend(sleepd(timings)?);
                files
            }
            Kind::Sleepd(timings) => sleepd(timings)?.into(),
            Kind::Uninstall => Vec::new(),
        })
    }

    fn webapp(self) -> bool {
        matches!(self, Kind::Loader(_))
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Loader(_) => "loader",
            Kind::Sleepd(_) => "sleep daemon",
            Kind::Uninstall => "uninstall",
        }
    }
}

fn lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn set_default(text: &str, prefix: &str, suffix: &str, value: u32) -> Result<String> {
    let mut found = 0;
    let rendered: String = text
        .split_inclusive('\n')
        .map(|line| {
            let body = line.trim_start();
            let indent = &line[..line.len() - body.len()];
            if let Some(rest) = body.strip_prefix(prefix) {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                if digits > 0 && rest[digits..].starts_with(suffix) {
                    found += 1;
                    return format!("{indent}{prefix}{value}{}", &rest[digits..]);
                }
            }
            line.to_owned()
        })
        .collect();
    ensure!(found == 1, "expected one {prefix:?} default, found {found}");
    Ok(rendered)
}

fn replace_once(text: &str, from: &str, to: &str) -> Result<String> {
    let found = text.matches(from).count();
    ensure!(found == 1, "expected one {from:?}, found {found}");
    Ok(text.replacen(from, to, 1))
}

fn key_id_tag(id: &str) -> String {
    format!("<meta name=\"tuxthing-key\" content=\"{id}\">")
}

pub fn render_loader(secret: &Secret) -> Result<String> {
    let html = set_default(&lf(LOADER_HTML), "var PORT = ", ";", u32::from(DEVICE_PORT))?;
    let html = replace_once(&html, LOADER_KEY, &format!("var KEY = '{}';", secret.hex()))?;
    replace_once(&html, LOADER_KEY_ID, &key_id_tag(&secret.id()))
}

fn sleepd_build() -> String {
    let source = lf(SLEEPD_SCRIPT) + &lf(SLEEPD_CONF);
    format!("SLEEPD_BUILD='{}'", fingerprint(source.as_bytes()))
}

pub(super) fn sleepd_build_line() -> String {
    quote(&format!("^{}$", sleepd_build()))
}

pub fn render_sleepd(timings: Timings) -> Result<String> {
    let mut script = replace_once(&lf(SLEEPD_SCRIPT), SLEEPD_BUILD, &sleepd_build())?;
    for (name, value) in [
        ("TUXTHING_PORT", u32::from(DEVICE_PORT)),
        ("SLEEP_AFTER", timings.sleep_after_s),
        ("DIM_AFTER", timings.dim_after_s),
        ("WAKE_FOR", timings.wake_for_s.max(1)),
    ] {
        script = set_default(&script, &format!("{name}=\"${{{name}:-"), "}\"", value)?;
    }
    Ok(script)
}

pub(super) fn quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:@%+,=-".contains(&b))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    root: String,
}

impl Layout {
    #[cfg(all(test, unix))]
    pub fn under(root: &std::path::Path) -> Self {
        Self {
            root: root.to_string_lossy().into_owned(),
        }
    }

    pub(super) fn raw(&self, path: &str) -> String {
        format!("{}{path}", self.root)
    }

    pub(super) fn at(&self, path: &str) -> String {
        quote(&self.raw(path))
    }

    fn list(&self, paths: &[&str]) -> String {
        paths
            .iter()
            .map(|path| self.at(path))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn boot_state(&self) -> String {
        format!(
            "awk '$2==\"/\"{{o=$4}} END{{print o}}' {}; \
             sed -n 's/.*androidboot.slot_suffix=\\([^ ]*\\).*/{SLOT_MARK}\\1/p' {} 2>/dev/null || :",
            self.at(PROC_MOUNTS),
            self.at(PROC_CMDLINE)
        )
    }

    fn firmware(&self) -> String {
        format!(
            "if [ -d {} ] && [ -f {} ]; then echo firmware=known; else echo {OTHER_FIRMWARE}; fi",
            self.at(SPOTIFY_APP),
            self.at(SUPERVISORD_CONF)
        )
    }

    fn stage(&self, webapp: bool) -> String {
        let stage = self.at(STAGE);
        if webapp {
            format!("rm -rf {stage} && mkdir -p {stage}/webapp")
        } else {
            format!("rm -rf {stage} && mkdir -p {stage}")
        }
    }

    fn verify(&self, files: &[(&str, String)], key_id: Option<&str>) -> String {
        let stage = self.at(STAGE);
        let mut checks: Vec<String> = files
            .iter()
            .map(|(name, text)| format!("[ $(wc -c < {stage}/{name}) -eq {} ]", text.len()))
            .collect();
        if let Some(id) = key_id {
            for needle in [quote(LOADER_MARK), quote(&key_id_tag(id))] {
                checks.push(format!("grep -qF {needle} {stage}/webapp/index.html"));
            }
        }
        checks.join(" && ")
    }

    fn backup(&self) -> String {
        let (b, w, sh, conf, sup) = (
            self.at(BACKUP),
            self.at(WEBAPP),
            self.at(SLEEPD_REMOTE),
            self.at(SLEEPD_CONF_REMOTE),
            self.at(SUPERVISORD_CONF),
        );
        format!(
            "rm -rf {b} && mkdir -p {b} && \
             {{ if [ -d {w} ]; then cp -a {w} {b}/webapp; else : > {b}/no-webapp; fi; }} && \
             {{ if [ -f {sh} ]; then cp -p {sh} {b}/sleepd.sh; else : > {b}/no-sleepd.sh; fi; }} && \
             {{ if [ -f {conf} ]; then cp -p {conf} {b}/sleepd.conf; else : > {b}/no-sleepd.conf; fi; }} && \
             {{ if [ -f {sup} ]; then cp -p {sup} {b}/supervisord.conf; fi; }} && \
             sync && : > {b}/.complete && sync"
        )
    }

    fn swap(&self, webapp: bool) -> String {
        let (s, w) = (self.at(STAGE), self.at(WEBAPP));
        let mut steps = Vec::new();
        if webapp {
            steps.push(format!("rm -rf {w} && mv {s}/webapp {w}"));
        }
        steps.push(format!(
            "chmod 755 {s}/{SLEEPD_NAME}.sh && mkdir -p {} && mv -f {s}/{SLEEPD_NAME}.sh {} && \
             mv -f {s}/{SLEEPD_NAME}.conf {}",
            self.at(SUPERVISOR_DIR),
            self.at(SLEEPD_REMOTE),
            self.at(SLEEPD_CONF_REMOTE),
        ));
        steps.push(format!("rm -rf {s} && sync"));
        steps.join(" && ")
    }

    fn restore(&self) -> String {
        let (b, s, w, sh, conf, sup) = (
            self.at(BACKUP),
            self.at(STAGE),
            self.at(WEBAPP),
            self.at(SLEEPD_REMOTE),
            self.at(SLEEPD_CONF_REMOTE),
            self.at(SUPERVISORD_CONF),
        );
        format!(
            "if [ -f {b}/.complete ]; then \
             {{ if [ -d {b}/webapp ]; then rm -rf {w} && mv {b}/webapp {w}; \
             elif [ -f {b}/no-webapp ]; then rm -rf {w}; fi; }} && \
             {{ if [ -f {b}/sleepd.sh ]; then mv -f {b}/sleepd.sh {sh}; \
             elif [ -f {b}/no-sleepd.sh ]; then rm -f {sh}; fi; }} && \
             {{ if [ -f {b}/sleepd.conf ]; then mv -f {b}/sleepd.conf {conf}; \
             elif [ -f {b}/no-sleepd.conf ]; then rm -f {conf}; fi; }} && \
             {{ if [ -f {b}/supervisord.conf ]; then mv -f {b}/supervisord.conf {sup}; fi; }} && \
             sync && rm -f {b}/.complete || exit 1; \
             fi; rm -rf {b} {s} && sync"
        )
    }

    fn stop_sleepd(&self) -> String {
        format!(
            "supervisorctl stop {SLEEPD_NAME} >/dev/null 2>&1; \
             if supervisorctl status {SLEEPD_NAME} 2>&1 | grep -q RUNNING; then \
             echo '{SLEEPD_NAME} is still running'; exit 1; fi"
        )
    }

    fn resume_sleepd(&self) -> String {
        format!(
            "if [ -f {} ]; then supervisorctl restart {SLEEPD_NAME}; fi",
            self.at(SLEEPD_CONF_REMOTE)
        )
    }

    fn start_sleepd(&self) -> String {
        format!(
            "if [ -f {} ] && ! supervisorctl status {SLEEPD_NAME} 2>&1 | grep -q RUNNING; then \
             supervisorctl start {SLEEPD_NAME}; fi",
            self.at(SLEEPD_CONF_REMOTE)
        )
    }

    fn commit(&self) -> String {
        let (b, s) = (self.at(BACKUP), self.at(STAGE));
        format!("rm -f {b}/.complete && rm -rf {b} {s} && sync")
    }

    fn remove_legacy(&self) -> String {
        format!("rm -f {}", self.list(&LEGACY_FILES))
    }

    fn remove_sleepd(&self) -> String {
        let mut files = vec![SLEEPD_REMOTE, SLEEPD_CONF_REMOTE];
        files.extend(SLEEPD_LOGS);
        files.extend(LEGACY_FILES);
        format!("rm -f {}", self.list(&files))
    }

    fn remove_state(&self, current: bool) -> String {
        let mut files = LEGACY_STATE.to_vec();
        if current {
            files.extend(SLEEPD_STATE);
        }
        format!("rm -f {}", self.list(&files))
    }

    pub fn probe(&self, key_id: Option<&str>) -> String {
        let index = format!("{}/index.html", self.at(WEBAPP));
        let mut script = format!(
            "if grep -q {} {index} 2>/dev/null; then echo loader=1; else echo loader=0; fi; \
             if [ -f {} ] && [ -f {script} ]; then echo sleepd=1; else echo sleepd=0; fi; \
             sed -n 's/^SLEEP_AFTER=\"${{SLEEP_AFTER:-\\([0-9]*\\)}}\".*/sleep_after=\\1/p; \
             s/^DIM_AFTER=\"${{DIM_AFTER:-\\([0-9]*\\)}}\".*/dim_after=\\1/p; \
             s/^WAKE_FOR=\"${{WAKE_FOR:-\\([0-9]*\\)}}\".*/wake_for=\\1/p' {script} 2>/dev/null; \
             if grep -q {} {script} 2>/dev/null; then echo build=1; else echo build=0; fi",
            quote(LOADER_MARK),
            self.at(SLEEPD_CONF_REMOTE),
            sleepd_build_line(),
            script = self.at(SLEEPD_REMOTE),
        );
        if let Some(id) = key_id {
            script.push_str(&format!(
                "; if grep -qF {} {index} 2>/dev/null; then echo key=1; else echo key=0; fi",
                quote(&key_id_tag(id))
            ));
        }
        script
    }

    pub fn checkup(&self) -> String {
        let index = format!("{}/index.html", self.at(WEBAPP));
        [
            format!(
                "if grep -qF {} {index} 2>/dev/null; then echo loader=yes; else echo loader=no; fi",
                quote(LOADER_MARK)
            ),
            format!(
                "sed -n 's/.*<meta name=\"tuxthing-key\" content=\"\\([0-9a-f]*\\)\">.*/loader_key=\\1/p' \
                 {index} 2>/dev/null | head -n 1"
            ),
            format!(
                "if [ -f {} ] && [ -f {} ]; then echo sleepd=yes; else echo sleepd=no; fi",
                self.at(SLEEPD_CONF_REMOTE),
                self.at(SLEEPD_REMOTE)
            ),
            "supervisorctl status 2>/dev/null | \
             awk 'NF >= 2 && $2 ~ /^[A-Z_]+$/ { print \"state.\" $1 \"=\" $2 }'"
                .into(),
            format!(
                "awk '/^\\[/ {{ p = \"\" }} \
                 /^\\[program:/ {{ p = $0; sub(/^\\[program:/, \"\", p); sub(/\\].*$/, \"\", p); \
                 print \"program.\" p \"=yes\" }} \
                 p != \"\" && /^autostart[ \\t]*=/ {{ v = $0; sub(/^[^=]*=[ \\t]*/, \"\", v); \
                 sub(/[ \\t\\r]*$/, \"\", v); print \"autostart.\" p \"=\" v }}' {} 2>/dev/null",
                self.at(SUPERVISORD_CONF)
            ),
            format!(
                "awk '$2 == \"/\" {{ o = $4 }} END {{ print \"root=\" o }}' {}",
                self.at(PROC_MOUNTS)
            ),
            format!(
                "sed -n 's/.*androidboot.slot_suffix=\\(_[ab]\\).*/slot=\\1/p' {} 2>/dev/null",
                self.at(PROC_CMDLINE)
            ),
            "echo clock=$(date +%s)".into(),
        ]
        .join("; ")
    }

    pub fn autostart(&self, program: &str, enable: bool) -> Result<String> {
        ensure!(
            !program.is_empty()
                && program
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                && !PROTECTED_PROGRAMS.contains(&program),
            "refusing to edit program {program:?}"
        );
        let (old, new) = if enable {
            ("false", "true")
        } else {
            ("true", "false")
        };
        Ok(format!(
            "sed -i '/^\\[program:{program}\\]/,/^\\[/ \
             s/^autostart[[:space:]]*=[[:space:]]*{old}[[:space:]]*$/autostart={new}/' {}",
            self.at(SUPERVISORD_CONF)
        ))
    }

    pub fn backlight(&self, on: bool) -> String {
        let power = self.at(&format!("{BACKLIGHT_DIR}/bl_power"));
        if on {
            format!("supervisorctl start {BACKLIGHT_PROGRAM} >/dev/null 2>&1; echo 0 > {power}")
        } else {
            let brightness = self.at(&format!("{BACKLIGHT_DIR}/brightness"));
            format!(
                "supervisorctl stop {BACKLIGHT_PROGRAM} >/dev/null 2>&1; echo 0 > {power}; \
                 echo {BACKLIGHT_DIM} > {brightness}"
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub loader: bool,
    pub sleepd: bool,
    pub key: bool,
    pub timings: Option<Timings>,
    pub lacks_dim_time: bool,
    pub current: Option<bool>,
}

pub fn parse_probe(text: &str) -> Option<Probe> {
    let mut loader = None;
    let mut sleepd = None;
    let mut key = false;
    let mut sleep_after = None;
    let mut dim_after = None;
    let mut wake_for = None;
    let mut current = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("sleep_after=") {
            sleep_after = value.parse().ok();
        } else if let Some(value) = line.strip_prefix("dim_after=") {
            dim_after = value.parse().ok();
        } else if let Some(value) = line.strip_prefix("wake_for=") {
            wake_for = value.parse().ok();
        }
        match line {
            "key=1" => key = true,
            "build=1" => current = Some(true),
            "build=0" => current = Some(false),
            "loader=1" => loader = Some(true),
            "loader=0" => loader = Some(false),
            "sleepd=1" => sleepd = Some(true),
            "sleepd=0" => sleepd = Some(false),
            _ => {}
        }
    }
    Some(Probe {
        loader: loader?,
        sleepd: sleepd?,
        key,
        timings: sleep_after.zip(dim_after).zip(wake_for).map(
            |((sleep_after_s, dim_after_s), wake_for_s)| Timings {
                sleep_after_s,
                dim_after_s,
                wake_for_s,
            },
        ),
        lacks_dim_time: sleep_after.is_some() && dim_after.is_none(),
        current,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boot {
    pub mount: Mount,
    pub slot: Option<String>,
}

fn other_firmware(answer: &str) -> bool {
    answer.lines().any(|line| line.trim() == OTHER_FIRMWARE)
}

fn parse_boot(text: &str) -> Boot {
    let mut lines = text.lines().map(str::trim);
    let mount = parse_mount(
        lines
            .clone()
            .find(|line| !line.starts_with(SLOT_MARK))
            .unwrap_or(""),
    );
    let slot = lines
        .find_map(|line| line.strip_prefix(SLOT_MARK))
        .filter(|slot| {
            !slot.is_empty()
                && slot.len() <= 8
                && slot.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .map(str::to_owned);
    Boot { mount, slot }
}

fn other_slot(recorded: Option<&str>, booted: Option<&str>) -> Option<String> {
    let (Some(recorded), Some(booted)) = (recorded, booted) else {
        return None;
    };
    (recorded != booted).then(|| {
        format!(
            "the Car Thing booted the other system slot ({booted}); the interrupted install \
             remains on slot {recorded}, which TuxThing leaves alone"
        )
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    Nothing,
    Busy,
    Recovered,
    OtherSlot(String),
    OtherFirmware,
}

fn parse_mount(text: &str) -> Mount {
    let options = text.trim();
    if options == "rw" || options.starts_with("rw,") {
        Mount::Rw
    } else {
        Mount::Ro
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Debug)]
pub struct WrongFirmware;

impl fmt::Display for WrongFirmware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "TuxThing can't work with the firmware on this Car Thing. It needs Thing Labs 8.9.2. \
             Nothing was changed on it.",
        )
    }
}

impl std::error::Error for WrongFirmware {}

#[derive(Debug, Default)]
pub struct Done {
    pub warnings: Vec<String>,
}

struct LocalFiles(PathBuf);

impl LocalFiles {
    fn write(files: &[(&str, String)]) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "tuxthing-push-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        create_private_dir(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let local = Self(dir);
        for (name, text) in files {
            let path = local.path(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
        }
        Ok(local)
    }

    fn path(&self, name: &str) -> PathBuf {
        name.split('/')
            .fold(self.0.clone(), |path, part| path.join(part))
    }
}

impl Drop for LocalFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    fs::create_dir(dir)
}

pub fn describe(listing: &Listing) -> String {
    let seen: Vec<_> = listing
        .entries
        .iter()
        .map(|entry| format!("{} ({})", entry.serial, entry.state))
        .collect();
    if seen.is_empty() {
        "none".into()
    } else {
        seen.join(", ")
    }
}

#[derive(Clone)]
pub struct Installer {
    pub adb: Adb,
    pub store: Store,
    pub layout: Layout,
    pub verbose: bool,
}

struct Run<'a> {
    installer: &'a Installer,
    serial: &'a str,
    cancel: &'a watch::Receiver<bool>,
    transport: Option<u64>,
    mount: Mount,
    slot: Option<String>,
    key_id: Option<String>,
    enrolled: bool,
}

impl Run<'_> {
    fn log(&self, step: &str) {
        if self.installer.verbose {
            log::info!("Car Thing {}: {step}", self.serial);
        }
    }

    async fn cancelled(&self) {
        let mut cancel = self.cancel.clone();
        if cancel.wait_for(|stop| *stop).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    fn check(&self) -> Result<()> {
        if *self.cancel.borrow() {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    async fn always(&self, step: &str, script: &str, limit: Duration) -> Result<String> {
        self.log(step);
        self.installer
            .adb
            .shell(self.serial, script, limit)
            .await
            .with_context(|| format!("{step} failed"))
    }

    async fn sh(&self, step: &str, script: &str, limit: Duration) -> Result<String> {
        self.check()?;
        self.always(step, script, limit).await
    }

    async fn best_effort(&self, step: &str, script: &str, limit: Duration) -> Result<()> {
        self.check()?;
        if let Err(error) = self.always(step, script, limit).await {
            log::warn!("Car Thing {}: {error:#}", self.serial);
        }
        Ok(())
    }

    async fn restore_mount(&self) -> Result<()> {
        if self.mount != Mount::Ro {
            return Ok(());
        }
        let mut result = self
            .always("remount / read-only", READ_ONLY, COMMAND_TIMEOUT)
            .await;
        for (attempt, delay) in REMOUNT_RETRIES.into_iter().enumerate() {
            let Err(error) = &result else {
                break;
            };
            if attempt > 0 && !format!("{error:#}").to_lowercase().contains("busy") {
                break;
            }
            log::warn!(
                "Car Thing {}: {error:#}; syncing and trying again",
                self.serial
            );
            tokio::time::sleep(delay).await;
            let _ = self.always("sync", "sync", COMMAND_TIMEOUT).await;
            result = self
                .always("remount / read-only again", READ_ONLY, COMMAND_TIMEOUT)
                .await;
        }
        result.map(drop)
    }

    async fn prepare(
        &self,
        kind: Kind,
        files: &[(&str, String)],
        local: &LocalFiles,
    ) -> Result<()> {
        let layout = &self.installer.layout;
        if !files.is_empty() {
            self.sh(
                "prepare the staging folder",
                &layout.stage(kind.webapp()),
                COMMAND_TIMEOUT,
            )
            .await?;
            for (name, _) in files {
                self.check()?;
                let remote = format!("{}/{name}", layout.raw(STAGE));
                self.log(&format!("push {name}"));
                let path = local.path(name);
                tokio::select! {
                    pushed = self.installer.adb.push(self.serial, &path, &remote) => {
                        pushed.with_context(|| format!("pushing {name} failed"))?;
                    }
                    () = self.cancelled() => return Err(Cancelled.into()),
                }
            }
            self.sh(
                "verify the staged files",
                &layout.verify(files, self.key_id.as_deref()),
                COMMAND_TIMEOUT,
            )
            .await?;
        }
        self.sh(
            "back up the current version",
            &layout.backup(),
            COMMAND_TIMEOUT,
        )
        .await?;
        if !files.is_empty() {
            self.sh(
                "swap in the new version",
                &layout.swap(kind.webapp()),
                COMMAND_TIMEOUT,
            )
            .await?;
        }
        match kind {
            Kind::Loader(_) | Kind::Sleepd(_) => {
                self.sh(
                    "remove legacy ctp-sleepd files",
                    &layout.remove_legacy(),
                    COMMAND_TIMEOUT,
                )
                .await?;
            }
            Kind::Uninstall => {}
        }
        let enable = kind == Kind::Uninstall;
        if !matches!(kind, Kind::Sleepd(_)) {
            for program in STOCK_DAEMONS {
                let verb = if enable { "enable" } else { "disable" };
                self.sh(
                    &format!("{verb} autostart of {program}"),
                    &layout.autostart(program, enable)?,
                    COMMAND_TIMEOUT,
                )
                .await?;
            }
        }
        if kind == Kind::Uninstall {
            self.sh(
                "remove sleep daemon files",
                &layout.remove_sleepd(),
                COMMAND_TIMEOUT,
            )
            .await?;
        }
        self.sh("sync", "sync", COMMAND_TIMEOUT).await?;
        Ok(())
    }

    async fn activate(&self, kind: Kind) -> Result<()> {
        let layout = &self.installer.layout;
        self.best_effort(
            "supervisorctl reread/update",
            "supervisorctl reread && supervisorctl update",
            SUPERVISOR_TIMEOUT,
        )
        .await?;
        self.best_effort(
            "remove sleep daemon state files",
            &layout.remove_state(kind == Kind::Uninstall),
            COMMAND_TIMEOUT,
        )
        .await?;
        match kind {
            Kind::Loader(_) | Kind::Sleepd(_) => {
                self.sh(
                    "restart tuxthing-sleepd",
                    "supervisorctl restart tuxthing-sleepd",
                    SUPERVISOR_TIMEOUT,
                )
                .await?;
            }
            Kind::Uninstall => {
                self.best_effort("backlight on", &layout.backlight(true), COMMAND_TIMEOUT)
                    .await?;
            }
        }
        if !matches!(kind, Kind::Sleepd(_)) {
            let verb = if kind == Kind::Uninstall {
                "start"
            } else {
                "stop"
            };
            for program in STOCK_DAEMONS {
                self.best_effort(
                    &format!("{verb} {program}"),
                    &format!("supervisorctl {verb} {program}"),
                    SUPERVISOR_TIMEOUT,
                )
                .await?;
            }
        }
        if kind.webapp() {
            self.sh(
                "restart chromium",
                "supervisorctl restart chromium",
                SUPERVISOR_TIMEOUT,
            )
            .await?;
        }
        let text = self
            .sh(
                "check the result",
                &layout.probe(self.key_id.as_deref()),
                COMMAND_TIMEOUT,
            )
            .await?;
        let probe = parse_probe(&text).context("could not read the install check")?;
        let expected = match kind {
            Kind::Loader(_) => probe.loader && probe.sleepd && probe.key,
            Kind::Sleepd(_) => probe.sleepd,
            Kind::Uninstall => !probe.sleepd,
        };
        ensure!(
            expected,
            "the Car Thing does not show the expected files after the {} (loader={}, sleep \
             daemon={})",
            kind.name(),
            probe.loader,
            probe.sleepd
        );
        Ok(())
    }

    async fn stop_sleepd(&self) -> Result<String> {
        self.always(
            "stop tuxthing-sleepd",
            &self.installer.layout.stop_sleepd(),
            SUPERVISOR_TIMEOUT,
        )
        .await
    }

    async fn resume_sleepd(&self) -> bool {
        let script = self.installer.layout.resume_sleepd();
        self.attempt("start tuxthing-sleepd", &script).await
    }

    async fn attempt(&self, step: &str, script: &str) -> bool {
        match self.always(step, script, SUPERVISOR_TIMEOUT).await {
            Ok(_) => true,
            Err(error) => {
                log::warn!("Car Thing {}: {error:#}", self.serial);
                false
            }
        }
    }

    fn journal(&self, phase: Phase) -> Result<()> {
        self.installer.store.set_pending(
            self.serial,
            Pending {
                transport: self.transport,
                mount: self.mount,
                phase,
                slot: self.slot.clone(),
            },
        )
    }

    async fn restore_previous(&self, reactivate: bool) -> Result<()> {
        let layout = &self.installer.layout;
        let restored = async {
            self.always("remount / read-write", READ_WRITE, COMMAND_TIMEOUT)
                .await?;
            self.stop_sleepd().await?;
            self.always(
                "restore the previous version",
                &layout.restore(),
                COMMAND_TIMEOUT,
            )
            .await
        }
        .await;
        let mounted = self.restore_mount().await;
        if reactivate && restored.is_ok() {
            self.attempt(
                "supervisorctl reread/update",
                "supervisorctl reread && supervisorctl update",
            )
            .await;
        }
        self.resume_sleepd().await;
        if reactivate && restored.is_ok() {
            self.attempt("restart chromium", "supervisorctl restart chromium")
                .await;
        }
        restored?;
        if mounted.is_err() {
            self.journal(Phase::Committing)?;
        }
        mounted
    }

    async fn roll_back(&self, error: anyhow::Error, reactivate: bool) -> anyhow::Error {
        let store = &self.installer.store;
        match self.restore_previous(reactivate).await {
            Ok(()) => match store.clear_pending(self.serial) {
                Ok(()) => error.context("Rolled back to the previous version"),
                Err(journal) => error.context(format!(
                    "Rolled back to the previous version, but the install record could not be \
                     cleared ({journal:#})"
                )),
            },
            Err(cleanup) => error.context(format!(
                "Not rolled back yet ({cleanup:#}); the previous version is restored when the Car \
                 Thing is reconnected"
            )),
        }
    }

    async fn commit(&self, kind: Kind, secret: Option<&Secret>) -> Vec<String> {
        let store = &self.installer.store;
        let layout = &self.installer.layout;
        let mut warnings = Vec::new();
        if let Err(error) = self.journal(Phase::Committing) {
            warnings.push(format!("could not record the install state: {error:#}"));
        }
        let recorded = match (kind, secret) {
            (Kind::Loader(_), Some(secret)) if self.enrolled => {
                store.renew_key(self.serial, secret).map(|kept| {
                    if !kept {
                        warnings.push(
                            "it was forgotten during the install, so it stays forgotten".into(),
                        );
                    }
                })
            }
            (Kind::Loader(_), Some(secret)) => store.enroll_with_key(self.serial, secret),
            (Kind::Uninstall, _) => store.forget(self.serial).map(drop),
            _ => Ok(()),
        };
        if let Err(error) = recorded {
            warnings.push(format!("could not update the enrolled devices: {error:#}"));
        }
        let removed = async {
            if self.mount == Mount::Ro {
                self.always("remount / read-write", READ_WRITE, COMMAND_TIMEOUT)
                    .await?;
            }
            self.always("remove the backup", &layout.commit(), COMMAND_TIMEOUT)
                .await
        }
        .await;
        let mounted = self.restore_mount().await;
        match (removed, mounted) {
            (Ok(_), Ok(())) => {
                if let Err(error) = store.clear_pending(self.serial) {
                    warnings.push(format!("could not clear the install record: {error:#}"));
                }
            }
            (removed, mounted) => {
                for error in [removed.err(), mounted.err()].into_iter().flatten() {
                    warnings.push(format!(
                        "cleanup after the install failed ({error:#}); it is retried when the \
                         Car Thing is reconnected"
                    ));
                }
            }
        }
        warnings
    }
}

impl Installer {
    pub fn new(adb: Adb, store: Store, verbose: bool) -> Self {
        Self {
            adb,
            store,
            layout: Layout::default(),
            verbose,
        }
    }

    pub async fn lock(&self, serial: &str, cancel: &watch::Receiver<bool>) -> Result<InstallLock> {
        let deadline = tokio::time::Instant::now() + LOCK_WAIT;
        let mut cancel = cancel.clone();
        loop {
            if let Some(held) = self.store.try_lock_install(serial)? {
                return Ok(held);
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "another TuxThing process is still installing on Car Thing {serial}; try again \
                 in a minute"
            );
            tokio::select! {
                Ok(_) = cancel.wait_for(|stop| *stop) => return Err(Cancelled.into()),
                () = tokio::time::sleep(LOCK_POLL) => {}
            }
        }
    }

    pub async fn run(
        &self,
        serial: &str,
        kind: Kind,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Done> {
        let held = self.lock(serial, cancel).await?;
        let enrolled = self.store.enrolled()?.contains(serial);
        self.run_locked(&held, kind, enrolled, cancel).await
    }

    pub async fn run_locked(
        &self,
        held: &InstallLock,
        kind: Kind,
        enrolled: bool,
        cancel: &watch::Receiver<bool>,
    ) -> Result<Done> {
        let serial = held.serial();
        let secret = match kind {
            Kind::Loader(_) => Some(Secret::generate()?),
            Kind::Sleepd(_) | Kind::Uninstall => None,
        };
        let files = kind.files(secret.as_ref())?;
        let local = LocalFiles::write(&files)?;
        let listing = self.adb.devices().await?;
        let transport = listing
            .find(serial)
            .with_context(|| {
                format!(
                    "Car Thing {serial} is not connected (adb devices: {})",
                    describe(&listing)
                )
            })?
            .transport;
        let previous = self.store.pending(serial)?;
        let mut run = Run {
            installer: self,
            serial,
            cancel,
            transport,
            mount: Mount::Ro,
            slot: None,
            key_id: secret.as_ref().map(Secret::id),
            enrolled,
        };
        run.check()?;
        let firmware = run
            .sh(
                "check the firmware",
                &self.layout.firmware(),
                COMMAND_TIMEOUT,
            )
            .await?;
        if other_firmware(&firmware) {
            return Err(WrongFirmware.into());
        }
        let boot = parse_boot(
            &run.sh(
                "read the mount state and system slot",
                &self.layout.boot_state(),
                COMMAND_TIMEOUT,
            )
            .await?,
        );
        let mut warnings = Vec::new();
        let previous = match previous {
            Some(pending) => match other_slot(pending.slot.as_deref(), boot.slot.as_deref()) {
                Some(message) => {
                    log::warn!("Car Thing {serial}: {message}");
                    warnings.push(message);
                    self.store.clear_pending(serial)?;
                    None
                }
                None => Some(pending),
            },
            None => None,
        };
        run.mount = previous
            .as_ref()
            .map_or(boot.mount, |pending| pending.mount);
        run.slot = boot.slot;
        run.journal(
            previous
                .as_ref()
                .map_or(Phase::Installing, |pending| pending.phase),
        )?;
        let started = async {
            run.sh("remount / read-write", READ_WRITE, COMMAND_TIMEOUT)
                .await?;
            run.check()?;
            run.stop_sleepd().await?;
            let leftover = match previous.as_ref().map(|pending| pending.phase) {
                Some(Phase::Committing) => self.layout.commit(),
                _ => self.layout.restore(),
            };
            run.sh(
                "clean up an earlier interrupted install",
                &leftover,
                COMMAND_TIMEOUT,
            )
            .await?;
            run.journal(Phase::Installing)
        }
        .await;
        if let Err(error) = started {
            let mounted = run.restore_mount().await;
            let resumed = run.resume_sleepd().await;
            if previous.is_none() && mounted.is_ok() && resumed {
                self.store.clear_pending(serial)?;
            }
            return Err(match mounted {
                Ok(()) => error,
                Err(mount) => error.context(format!(
                    "the root filesystem may still be writable: {mount:#}"
                )),
            });
        }
        if let Err(error) = run.prepare(kind, &files, &local).await {
            return Err(run.roll_back(error, false).await);
        }
        if let Err(error) = run.restore_mount().await {
            warnings.push(format!("{error:#}"));
        }
        if let Err(error) = run.activate(kind).await {
            return Err(run.roll_back(error, true).await);
        }
        warnings.extend(run.commit(kind, secret.as_ref()).await);
        Ok(Done { warnings })
    }

    pub async fn recover(&self, serial: &str) -> Result<Recovery> {
        let Some(_held) = self.store.try_lock_install(serial)? else {
            return Ok(Recovery::Busy);
        };
        let Some(pending) = self.store.pending(serial)? else {
            return Ok(Recovery::Nothing);
        };
        if pending.slot.is_some() {
            let text = self
                .adb
                .shell(serial, &self.layout.boot_state(), COMMAND_TIMEOUT)
                .await
                .context("reading the system slot failed")?;
            if let Some(message) =
                other_slot(pending.slot.as_deref(), parse_boot(&text).slot.as_deref())
            {
                self.store.clear_pending(serial)?;
                return Ok(Recovery::OtherSlot(message));
            }
        }
        let firmware = self
            .adb
            .shell(serial, &self.layout.firmware(), COMMAND_TIMEOUT)
            .await
            .context("checking the firmware failed")?;
        if other_firmware(&firmware) {
            self.store.clear_pending(serial)?;
            return Ok(Recovery::OtherFirmware);
        }
        let (_keep, never) = watch::channel(false);
        let run = Run {
            installer: self,
            serial,
            cancel: &never,
            transport: pending.transport,
            mount: pending.mount,
            slot: pending.slot.clone(),
            key_id: None,
            enrolled: false,
        };
        match pending.phase {
            Phase::Installing => run.restore_previous(true).await?,
            Phase::Committing => {
                let removed = async {
                    run.always("remount / read-write", READ_WRITE, COMMAND_TIMEOUT)
                        .await?;
                    run.always("remove the backup", &self.layout.commit(), COMMAND_TIMEOUT)
                        .await
                }
                .await;
                let mounted = run.restore_mount().await;
                run.attempt("start tuxthing-sleepd", &self.layout.start_sleepd())
                    .await;
                removed?;
                mounted?;
            }
        }
        self.store.clear_pending(serial)?;
        Ok(Recovery::Recovered)
    }

    pub async fn probe(&self, serial: &str, key: Option<&Secret>) -> Result<Probe> {
        let script = self.layout.probe(key.map(Secret::id).as_deref());
        let text = self
            .adb
            .shell(serial, &script, Duration::from_secs(5))
            .await?;
        parse_probe(&text).ok_or_else(|| anyhow!("unreadable install check: {}", text.trim()))
    }
}

#[cfg(all(test, unix))]
mod tests;
