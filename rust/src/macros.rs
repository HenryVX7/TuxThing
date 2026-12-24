use crate::config;
use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError},
    time::{Duration, SystemTime},
};
use tokio::{
    process::Child,
    sync::mpsc,
    task::JoinSet,
    time::{Instant, timeout},
};

pub const FILE_NAME: &str = "macros.toml";
pub const SLOTS: [u32; 3] = [1, 3, 4];
pub const FAIL_WINDOW: Duration = Duration::from_secs(10);
pub const RELOAD_INTERVAL: Duration = Duration::from_secs(5);
pub const TEST_WAIT: Duration = Duration::from_secs(2);
pub const SPAWN_FAILED: i32 = 127;
pub const COMMAND_CHANGED: &str = "Saved command changed. Reload settings before testing.";
const MAX_LABEL: usize = 200;
const MAX_COMMAND: usize = 4000;

pub type Reports = mpsc::UnboundedSender<Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    Sh,
    PowerShell,
}

impl Shell {
    pub const NATIVE: Shell = if cfg!(windows) {
        Shell::PowerShell
    } else {
        Shell::Sh
    };

    pub fn as_str(self) -> &'static str {
        match self {
            Shell::Sh => "sh",
            Shell::PowerShell => "powershell",
        }
    }

    pub fn default_file(self) -> &'static str {
        match self {
            Shell::Sh => SH_DEFAULT_FILE,
            Shell::PowerShell => POWERSHELL_DEFAULT_FILE,
        }
    }

    fn header(self) -> [&'static str; 3] {
        match self {
            Shell::Sh => SH_HEADER,
            Shell::PowerShell => POWERSHELL_HEADER,
        }
    }
}

const SH_DEFAULT_FILE: &str = r#"# tuxthing macros: long-press buttons 1, 3 and 4 on the Car Thing.
# Each command runs as `sh -c "<command>"` in your home directory, detached
# from the service. The file is reloaded automatically when it changes.
# The Car Thing runs them only while TuxThing controls are enabled.
#
# [macros.1]
# label = "Open Discord"
# command = "discord"
#
# [macros.3]
# label = "Screenshot"
# command = "spectacle -b -n"
#
# [macros.4]
# label = "Lock screen"
# command = "loginctl lock-session"
"#;

const POWERSHELL_DEFAULT_FILE: &str = r#"# tuxthing macros: long-press buttons 1, 3 and 4 on the Car Thing.
# Each command runs in Windows PowerShell (powershell.exe -NoProfile
# -NonInteractive) in your home folder, detached from the service and without
# a window. The file is reloaded automatically when it changes.
# The Car Thing runs them only while TuxThing controls are enabled.
#
# [macros.1]
# label = "Open Notepad"
# command = "Start-Process notepad"
#
# [macros.3]
# label = "Screenshot"
# command = "Start-Process ms-screenclip:"
#
# [macros.4]
# label = "Lock screen"
# command = "rundll32.exe user32.dll,LockWorkStation"
"#;

const SH_HEADER: [&str; 3] = [
    "# TuxThing macros: long-press buttons 1, 3 and 4 on the Car Thing.",
    "# Each command runs as `sh -c \"<command>\"` in your home directory, detached.",
    "# Edited by the settings page; safe to edit by hand (reloaded automatically).",
];

const POWERSHELL_HEADER: [&str; 3] = [
    "# TuxThing macros: long-press buttons 1, 3 and 4 on the Car Thing.",
    "# Each command runs in Windows PowerShell in your home folder, detached, without a window.",
    "# Edited by the settings page; safe to edit by hand (reloaded automatically).",
];

const PYTHON_WINDOWS_HEADERS: [[&str; 3]; 2] = [
    [
        "# tuxthing macros: long-press buttons 1, 3 and 4 on the Car Thing.",
        "# Macros are not supported on Windows yet: TuxThing keeps this file but",
        "# doesn't run its commands. The file is reloaded automatically when it changes.",
    ],
    [
        "# TuxThing macros: long-press buttons 1, 3 and 4 on the Car Thing.",
        "# Macros are not supported on Windows yet: TuxThing keeps them but doesn't run them.",
        "# Edited by the settings page; safe to edit by hand (reloaded automatically).",
    ],
];

fn after_line<'a>(text: &'a str, line: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(line)?;
    rest.strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .or_else(|| rest.is_empty().then_some(rest))
}

