use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::Mutex;
use tuxthing::doctor::{USB_PRODUCT, USB_VENDOR};

use super::{
    adb::{Adb, Listing},
    store::Store,
};

const ADB_INTERFACE: [(&str, &str); 3] = [
    ("bInterfaceClass", "ff"),
    ("bInterfaceSubClass", "42"),
    ("bInterfaceProtocol", "01"),
];
const FIRST_RETRY: u32 = 3;
const LAST_RETRY: u32 = 30;

#[derive(Clone)]
pub struct Usb {
    devices: PathBuf,
    nodes: PathBuf,
}

fn attribute(dir: &Path, name: &str) -> Option<String> {
    let text = fs::read_to_string(dir.join(name)).ok()?;
    Some(text.trim().to_owned())
}

#[cfg(unix)]
fn accessible(node: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(node.as_os_str().as_bytes())
        .is_ok_and(|node| unsafe { libc::access(node.as_ptr(), libc::R_OK | libc::W_OK) } == 0)
}

#[cfg(not(unix))]
fn accessible(_: &Path) -> bool {
    false
}

impl Usb {
    pub fn system() -> Option<Self> {
        super::refuse_in_tests("USB devices");
        cfg!(target_os = "linux").then(|| Self {
            devices: "/sys/bus/usb/devices".into(),
            nodes: "/dev/bus/usb".into(),
        })
    }

    fn car_things(&self) -> BTreeMap<String, PathBuf> {
        let names: Vec<String> = fs::read_dir(&self.devices)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names
            .iter()
            .filter(|name| !name.contains(':'))
            .filter_map(|name| {
                let interfaces = format!("{name}:");
                let device = self.car_thing(&self.devices.join(name))?;
                names
                    .iter()
                    .filter(|name| name.starts_with(&interfaces))
                    .any(|name| self.speaks_adb(name))
                    .then_some(device)
            })
            .collect()
    }

    fn car_thing(&self, dir: &Path) -> Option<(String, PathBuf)> {
        let ours = attribute(dir, "idVendor")? == USB_VENDOR
            && attribute(dir, "idProduct")? == USB_PRODUCT;
        if !ours {
            return None;
        }
        let number = |name| attribute(dir, name)?.parse::<u32>().ok();
        let node = self
            .nodes
            .join(format!("{:03}", number("busnum")?))
            .join(format!("{:03}", number("devnum")?));
        accessible(&node).then_some((attribute(dir, "serial")?, node))
    }

    fn speaks_adb(&self, interface: &str) -> bool {
        let dir = self.devices.join(interface);
        ADB_INTERFACE
            .iter()
            .all(|(name, value)| attribute(&dir, name).as_deref() == Some(value))
    }
}

pub struct Watch {
    adb: Adb,
    store: Store,
    usb: Option<Usb>,
    busy: Arc<Mutex<()>>,
    wait: Duration,
    missing: BTreeMap<String, PathBuf>,
    since: Instant,
    restarts: u32,
    next: Option<Instant>,
    blocked: bool,
}

impl Watch {
    pub fn new(
        adb: Adb,
        store: Store,
        usb: Option<Usb>,
        busy: Arc<Mutex<()>>,
        wait: Duration,
    ) -> Self {
        Self {
            adb,
            store,
            usb,
            busy,
            wait,
            missing: BTreeMap::new(),
            since: Instant::now(),
            restarts: 0,
            next: None,
            blocked: false,
        }
    }

    pub fn interrupted(&mut self) {
        self.missing.clear();
    }

    pub fn reset(&mut self) {
        self.missing.clear();
        self.restarts = 0;
        self.next = None;
        self.blocked = false;
    }

    pub async fn check(
        &mut self,
        listing: &Listing,
        wanted: impl Iterator<Item = &String>,
        now: Instant,
    ) {
        let unlisted: Vec<&String> = wanted
            .filter(|serial| !listing.entries.iter().any(|entry| entry.serial == **serial))
            .collect();
        let Some(usb) = self.usb.clone().filter(|_| !unlisted.is_empty()) else {
            return self.reset();
        };
        let mut missing = tokio::task::spawn_blocking(move || usb.car_things())
            .await
            .unwrap_or_default();
        missing.retain(|serial, _| unlisted.contains(&serial));
        if missing.is_empty() {
            return self.reset();
        }
        if self.missing != missing || listing.restarted {
            self.missing = missing;
            self.since = now;
        }
        if now < self.since + self.wait || self.next.is_some_and(|next| now < next) {
            return;
        }
        for serial in self.missing.keys() {
            tuxthing::logs::hide_serial(serial);
        }
        if listing.entries.is_empty() {
            self.restart(now).await;
        } else if !self.blocked {
            self.blocked = true;
            log::warn!(
                "Car Thing {}: on USB, but adb does not list it. Restarting the adb server may \
                 help, but would disconnect the other devices adb lists; run adb kill-server \
                 when they are not in use, or replug the Car Thing",
                self.serials()
            );
        }
    }

    fn serials(&self) -> String {
        let serials: Vec<&str> = self.missing.keys().map(String::as_str).collect();
        serials.join(", ")
    }

    async fn restart(&mut self, now: Instant) {
        let Ok(_busy) = self.busy.clone().try_lock_owned() else {
            return;
        };
        let mut held = Vec::new();
        for serial in self.missing.keys() {
            match self.store.try_lock_install(serial) {
                Ok(Some(lock)) => held.push(lock),
                Ok(None) | Err(_) => return,
            }
        }
        match self.adb.devices().await {
            Ok(listing) if listing.entries.is_empty() && !listing.restarted => {}
            Ok(_) | Err(_) => return,
        }
        let serials = self.serials();
        if self.restarts == 0 {
            log::warn!(
                "Car Thing {serials}: on USB, but adb has not listed it for {} s; restarting the \
                 adb server",
                (now - self.since).as_secs()
            );
        } else {
            log::warn!(
                "Car Thing {serials}: still not listed after restarting the adb server; another \
                 program may be using it (DeskThing runs its own adb). Restarting it again"
            );
        }
        let delay = self.wait * (FIRST_RETRY << self.restarts.min(4)).min(LAST_RETRY);
        self.restarts += 1;
        self.next = Some(now + delay);
        if let Err(error) = self.adb.restart_server().await {
            log::warn!("Car Thing {serials}: {error:#}");
        }
    }
}

#[cfg(all(test, unix))]
pub mod tests;
