use crate::{admin, config, model::now_ms};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    future::Future,
    io::IsTerminal,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

pub const UNIT: &str = "tuxthing.service";
pub const OLD_UNIT: &str = "tuxthing-rs.service";
pub const UDEV_RULE_NAME: &str = "60-tuxthing.rules";
pub const USB_VENDOR: &str = "1d6b";
pub const USB_PRODUCT: &str = "1014";
const USB_IDS: [(&str, &str); 2] = [(USB_VENDOR, USB_PRODUCT), ("18d1", "4e40")];
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const UDEV_DIRS: [&str; 2] = ["/usr/lib/udev/rules.d", "/etc/udev/rules.d"];
const PACKAGED_UNIT: &str = "/usr/lib/systemd/user/tuxthing.service";
const PACKAGE_MANAGERS: [&str; 4] = ["pacman", "apt", "dnf", "zypper"];
const NO_PERMISSIONS: &str = "no permissions";
pub const CLOCK_TOLERANCE_S: i64 = 5;
const SHOWN_SERIAL: usize = 4;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
    pub fix: Option<String>,
}

impl Check {
    fn pass(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            ok: true,
            detail: detail.into(),
            fix: None,
        }
    }

    fn warn(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            fix: Some(fix.into()),
            ..Self::pass(name, detail)
        }
    }

    fn fail(name: &'static str, detail: impl Into<String>, fix: Option<String>) -> Self {
        Self {
            name,
            ok: false,
            detail: detail.into(),
            fix,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Os {
    Linux,
    Windows,
    Other,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub path: PathBuf,
    pub overrides_packaged: bool,
    pub enabled: String,
    pub active: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Server {
    Answering,
    PortTaken,
    Silent,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Link {
    pub forwarding: Vec<String>,
    pub enrolled: Vec<String>,
    pub named: Vec<String>,
    pub needs_reinstall: Vec<String>,
    pub installing: Vec<String>,
    pub state_dir: Option<PathBuf>,
    pub screen: bool,
    pub scores: Option<Scores>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scores {
    NotNeeded,
    Answering,
    Failing { seconds: u64 },
}

impl Scores {
    fn from_status(sports: &Value, now: u64) -> Option<Self> {
        if sports["enabled"] != json!(true) {
            return None;
        }
        let since = sports["since"].as_u64();
        Some(match (sports["source"].as_str(), since) {
            (Some("failing"), since) => Self::Failing {
                seconds: now.saturating_sub(since.unwrap_or(now)) / 1000,
            },
            (_, None) => Self::NotNeeded,
            _ => Self::Answering,
        })
    }
}

impl Link {
    pub fn from_status(status: &Value) -> Self {
        let serials = |key: &str| {
            status[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        Self {
            forwarding: serials("forwarding"),
            enrolled: serials("enrolled"),
            named: serials("named"),
            needs_reinstall: serials("needsReinstall"),
            installing: serials("installing"),
            state_dir: status["stateDir"].as_str().map(PathBuf::from),
            screen: status["device"].as_bool().unwrap_or(false),
            scores: Scores::from_status(&status["sports"], now_ms()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Channel {
    ThisRequest(Link),
    Answering(Link),
    Offline(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Settings {
    Missing,
    Valid(Vec<String>),
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub car_thing: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Devices {
    Unchecked,
    Failed(String),
    Listed(Vec<Device>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Installed {
    pub loader: bool,
    pub loader_key: Option<String>,
    pub service_key: Option<String>,
    pub slot: Option<String>,
    pub sleepd: bool,
    pub supervisor: bool,
    pub sleepd_state: Option<String>,
    pub stock_running: Vec<String>,
    pub stock_autostart: Vec<String>,
    pub root: Option<String>,
    pub clock_skew: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Probe {
    Read(Installed),
    Busy,
    Failed(String),
}

pub type ProbeFuture<'a> = Pin<Box<dyn Future<Output = Probe> + Send + 'a>>;

pub trait Prober: Send + Sync {
    fn enrolled(&self) -> Vec<String>;
    fn probe<'a>(&'a self, serial: &'a str) -> ProbeFuture<'a>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct UdevRule {
    pub path: PathBuf,
    pub everyone: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Access {
    Works,
    Denied,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub os: Os,
    pub port: u16,
    pub adb: Option<PathBuf>,
    pub pactl: Option<PathBuf>,
    pub wpctl: Option<PathBuf>,
    pub package_manager: Option<&'static str>,
    pub udev_rule: Option<UdevRule>,
    pub system_adb_rule: Option<PathBuf>,
    pub unit: Option<Unit>,
    pub old_unit: Vec<PathBuf>,
    pub server: Server,
    pub channel: Channel,
    pub config_path: PathBuf,
    pub settings: Settings,
    pub devices: Devices,
    pub stored: Vec<String>,
    pub state_dir: Option<PathBuf>,
    pub probe: Option<Probe>,
}

pub fn masked(serial: &str) -> String {
    let count = serial.chars().count();
    if count <= SHOWN_SERIAL {
        return serial.to_owned();
    }
    let tail: String = serial.chars().skip(count - SHOWN_SERIAL).collect();
    format!("…{tail}")
}

fn redact(text: &str, serial: &str) -> String {
    if serial.chars().count() <= SHOWN_SERIAL {
        return text.to_owned();
    }
    text.replace(serial, &masked(serial))
}

fn install_hint(manager: Option<&str>, tool: &str) -> String {
    let package = |manager: &str| match (tool, manager) {
        ("adb", "apt") => "adb",
        ("adb", _) => "android-tools",
        ("pactl", "pacman") => "libpulse",
        (_, _) => "pulseaudio-utils",
    };
    match manager {
        Some(m @ ("pacman" | "dnf" | "zypper")) => {
            let verb = if m == "pacman" { "-S" } else { "install" };
            format!("Install it: sudo {m} {verb} {}", package(m))
        }
        Some("apt") => format!("Install it: sudo apt install {}", package("apt")),
        _ => format!("Install {tool} with your package manager"),
    }
}

fn package_manager() -> Option<&'static str> {
    PACKAGE_MANAGERS
        .into_iter()
        .find(|manager| which(manager).is_some())
}

fn adb_hint(os: Os, manager: Option<&str>) -> String {
    match os {
        Os::Windows => "Run winget install Google.PlatformTools in a terminal, or see \"adb on Windows\" in the README".into(),
        _ => install_hint(manager, "adb"),
    }
}

pub fn missing_adb() -> String {
    format!(
        "adb not found. {}",
        adb_hint(Os::current(), package_manager())
    )
}

fn start_hint(os: Os) -> String {
    match os {
        Os::Windows => "Open the TuxThing app".into(),
        _ => format!("Start it: systemctl --user start {UNIT}"),
    }
}

fn dependency_checks(facts: &Facts, checks: &mut Vec<Check>) {
    match &facts.adb {
        Some(path) => checks.push(Check::pass(
            "adb",
            format!("adb found ({})", path.display()),
        )),
        None => checks.push(Check::fail(
            "adb",
            "adb not found",
            Some(adb_hint(facts.os, facts.package_manager)),
        )),
    }
    if facts.os != Os::Linux {
        return;
    }
    match &facts.pactl {
        Some(_) => checks.push(Check::pass("pactl", "pactl found")),
        None => checks.push(Check::fail(
            "pactl",
            "pactl not found (needed for volume and mic)",
            Some(install_hint(facts.package_manager, "pactl")),
        )),
    }
    checks.push(Check::pass(
        "wpctl",
        if facts.wpctl.is_some() {
            "wpctl found"
        } else {
            "wpctl not found, using pactl"
        },
    ));
    checks.push(udev_check(facts));
}

fn access(devices: &Devices) -> Access {
    let Devices::Listed(devices) = devices else {
        return Access::Unknown;
    };
    if devices.iter().any(|device| device.state == NO_PERMISSIONS) {
        Access::Denied
    } else if devices
        .iter()
        .any(|device| device.car_thing && device.state == "device")
    {
        Access::Works
    } else {
        Access::Unknown
    }
}

fn open_to_everyone_note() -> String {
    format!(
        "That rule (MODE 0666) opens the Car Thing to every local user. Remove it and reinstall \
         tuxthing for {UDEV_RULE_NAME}"
    )
}

fn missing_rule_fix() -> String {
    format!(
        "Reinstall tuxthing, or from the source run:\n\
         sudo install -Dm644 packaging/rust/udev/60-tuxthing.rules /etc/udev/rules.d/{UDEV_RULE_NAME}\n\
         sudo udevadm control --reload && sudo udevadm trigger\n\
         Then replug the Car Thing"
    )
}

fn granted_by(facts: &Facts) -> String {
    match (&facts.udev_rule, &facts.system_adb_rule) {
        (Some(rule), _) => format!("via {}", rule.path.display()),
        (None, Some(system)) => format!("via {}", system.display()),
        (None, None) => "via another rule".into(),
    }
}

fn udev_check(facts: &Facts) -> Check {
    const NAME: &str = "udev_rule";
    match (access(&facts.devices), &facts.udev_rule) {
        (Access::Works, Some(rule)) if rule.everyone => Check::warn(
            NAME,
            format!("adb can open the Car Thing ({})", granted_by(facts)),
            open_to_everyone_note(),
        ),
        (Access::Works, _) => Check::pass(
            NAME,
            format!("adb can open the Car Thing ({})", granted_by(facts)),
        ),
        (Access::Denied, None) => Check::fail(
            NAME,
            "Car Thing udev rule missing",
            Some(missing_rule_fix()),
        ),
        (Access::Denied, Some(rule)) => Check::warn(
            NAME,
            format!("adb has no permission despite {}", rule.path.display()),
            "Run sudo udevadm control --reload && sudo udevadm trigger, then replug the Car Thing",
        ),
        (Access::Unknown, Some(rule)) if rule.everyone => Check::warn(
            NAME,
            format!("Car Thing udev rule found ({})", rule.path.display()),
            open_to_everyone_note(),
        ),
        (Access::Unknown, Some(rule)) => Check::pass(
            NAME,
            format!("Car Thing udev rule found ({})", rule.path.display()),
        ),
        (Access::Unknown, None) => match &facts.system_adb_rule {
            Some(_) => Check::pass(NAME, format!("adb has access ({})", granted_by(facts))),
            None => Check::warn(NAME, "No Car Thing udev rule found", missing_rule_fix()),
        },
    }
}

fn old_unit_check(facts: &Facts) -> Option<Check> {
    if facts.old_unit.is_empty() {
        return None;
    }
    let paths = facts
        .old_unit
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    Some(Check::warn(
        "old_unit",
        format!("Leftovers of {OLD_UNIT}: {paths}"),
        format!(
            "Move any settings from {OLD_UNIT}.d into systemctl --user edit {UNIT}, then \
             run:\nsystemctl --user stop {OLD_UNIT}\nrm -r {paths}\nsystemctl --user daemon-reload"
        ),
    ))
}

fn service_checks(facts: &Facts, checks: &mut Vec<Check>) {
    if facts.os != Os::Linux {
        return;
    }
    checks.extend(old_unit_check(facts));
    let Some(unit) = &facts.unit else {
        checks.push(Check::fail(
            "service_installed",
            format!("{UNIT} is not installed"),
            Some("Install the tuxthing package".into()),
        ));
        return;
    };
    checks.push(if unit.overrides_packaged {
        Check::warn(
            "service_installed",
            format!("{} overrides the packaged service", unit.path.display()),
            format!(
                "If it's stale: rm {} && systemctl --user daemon-reload",
                unit.path.display()
            ),
        )
    } else {
        Check::pass(
            "service_installed",
            format!("{UNIT} installed ({})", unit.path.display()),
        )
    });
    checks.push(if unit.enabled == "enabled" {
        Check::pass("service_enabled", format!("{UNIT} enabled"))
    } else {
        Check::warn(
            "service_enabled",
            format!("{UNIT} is {} (won't start at login)", unit.enabled),
            format!("Enable it: systemctl --user enable {UNIT}"),
        )
    });
    checks.push(if unit.active == "active" {
        Check::pass("service_running", format!("{UNIT} running"))
    } else {
        Check::fail(
            "service_running",
            format!("{UNIT} is {}", unit.active),
            Some(format!(
                "Logs: journalctl --user -u {UNIT} -n 50\nStart: systemctl --user start {UNIT}"
            )),
        )
    });
}

fn server_checks(facts: &Facts, checks: &mut Vec<Check>) {
    let base = format!("http://127.0.0.1:{}", facts.port);
    checks.push(match facts.server {
        Server::Answering => Check::pass("server", format!("Server answering on {base}")),
        Server::PortTaken => Check::fail(
            "server",
            format!("Port {} is taken but TuxThing isn't answering", facts.port),
            Some(match facts.os {
                Os::Windows => format!("Find the program: netstat -ano | findstr :{}", facts.port),
                _ => format!("Find the program: ss -ltnp 'sport = :{}'", facts.port),
            }),
        ),
        Server::Silent => Check::fail("server", format!("Nothing listening on {base}"), None),
    });
    checks.push(match &facts.channel {
        Channel::ThisRequest(_) => Check::pass("admin_channel", "Admin channel answering"),
        Channel::Answering(_) => Check::pass("admin_channel", "Admin channel answering"),
        Channel::Offline(error) => Check::fail(
            "admin_channel",
            format!("Admin channel offline: {error}"),
            Some(start_hint(facts.os)),
        ),
        Channel::Failed(error) => Check::fail(
            "admin_channel",
            format!("Admin channel unusable: {error}"),
            Some(format!(
                "Restart the service, with the same {} as this command if you set it",
                admin::SOCKET_ENV
            )),
        ),
    });
    if let Channel::Answering(link) = &facts.channel {
        checks.extend(state_dir_check(facts, link));
    }
    let path = facts.config_path.display();
    checks.push(match &facts.settings {
        Settings::Missing => Check::pass("config", format!("{path} not created yet")),
        Settings::Valid(warnings) if warnings.is_empty() => {
            Check::pass("config", format!("{path} is valid"))
        }
        Settings::Valid(warnings) => Check::warn(
            "config",
            format!("{path} has ignored settings: {}", warnings.join("; ")),
            "Fix or remove them",
        ),
        Settings::Invalid(error) => Check::fail(
            "config",
            error.clone(),
            Some(format!(
                "Fix or remove {path}; until then the service uses defaults"
            )),
        ),
    });
}

fn driver_hint(os: Os) -> String {
    match os {
        Os::Windows => format!(
            "If adb devices doesn't list it, bind WinUSB to {USB_VENDOR}:{USB_PRODUCT} with Zadig"
        ),
        _ => "Fix the udev rule, then replug the Car Thing".into(),
    }
}

pub fn no_permission_fix(os: Os) -> String {
    match os {
        Os::Windows => driver_hint(os),
        _ => format!(
            "Check that /usr/lib/udev/rules.d/{UDEV_RULE_NAME} (uaccess) exists, then replug the \
             Car Thing"
        ),
    }
}

fn state_dir_check(facts: &Facts, link: &Link) -> Option<Check> {
    let (Some(service), Some(here)) = (&link.state_dir, &facts.state_dir) else {
        return None;
    };
    (service != here).then(|| {
        Check::warn(
            "state_dir",
            format!(
                "The service keeps Car Thing keys in {}, this shell in {}",
                service.display(),
                here.display()
            ),
            "Give the service and your shell the same HOME and XDG_STATE_HOME \
             (see systemctl --user show-environment); don't run tuxthing with sudo",
        )
    })
}

fn installing(facts: &Facts, serial: &str) -> bool {
    link(facts).is_some_and(|link| listed(&link.installing, serial))
}

fn link(facts: &Facts) -> Option<&Link> {
    match &facts.channel {
        Channel::ThisRequest(link) | Channel::Answering(link) => Some(link),
        Channel::Offline(_) | Channel::Failed(_) => None,
    }
}

fn listed(list: &[String], serial: &str) -> bool {
    list.iter().any(|s| s == serial)
}

fn eligible(facts: &Facts, serial: &str) -> bool {
    link(facts).is_some_and(|link| {
        listed(&link.forwarding, serial)
            || listed(&link.enrolled, serial)
            || listed(&link.named, serial)
    }) || listed(&facts.stored, serial)
}

fn pick<'a>(facts: &Facts, devices: &'a [Device]) -> Option<&'a Device> {
    let mut connected = devices
        .iter()
        .filter(|device| device.state == "device" && device.car_thing);
    let first = connected.clone().next();
    connected
        .find(|device| eligible(facts, &device.serial))
        .or(first)
}

pub fn target(facts: &Facts) -> Option<String> {
    let Devices::Listed(devices) = &facts.devices else {
        return None;
    };
    pick(facts, devices)
        .filter(|device| eligible(facts, &device.serial))
        .map(|device| device.serial.clone())
}

fn device_checks(facts: &Facts, checks: &mut Vec<Check>) {
    let devices = match &facts.devices {
        Devices::Unchecked => {
            checks.push(Check::fail(
                "car_thing",
                "Can't check the Car Thing without adb",
                None,
            ));
            return;
        }
        Devices::Failed(error) => {
            checks.push(Check::fail(
                "car_thing",
                format!("adb devices failed: {error}"),
                Some("Restart the adb server: adb kill-server".into()),
            ));
            return;
        }
        Devices::Listed(devices) => devices,
    };
    if let Some(device) = pick(facts, devices) {
        let serial = &device.serial;
        checks.push(Check::pass(
            "car_thing",
            format!("Car Thing connected ({})", masked(serial)),
        ));
        checks.push(forwarding_check(facts, serial));
        if let Some(check) = key_check(facts, serial) {
            checks.push(check);
        }
        inside_checks(facts, serial, checks);
        return;
    }
    let mut explained = false;
    for device in devices {
        match device.state.as_str() {
            NO_PERMISSIONS => {
                explained = true;
                checks.push(Check::fail(
                    "car_thing",
                    format!("adb has no permission for {}", masked(&device.serial)),
                    Some(no_permission_fix(facts.os)),
                ));
            }
            state @ ("unauthorized" | "offline") => {
                explained = true;
                checks.push(Check::fail(
                    "car_thing",
                    format!("Device {} is {state}", masked(&device.serial)),
                    Some("Replug the Car Thing".into()),
                ));
            }
            _ => {}
        }
    }
    if !explained {
        let fix = match facts.os {
            Os::Windows => format!("Plug it in via USB. {}", driver_hint(facts.os)),
            _ => "Plug it in via USB".into(),
        };
        checks.push(Check::fail(
            "car_thing",
            "No Car Thing connected",
            Some(fix),
        ));
    }
}

fn forwarding_check(facts: &Facts, serial: &str) -> Check {
    match link(facts) {
        Some(link) if listed(&link.forwarding, serial) => {
            Check::pass("forwarding", "Port forwarding active")
        }
        Some(link) if listed(&link.enrolled, serial) || listed(&link.named, serial) => {
            let why = if listed(&link.enrolled, serial) {
                "Car Thing enrolled"
            } else {
                "Car Thing named with --device"
            };
            Check::fail(
                "forwarding",
                format!("{why} but not forwarded yet"),
                Some(
                    "If it persists, another TuxThing holds port 8780 on the Car Thing (log: \
                     \"already forwarded, and not to this service\"). Stop it, then replug the \
                     Car Thing. Don't run adb reverse --list or --remove: they crash the Car \
                     Thing's adb"
                        .into(),
                ),
            )
        }
        Some(_) => Check::fail(
            "forwarding",
            "Car Thing not enrolled",
            Some(format!("Enroll it: tuxthing setup --serial {serial}")),
        ),
        None => Check::fail(
            "forwarding",
            "Can't check forwarding without the admin channel",
            None,
        ),
    }
}

fn key_check(facts: &Facts, serial: &str) -> Option<Check> {
    let link = link(facts)?;
    if !listed(&link.enrolled, serial) {
        return None;
    }
    let shown = masked(serial);
    Some(if listed(&link.needs_reinstall, serial) {
        Check::warn(
            "device_key",
            format!("Car Thing {shown} needs reinstall: no device key yet"),
            format!("Reinstall: tuxthing install-loader --serial {serial}"),
        )
    } else {
        Check::pass("device_key", format!("Car Thing {shown} has a device key"))
    })
}

fn inside_checks(facts: &Facts, serial: &str, checks: &mut Vec<Check>) {
    if !eligible(facts, serial) {
        checks.push(Check::warn(
            "device_probe",
            format!("Car Thing {} not enrolled, so not checked", masked(serial)),
            format!("Enroll it: tuxthing setup --serial {serial}"),
        ));
        return;
    }
    if installing(facts, serial) {
        checks.push(Check::warn(
            "device_probe",
            format!("Car Thing {} installing, not checked", masked(serial)),
            "Check again in a few seconds",
        ));
        return;
    }
    match &facts.probe {
        Some(Probe::Read(installed)) => installed_checks(installed, serial, checks),
        Some(Probe::Busy) => checks.push(Check::warn(
            "device_probe",
            "Car Thing busy with another operation, not checked",
            "Check again in a minute",
        )),
        Some(Probe::Failed(error)) => checks.push(Check::fail(
            "device_probe",
            format!("Couldn't check the Car Thing: {}", redact(error, serial)),
            Some("Replug the Car Thing".into()),
        )),
        None => {}
    }
    if let Some(link) = link(facts).filter(|link| listed(&link.forwarding, serial)) {
        checks.push(if link.screen {
            Check::pass("screen", "Car Thing page connected")
        } else {
            Check::fail(
                "screen",
                "Car Thing page not connected",
                Some("Wait a few seconds; if it persists, replug the Car Thing".into()),
            )
        });
    }
}

fn installed_checks(installed: &Installed, serial: &str, checks: &mut Vec<Check>) {
    checks.push(loader_check(installed, serial));
    checks.push(sleepd_check(installed, serial));
    checks.push(stock_check(installed, serial));
    checks.push(root_check(installed, serial));
    checks.push(clock_check(installed));
}

fn loader_check(installed: &Installed, serial: &str) -> Check {
    let reinstall = format!("Reinstall: tuxthing install-loader --serial {serial}");
    let stock_back = !installed.loader
        && !installed.sleepd
        && installed.sleepd_state.is_none()
        && !installed.stock_running.is_empty();
    if stock_back {
        let slot = installed
            .slot
            .as_deref()
            .map(|slot| format!(" (system slot {slot})"))
            .unwrap_or_default();
        return Check::fail(
            "loader",
            format!("Car Thing is back on its stock software{slot}"),
            Some(reinstall),
        );
    }
    if !installed.loader {
        return Check::fail("loader", "Loader page not installed", Some(reinstall));
    }
    match (&installed.service_key, &installed.loader_key) {
        (None, _) => Check::pass("loader", "Loader page installed"),
        (Some(ours), Some(theirs)) if ours == theirs => {
            Check::pass("loader", "Loader page installed")
        }
        (Some(_), None) => Check::fail("loader", "Loader page has no device key", Some(reinstall)),
        (Some(_), Some(_)) => Check::fail(
            "loader",
            "Loader page has another device key",
            Some(reinstall),
        ),
    }
}

fn sleepd_check(installed: &Installed, serial: &str) -> Check {
    let reinstall = format!("Reinstall it: tuxthing install-sleepd --serial {serial}");
    if !installed.sleepd {
        return Check::fail("sleepd", "Sleep daemon not installed", Some(reinstall));
    }
    if !installed.supervisor {
        return Check::fail(
            "sleepd",
            "Couldn't read supervisorctl status",
            Some(format!(
                "Replug the Car Thing. If that fails: tuxthing install-sleepd --serial {serial}"
            )),
        );
    }
    match installed.sleepd_state.as_deref() {
        Some("RUNNING") => Check::pass("sleepd", "Sleep daemon running"),
        Some(state) => Check::fail(
            "sleepd",
            format!("Sleep daemon is {state}"),
            Some(reinstall),
        ),
        None => Check::fail(
            "sleepd",
            "Sleep daemon not loaded by supervisord",
            Some(reinstall),
        ),
    }
}

fn stock_check(installed: &Installed, serial: &str) -> Check {
    let fix = format!("Stop them: tuxthing install-loader --serial {serial}");
    if !installed.stock_running.is_empty() {
        return Check::fail(
            "stock_daemons",
            format!(
                "Stock daemons running: {}",
                installed.stock_running.join(", ")
            ),
            Some(fix),
        );
    }
    if !installed.stock_autostart.is_empty() {
        return Check::warn(
            "stock_daemons",
            format!(
                "Stock daemons start at next boot: {}",
                installed.stock_autostart.join(", ")
            ),
            fix,
        );
    }
    if !installed.supervisor {
        return Check::warn(
            "stock_daemons",
            "Couldn't read whether stock daemons run",
            "Replug the Car Thing",
        );
    }
    Check::pass("stock_daemons", "Stock daemons stopped")
}

fn root_check(installed: &Installed, serial: &str) -> Check {
    let mode = installed
        .root
        .as_deref()
        .and_then(|options| options.split(',').next());
    match mode {
        Some("ro") => Check::pass("root_fs", "Root filesystem read-only"),
        Some("rw") => Check::fail(
            "root_fs",
            "Car Thing root filesystem is writable",
            Some(format!(
                "Replug the Car Thing. If it stays writable: adb -s {serial} shell mount -o \
                 remount,ro /"
            )),
        ),
        _ => Check::fail(
            "root_fs",
            "Couldn't read the Car Thing's root mount",
            Some("Replug the Car Thing".into()),
        ),
    }
}

fn skew_text(seconds: i64) -> String {
    let size = seconds.unsigned_abs();
    let amount = if size >= 2 * 86_400 {
        format!("{} days", size / 86_400)
    } else if size >= 7_200 {
        format!("{} hours", size / 3_600)
    } else if size >= 120 {
        format!("{} minutes", size / 60)
    } else {
        format!("{size} s")
    };
    let side = if seconds < 0 { "behind" } else { "ahead of" };
    format!("{amount} {side}")
}

fn clock_check(installed: &Installed) -> Check {
    let fix = "Replug the Car Thing to set its clock";
    match installed.clock_skew {
        None => Check::warn("clock", "Couldn't read the Car Thing's clock", fix),
        Some(0) => Check::pass("clock", "Car Thing clock matches the PC"),
        Some(skew) if skew.abs() <= CLOCK_TOLERANCE_S => Check::pass(
            "clock",
            format!("Car Thing clock matches the PC ({skew:+} s)"),
        ),
        Some(skew) => Check::warn(
            "clock",
            format!("Car Thing clock is {} the PC", skew_text(skew)),
            fix,
        ),
    }
}

fn time_ago(seconds: u64) -> String {
    match seconds {
        0..60 => "less than a minute ago".into(),
        60..7200 => format!("{} min ago", seconds / 60),
        _ => format!("{} hours ago", seconds / 3600),
    }
}

fn sports_check(facts: &Facts) -> Option<Check> {
    const NAME: &str = "sports_source";
    Some(match link(facts)?.scores? {
        Scores::NotNeeded => Check::pass(NAME, "ESPN's scores not needed right now"),
        Scores::Answering => Check::pass(NAME, "ESPN's scores answering"),
        Scores::Failing { seconds } => Check::warn(
            NAME,
            format!("ESPN's scores stopped answering {}", time_ago(seconds)),
            "Nothing to fix on this PC. The Sports page hides itself until ESPN answers again",
        ),
    })
}

pub fn evaluate(facts: &Facts) -> Vec<Check> {
    let mut checks = Vec::new();
    dependency_checks(facts, &mut checks);
    service_checks(facts, &mut checks);
    server_checks(facts, &mut checks);
    device_checks(facts, &mut checks);
    checks.extend(sports_check(facts));
    checks
}

pub fn report(checks: &[Check]) -> Value {
    let problems = checks.iter().filter(|c| !c.ok).count();
    let warnings = checks.iter().filter(|c| c.ok && c.fix.is_some()).count();
    json!({"checks": checks, "problems": problems, "warnings": warnings})
}

pub fn parse_devices(output: &str) -> Vec<Device> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("List of devices") && !line.starts_with('*')
        })
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let serial = fields.next()?;
            let state = fields.next()?;
            let rest = line[serial.len()..].trim_start();
            let state = if rest.starts_with(NO_PERMISSIONS) {
                NO_PERMISSIONS
            } else {
                state
            };
            let car_thing = fields.any(|field| {
                field.eq_ignore_ascii_case("product:spotify-car-thing")
                    || field.eq_ignore_ascii_case("model:Car_Thing")
            });
            Some(Device {
                serial: serial.into(),
                state: state.into(),
                car_thing,
            })
        })
        .collect()
}

fn ours(rule: &Path) -> bool {
    rule.file_name()
        .is_some_and(|name| name.to_string_lossy().contains("tuxthing"))
}

fn effective_rules(dirs: &[PathBuf]) -> Vec<(PathBuf, Vec<String>)> {
    let mut effective = std::collections::BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_some_and(|e| e == "rules")
                && let Some(name) = path.file_name()
            {
                effective.insert(name.to_owned(), path);
            }
        }
    }
    effective
        .into_values()
        .filter_map(|file| {
            let text = fs::read(&file).ok()?;
            let lines = String::from_utf8_lossy(&text)
                .lines()
                .map(|line| line.trim().to_lowercase())
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .collect();
            Some((file, lines))
        })
        .collect()
}

fn grants_car_thing(line: &str) -> bool {
    USB_IDS
        .iter()
        .any(|(vendor, product)| line.contains(vendor) && line.contains(product))
        && ["uaccess", "mode=", "group="]
            .iter()
            .any(|grant| line.contains(grant))
}

pub fn find_udev_rule(dirs: &[PathBuf]) -> Option<UdevRule> {
    let found: Vec<UdevRule> = effective_rules(dirs)
        .into_iter()
        .filter_map(|(path, lines)| {
            let granting: Vec<&String> = lines.iter().filter(|l| grants_car_thing(l)).collect();
            (!granting.is_empty()).then(|| UdevRule {
                everyone: granting.iter().any(|line| line.contains("\"0666\"")),
                path,
            })
        })
        .collect();
    let preferred = found.iter().position(|rule| ours(&rule.path)).unwrap_or(0);
    found.into_iter().nth(preferred)
}

pub fn find_system_adb_rule(dirs: &[PathBuf]) -> Option<PathBuf> {
    effective_rules(dirs).into_iter().find_map(|(path, lines)| {
        let tags_adb = lines
            .iter()
            .any(|l| l.contains("id_debug_appliance") && l.contains(":ff4201:"));
        let grants = lines
            .iter()
            .any(|l| l.contains("id_debug_appliance") && l.contains("uaccess"));
        (tags_adb && grants).then_some(path)
    })
}

pub fn which(tool: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{tool}.exe"), tool.to_owned()]
    } else {
        vec![tool.to_owned()]
    };
    env::split_paths(&env::var_os("PATH")?).find_map(|dir| {
        names
            .iter()
            .map(|name| dir.join(name))
            .find(|path| executable(path))
    })
}

fn find_adb() -> Option<PathBuf> {
    which("adb").or_else(newly_installed_adb)
}

pub fn adb_program() -> PathBuf {
    match which("adb") {
        Some(_) => None,
        None => newly_installed_adb(),
    }
    .unwrap_or_else(|| "adb".into())
}

#[cfg(not(windows))]
fn newly_installed_adb() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn newly_installed_adb() -> Option<PathBuf> {
    use winreg::{RegKey, enums::*};
    const SYSTEM: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    [
        (HKEY_LOCAL_MACHINE, SYSTEM),
        (HKEY_CURRENT_USER, "Environment"),
    ]
    .into_iter()
    .filter_map(|(root, key)| {
        let key = RegKey::predef(root).open_subkey_with_flags(key, KEY_READ);
        key.ok()?.get_value::<String, _>("Path").ok()
    })
    .find_map(|path| listed_program(&path, "adb.exe", |name| env::var(name).ok()))
}

#[cfg(any(windows, test))]
fn listed_program(
    path: &str,
    program: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    path.split(';')
        .map(|dir| PathBuf::from(expanded(dir.trim().trim_matches('"'), &env)))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|file| executable(file))
}

#[cfg(any(windows, test))]
fn expanded(text: &str, env: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        let value = after
            .split_once('%')
            .and_then(|(name, tail)| Some((env(name)?, tail)));
        match value {
            Some((value, tail)) => {
                out.push_str(&value);
                rest = tail;
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

async fn output(program: &Path, args: &[&str]) -> Result<(bool, String), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = timeout(COMMAND_TIMEOUT, command.output())
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok((true, stdout));
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Ok((false, if stderr.is_empty() { stdout } else { stderr }))
}

async fn systemctl_state(systemctl: Option<&Path>, verb: &str) -> String {
    let Some(systemctl) = systemctl else {
        return "unknown".into();
    };
    match output(systemctl, &["--user", verb, UNIT]).await {
        Ok((_, text)) if !text.trim().is_empty() => text.trim().to_owned(),
        _ => "unknown".into(),
    }
}

fn user_unit_dir() -> Option<PathBuf> {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))?;
    Some(config_home.join("systemd/user"))
}

pub fn old_unit_leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = [OLD_UNIT.to_owned(), format!("{OLD_UNIT}.d")]
        .iter()
        .map(|name| dir.join(name))
        .collect();
    if let Ok(entries) = fs::read_dir(dir) {
        found.extend(
            entries
                .flatten()
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    name.ends_with(".wants") || name.ends_with(".requires")
                })
                .map(|entry| entry.path().join(OLD_UNIT)),
        );
    }
    found.retain(|path| fs::symlink_metadata(path).is_ok());
    found.sort();
    found
}

async fn unit(os: Os) -> Option<Unit> {
    if os != Os::Linux {
        return None;
    }
    let user = user_unit_dir()?.join(UNIT);
    let packaged = PathBuf::from(PACKAGED_UNIT);
    let user_present = fs::symlink_metadata(&user).is_ok();
    let path = if user_present {
        user
    } else if packaged.exists() {
        packaged.clone()
    } else {
        return None;
    };
    let systemctl = which("systemctl");
    Some(Unit {
        overrides_packaged: user_present && packaged.exists(),
        path,
        enabled: systemctl_state(systemctl.as_deref(), "is-enabled").await,
        active: systemctl_state(systemctl.as_deref(), "is-active").await,
    })
}

async fn health(port: u16) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .no_proxy()
        .build()
    else {
        return false;
    };
    let Ok(response) = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
    else {
        return false;
    };
    response.status().is_success()
        && response
            .text()
            .await
            .is_ok_and(|body| body.trim().to_lowercase().starts_with("ok"))
}

fn port_in_use(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

async fn server(port: u16) -> Server {
    if health(port).await {
        Server::Answering
    } else if port_in_use(port) {
        Server::PortTaken
    } else {
        Server::Silent
    }
}

async fn channel() -> Channel {
    let endpoint = match admin::default_endpoint() {
        Ok(endpoint) => endpoint,
        Err(e) => return Channel::Failed(format!("{e:#}")),
    };
    match admin::call(&endpoint, "status", Value::Null, HTTP_TIMEOUT).await {
        Ok(status) => Channel::Answering(Link::from_status(&status)),
        Err(error @ admin::ClientError::Offline(_)) => Channel::Offline(error.to_string()),
        Err(error) => Channel::Failed(error.to_string()),
    }
}

fn settings(path: &Path) -> Settings {
    if fs::symlink_metadata(path).is_err() {
        return Settings::Missing;
    }
    let mut settings = config::Settings::new(path);
    match settings.reload() {
        Ok(_) => Settings::Valid(settings.load_warnings().to_vec()),
        Err(e) => Settings::Invalid(format!("{e:#}")),
    }
}

async fn devices(adb: Option<&Path>) -> Devices {
    let Some(adb) = adb else {
        return Devices::Unchecked;
    };
    match output(adb, &["devices", "-l"]).await {
        Ok((true, text)) => Devices::Listed(parse_devices(&text)),
        Ok((false, text)) => Devices::Failed(text.trim().to_owned()),
        Err(error) => Devices::Failed(error),
    }
}

pub async fn gather(port: u16, inside: Option<Link>, prober: &dyn Prober) -> Facts {
    config::refuse_in_tests("adb, systemd and config");
    let os = Os::current();
    let adb = find_adb();
    let config_path = config::config_path();
    let state_dir = inside.is_none().then(config::state_dir);
    let channel = match inside {
        Some(link) => Channel::ThisRequest(link),
        None => channel().await,
    };
    let (unit, server, devices) = tokio::join!(unit(os), server(port), devices(adb.as_deref()));
    let mut facts = Facts {
        os,
        port,
        pactl: which("pactl"),
        wpctl: which("wpctl"),
        package_manager: package_manager(),
        udev_rule: (os == Os::Linux)
            .then(|| find_udev_rule(&UDEV_DIRS.map(PathBuf::from)))
            .flatten(),
        system_adb_rule: (os == Os::Linux)
            .then(|| find_system_adb_rule(&UDEV_DIRS.map(PathBuf::from)))
            .flatten(),
        unit,
        old_unit: match os {
            Os::Linux => user_unit_dir()
                .map(|dir| old_unit_leftovers(&dir))
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        server,
        channel,
        settings: settings(&config_path),
        config_path,
        devices,
        adb,
        stored: prober.enrolled(),
        state_dir,
        probe: None,
    };
    if let Some(serial) = target(&facts).filter(|serial| !installing(&facts, serial)) {
        facts.probe = Some(prober.probe(&serial).await);
    }
    facts
}

pub async fn run_in_service(port: u16, status: &Value, prober: &dyn Prober) -> Value {
    report(&evaluate(
        &gather(port, Some(Link::from_status(status)), prober).await,
    ))
}

pub fn print(checks: &[Check], out: &mut impl std::io::Write, fancy: bool) -> std::io::Result<()> {
    let paint = |code: &str, text: &str| {
        if fancy {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    };
    let pad = if fancy { "      " } else { "         " };
    for check in checks {
        let mark = match (check.ok, &check.fix, fancy) {
            (true, None, true) => paint("32", "✓"),
            (true, Some(_), true) => paint("33", "!"),
            (false, _, true) => paint("31", "✗"),
            (true, None, false) => "[ OK ]".into(),
            (true, Some(_), false) => "[WARN]".into(),
            (false, _, false) => "[FAIL]".into(),
        };
        writeln!(out, "  {mark} {}", check.detail)?;
        for line in check.fix.iter().flat_map(|fix| fix.lines()) {
            writeln!(out, "{pad}{line}")?;
        }
    }
    let problems = checks.iter().filter(|c| !c.ok).count();
    let warnings = checks.iter().filter(|c| c.ok && c.fix.is_some()).count();
    writeln!(out)?;
    if problems == 0 {
        let note = if warnings > 0 {
            format!(" ({warnings} warning(s))")
        } else {
            String::new()
        };
        writeln!(out, "  {} No problems found{note}", paint("32", "✓"))
    } else {
        writeln!(
            out,
            "  {} {problems} problem(s), {warnings} warning(s)",
            if fancy {
                paint("31", "✗")
            } else {
                "[FAIL]".into()
            }
        )
    }
}

pub async fn cli(port: u16, prober: &dyn Prober) -> i32 {
    let checks = evaluate(&gather(port, None, prober).await);
    let stdout = std::io::stdout();
    let fancy = stdout.is_terminal() && env::var("TERM").is_ok_and(|t| t != "dumb");
    let _ = print(&checks, &mut stdout.lock(), fancy);
    i32::from(checks.iter().any(|c| !c.ok))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_windows_adb_steps_exist_in_the_readme() {
        assert!(adb_hint(Os::Windows, None).contains("\"adb on Windows\" in the README"));
        let readme = include_str!("../../README.md");
        assert!(readme.lines().any(|line| line == "### adb on Windows"));
        assert!(readme.contains("winget install Google.PlatformTools"));
    }

    #[test]
    fn a_program_is_found_in_a_path_written_with_variables() {
        let home = scratch_dir("listed-program");
        let tools = home.join("platform-tools");
        fs::create_dir_all(&tools).unwrap();
        fs::write(tools.join("adb.exe"), "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(tools.join("adb.exe"), mode).unwrap();
        }
        let env = |name: &str| (name == "HOME_DIR").then(|| home.display().to_string());
        let found = |path: &str| listed_program(path, "adb.exe", env);
        assert_eq!(
            found("relative;;%HOME_DIR%/none;\"%HOME_DIR%/platform-tools\""),
            Some(tools.join("adb.exe"))
        );
        for path in ["", ".", "%MISSING%/platform-tools", "%HOME_DIR%/none"] {
            assert_eq!(found(path), None, "{path}");
        }
        assert_eq!(expanded("100% %HOME_DIR", env), "100% %HOME_DIR");
        fs::remove_dir_all(home).unwrap();
    }

    fn healthy(os: Os) -> Facts {
        Facts {
            os,
            port: 8781,
            adb: Some("/usr/bin/adb".into()),
            pactl: Some("/usr/bin/pactl".into()),
            wpctl: Some("/usr/bin/wpctl".into()),
            package_manager: Some("pacman"),
            udev_rule: Some(UdevRule {
                path: "/usr/lib/udev/rules.d/60-tuxthing.rules".into(),
                everyone: false,
            }),
            system_adb_rule: None,
            unit: Some(Unit {
                path: PACKAGED_UNIT.into(),
                overrides_packaged: false,
                enabled: "enabled".into(),
                active: "active".into(),
            }),
            old_unit: Vec::new(),
            server: Server::Answering,
            channel: Channel::Answering(Link {
                forwarding: vec!["8550".into()],
                enrolled: vec!["8550".into()],
                named: Vec::new(),
                needs_reinstall: Vec::new(),
                installing: Vec::new(),
                state_dir: None,
                screen: true,
                scores: None,
            }),
            config_path: "/home/u/.config/tuxthing/config.toml".into(),
            settings: Settings::Valid(Vec::new()),
            devices: Devices::Listed(parse_devices(
                "List of devices attached\n8550 device usb:1-2 product:spotify-car-thing model:Car_Thing transport_id:3\n",
            )),
            stored: vec!["8550".into()],
            state_dir: None,
            probe: Some(Probe::Read(installed())),
        }
    }

    fn installed() -> Installed {
        Installed {
            loader: true,
            loader_key: Some("ab12".into()),
            service_key: Some("ab12".into()),
            slot: Some("_a".into()),
            sleepd: true,
            supervisor: true,
            sleepd_state: Some("RUNNING".into()),
            stock_running: Vec::new(),
            stock_autostart: Vec::new(),
            root: Some("ro,relatime".into()),
            clock_skew: Some(0),
        }
    }

    fn with(change: impl FnOnce(&mut Installed)) -> Vec<Check> {
        let mut facts = healthy(Os::Linux);
        let mut installed = installed();
        change(&mut installed);
        facts.probe = Some(Probe::Read(installed));
        evaluate(&facts)
    }

    const DEVICE_CHECKS: [&str; 6] = [
        "loader",
        "sleepd",
        "stock_daemons",
        "root_fs",
        "clock",
        "screen",
    ];

    fn names(checks: &[Check]) -> Vec<&str> {
        checks.iter().map(|c| c.name).collect()
    }

    fn find<'a>(checks: &'a [Check], name: &str) -> &'a Check {
        checks.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn a_healthy_linux_setup_passes_every_check() {
        let checks = evaluate(&healthy(Os::Linux));
        assert_eq!(
            names(&checks),
            [
                "adb",
                "pactl",
                "wpctl",
                "udev_rule",
                "service_installed",
                "service_enabled",
                "service_running",
                "server",
                "admin_channel",
                "config",
                "car_thing",
                "forwarding",
                "device_key",
                "loader",
                "sleepd",
                "stock_daemons",
                "root_fs",
                "clock",
                "screen"
            ]
        );
        assert!(
            checks.iter().all(|c| c.ok && c.fix.is_none()),
            "{checks:#?}"
        );
        assert_eq!(
            find(&checks, "car_thing").detail,
            "Car Thing connected (8550)"
        );
        assert_eq!(report(&checks)["problems"], 0);
    }

    #[test]
    fn windows_skips_linux_tools_and_systemd() {
        let mut facts = healthy(Os::Windows);
        facts.unit = None;
        facts.udev_rule = None;
        let checks = evaluate(&facts);
        assert_eq!(
            names(&checks),
            [
                "adb",
                "server",
                "admin_channel",
                "config",
                "car_thing",
                "forwarding",
                "device_key",
                "loader",
                "sleepd",
                "stock_daemons",
                "root_fs",
                "clock",
                "screen"
            ]
        );
        assert!(checks.iter().all(|c| c.ok));
    }

    #[test]
    fn missing_tools_get_package_manager_hints() {
        let mut facts = healthy(Os::Linux);
        facts.adb = None;
        facts.pactl = None;
        facts.wpctl = None;
        facts.package_manager = Some("apt");
        facts.devices = Devices::Unchecked;
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "adb").fix.as_deref(),
            Some("Install it: sudo apt install adb")
        );
        assert_eq!(
            find(&checks, "pactl").fix.as_deref(),
            Some("Install it: sudo apt install pulseaudio-utils")
        );
        assert!(find(&checks, "wpctl").ok);
        assert_eq!(
            find(&checks, "car_thing").detail,
            "Can't check the Car Thing without adb"
        );
        assert!(!names(&checks).contains(&"forwarding"));
        facts.package_manager = Some("pacman");
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "pactl").fix.as_deref(),
            Some("Install it: sudo pacman -S libpulse")
        );
        facts.os = Os::Windows;
        assert!(
            find(&evaluate(&facts), "adb")
                .fix
                .as_deref()
                .unwrap()
                .contains("winget install Google.PlatformTools")
        );
    }

    #[test]
    fn no_permissions_points_at_udev_on_linux_and_the_driver_on_windows() {
        let mut facts = healthy(Os::Linux);
        facts.udev_rule = None;
        facts.devices = Devices::Listed(parse_devices(
            "List of devices attached\n8550 no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-2 transport_id:1\n",
        ));
        let checks = evaluate(&facts);
        let rule = find(&checks, "udev_rule");
        assert!(!rule.ok);
        assert!(rule.detail.contains("missing"), "{}", rule.detail);
        assert!(rule.fix.as_deref().unwrap().contains(UDEV_RULE_NAME));
        let device = find(&checks, "car_thing");
        assert_eq!(device.detail, "adb has no permission for 8550");
        let fix = device.fix.as_deref().unwrap();
        for needle in [
            "60-tuxthing.rules",
            "/usr/lib/udev/rules.d",
            "uaccess",
            "replug",
        ] {
            assert!(fix.contains(needle), "{needle}: {fix}");
        }
        assert!(!fix.contains("adb kill-server"));
        facts.os = Os::Windows;
        let checks = evaluate(&facts);
        assert!(
            find(&checks, "car_thing")
                .fix
                .as_deref()
                .unwrap()
                .contains("WinUSB")
        );
        facts.devices = Devices::Listed(Vec::new());
        let checks = evaluate(&facts);
        let missing = find(&checks, "car_thing");
        assert_eq!(missing.detail, "No Car Thing connected");
        assert!(missing.fix.as_deref().unwrap().contains("Zadig"));
    }

    #[test]
    fn other_devices_and_unauthorized_ones_are_explained() {
        let mut facts = healthy(Os::Linux);
        facts.devices = Devices::Listed(parse_devices(
            "List of devices attached\nphone device usb:1 product:pixel model:Pixel_8\n8550 unauthorized usb:1-2 transport_id:4\n",
        ));
        let checks = evaluate(&facts);
        let device = find(&checks, "car_thing");
        assert_eq!(
            (device.detail.as_str(), device.fix.as_deref()),
            ("Device 8550 is unauthorized", Some("Replug the Car Thing"))
        );
        facts.devices = Devices::Listed(parse_devices("phone device product:pixel\n"));
        assert_eq!(
            find(&evaluate(&facts), "car_thing").detail,
            "No Car Thing connected"
        );
    }

    #[test]
    fn service_problems_carry_systemctl_fixes() {
        let mut facts = healthy(Os::Linux);
        facts.unit = None;
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "service_installed").detail,
            "tuxthing.service is not installed"
        );
        assert_eq!(
            find(&checks, "service_installed").fix.as_deref(),
            Some("Install the tuxthing package")
        );
        assert!(!names(&checks).contains(&"service_running"));
        facts.unit = Some(Unit {
            path: "/home/u/.config/systemd/user/tuxthing.service".into(),
            overrides_packaged: true,
            enabled: "disabled".into(),
            active: "failed".into(),
        });
        let checks = evaluate(&facts);
        let installed = find(&checks, "service_installed");
        assert!(installed.ok && installed.fix.is_some());
        let enabled = find(&checks, "service_enabled");
        assert!(enabled.ok);
        assert_eq!(
            enabled.fix.as_deref(),
            Some("Enable it: systemctl --user enable tuxthing.service")
        );
        let running = find(&checks, "service_running");
        assert_eq!(running.detail, "tuxthing.service is failed");
        assert!(running.fix.as_deref().unwrap().contains("journalctl"));
        let summary = report(&checks);
        assert_eq!(
            (summary["problems"].clone(), summary["warnings"].clone()),
            (json!(1), json!(2))
        );
    }

    #[test]
    fn server_channel_config_and_forwarding_failures() {
        let mut facts = healthy(Os::Linux);
        facts.server = Server::PortTaken;
        facts.channel = Channel::Offline("The service is not running".into());
        facts.settings = Settings::Invalid("cannot parse config.toml".into());
        let checks = evaluate(&facts);
        assert!(
            find(&checks, "server")
                .fix
                .as_deref()
                .unwrap()
                .contains("ss -ltnp 'sport = :8781'")
        );
        assert_eq!(
            find(&checks, "admin_channel").fix.as_deref(),
            Some("Start it: systemctl --user start tuxthing.service")
        );
        assert!(!find(&checks, "config").ok);
        assert!(!find(&checks, "forwarding").ok);
        facts.server = Server::Silent;
        facts.channel = Channel::ThisRequest(Link::from_status(&json!({
            "forwarding": ["other"],
            "enrolled": [],
        })));
        facts.settings = Settings::Valid(vec!["knob.volume_step: out of range".into()]);
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "server").detail,
            "Nothing listening on http://127.0.0.1:8781"
        );
        assert!(find(&checks, "admin_channel").ok);
        let config = find(&checks, "config");
        assert!(config.ok && config.fix.is_some());
        assert!(
            find(&checks, "forwarding")
                .fix
                .as_deref()
                .unwrap()
                .contains("setup --serial 8550")
        );
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": [],
            "enrolled": ["8550"],
        })));
        let checks = evaluate(&facts);
        let forwarding = find(&checks, "forwarding");
        assert!(!forwarding.ok && forwarding.detail.contains("enrolled"));
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": [],
            "enrolled": [],
            "named": ["8550"],
        })));
        let checks = evaluate(&facts);
        let forwarding = find(&checks, "forwarding");
        let fix = forwarding.fix.as_deref().unwrap();
        assert!(!forwarding.ok && forwarding.detail.contains("--device"));
        assert!(
            fix.contains("already forwarded, and not to this service"),
            "{fix}"
        );
        assert!(!fix.contains("Enroll it"), "{fix}");
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": ["8550"],
        })));
        assert!(find(&evaluate(&facts), "forwarding").ok);
        facts.settings = Settings::Missing;
        assert!(find(&evaluate(&facts), "config").ok);
    }

    #[test]
    fn enrolled_car_things_without_a_device_key_need_reinstall() {
        let mut facts = healthy(Os::Linux);
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": ["8550"],
            "enrolled": ["8550"],
            "needsReinstall": ["8550"],
        })));
        let checks = evaluate(&facts);
        let key = find(&checks, "device_key");
        assert!(key.ok);
        assert!(key.detail.contains("needs reinstall"), "{}", key.detail);
        assert!(
            key.fix
                .as_deref()
                .unwrap()
                .contains("install-loader --serial 8550")
        );
        assert_eq!(report(&checks)["warnings"], 1);
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": ["8550"],
            "enrolled": [],
        })));
        assert!(!names(&evaluate(&facts)).contains(&"device_key"));
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tuxthing-udev-{name}-{}-{}",
            std::process::id(),
            crate::model::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn finds_what_is_left_of_the_renamed_unit() {
        let dir = scratch_dir("old-unit");
        assert!(old_unit_leftovers(&dir).is_empty());
        let wants = dir.join("default.target.wants");
        fs::create_dir_all(&wants).unwrap();
        std::os::unix::fs::symlink(
            "/usr/lib/systemd/user/tuxthing-rs.service",
            wants.join(OLD_UNIT),
        )
        .unwrap();
        std::os::unix::fs::symlink("/usr/lib/systemd/user/tuxthing.service", wants.join(UNIT))
            .unwrap();
        fs::create_dir_all(dir.join(format!("{OLD_UNIT}.d"))).unwrap();
        fs::create_dir_all(dir.join("other.service.d")).unwrap();
        assert_eq!(
            old_unit_leftovers(&dir),
            vec![wants.join(OLD_UNIT), dir.join(format!("{OLD_UNIT}.d"))],
            "a dangling enable link counts"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn leftovers_of_the_renamed_unit_are_a_warning_with_the_fix() {
        let mut facts = healthy(Os::Linux);
        assert!(!names(&evaluate(&facts)).contains(&"old_unit"));
        facts.old_unit = vec!["/home/u/.config/systemd/user/tuxthing-rs.service.d".into()];
        facts.unit = None;
        let checks = evaluate(&facts);
        let old = find(&checks, "old_unit");
        assert!(old.ok);
        assert!(
            old.detail.contains("tuxthing-rs.service.d"),
            "{}",
            old.detail
        );
        let fix = old.fix.as_deref().unwrap();
        assert!(
            fix.contains("systemctl --user edit tuxthing.service")
                && fix.contains("rm -r /home/u/.config/systemd/user/tuxthing-rs.service.d"),
            "{fix}"
        );
        facts.os = Os::Windows;
        assert!(!names(&evaluate(&facts)).contains(&"old_unit"));
    }

    const GRANT: &str =
        "SUBSYSTEM==\"usb\", ATTR{idVendor}==\"1D6B\", ATTR{idProduct}==\"1014\", TAG+=\"uaccess\"";

    #[test]
    fn finds_rules_that_grant_the_car_thing_access_by_content() {
        let dir = scratch_dir("rules");
        let path = |rule: Option<UdevRule>| rule.map(|rule| rule.path);
        fs::write(
            dir.join("50-other.rules"),
            "ATTR{idVendor}==\"1d6b\", ATTR{idProduct}==\"1014\", RUN+=\"/bin/true\"",
        )
        .unwrap();
        fs::write(dir.join("60-superbird.rules"), "ATTR{idVendor}==\"18d1\"").unwrap();
        fs::write(dir.join("61-tuxthing-notes.rules"), format!("# {GRANT}\n")).unwrap();
        assert_eq!(find_udev_rule(std::slice::from_ref(&dir)), None);
        fs::write(dir.join("51-android.rules"), GRANT).unwrap();
        assert_eq!(
            path(find_udev_rule(std::slice::from_ref(&dir))),
            Some(dir.join("51-android.rules")),
            "any file that grants access counts, whatever its name"
        );
        fs::write(
            dir.join("50-carthing.rules"),
            GRANT.replace("TAG+=\"uaccess\"", "MODE=\"0666\", TAG+=\"uaccess\""),
        )
        .unwrap();
        let etc = dir.join("etc");
        fs::create_dir_all(&etc).unwrap();
        fs::write(etc.join(UDEV_RULE_NAME), GRANT).unwrap();
        let found = find_udev_rule(&[dir.join("missing"), dir.clone(), etc.clone()]).unwrap();
        assert_eq!(
            found.path,
            etc.join(UDEV_RULE_NAME),
            "the tuxthing rule wins"
        );
        assert!(!found.everyone);
        fs::remove_file(dir.join("51-android.rules")).unwrap();
        let open = find_udev_rule(std::slice::from_ref(&dir)).unwrap();
        assert_eq!(open.path, dir.join("50-carthing.rules"));
        assert!(open.everyone);
        let masked = dir.join("masked");
        fs::create_dir_all(&masked).unwrap();
        fs::write(masked.join("50-carthing.rules"), "").unwrap();
        assert_eq!(
            find_udev_rule(&[dir.clone(), masked.clone()]),
            None,
            "a same-named file in a later directory overrides the rule"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_systemds_own_adb_access() {
        let dir = scratch_dir("uaccess");
        fs::write(
            dir.join("70-uaccess.rules"),
            "# Debug interfaces\nSUBSYSTEM==\"usb\", ENV{ID_USB_INTERFACES}==\"*:dc0201:*|*:ff4201:*|*:ff4203:*\", ENV{ID_DEBUG_APPLIANCE}=\"android\"\n\
             ENV{ID_DEBUG_APPLIANCE}==\"?*\", TAG+=\"uaccess\"\n",
        )
        .unwrap();
        assert_eq!(
            find_system_adb_rule(std::slice::from_ref(&dir)),
            Some(dir.join("70-uaccess.rules"))
        );
        fs::write(
            dir.join("70-uaccess.rules"),
            "SUBSYSTEM==\"sound\", TAG+=\"uaccess\"\n",
        )
        .unwrap();
        assert_eq!(find_system_adb_rule(std::slice::from_ref(&dir)), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn working_access_passes_the_udev_check_whatever_grants_it() {
        let mut facts = healthy(Os::Linux);
        facts.udev_rule = None;
        facts.system_adb_rule = Some("/usr/lib/udev/rules.d/70-uaccess.rules".into());
        let checks = evaluate(&facts);
        let rule = find(&checks, "udev_rule");
        assert!(rule.ok && rule.fix.is_none(), "{rule:?}");
        assert!(
            rule.detail.contains("adb can open the Car Thing"),
            "{}",
            rule.detail
        );
        assert!(rule.detail.contains("70-uaccess.rules"), "{}", rule.detail);
        assert!(!rule.detail.contains("missing"));
        facts.system_adb_rule = None;
        let rule = find(&evaluate(&facts), "udev_rule").clone();
        assert!(rule.ok && rule.fix.is_none(), "{rule:?}");
        let checks = evaluate(&healthy(Os::Linux));
        let rule = find(&checks, "udev_rule");
        assert!(
            rule.detail
                .contains("via /usr/lib/udev/rules.d/60-tuxthing.rules")
        );
        facts.devices = Devices::Listed(Vec::new());
        let unknown = find(&evaluate(&facts), "udev_rule").clone();
        assert!(unknown.ok && unknown.fix.is_some(), "{unknown:?}");
        assert!(
            unknown.detail.contains("No Car Thing udev rule"),
            "{}",
            unknown.detail
        );
        facts.system_adb_rule = Some("/usr/lib/udev/rules.d/70-uaccess.rules".into());
        let unknown = find(&evaluate(&facts), "udev_rule").clone();
        assert!(unknown.ok && unknown.fix.is_none(), "{unknown:?}");
    }

    #[test]
    fn a_rule_that_does_not_work_yet_asks_for_a_reload_and_replug() {
        let mut facts = healthy(Os::Linux);
        facts.devices = Devices::Listed(parse_devices(
            "List of devices attached\n8550 no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-2 transport_id:1\n",
        ));
        let checks = evaluate(&facts);
        let rule = find(&checks, "udev_rule");
        assert!(rule.ok, "the car_thing check already fails");
        assert!(
            rule.fix
                .as_deref()
                .unwrap()
                .contains("udevadm control --reload")
        );
        assert!(!find(&checks, "car_thing").ok);
    }

    #[test]
    fn an_open_udev_rule_is_accepted_with_a_note() {
        let mut facts = healthy(Os::Linux);
        facts.udev_rule = Some(UdevRule {
            path: "/etc/udev/rules.d/60-tuxthing.rules".into(),
            everyone: true,
        });
        let checks = evaluate(&facts);
        let rule = find(&checks, "udev_rule");
        assert!(rule.ok, "not a failure");
        assert!(
            rule.detail.contains("adb can open the Car Thing"),
            "{}",
            rule.detail
        );
        assert!(rule.detail.contains("60-tuxthing.rules"), "{}", rule.detail);
        let fix = rule.fix.as_deref().unwrap();
        assert!(
            fix.contains("60-tuxthing.rules") && fix.contains("0666"),
            "{fix}"
        );
        assert_eq!(report(&checks)["problems"], 0);
    }

    #[test]
    fn prints_python_style_markers() {
        let checks = evaluate(&healthy(Os::Linux));
        let mut plain = Vec::new();
        print(&checks[..2], &mut plain, false).unwrap();
        let text = String::from_utf8(plain).unwrap();
        assert!(text.starts_with("  [ OK ] adb found (/usr/bin/adb)\n"));
        assert!(text.ends_with("No problems found\n"));
        let mut facts = healthy(Os::Linux);
        facts.adb = None;
        facts.devices = Devices::Unchecked;
        let mut plain = Vec::new();
        print(&evaluate(&facts), &mut plain, false).unwrap();
        let text = String::from_utf8(plain).unwrap();
        assert!(text.contains(
            "  [FAIL] adb not found\n         Install it: sudo pacman -S android-tools\n"
        ));
        assert!(text.ends_with("[FAIL] 2 problem(s), 0 warning(s)\n"));
    }

    #[test]
    fn serials_in_details_show_only_their_last_four_characters() {
        assert_eq!(masked("8551X0A1B2"), "…A1B2");
        assert_eq!(masked("8550"), "8550");
        let long = "8551X0A1B2";
        let mut facts = healthy(Os::Linux);
        facts.devices = Devices::Listed(parse_devices(&format!(
            "{long} device product:spotify-car-thing model:Car_Thing\n"
        )));
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": [long],
            "enrolled": [long],
            "needsReinstall": [long],
        })));
        facts.stored = vec![long.into()];
        facts.probe = Some(Probe::Failed(format!(
            "adb -s {long} shell: error: device '{long}' not found"
        )));
        let checks = evaluate(&facts);
        assert_eq!(
            find(&checks, "car_thing").detail,
            "Car Thing connected (…A1B2)"
        );
        for check in &checks {
            assert!(!check.detail.contains(long), "{check:?}");
        }
        let probe = find(&checks, "device_probe");
        assert!(!probe.ok);
        assert!(
            probe.detail.contains("adb -s …A1B2 shell"),
            "{}",
            probe.detail
        );
        assert!(
            find(&checks, "device_key")
                .fix
                .as_deref()
                .unwrap()
                .contains(&format!("--serial {long}")),
            "fixes keep the full serial so they can be run"
        );
        facts.devices = Devices::Listed(parse_devices(&format!("{long} unauthorized usb:1-2\n")));
        assert_eq!(
            find(&evaluate(&facts), "car_thing").detail,
            "Device …A1B2 is unauthorized"
        );
    }

    #[test]
    fn a_car_thing_that_is_neither_enrolled_nor_forwarded_is_not_probed() {
        let mut facts = healthy(Os::Linux);
        facts.channel = Channel::Answering(Link::default());
        facts.stored = Vec::new();
        assert_eq!(target(&facts), None);
        let checks = evaluate(&facts);
        for name in DEVICE_CHECKS {
            assert!(!names(&checks).contains(&name), "{name}");
        }
        let skipped = find(&checks, "device_probe");
        assert!(skipped.ok);
        assert!(skipped.detail.contains("not enrolled"));
        assert!(
            skipped
                .fix
                .as_deref()
                .unwrap()
                .contains("setup --serial 8550")
        );
        facts.channel = Channel::Offline("down".into());
        facts.stored = vec!["8550".into()];
        assert_eq!(
            target(&facts).as_deref(),
            Some("8550"),
            "enrolled per the store"
        );
        facts.stored = Vec::new();
        facts.channel = Channel::Answering(Link::from_status(&json!({"forwarding": ["8550"]})));
        assert_eq!(
            target(&facts).as_deref(),
            Some("8550"),
            "forwarded with --device"
        );
        facts.channel = Channel::Answering(Link::from_status(&json!({"named": ["8550"]})));
        assert_eq!(
            target(&facts).as_deref(),
            Some("8550"),
            "named with --device, not forwarded yet"
        );
        facts.channel = Channel::Answering(Link::from_status(&json!({"forwarding": ["8550"]})));
        facts.devices = Devices::Listed(parse_devices(
            "OTHER device product:spotify-car-thing model:Car_Thing\n8550 device product:spotify-car-thing model:Car_Thing\n",
        ));
        assert_eq!(
            target(&facts).as_deref(),
            Some("8550"),
            "the eligible one wins"
        );
        assert_eq!(
            find(&evaluate(&facts), "car_thing").detail,
            "Car Thing connected (8550)"
        );
        facts.devices = Devices::Listed(parse_devices("8550 device product:pixel model:Pixel\n"));
        assert_eq!(target(&facts), None, "not a Car Thing");
    }

    #[test]
    fn the_loader_must_carry_this_services_key() {
        let loader = |change: fn(&mut Installed)| find(&with(change), "loader").clone();
        let missing = loader(|i| i.loader = false);
        assert!(!missing.ok);
        assert_eq!(
            missing.fix.as_deref(),
            Some("Reinstall: tuxthing install-loader --serial 8550")
        );
        let other = loader(|i| i.loader_key = Some("cd34".into()));
        assert!(
            !other.ok && other.detail.contains("another device key"),
            "{other:?}"
        );
        let keyless = loader(|i| i.loader_key = None);
        assert!(
            !keyless.ok && keyless.detail.contains("no device key"),
            "{keyless:?}"
        );
        let unkeyed_service = loader(|i| {
            i.service_key = None;
            i.loader_key = None;
        });
        assert!(unkeyed_service.ok && unkeyed_service.fix.is_none());
        let stock = loader(|i| {
            i.loader = false;
            i.sleepd = false;
            i.sleepd_state = None;
            i.slot = Some("_b".into());
            i.stock_running = vec!["superbird".into()];
        });
        assert_eq!(
            stock.detail,
            "Car Thing is back on its stock software (system slot _b)"
        );
        assert!(
            stock
                .fix
                .as_deref()
                .unwrap()
                .contains("install-loader --serial 8550")
        );
    }

    #[test]
    fn the_sleep_daemon_must_be_installed_and_running() {
        let sleepd = |change: fn(&mut Installed)| find(&with(change), "sleepd").clone();
        let fix = Some("Reinstall it: tuxthing install-sleepd --serial 8550");
        let missing = sleepd(|i| i.sleepd = false);
        assert!(!missing.ok);
        assert_eq!(missing.fix.as_deref(), fix);
        let fatal = sleepd(|i| i.sleepd_state = Some("FATAL".into()));
        assert_eq!(fatal.detail, "Sleep daemon is FATAL");
        assert_eq!(fatal.fix.as_deref(), fix);
        let unloaded = sleepd(|i| i.sleepd_state = None);
        assert!(!unloaded.ok && unloaded.detail.contains("not loaded"));
        let unreadable = sleepd(|i| {
            i.supervisor = false;
            i.sleepd_state = None;
        });
        assert!(!unreadable.ok && unreadable.detail.contains("supervisorctl status"));
    }

    #[test]
    fn stock_daemons_must_be_stopped_and_stay_off() {
        let stock = |change: fn(&mut Installed)| find(&with(change), "stock_daemons").clone();
        let running = stock(|i| i.stock_running = vec!["superbird".into(), "swupdate".into()]);
        assert!(!running.ok);
        assert!(
            running
                .detail
                .starts_with("Stock daemons running: superbird, swupdate")
        );
        assert!(
            running
                .fix
                .as_deref()
                .unwrap()
                .contains("install-loader --serial 8550")
        );
        let autostart = stock(|i| i.stock_autostart = vec!["bluetoothd".into()]);
        assert!(autostart.ok && autostart.fix.is_some(), "a warning");
        assert!(autostart.detail.contains("start at next boot: bluetoothd"));
        let unknown = stock(|i| i.supervisor = false);
        assert!(unknown.ok && unknown.fix.is_some());
    }

    #[test]
    fn the_root_filesystem_must_be_read_only() {
        let root = |change: fn(&mut Installed)| find(&with(change), "root_fs").clone();
        let writable = root(|i| i.root = Some("rw,relatime".into()));
        assert!(!writable.ok);
        let fix = writable.fix.unwrap();
        assert!(fix.contains("Replug") && fix.contains("adb -s 8550 shell mount -o remount,ro /"));
        assert!(!root(|i| i.root = None).ok);
        assert!(root(|i| i.root = Some("ro".into())).ok);
    }

    #[test]
    fn the_clock_may_be_off_by_a_few_seconds() {
        let clock = |change: fn(&mut Installed)| find(&with(change), "clock").clone();
        assert_eq!(
            clock(|i| i.clock_skew = Some(-3)).detail,
            "Car Thing clock matches the PC (-3 s)"
        );
        let behind = clock(|i| i.clock_skew = Some(-3 * 3600));
        assert!(behind.ok && behind.fix.as_deref().unwrap().contains("Replug"));
        assert_eq!(behind.detail, "Car Thing clock is 3 hours behind the PC");
        assert_eq!(
            clock(|i| i.clock_skew = Some(6)).detail,
            "Car Thing clock is 6 s ahead of the PC"
        );
        assert_eq!(
            clock(|i| i.clock_skew = Some(400 * 86_400)).detail,
            "Car Thing clock is 400 days ahead of the PC"
        );
        let unknown = clock(|i| i.clock_skew = None);
        assert!(unknown.ok && unknown.fix.is_some());
    }

    #[test]
    fn the_page_must_be_connected_when_forwarded() {
        let mut facts = healthy(Os::Linux);
        facts.channel = Channel::ThisRequest(Link::from_status(&json!({
            "forwarding": ["8550"],
            "enrolled": ["8550"],
            "device": false,
        })));
        let screen = find(&evaluate(&facts), "screen").clone();
        assert!(!screen.ok);
        assert!(screen.fix.as_deref().unwrap().contains("replug"));
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": [],
            "enrolled": ["8550"],
            "device": false,
        })));
        assert!(
            !names(&evaluate(&facts)).contains(&"screen"),
            "the forwarding check explains it"
        );
        facts.probe = Some(Probe::Busy);
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": ["8550"],
            "device": true,
        })));
        let checks = evaluate(&facts);
        let busy = find(&checks, "device_probe");
        assert!(busy.ok && busy.fix.is_some());
        assert!(find(&checks, "screen").ok);
        assert!(!names(&checks).contains(&"loader"));
    }

    #[test]
    fn a_running_or_fresh_install_is_reported_as_busy_not_as_broken() {
        let mut facts = healthy(Os::Linux);
        facts.probe = Some(Probe::Read(Installed {
            loader_key: Some("old".into()),
            ..installed()
        }));
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": ["8550"],
            "enrolled": ["8550"],
            "installing": ["8550"],
            "device": false,
        })));
        let checks = evaluate(&facts);
        let busy = find(&checks, "device_probe");
        assert!(busy.ok && busy.detail.contains("installing"), "{busy:?}");
        assert!(busy.fix.as_deref().unwrap().contains("a few seconds"));
        assert!(!names(&checks).contains(&"loader"));
        assert!(!names(&checks).contains(&"screen"));
        assert!(checks.iter().all(|check| check.ok), "{checks:?}");
    }

    #[test]
    fn a_command_with_another_state_dir_than_the_service_is_flagged() {
        let mut facts = healthy(Os::Linux);
        facts.state_dir = Some("/home/u/.local/state/tuxthing".into());
        facts.channel = Channel::Answering(Link::from_status(&json!({
            "forwarding": ["8550"],
            "enrolled": ["8550"],
            "device": true,
            "stateDir": "/home/u/.local/state/tuxthing",
        })));
        assert!(!names(&evaluate(&facts)).contains(&"state_dir"));
        facts.state_dir = Some("/root/.local/state/tuxthing".into());
        let checks = evaluate(&facts);
        let check = find(&checks, "state_dir");
        assert!(check.ok && check.fix.as_deref().unwrap().contains("sudo"));
        assert!(check.detail.contains("/root/.local/state/tuxthing"));
    }

    #[test]
    fn the_scores_source_is_checked_only_while_sports_is_on() {
        let now = 10_000_000;
        let read = |sports: Value| Scores::from_status(&sports, now);
        assert_eq!(read(Value::Null), None);
        assert_eq!(read(json!({"enabled": false, "source": "off"})), None);
        let on = |source: &str, since: Value| {
            read(json!({"enabled": true, "source": source, "since": since}))
        };
        assert_eq!(on("ok", Value::Null), Some(Scores::NotNeeded));
        assert_eq!(on("ok", json!(9_000_000)), Some(Scores::Answering));
        let failing = on("failing", json!(9_280_000));
        assert_eq!(failing, Some(Scores::Failing { seconds: 720 }));

        let check = |scores| {
            let mut facts = healthy(Os::Linux);
            facts.channel = Channel::Answering(Link {
                scores,
                ..Link::default()
            });
            let checks = evaluate(&facts);
            checks.into_iter().find(|c| c.name == "sports_source")
        };
        assert_eq!(check(None), None);
        for fine in [Scores::NotNeeded, Scores::Answering] {
            let check = check(Some(fine)).unwrap();
            assert!(check.ok && check.fix.is_none(), "{check:?}");
        }
        let warned = check(failing).unwrap();
        assert!(warned.ok, "a warning, not a problem");
        assert_eq!(warned.detail, "ESPN's scores stopped answering 12 min ago");
        let fix = warned.fix.unwrap();
        assert!(fix.starts_with("Nothing to fix on this PC") && fix.contains("hides itself"));
        assert_eq!(time_ago(59), "less than a minute ago");
        assert_eq!(time_ago(7200), "2 hours ago");
    }
}
