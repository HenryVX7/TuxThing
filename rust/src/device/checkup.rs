use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Result, bail};
use tokio::{sync::Mutex, time::timeout};
use tuxthing::doctor::{Installed, Probe, ProbeFuture, Prober};

use super::{
    adb::{Adb, COMMAND_TIMEOUT, valid_serial},
    install::{Layout, SLEEPD_NAME, STOCK_DAEMONS},
    store::{Credential, Store},
};

const BUSY_WAIT: Duration = Duration::from_secs(2);
const ACTIVE_STATES: [&str; 3] = ["RUNNING", "STARTING", "BACKOFF"];
const KEY_ID_MAX: usize = 64;
const ANSWER_SHOWN: usize = 200;

#[derive(Clone)]
pub struct Checkup {
    adb: Adb,
    store: Store,
    layout: Layout,
    busy: Option<Arc<Mutex<()>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub before_ms: u128,
    pub after_ms: u128,
}

impl Window {
    fn skew(self, device_s: u64) -> i64 {
        let earliest = i64::try_from(self.before_ms / 1000).unwrap_or(i64::MAX);
        let latest = i64::try_from(self.after_ms / 1000).unwrap_or(i64::MAX);
        let device = i64::try_from(device_s).unwrap_or(i64::MAX);
        if device < earliest {
            device - earliest
        } else if device > latest {
            device - latest
        } else {
            0
        }
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn flag(value: &str) -> Option<bool> {
    match value {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

fn name_like(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
}

fn mount_options(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 256
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b",=_.:-".contains(&b))
}

fn supervisor_true(value: &str) -> bool {
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "false" | "no" | "off" | "0"
    )
}

pub fn parse(text: &str, window: Window) -> Result<Installed> {
    let mut loader = None;
    let mut sleepd = None;
    let mut installed = Installed::default();
    let mut states = BTreeMap::new();
    let mut sections = BTreeSet::new();
    let mut autostart = BTreeMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match key {
            "loader" => loader = flag(value),
            "sleepd" => sleepd = flag(value),
            "loader_key" => {
                installed.loader_key = (!value.is_empty()
                    && value.len() <= KEY_ID_MAX
                    && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| value.to_owned());
            }
            "slot" if matches!(value, "_a" | "_b") => installed.slot = Some(value.to_owned()),
            "root" if mount_options(value) => {
                installed.root = Some(value.to_owned());
            }
            "clock" => installed.clock_skew = value.parse().ok().map(|s| window.skew(s)),
            _ => {
                if let Some(program) = key.strip_prefix("state.").filter(|p| name_like(p)) {
                    if !value.is_empty()
                        && value.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
                    {
                        states.insert(program.to_owned(), value.to_owned());
                    }
                } else if let Some(program) = key.strip_prefix("program.").filter(|p| name_like(p))
                {
                    sections.insert(program.to_owned());
                } else if let Some(program) =
                    key.strip_prefix("autostart.").filter(|p| name_like(p))
                {
                    autostart.insert(program.to_owned(), supervisor_true(value));
                }
            }
        }
    }
    let (Some(loader), Some(sleepd)) = (loader, sleepd) else {
        let shown: String = text.trim().chars().take(ANSWER_SHOWN).collect();
        bail!("unreadable answer: {shown}");
    };
    installed.loader = loader;
    installed.sleepd = sleepd;
    installed.supervisor = !states.is_empty();
    installed.sleepd_state = states.get(SLEEPD_NAME).cloned();
    installed.stock_running = STOCK_DAEMONS
        .into_iter()
        .filter(|program| {
            states
                .get(*program)
                .is_some_and(|state| ACTIVE_STATES.contains(&state.as_str()))
        })
        .map(str::to_owned)
        .collect();
    installed.stock_autostart = STOCK_DAEMONS
        .into_iter()
        .filter(|program| {
            sections.contains(*program) && autostart.get(*program).copied().unwrap_or(true)
        })
        .map(str::to_owned)
        .collect();
    Ok(installed)
}

impl Checkup {
    pub fn new(adb: Adb, store: Store, layout: Layout, busy: Option<Arc<Mutex<()>>>) -> Self {
        Self {
            adb,
            store,
            layout,
            busy,
        }
    }

    pub fn platform(store: Store) -> Self {
        Self::new(Adb::platform(), store, Layout::default(), None)
    }

    fn service_key(&self, serial: &str) -> Option<String> {
        match self.store.devices().ok()?.remove(serial)? {
            Credential::Key(secret) => Some(secret.id()),
            Credential::Pending | Credential::Legacy => None,
        }
    }

    async fn run(&self, serial: &str) -> Probe {
        if !valid_serial(serial) {
            return Probe::Failed(format!("invalid serial {serial:?}"));
        }
        let _guard = match &self.busy {
            Some(busy) => match timeout(BUSY_WAIT, busy.clone().lock_owned()).await {
                Ok(guard) => Some(guard),
                Err(_) => return Probe::Busy,
            },
            None => None,
        };
        let before_ms = now_ms();
        let answer = self
            .adb
            .shell(serial, &self.layout.checkup(), COMMAND_TIMEOUT)
            .await;
        let window = Window {
            before_ms,
            after_ms: now_ms(),
        };
        match answer.and_then(|text| parse(&text, window)) {
            Ok(installed) => Probe::Read(Installed {
                service_key: self.service_key(serial),
                ..installed
            }),
            Err(error) => Probe::Failed(format!("{error:#}")),
        }
    }
}

impl Prober for Checkup {
    fn enrolled(&self) -> Vec<String> {
        self.store
            .enrolled()
            .map(|serials| serials.into_iter().collect())
            .unwrap_or_default()
    }

    fn probe<'a>(&'a self, serial: &'a str) -> ProbeFuture<'a> {
        Box::pin(self.run(serial))
    }
}

#[cfg(all(test, unix))]
mod tests;