pub fn refreshed_header(text: &str, shell: Shell) -> Option<String> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    PYTHON_WINDOWS_HEADERS.iter().find_map(|stale| {
        let rest = stale
            .iter()
            .try_fold(text, |rest, line| after_line(rest, line))?;
        Some(if rest.trim().is_empty() {
            shell.default_file().replace('\n', newline)
        } else {
            shell.header().join(newline) + newline + rest
        })
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Macro {
    pub slot: u32,
    pub label: String,
    pub command: String,
}

pub fn parse(text: &str) -> Result<(BTreeMap<u32, Macro>, Vec<String>), toml::de::Error> {
    let data: toml::Table = toml::from_str(text)?;
    let mut macros = BTreeMap::new();
    let mut warnings = Vec::new();
    let Some(toml::Value::Table(table)) = data.get("macros") else {
        return Ok((macros, warnings));
    };
    for (key, entry) in table {
        let Ok(slot) = key.trim().parse::<u32>() else {
            warnings.push(format!("ignoring non-numeric slot {key:?}"));
            continue;
        };
        let toml::Value::Table(entry) = entry else {
            continue;
        };
        let command = match entry.get("command") {
            Some(toml::Value::String(command)) if !command.trim().is_empty() => command.clone(),
            _ => {
                warnings.push(format!("slot {slot} has no command"));
                continue;
            }
        };
        let label = match entry.get("label") {
            Some(toml::Value::String(label)) if !label.trim().is_empty() => label.trim().to_owned(),
            _ => format!("Macro {slot}"),
        };
        macros.insert(
            slot,
            Macro {
                slot,
                label,
                command,
            },
        );
    }
    Ok((macros, warnings))
}

pub fn dump(macros: &BTreeMap<u32, (String, String)>, shell: Shell) -> String {
    let mut lines: Vec<String> = shell.header().iter().map(|line| line.to_string()).collect();
    for (slot, (label, command)) in macros {
        lines.push(String::new());
        lines.push(format!("[macros.{slot}]"));
        if !label.is_empty() {
            lines.push(format!("label = {}", toml_string(label)));
        }
        lines.push(format!("command = {}", toml_string(command)));
    }
    lines.join("\n") + "\n"
}

fn toml_string(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

fn slots_text() -> String {
    SLOTS.map(|slot| slot.to_string()).join(", ")
}

#[derive(Default)]
struct Loaded {
    macros: BTreeMap<u32, Macro>,
    error: Option<String>,
}

type Seen = Option<SystemTime>;

struct Inner {
    path: PathBuf,
    cwd: PathBuf,
    fail_window: Duration,
    test_wait: Duration,
    file: Mutex<Seen>,
    loaded: Mutex<Loaded>,
    watchers: Mutex<JoinSet<()>>,
}

#[derive(Clone)]
pub struct Macros(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub fn macros_path() -> PathBuf {
    config::config_dir().join(FILE_NAME)
}

fn home() -> PathBuf {
    dirs::home_dir()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(std::env::temp_dir)
}

impl Default for Macros {
    fn default() -> Self {
        Self::new(macros_path(), home(), FAIL_WINDOW, TEST_WAIT)
    }
}

impl Macros {
    pub fn new(path: PathBuf, cwd: PathBuf, fail_window: Duration, test_wait: Duration) -> Self {
        Self(Arc::new(Inner {
            path,
            cwd,
            fail_window,
            test_wait,
            file: Mutex::default(),
            loaded: Mutex::default(),
            watchers: Mutex::new(JoinSet::new()),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.0.path
    }

    pub fn ensure_file(&self) -> Result<bool> {
        let path = &self.0.path;
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            config::create_private_dir(dir)?;
        }
        match config::create_private_file(path) {
            Ok(mut file) => {
                file.write_all(Shell::NATIVE.default_file().as_bytes())?;
                eprintln!("Macros: created {}", path.display());
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn refresh_header(&self) -> Result<bool> {
        let mut seen = lock(&self.0.file);
        let path = &self.0.path;
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(false);
        };
        let Some(updated) = refreshed_header(&text, Shell::NATIVE) else {
            return Ok(false);
        };
        let same_macros = match (parse(&text), parse(&updated)) {
            (Ok((before, _)), Ok((after, _))) => before == after,
            _ => false,
        };
        if !same_macros {
            return Ok(false);
        }
        config::write_atomic(path, &updated)?;
        *seen = None;
        Ok(true)
    }

    pub fn reload_if_changed(&self) -> bool {
        self.reload_locked(&mut lock(&self.0.file))
    }

    fn reload_unless_busy(&self) {
        let mut seen = match self.0.file.try_lock() {
            Ok(seen) => seen,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        self.reload_locked(&mut seen);
    }

    fn reload_locked(&self, seen: &mut Seen) -> bool {
        let path = &self.0.path;
        let Some(mtime) = modified(path) else {
            let forgotten = std::mem::take(&mut *lock(&self.0.loaded));
            if seen.take().is_some() || !forgotten.macros.is_empty() {
                eprintln!("Macros: {} is gone; no macros", path.display());
            }
            return false;
        };
        if *seen == Some(mtime) {
            return false;
        }
        *seen = Some(mtime);
        let parsed = fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| Ok(parse(&String::from_utf8_lossy(&bytes))?));
        match parsed {
            Ok((macros, warnings)) => {
                for warning in warnings {
                    eprintln!("Macros: {warning}");
                }
                eprintln!(
                    "Macros: loaded {} macro(s) from {}",
                    macros.len(),
                    path.display()
                );
                *lock(&self.0.loaded) = Loaded {
                    macros,
                    error: None,
                };
            }
            Err(e) => {
                eprintln!(
                    "Macros: cannot load {} (keeping previous macros): {e:#}",
                    path.display()
                );
                lock(&self.0.loaded).error = Some(format!("{e:#}"));
            }
        }
        true
    }

    pub fn get(&self, slot: u32) -> Option<Macro> {
        self.reload_unless_busy();
        lock(&self.0.loaded).macros.get(&slot).cloned()
    }

    fn slots_json(loaded: &Loaded) -> Value {
        let slots: Map<String, Value> = SLOTS
            .iter()
            .map(|slot| {
                let entry = loaded.macros.get(slot);
                (
                    slot.to_string(),
                    json!({
                        "label": entry.map_or("", |m| m.label.as_str()),
                        "command": entry.map_or("", |m| m.command.as_str()),
                    }),
                )
            })
            .collect();
        Value::Object(slots)
    }

    pub fn to_admin(&self) -> Value {
        self.reload_unless_busy();
        self.shown()
    }

    fn shown(&self) -> Value {
        let loaded = lock(&self.0.loaded);
        let mut shown = json!({
            "slots": Self::slots_json(&loaded),
            "shell": Shell::NATIVE.as_str(),
            "path": self.0.path.display().to_string(),
        });
        if let Some(error) = &loaded.error {
            shown["error"] = json!(error);
        }
        shown
    }

    pub fn save(&self, data: &Value) -> Result<Value> {
        let Value::Object(data) = data else {
            bail!("expected an object of slots");
        };
        let mut seen = lock(&self.0.file);
        self.reload_locked(&mut seen);
        let (mut current, unreadable) = {
            let loaded = lock(&self.0.loaded);
            let slots = loaded.macros.iter();
            let current: BTreeMap<u32, (String, String)> = slots
                .map(|(slot, m)| (*slot, (m.label.clone(), m.command.clone())))
                .collect();
            (current, loaded.error.is_some())
        };
        for (key, entry) in data {
            let slot = key
                .trim()
                .parse::<i64>()
                .map_err(|_| anyhow!("bad slot {key:?}"))?;
            let Some(slot) = u32::try_from(slot).ok().filter(|s| SLOTS.contains(s)) else {
                bail!("slot {slot} is not a macro slot ({})", slots_text());
            };
            let empty = Map::new();
            let entry = match entry {
                Value::Null => &empty,
                Value::Object(entry) => entry,
                _ => bail!("slot {slot} must be an object"),
            };
            let text = |name: &str| match entry.get(name) {
                None => Some(""),
                Some(Value::String(text)) => Some(text.as_str()),
                Some(_) => None,
            };
            let (Some(label), Some(command)) = (text("label"), text("command")) else {
                bail!("slot {slot}: label/command must be strings");
            };
            if label.chars().count() > MAX_LABEL || command.chars().count() > MAX_COMMAND {
                bail!("slot {slot}: too long");
            }
            if command.trim().is_empty() {
                current.remove(&slot);
            } else {
                current.insert(slot, (label.trim().to_owned(), command.to_owned()));
            }
        }
        let path = &self.0.path;
        let copy = unreadable.then(|| config::keep_copy(path)).transpose()?;
        config::write_atomic(path, &dump(&current, Shell::NATIVE))?;
        *seen = None;
        self.reload_locked(&mut seen);
        let mut saved = self.shown();
        if let Some(copy) = copy {
            let warning = format!(
                "{FILE_NAME} was unreadable, your version is kept as {}",
                copy.display()
            );
            eprintln!("Macros: {warning}");
            saved["warnings"] = json!([warning]);
        }
        Ok(saved)
    }

    pub fn run(&self, slot: u32, expected: Option<&str>, reports: &Reports) -> Result<bool> {
        let found = self.get(slot);
        if let Some(expected) = expected
            && found.as_ref().is_none_or(|m| m.command != expected)
        {
            bail!(COMMAND_CHANGED);
        }
        let Some(found) = found else {
            let _ = reports.send(json!({"type":"toast","text":format!("Macro {slot} not set")}));
            return Ok(false);
        };
        let base = json!({"type":"macro_result","slot":slot,"label":found.label});
        let report = |phase: &str, code: Option<i32>| {
            let mut message = base.clone();
            message["phase"] = json!(phase);
            if let Some(code) = code {
                message["code"] = json!(code);
            }
            message
        };
        let child = match spawn::detached(&found.command, &self.0.cwd) {
            Ok(child) => child,
            Err(e) => {
                eprintln!(
                    "Macros: macro {slot} ({}) failed to start: {e}",
                    found.label
                );
                let _ = reports.send(report("failed", Some(SPAWN_FAILED)));
                return Ok(false);
            }
        };
        eprintln!(
            "Macros: macro {slot} ({}) started: pid {}",
            found.label,
            child.id().unwrap_or_default()
        );
        let _ = reports.send(report("started", None));
        let failed = report("failed", None);
        let reports = reports.clone();
        let fail_window = self.0.fail_window;
        let mut watchers = lock(&self.0.watchers);
        while watchers.try_join_next().is_some() {}
        watchers.spawn(watch_exit(child, fail_window, failed, reports));
        Ok(true)
    }

    pub async fn test(&self, args: &Value) -> Result<Value> {
        let slot = match &args["slot"] {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
        .and_then(|slot| u32::try_from(slot).ok())
        .ok_or_else(|| anyhow!("bad slot"))?;
        let Value::String(expected) = &args["expected"] else {
            bail!("expected a saved command");
        };
        let (reports, mut received) = mpsc::unbounded_channel();
        self.run(slot, Some(expected), &reports)?;
        drop(reports);
        let deadline = Instant::now() + self.0.test_wait;
        while let Ok(Some(message)) = tokio::time::timeout_at(deadline, received.recv()).await {
            if message["phase"] == "failed" {
                return Ok(json!({"phase": "failed", "code": message["code"]}));
            }
        }
        Ok(json!({"phase": "started"}))
    }

    pub fn watch(&self) {
        let macros = self.clone();
        lock(&self.0.watchers).spawn(async move {
            let mut timer = tokio::time::interval(RELOAD_INTERVAL);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                let reloading = macros.clone();
                let _ = tokio::task::spawn_blocking(move || reloading.reload_if_changed()).await;
            }
        });
    }

    pub fn watchers(&self) -> usize {
        let mut watchers = lock(&self.0.watchers);
        while watchers.try_join_next().is_some() {}
        watchers.len()
    }

    pub async fn stop(&self) {
        let mut watchers = std::mem::take(&mut *lock(&self.0.watchers));
        watchers.shutdown().await;
    }
}

async fn watch_exit(mut child: Child, fail_window: Duration, mut failed: Value, reports: Reports) {
    match timeout(fail_window, child.wait()).await {
        Ok(Ok(status)) if !status.success() => {
            let code = spawn::exit_code(status);
            eprintln!(
                "Macros: macro {} ({}) exited with {code}",
                failed["slot"],
                failed["label"].as_str().unwrap_or_default()
            );
            failed["code"] = json!(code);
            let _ = reports.send(failed);
        }
        Ok(Ok(_)) | Err(_) => {}
        Ok(Err(e)) => eprintln!("Macros: cannot watch macro {}: {e}", failed["slot"]),
    }
}

fn null_stdio(command: &mut std::process::Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
}

#[cfg(unix)]
mod spawn {
    use super::null_stdio;
    use std::{
        io,
        os::unix::process::{CommandExt, ExitStatusExt},
        path::Path,
        process::ExitStatus,
    };
    use tokio::process::{Child, Command};

    const SWEEP_LIMIT: libc::c_int = 65536;

    fn open_file_limit() -> libc::c_int {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return 1024;
        }
        libc::c_int::try_from(limit.rlim_cur)
            .unwrap_or(SWEEP_LIMIT)
            .min(SWEEP_LIMIT)
    }

    #[cfg(target_os = "linux")]
    fn close_range_cloexec() -> bool {
        unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) == 0
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn close_range_cloexec() -> bool {
        false
    }

    fn close_on_exec_above_stdio(limit: libc::c_int) {
        if close_range_cloexec() {
            return;
        }
        for fd in 3..limit {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
            }
        }
    }

    pub fn detached(text: &str, cwd: &Path) -> io::Result<Child> {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(text).current_dir(cwd);
        null_stdio(&mut command);
        let limit = open_file_limit();
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                close_on_exec_above_stdio(limit);
                Ok(())
            });
        }
        Command::from(command).spawn()
    }

    pub fn exit_code(status: ExitStatus) -> i32 {
        status
            .code()
            .or_else(|| status.signal().map(|signal| -signal))
            .unwrap_or(1)
    }
}

#[cfg(windows)]
mod spawn {
    use super::null_stdio;
    use std::{
        io,
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::ExitStatus,
    };
    use tokio::process::{Child, Command};
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

    fn powershell() -> PathBuf {
        match std::env::var_os("SystemRoot").filter(|root| !root.is_empty()) {
            Some(root) => PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
            None => PathBuf::from("powershell.exe"),
        }
    }

    pub fn detached(text: &str, cwd: &Path) -> io::Result<Child> {
        let mut command = std::process::Command::new(powershell());
        command
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
            .arg(super::encoded_command(text))
            .current_dir(cwd)
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        null_stdio(&mut command);
        Command::from(command).spawn()
    }

    pub fn exit_code(status: ExitStatus) -> i32 {
        status.code().unwrap_or(1)
    }
}

pub fn encoded_command(text: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (i, &byte)| {
            word | (u32::from(byte) << (16 - 8 * i))
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((word >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "tuxthing-macros-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("cfg").join(FILE_NAME)
        }

        fn macros(&self, fail_window: Duration) -> Macros {
            Macros::new(
                self.file(),
                self.0.clone(),
                fail_window,
                Duration::from_millis(500),
            )
        }

        fn with(&self, text: &str, fail_window: Duration) -> Macros {
            self.write(text);
            Macros::new(
                self.file(),
                self.0.clone(),
                fail_window,
                Duration::from_millis(800),
            )
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn write(&self, text: &str) {
            let path = self.file();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let before = modified(&path);
            fs::write(&path, text).unwrap();
            if let Some(before) = before
                && modified(&path) == Some(before)
            {
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(before + Duration::from_millis(5))
                    .unwrap();
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn uncommented(text: &str) -> String {
        text.lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(rest)
                    if rest.starts_with('[')
                        || rest.starts_with("label = ")
                        || rest.starts_with("command = ") =>
                {
                    rest
                }
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn default_files_hold_valid_examples_for_every_slot() {
        for shell in [Shell::Sh, Shell::PowerShell] {
            let (commented, _) = parse(shell.default_file()).unwrap();
            assert!(commented.is_empty());
            let (macros, warnings) = parse(&uncommented(shell.default_file())).unwrap();
            assert!(warnings.is_empty());
            assert_eq!(macros.keys().copied().collect::<Vec<_>>(), SLOTS);
        }
        let (sh, _) = parse(&uncommented(Shell::Sh.default_file())).unwrap();
        assert_eq!(sh[&1].label, "Open Discord");
        assert_eq!(sh[&1].command, "discord");
    }

    #[test]
    fn default_file_is_created_and_never_overwritten() {
        let scratch = Scratch::new();
        let macros = scratch.macros(FAIL_WINDOW);
        assert!(macros.ensure_file().unwrap());
        assert_eq!(
            fs::read_to_string(scratch.file()).unwrap(),
            Shell::NATIVE.default_file()
        );
        assert_eq!(macros.get(1), None);
        scratch.write("[macros.1]\ncommand = \"true\"\n");
        assert!(!macros.ensure_file().unwrap());
        assert!(fs::read_to_string(scratch.file()).unwrap().contains("true"));
    }

    const PYTHON_WINDOWS_DEFAULT: &str = "# tuxthing macros: long-press buttons 1, 3 and 4 on the Car Thing.\r\n\
        # Macros are not supported on Windows yet: TuxThing keeps this file but\r\n\
        # doesn't run its commands. The file is reloaded automatically when it changes.\r\n";

    const PYTHON_WINDOWS_SAVED: &str = "# TuxThing macros: long-press buttons 1, 3 and 4 on the Car Thing.\r\n\
        # Macros are not supported on Windows yet: TuxThing keeps them but doesn't run them.\r\n\
        # Edited by the settings page; safe to edit by hand (reloaded automatically).\r\n\
        \r\n\
        [macros.1]\r\n\
        label = \"Caf\u{e9} \u{1f3b5}\"\r\n\
        command = \"Start-Process \\\"C:\\\\Program Files\\\\App\\\\app.exe\\\" -ArgumentList '--x'\"\r\n\
        \r\n\
        # my own note\r\n\
        [macros.4]\r\n\
        command = \"rundll32.exe user32.dll,LockWorkStation\\t\"\r\n";

    #[test]
    fn python_windows_headers_are_replaced_and_everything_else_kept() {
        let updated = refreshed_header(PYTHON_WINDOWS_SAVED, Shell::PowerShell).unwrap();
        let header = POWERSHELL_HEADER.join("\r\n") + "\r\n";
        assert_eq!(updated.strip_prefix(&header).unwrap(), {
            let stale = PYTHON_WINDOWS_HEADERS[1].join("\r\n") + "\r\n";
            PYTHON_WINDOWS_SAVED.strip_prefix(&stale).unwrap()
        });
        assert_eq!(
            parse(&updated).unwrap().0,
            parse(PYTHON_WINDOWS_SAVED).unwrap().0
        );
        assert_eq!(
            refreshed_header(PYTHON_WINDOWS_DEFAULT, Shell::PowerShell).unwrap(),
            POWERSHELL_DEFAULT_FILE.replace('\n', "\r\n")
        );
        let unix = PYTHON_WINDOWS_DEFAULT.replace("\r\n", "\n");
        assert_eq!(
            refreshed_header(unix.trim_end(), Shell::PowerShell).unwrap(),
            POWERSHELL_DEFAULT_FILE
        );
        let edited = PYTHON_WINDOWS_DEFAULT.to_owned() + "[macros.3]\r\ncommand = \"x\"\r\n";
        assert_eq!(
            refreshed_header(&edited, Shell::PowerShell).unwrap(),
            header + "[macros.3]\r\ncommand = \"x\"\r\n"
        );
    }

    #[test]
    fn other_headers_are_left_alone() {
        for shell in [Shell::Sh, Shell::PowerShell] {
            assert_eq!(refreshed_header(shell.default_file(), shell), None);
            let saved = dump(&BTreeMap::from([(1, ("A".into(), "a".into()))]), shell);
            assert_eq!(refreshed_header(&saved, shell), None);
        }
        let moved = format!("# mine\n{PYTHON_WINDOWS_DEFAULT}");
        assert_eq!(refreshed_header(&moved, Shell::PowerShell), None);
        let changed = PYTHON_WINDOWS_DEFAULT.replace("this file", "the file");
        assert_eq!(refreshed_header(&changed, Shell::PowerShell), None);
    }

    #[test]
    fn service_start_rewrites_a_python_windows_file_once() {
        let scratch = Scratch::new();
        scratch.write(PYTHON_WINDOWS_SAVED);
        let macros = scratch.macros(FAIL_WINDOW);
        let before = macros.get(1).unwrap();
        assert!(macros.refresh_header().unwrap());
        let text = fs::read_to_string(scratch.file()).unwrap();
        assert!(text.starts_with(&(Shell::NATIVE.header().join("\r\n") + "\r\n")));
        assert!(!text.contains("not supported"));
        assert!(text.ends_with(PYTHON_WINDOWS_SAVED.split_once("\r\n\r\n").unwrap().1));
        assert_eq!(macros.get(1).unwrap(), before);
        assert_eq!(
            macros.get(4).unwrap().command,
            "rundll32.exe user32.dll,LockWorkStation\t"
        );
        assert!(!macros.refresh_header().unwrap());
        assert_eq!(fs::read_to_string(scratch.file()).unwrap(), text);
    }

    #[test]
    fn service_start_leaves_unparseable_and_missing_files_alone() {
        let scratch = Scratch::new();
        let macros = scratch.macros(FAIL_WINDOW);
        assert!(!macros.refresh_header().unwrap());
        assert!(!scratch.file().exists());
        let broken = PYTHON_WINDOWS_SAVED.replace("[macros.4]", "[macros.4");
        scratch.write(&broken);
        assert!(!macros.refresh_header().unwrap());
        assert_eq!(fs::read_to_string(scratch.file()).unwrap(), broken);
    }

    #[test]
    fn parse_skips_bad_entries() {
        let (macros, warnings) = parse(
            "[macros.1]\nlabel = \"A\"\ncommand = \"a\"\n\
             [macros.x]\ncommand = \"b\"\n\
             [macros.3]\nlabel = \"no command\"\n\
             [macros.4]\ncommand = \"c\"\nlabel = \"  \"\n",
        )
        .unwrap();
        assert_eq!(macros.keys().copied().collect::<Vec<_>>(), [1, 4]);
        assert_eq!(macros[&4].label, "Macro 4");
        assert_eq!(warnings.len(), 2);
        assert!(parse("macros = 3").unwrap().0.is_empty());
        assert!(parse("[macros.1\nbroken").is_err());
    }

    #[test]
    fn dump_round_trips_awkward_text() {
        let mut slots = BTreeMap::new();
        slots.insert(
            3,
            (
                "Say \"hi\"".to_owned(),
                "echo 'a' \\ \"b\"\n\u{7f}é".to_owned(),
            ),
        );
        slots.insert(4, (String::new(), "true".to_owned()));
        for shell in [Shell::Sh, Shell::PowerShell] {
            let text = dump(&slots, shell);
            assert!(text.starts_with(shell.header()[0]));
            let (macros, _) = parse(&text).unwrap();
            assert_eq!(macros[&3].label, "Say \"hi\"");
            assert_eq!(macros[&3].command, slots[&3].1);
            assert_eq!(macros[&4].label, "Macro 4");
            assert!(!text.contains("label = \"\""));
        }
    }

    #[test]
    fn reloads_on_change_keeps_previous_on_bad_toml_and_forgets_a_deleted_file() {
        let scratch = Scratch::new();
        scratch.write("[macros.1]\nlabel = \"One\"\ncommand = \"true\"\n");
        let macros = scratch.macros(FAIL_WINDOW);
        assert_eq!(macros.get(1).unwrap().label, "One");
        scratch.write("[macros.1]\nlabel = \"Uno\"\ncommand = \"true\"\n");
        assert_eq!(macros.get(1).unwrap().label, "Uno");
        scratch.write("[macros.1\nbroken");
        assert_eq!(macros.get(1).unwrap().label, "Uno");
        fs::remove_file(scratch.file()).unwrap();
        assert_eq!(macros.get(1), None);
    }

    #[test]
    fn save_validates_writes_privately_and_keeps_other_slots() {
        let scratch = Scratch::new();
        scratch.write(
            "[macros.1]\nlabel = \"Fail\"\ncommand = \"exit 2\"\n[macros.7]\ncommand = \"x\"\n",
        );
        let macros = scratch.macros(FAIL_WINDOW);
        let shown = macros.to_admin();
        assert_eq!(
            shown["slots"],
            json!({
                "1": {"label": "Fail", "command": "exit 2"},
                "3": {"label": "", "command": ""},
                "4": {"label": "", "command": ""},
            })
        );
        assert_eq!(shown["shell"], Shell::NATIVE.as_str());
        assert_eq!(shown["path"], scratch.file().display().to_string());

        let saved = macros
            .save(&json!({
                "1": {"label": "", "command": " "},
                "3": {"label": " Say \"hi\" ", "command": "true"},
                "4": {"command": "exit 7"},
            }))
            .unwrap();
        assert_eq!(saved["slots"]["1"], json!({"label": "", "command": ""}));
        assert_eq!(
            saved["slots"]["3"],
            json!({"label": "Say \"hi\"", "command": "true"})
        );
        assert_eq!(
            saved["slots"]["4"],
            json!({"label": "Macro 4", "command": "exit 7"})
        );
        let on_disk = parse(&fs::read_to_string(scratch.file()).unwrap())
            .unwrap()
            .0;
        assert_eq!(on_disk.keys().copied().collect::<Vec<_>>(), [3, 4, 7]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(scratch.file()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let before = fs::read_to_string(scratch.file()).unwrap();
        for (bad, error) in [
            (json!([]), "expected an object of slots"),
            (json!({"x": {}}), "bad slot \"x\""),
            (
                json!({"2": {"command": "x"}}),
                "slot 2 is not a macro slot (1, 3, 4)",
            ),
            (json!({"3": "x"}), "slot 3 must be an object"),
            (
                json!({"3": {"command": 5}}),
                "slot 3: label/command must be strings",
            ),
            (
                json!({"3": {"command": "x".repeat(4001)}}),
                "slot 3: too long",
            ),
            (
                json!({"3": {"label": "é".repeat(201), "command": "x"}}),
                "slot 3: too long",
            ),
        ] {
            assert_eq!(macros.save(&bad).unwrap_err().to_string(), error);
        }
        assert_eq!(fs::read_to_string(scratch.file()).unwrap(), before);
        macros.save(&json!({"4": null})).unwrap();
        assert_eq!(macros.get(4), None);
        assert_eq!(macros.get(3).unwrap().command, "true");
    }

    #[test]
    fn saving_over_an_unreadable_file_keeps_a_copy() {
        let scratch = Scratch::new();
        let broken = "# mine\n[macros.3]\ncommand = \"a\"\n[macros.4";
        scratch.write(broken);
        let macros = scratch.macros(FAIL_WINDOW);
        let backup = scratch.file().with_file_name("macros.toml.bak");
        assert!(macros.save(&json!({"2": {"command": "b"}})).is_err());
        assert!(!backup.exists());
        let error = macros.to_admin()["error"].as_str().unwrap().to_owned();
        assert!(error.contains("line 4"), "{error}");

        let saved = macros.save(&json!({"1": {"command": "b"}})).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), broken);
        assert_eq!(saved["slots"]["1"]["command"], "b");
        assert_eq!(saved.get("error"), None);
        let warning = saved["warnings"][0].as_str().unwrap();
        assert!(warning.contains("macros.toml.bak"), "{warning}");
        let shown = macros.to_admin();
        assert_eq!((shown.get("error"), shown.get("warnings")), (None, None));
        let saved = macros.save(&json!({"4": {"command": "c"}})).unwrap();
        assert_eq!(saved.get("warnings"), None);
        assert_eq!(fs::read_to_string(&backup).unwrap(), broken);

        fs::remove_file(&backup).unwrap();
        fs::create_dir(&backup).unwrap();
        scratch.write("[macros.1\nmine");
        assert!(macros.save(&json!({"1": {"command": "d"}})).is_err());
        assert_eq!(
            fs::read_to_string(scratch.file()).unwrap(),
            "[macros.1\nmine"
        );
        assert_eq!(macros.get(1).unwrap().command, "b");
    }

    #[cfg(unix)]
    #[test]
    fn a_save_waiting_for_the_disk_does_not_hold_up_a_button() {
        use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
        let scratch = Scratch::new();
        let before = "[macros.1]\ncommand = \"a\"\n";
        scratch.write(before);
        let macros = scratch.macros(FAIL_WINDOW);
        assert_eq!(macros.get(1).unwrap().command, "a");
        fs::remove_file(scratch.file()).unwrap();
        let name = std::ffi::CString::new(scratch.file().as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let saver = macros.clone();
        let saving =
            std::thread::spawn(move || saver.save(&json!({"3": {"command": "b"}})).unwrap());
        let mut slow_disk = loop {
            let mut options = fs::File::options();
            options.write(true).custom_flags(libc::O_NONBLOCK);
            match options.open(scratch.file()) {
                Ok(file) => break file,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => std::thread::yield_now(),
                Err(e) => panic!("{e}"),
            }
        };
        let (answers, answered) = std::sync::mpsc::channel();
        let pressed = macros.clone();
        std::thread::spawn(move || {
            let _ = answers.send((pressed.get(1), pressed.to_admin()));
        });
        let answer = answered.recv_timeout(Duration::from_secs(60));
        slow_disk.write_all(before.as_bytes()).unwrap();
        drop(slow_disk);
        let saved = saving.join().unwrap();
        let (button, shown) = answer.expect("a button waited for the save");
        assert_eq!(button.unwrap().command, "a");
        assert_eq!(shown["slots"]["3"]["command"], "");
        assert_eq!(saved["slots"]["3"]["command"], "b");
        assert_eq!(macros.get(1).unwrap().command, "a");
    }

    #[test]
    fn encodes_powershell_commands_as_utf16_base64() {
        assert_eq!(encoded_command("exit 7"), "ZQB4AGkAdAAgADcA");
        assert_eq!(encoded_command("é✓"), "6QATJw==");
        assert_eq!(encoded_command(""), "");
    }

    async fn collect(received: &mut mpsc::UnboundedReceiver<Value>, count: usize) -> Vec<Value> {
        let mut out = Vec::new();
        while out.len() < count {
            match timeout(Duration::from_secs(5), received.recv()).await {
                Ok(Some(message)) => out.push(message),
                _ => break,
            }
        }
        out
    }

    #[tokio::test]
    async fn unconfigured_slot_toasts() {
        let scratch = Scratch::new();
        let macros = scratch.macros(FAIL_WINDOW);
        macros.ensure_file().unwrap();
        let (reports, mut received) = mpsc::unbounded_channel();
        assert!(!macros.run(3, None, &reports).unwrap());
        assert_eq!(
            collect(&mut received, 1).await,
            [json!({"type": "toast", "text": "Macro 3 not set"})]
        );
        assert_eq!(macros.watchers(), 0);
    }

    #[tokio::test]
    async fn the_expected_command_must_match_the_saved_one() {
        let scratch = Scratch::new();
        scratch.write("[macros.4]\ncommand = \"exit 7\"\n");
        let macros = scratch.macros(FAIL_WINDOW);
        let (reports, mut received) = mpsc::unbounded_channel();
        let error = macros.run(4, Some("true"), &reports).unwrap_err();
        assert_eq!(error.to_string(), COMMAND_CHANGED);
        let error = macros.run(1, Some(""), &reports).unwrap_err();
        assert_eq!(error.to_string(), COMMAND_CHANGED);
        drop(reports);
        assert!(received.recv().await.is_none());
        let error = macros
            .test(&json!({"slot": 4, "expected": "true"}))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), COMMAND_CHANGED);
        for args in [json!({"slot": 4}), json!({"slot": 4, "expected": null})] {
            let error = macros.test(&args).await.unwrap_err();
            assert_eq!(error.to_string(), "expected a saved command");
        }
        let error = macros.test(&json!({"slot": true, "expected": "x"})).await;
        assert_eq!(error.unwrap_err().to_string(), "bad slot");
    }

    #[cfg(unix)]
    mod run {
        use super::*;

        async fn messages(
            received: &mut mpsc::UnboundedReceiver<Value>,
            within: Duration,
        ) -> Vec<Value> {
            let mut out = Vec::new();
            let deadline = Instant::now() + within;
            while let Ok(Some(message)) = tokio::time::timeout_at(deadline, received.recv()).await {
                out.push(message);
            }
            out
        }

        async fn read_when_written(path: &Path) -> String {
            for _ in 0..250 {
                if let Ok(text) = fs::read_to_string(path)
                    && text.ends_with('\n')
                {
                    return text;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("{} was never written", path.display());
        }

        fn alive(pid: u32) -> bool {
            match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(stat) => !stat
                    .rsplit_once(')')
                    .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
                Err(_) => false,
            }
        }

        fn exists(pid: u32) -> bool {
            Path::new(&format!("/proc/{pid}")).exists()
        }

        #[tokio::test]
        async fn success_reports_started_only_and_runs_in_the_working_directory() {
            let scratch = Scratch::new();
            let marker = scratch.path("ran");
            let macros = scratch.with(
                &format!(
                    "[macros.1]\nlabel = \"Touch\"\ncommand = \"pwd > '{}'\"\n",
                    marker.display()
                ),
                Duration::from_secs(1),
            );
            let (reports, mut received) = mpsc::unbounded_channel();
            assert!(macros.run(1, None, &reports).unwrap());
            drop(reports);
            assert_eq!(
                messages(&mut received, Duration::from_secs(3)).await,
                [json!({"type": "macro_result", "slot": 1, "label": "Touch", "phase": "started"})]
            );
            assert_eq!(
                read_when_written(&marker).await.trim(),
                scratch.0.display().to_string()
            );
            assert_eq!(macros.watchers(), 0);
        }

        #[tokio::test]
        async fn failure_within_the_window_reports_the_exit_code() {
            let scratch = Scratch::new();
            let macros = scratch.with(
                "[macros.4]\nlabel = \"Nope\"\ncommand = \"sleep 0.2; exit 3\"\n\
                 [macros.1]\ncommand = \"false\"\n\
                 [macros.3]\ncommand = \"definitely-not-a-command-xyz\"\n",
                Duration::from_secs(3),
            );
            let (reports, mut received) = mpsc::unbounded_channel();
            for slot in [4, 1, 3] {
                assert!(macros.run(slot, None, &reports).unwrap());
            }
            drop(reports);
            let all = messages(&mut received, Duration::from_secs(4)).await;
            assert_eq!(all.len(), 6, "{all:?}");
            assert!(all.contains(&json!({"type": "macro_result", "slot": 4, "label": "Nope", "phase": "failed", "code": 3})));
            assert!(all.contains(&json!({"type": "macro_result", "slot": 1, "label": "Macro 1", "phase": "failed", "code": 1})));
            assert!(all.contains(&json!({"type": "macro_result", "slot": 3, "label": "Macro 3", "phase": "failed", "code": 127})));
            let first_nope = all.iter().position(|m| m["slot"] == 4).unwrap();
            assert_eq!(all[first_nope]["phase"], "started");
        }

        #[tokio::test]
        async fn a_signal_is_reported_as_a_negative_code() {
            let scratch = Scratch::new();
            let macros = scratch.with(
                "[macros.1]\ncommand = \"kill -9 $$\"\n",
                Duration::from_secs(3),
            );
            assert_eq!(
                macros
                    .test(&json!({"slot": 1, "expected": "kill -9 $$"}))
                    .await
                    .unwrap(),
                json!({"phase": "failed", "code": -9})
            );
        }

        #[tokio::test]
        async fn failure_after_the_window_is_not_reported_and_the_process_is_reaped() {
            let scratch = Scratch::new();
            let pid_file = scratch.path("pid");
            let macros = scratch.with(
                &format!(
                    "[macros.1]\ncommand = \"echo $$ > '{}'; sleep 0.4; false\"\n",
                    pid_file.display()
                ),
                Duration::from_millis(100),
            );
            let (reports, mut received) = mpsc::unbounded_channel();
            assert!(macros.run(1, None, &reports).unwrap());
            drop(reports);
            let pid: u32 = read_when_written(&pid_file).await.trim().parse().unwrap();
            let phases: Vec<_> = messages(&mut received, Duration::from_secs(1))
                .await
                .into_iter()
                .map(|m| m["phase"].clone())
                .collect();
            assert_eq!(phases, [json!("started")]);
            assert_eq!(macros.watchers(), 0);
            for _ in 0..100 {
                if !exists(pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!exists(pid), "pid {pid} was not reaped");
        }

        #[tokio::test]
        async fn runs_in_its_own_session_without_inherited_descriptors() {
            let scratch = Scratch::new();
            let out = scratch.path("ids");
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let leaked = unsafe {
                libc::fcntl(
                    std::os::fd::AsRawFd::as_raw_fd(&listener),
                    libc::F_DUPFD,
                    900,
                )
            };
            assert!(leaked >= 900);
            let macros = scratch.with(
                &format!(
                    "[macros.1]\ncommand = \"echo $$ $(sed 's/.*) //' /proc/$$/stat | cut -d' ' -f4) $(ls /proc/$$/fd | tr '\\\\n' ' ') > '{}'\"\n",
                    out.display()
                ),
                Duration::from_secs(2),
            );
            let (reports, _received) = mpsc::unbounded_channel();
            assert!(macros.run(1, None, &reports).unwrap());
            let text = read_when_written(&out).await;
            unsafe { libc::close(leaked) };
            let mut fields = text.split_whitespace();
            let pid = fields.next().unwrap();
            let sid = fields.next().unwrap();
            assert_eq!(pid, sid);
            assert_ne!(sid.parse::<i32>().unwrap(), unsafe { libc::getsid(0) });
            let fds: Vec<i32> = fields.map(|fd| fd.parse().unwrap()).collect();
            assert!(fds.contains(&0) && fds.contains(&2), "{fds:?}");
            assert!(!fds.contains(&leaked), "{fds:?}");
            macros.stop().await;
        }

        #[tokio::test]
        async fn stopping_ends_the_watchers_but_not_the_macros() {
            let scratch = Scratch::new();
            let marker = scratch.path("survived");
            let pid_file = scratch.path("pid");
            let macros = scratch.with(
                &format!(
                    "[macros.1]\ncommand = \"echo $$ > '{}'; sleep 0.5; echo yes > '{}'\"\n",
                    pid_file.display(),
                    marker.display()
                ),
                Duration::from_secs(30),
            );
            macros.watch();
            let (reports, mut received) = mpsc::unbounded_channel();
            assert!(macros.run(1, None, &reports).unwrap());
            drop(reports);
            let pid: u32 = read_when_written(&pid_file).await.trim().parse().unwrap();
            assert_eq!(macros.watchers(), 2);
            macros.stop().await;
            assert_eq!(macros.watchers(), 0);
            assert!(alive(pid));
            assert_eq!(read_when_written(&marker).await, "yes\n");
            assert_eq!(collect_phases(&mut received).await, ["started"]);
        }

        async fn collect_phases(received: &mut mpsc::UnboundedReceiver<Value>) -> Vec<String> {
            messages(received, Duration::from_secs(1))
                .await
                .into_iter()
                .map(|m| m["phase"].as_str().unwrap_or_default().to_owned())
                .collect()
        }

        #[tokio::test]
        async fn the_admin_test_waits_briefly_for_a_failure() {
            let scratch = Scratch::new();
            let macros = scratch.with(
                "[macros.3]\nlabel = \"ok\"\ncommand = \"sleep 1\"\n\
                 [macros.4]\ncommand = \"exit 7\"\n\
                 [macros.1]\ncommand = \"true\"\n",
                Duration::from_secs(10),
            );
            let started = Instant::now();
            assert_eq!(
                macros
                    .test(&json!({"slot": "4", "expected": "exit 7"}))
                    .await
                    .unwrap(),
                json!({"phase": "failed", "code": 7})
            );
            assert_eq!(
                macros
                    .test(&json!({"slot": 1, "expected": "true"}))
                    .await
                    .unwrap(),
                json!({"phase": "started"})
            );
            assert!(started.elapsed() < Duration::from_millis(700));
            assert_eq!(
                macros
                    .test(&json!({"slot": 3, "expected": "sleep 1"}))
                    .await
                    .unwrap(),
                json!({"phase": "started"})
            );
            scratch.write("");
            let error = macros
                .test(&json!({"slot": 3, "expected": "sleep 1"}))
                .await;
            assert_eq!(error.unwrap_err().to_string(), COMMAND_CHANGED);
            macros.stop().await;
        }
    }

    #[cfg(windows)]
    mod powershell {
        use super::*;

        fn file(commands: &[(u32, &str)]) -> String {
            let slots = commands
                .iter()
                .map(|(slot, command)| (*slot, (String::new(), command.to_string())))
                .collect();
            dump(&slots, Shell::PowerShell)
        }

        #[tokio::test]
        async fn exit_codes_come_back_from_powershell() {
            let scratch = Scratch::new();
            let macros = scratch.with(
                &file(&[
                    (1, "exit 7"),
                    (3, "$null = 1"),
                    (4, "definitely-not-a-command-xyz"),
                ]),
                Duration::from_secs(10),
            );
            assert_eq!(
                macros
                    .test(&json!({"slot": 1, "expected": "exit 7"}))
                    .await
                    .unwrap(),
                json!({"phase": "failed", "code": 7})
            );
            assert_eq!(
                macros
                    .test(&json!({"slot": 3, "expected": "$null = 1"}))
                    .await
                    .unwrap(),
                json!({"phase": "started"})
            );
            assert_eq!(
                macros
                    .test(&json!({"slot": 4, "expected": "definitely-not-a-command-xyz"}))
                    .await
                    .unwrap(),
                json!({"phase": "failed", "code": 1})
            );
            macros.stop().await;
        }

        #[tokio::test]
        async fn runs_in_the_working_directory_with_quotes_intact() {
            let scratch = Scratch::new();
            let marker = scratch.path("ran.txt");
            let command = format!(
                "(Get-Location).Path + ' \"q\" é' | Set-Content -Encoding UTF8 -LiteralPath '{}'",
                marker.display()
            );
            let macros = scratch.with(&file(&[(1, &command)]), Duration::from_secs(10));
            let reply = macros
                .test(&json!({"slot": 1, "expected": command}))
                .await
                .unwrap();
            assert_eq!(reply, json!({"phase": "started"}));
            let mut text = String::new();
            for _ in 0..250 {
                if let Ok(found) = fs::read_to_string(&marker)
                    && found.ends_with('\n')
                {
                    text = found;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(
                text.trim_start_matches('\u{feff}').trim_end(),
                format!("{} \"q\" é", scratch.0.display())
            );
            macros.stop().await;
        }
    }
}
