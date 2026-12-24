use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{
        Arc, Mutex as StdMutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, OwnedMutexGuard, oneshot, watch},
    time::{sleep, sleep_until, timeout},
};
use tuxthing::{
    config,
    doctor::{self, Os},
};

use super::{
    adb::{Adb, Listing, NO_PERMISSIONS, ServerWatch, valid_serial},
    checkup::Checkup,
    control::{OUTDATED, Power, parse_info},
    forward::{self, Bound, Links},
    install::{Installer, Kind, Probe, Recovery, Timings, describe},
    key::{Tag, Verifier},
    ownership::Ownership,
    store::{Credential, Store},
    stuck::{self, Usb},
};

const CLOCK_TIMEOUT: Duration = Duration::from_secs(5);
const CLOCK_LIMIT: Duration = Duration::from_secs(10);
const PROBE_LIMIT: Duration = Duration::from_secs(15);
const BACKLIGHT_TIMEOUT: Duration = Duration::from_secs(10);
const INFO_TIMEOUT: Duration = Duration::from_secs(8);
const INFO_LIMIT: Duration = Duration::from_secs(10);
const INFO_WAIT: Duration = Duration::from_secs(4);
const POWER_TIMEOUT: Duration = Duration::from_secs(8);
const POWER_LIMIT: Duration = Duration::from_secs(10);
const POWER_GONE_POLL: Duration = Duration::from_millis(500);
const READ_ONLY: &str = "Controls are read-only";
const BUSY: &str = "another Car Thing operation is running; try again shortly";
const DRAIN: Duration = Duration::from_secs(60);
const SETTLE: Duration = Duration::from_secs(20);
const LIST_MISSES: u32 = 2;
const RECENT_LIST: Duration = Duration::from_secs(2);
const RECOVER_RETRY_MAX: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug)]
pub struct Pace {
    pub poll: Duration,
    pub relist: Duration,
    pub max_retry: Duration,
    pub clock_resync: Duration,
    pub sleepd_debounce: Duration,
    pub brightness_debounce: Duration,
    pub preview: Duration,
    pub power_wait: Duration,
    pub stuck_wait: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(2),
            relist: Duration::from_secs(30),
            max_retry: Duration::from_secs(30),
            clock_resync: Duration::from_secs(4 * 3600),
            sleepd_debounce: Duration::from_millis(1500),
            brightness_debounce: Duration::from_millis(300),
            preview: Duration::from_secs(10),
            power_wait: Duration::from_secs(8),
            stuck_wait: Duration::from_secs(20),
        }
    }
}

pub fn clock_command(epoch: u64) -> String {
    format!(
        "{{ date -u -s @{epoch} || date -u -D %s -s {epoch}; }} >/dev/null 2>&1 || exit 3; \
         hwclock -w -u >/dev/null 2>&1; date +%s"
    )
}

pub fn parse_epoch(text: &str) -> Option<u64> {
    text.lines()
        .map(str::trim)
        .find(|line| (9..=11).contains(&line.len()) && line.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|line| line.parse().ok())
}

fn guard<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Listed {
    listing: Listing,
    wanted: BTreeSet<String>,
    next: Instant,
}

struct Attempt {
    transport: Option<u64>,
    running: bool,
    next: Instant,
    delay: Duration,
}

struct Access {
    tags: Vec<Tag>,
    open: bool,
    keyless: bool,
    removals: u64,
}

impl Access {
    fn keyed(&self, verifier: &Verifier, presented: Option<&str>) -> bool {
        presented.is_some_and(|presented| {
            self.tags
                .iter()
                .fold(false, |found, tag| verifier.matches(presented, tag) | found)
        })
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub struct Manager {
    adb: Adb,
    usb: Option<Usb>,
    installer: Installer,
    store: Store,
    serial: Option<String>,
    local: String,
    track: bool,
    control: bool,
    pace: Pace,
    settings: watch::Receiver<config::CarThing>,
    bound: watch::Sender<Bound>,
    enrolled: watch::Sender<BTreeMap<String, Credential>>,
    verifier: Verifier,
    ownership: Ownership,
    access: StdMutex<Access>,
    access_changed: watch::Sender<()>,
    configured: AtomicBool,
    clients: StdMutex<BTreeMap<u64, Option<String>>>,
    next_client: AtomicU64,
    backlight: watch::Sender<Option<bool>>,
    screen: Mutex<()>,
    busy: Arc<Mutex<()>>,
    installs: StdMutex<BTreeMap<String, Option<Instant>>>,
    recoveries: StdMutex<BTreeMap<String, Attempt>>,
    refreshed: StdMutex<BTreeSet<String>>,
    recent: StdMutex<Option<(Instant, Listing)>>,
    jobs: watch::Sender<usize>,
    shutdown: watch::Receiver<bool>,
}

struct Installing<'a> {
    manager: &'a Manager,
    serial: String,
}

impl Drop for Installing<'_> {
    fn drop(&mut self) {
        guard(&self.manager.installs).insert(self.serial.clone(), Some(Instant::now()));
    }
}

pub struct Client {
    manager: Arc<Manager>,
    id: u64,
}

impl Client {
    fn key(&self) -> Option<String> {
        guard(&self.manager.clients)
            .get(&self.id)
            .cloned()
            .flatten()
    }

    pub fn authorized(&self) -> bool {
        self.manager.authorized(self.key().as_deref())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        guard(&self.manager.clients).remove(&self.id);
    }
}

pub struct Gate {
    manager: Arc<Manager>,
    changed: watch::Receiver<()>,
    removals: u64,
    client: Option<Client>,
}

impl Gate {
    pub fn hello(&mut self, key: Option<String>) {
        if self.client.is_none() {
            self.client = Some(self.manager.client(key));
        }
    }

    pub fn greeted(&self) -> bool {
        self.client.is_some()
    }

    pub fn authorized(&self) -> bool {
        self.client.as_ref().is_some_and(Client::authorized)
    }

    pub fn admitted(&self) -> bool {
        let presented = self.client.as_ref().and_then(Client::key);
        let access = guard(&self.manager.access);
        access.keyed(&self.manager.verifier, presented.as_deref())
            || (access.removals == self.removals
                && (access.open || (access.keyless && access.tags.is_empty())))
    }

    pub async fn changed(&mut self) {
        if self.changed.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

struct Job(Arc<Manager>);

impl Drop for Job {
    fn drop(&mut self) {
        self.0.jobs.send_modify(|count| *count -= 1);
    }
}

pub struct Setup {
    pub adb: Adb,
    pub usb: Option<Usb>,
    pub store: Store,
    pub serial: Option<String>,
    pub port: u16,
    pub track: bool,
    pub control: bool,
    pub pace: Pace,
    pub settings: watch::Receiver<config::CarThing>,
    pub shutdown: watch::Receiver<bool>,
}

impl Manager {
    pub fn new(setup: Setup) -> Arc<Self> {
        let installer = Installer::new(setup.adb.clone(), setup.store.clone(), true);
        Arc::new(Self {
            adb: setup.adb,
            usb: setup.usb,
            installer,
            store: setup.store,
            configured: AtomicBool::new(setup.serial.is_some()),
            access: StdMutex::new(Access {
                tags: Vec::new(),
                open: setup.serial.is_some(),
                keyless: false,
                removals: 0,
            }),
            access_changed: watch::Sender::new(()),
            serial: setup.serial,
            local: format!("tcp:{}", setup.port),
            track: setup.track,
            control: setup.control,
            pace: setup.pace,
            settings: setup.settings,
            bound: watch::Sender::new(Bound::new()),
            enrolled: watch::Sender::new(BTreeMap::new()),
            verifier: Verifier::new(),
            ownership: Ownership::default(),
            clients: StdMutex::new(BTreeMap::new()),
            next_client: AtomicU64::new(1),
            backlight: watch::Sender::new(None),
            screen: Mutex::new(()),
            busy: Arc::new(Mutex::new(())),
            installs: StdMutex::new(BTreeMap::new()),
            recoveries: StdMutex::new(BTreeMap::new()),
            refreshed: StdMutex::new(BTreeSet::new()),
            recent: StdMutex::new(None),
            jobs: watch::Sender::new(0),
            shutdown: setup.shutdown,
        })
    }

    #[cfg(all(test, unix))]
    pub fn with_installer(self: Arc<Self>, installer: Installer) -> Arc<Self> {
        let mut manager = Arc::into_inner(self).expect("manager not shared yet");
        manager.installer = installer;
        Arc::new(manager)
    }

    pub fn checkup(&self) -> Checkup {
        Checkup::new(
            self.adb.clone(),
            self.store.clone(),
            self.installer.layout.clone(),
            Some(self.busy.clone()),
        )
    }

    pub fn answer_ownership_probe(&self, nonce: &str) -> bool {
        self.ownership.answer(nonce)
    }

    pub fn accepts_device_port(&self) -> bool {
        self.configured.load(Ordering::Relaxed)
    }

    pub fn client(self: &Arc<Self>, key: Option<String>) -> Client {
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        guard(&self.clients).insert(id, key);
        Client {
            manager: self.clone(),
            id,
        }
    }

    pub fn gate(self: &Arc<Self>) -> Gate {
        Gate {
            manager: self.clone(),
            changed: self.access_changed.subscribe(),
            removals: guard(&self.access).removals,
            client: None,
        }
    }

    fn authorized(&self, presented: Option<&str>) -> bool {
        let access = guard(&self.access);
        access.open || access.keyed(&self.verifier, presented)
    }

    pub fn connected(&self) -> bool {
        let presented: Vec<Option<String>> = guard(&self.clients).values().cloned().collect();
        presented.iter().any(|key| self.authorized(key.as_deref()))
    }

    pub fn needs_reinstall(&self) -> Vec<String> {
        self.enrolled
            .borrow()
            .iter()
            .filter(|(_, credential)| credential.needs_install())
            .map(|(serial, _)| serial.clone())
            .collect()
    }

    pub fn forwarding(&self) -> Vec<String> {
        self.bound.borrow().keys().cloned().collect()
    }

    fn installing_now(&self, serial: &str) -> Installing<'_> {
        guard(&self.installs).insert(serial.to_owned(), None);
        Installing {
            manager: self,
            serial: serial.to_owned(),
        }
    }

    pub fn installing(&self) -> Vec<String> {
        let mut installs = guard(&self.installs);
        installs.retain(|_, finished| finished.is_none_or(|at| at.elapsed() < SETTLE));
        installs.keys().cloned().collect()
    }

    pub fn working(&self) -> Vec<String> {
        guard(&self.installs)
            .iter()
            .filter(|(_, finished)| finished.is_none())
            .map(|(serial, _)| serial.clone())
            .collect()
    }

    pub fn state_dir(&self) -> &std::path::Path {
        self.store.dir()
    }

    pub fn named(&self) -> Vec<String> {
        self.serial.iter().cloned().collect()
    }

    pub fn enrolled(&self) -> Vec<String> {
        self.enrolled.borrow().keys().cloned().collect()
    }

    fn note_enrolled(&self, devices: &BTreeMap<String, Credential>) {
        self.configured.store(
            !devices.is_empty() || self.serial.as_deref().is_some_and(valid_serial),
            Ordering::Relaxed,
        );
        let mut removed = false;
        let changed = self.enrolled.send_if_modified(|current| {
            let changed = current != devices;
            removed = current.keys().any(|serial| !devices.contains_key(serial));
            if changed {
                current.clone_from(devices);
            }
            changed
        });
        if !changed {
            return;
        }
        let unenrolled_flag = self
            .serial
            .as_ref()
            .is_some_and(|serial| !devices.contains_key(serial));
        let mut access = guard(&self.access);
        access.tags = devices
            .values()
            .filter_map(|credential| match credential {
                Credential::Key(secret) => Some(self.verifier.tag(secret)),
                Credential::Pending | Credential::Legacy => None,
            })
            .collect();
        access.open = unenrolled_flag
            || devices
                .values()
                .any(|credential| *credential == Credential::Legacy);
        access.keyless = devices.values().any(Credential::needs_install);
        access.removals += u64::from(removed);
        drop(access);
        self.access_changed.send_replace(());
    }

    fn refresh_enrolled(&self) {
        match self.store.devices() {
            Ok(devices) => self.note_enrolled(&devices),
            Err(_) => self.note_enrolled(&BTreeMap::new()),
        }
    }

    pub fn set_backlight(&self, on: bool) {
        self.backlight.send_replace(Some(on));
    }

    fn stopping(&self) -> bool {
        *self.shutdown.borrow()
    }

    fn counted(self: &Arc<Self>) -> Job {
        self.jobs.send_modify(|count| *count += 1);
        Job(self.clone())
    }

    fn spawn(self: &Arc<Self>, work: impl Future<Output = ()> + Send + 'static) {
        let job = self.counted();
        tokio::spawn(async move {
            work.await;
            drop(job);
        });
    }

    async fn stopped(&self) {
        let mut shutdown = self.shutdown.clone();
        let _ = shutdown.wait_for(|stop| *stop).await;
    }

    async fn lock(&self) -> Option<OwnedMutexGuard<()>> {
        tokio::select! {
            biased;
            () = self.stopped() => None,
            guard = self.busy.clone().lock_owned() => Some(guard),
        }
    }

    fn wanted(&self, last_error: &mut Option<String>) -> BTreeSet<String> {
        let mut wanted = match self.store.devices() {
            Ok(devices) => {
                self.note_enrolled(&devices);
                devices.into_keys().collect()
            }
            Err(error) => {
                self.note_enrolled(&BTreeMap::new());
                let message = format!("Car Thing: enrolled devices unreadable: {error:#}");
                if last_error.as_ref() != Some(&message) {
                    log::warn!("{message}");
                    *last_error = Some(message);
                }
                BTreeSet::new()
            }
        };
        wanted.extend(self.serial.iter().cloned());
        wanted
    }

    pub async fn run(self: Arc<Self>) {
        tokio::spawn(self.clone().backlight_worker());
        tokio::spawn(self.clone().brightness_worker());
        tokio::spawn(self.clone().sleepd_worker());
        self.clone().supervise().await;
        let mut jobs = self.jobs.subscribe();
        if timeout(DRAIN, jobs.wait_for(|count| *count == 0))
            .await
            .is_err()
        {
            log::warn!("Car Thing: device work still running at exit");
        }
    }

    async fn supervise(self: Arc<Self>) {
        if let Some(serial) = &self.serial
            && !valid_serial(serial)
        {
            log::warn!("Car Thing: ignoring invalid serial {serial:?}");
        }
        let mut server = ServerWatch::default();
        let mut links = Links::default();
        let mut stuck = stuck::Watch::new(
            self.adb.clone(),
            self.store.clone(),
            self.usb.clone(),
            self.busy.clone(),
            self.pace.stuck_wait,
        );
        let mut attachments: BTreeMap<String, oneshot::Sender<()>> = BTreeMap::new();
        let mut misses = 0;
        let mut retry = self.pace.poll;
        let mut store_error = None;
        let mut last_error = None;
        let mut denied = BTreeSet::new();
        let mut listed: Option<Listed> = None;
        let mut list_changed = false;
        while !self.stopping() {
            let wanted: BTreeSet<String> = self
                .wanted(&mut store_error)
                .into_iter()
                .filter(|serial| valid_serial(serial))
                .collect();
            let pending = self.store.pending_all().unwrap_or_default();
            let mut delay = self.pace.poll;
            if wanted.is_empty() && pending.is_empty() {
                server.stop();
                links.bound.clear();
                stuck.reset();
                listed = None;
            } else {
                let lost = self.track
                    && tokio::select! {
                        biased;
                        () = self.stopped() => break,
                        lost = server.lost(&self.adb) => lost,
                    };
                let up_to_date = !lost
                    && !list_changed
                    && server.live()
                    && listed
                        .as_ref()
                        .is_some_and(|last| last.wanted == wanted && Instant::now() < last.next);
                if !up_to_date {
                    listed = None;
                    let pass = tokio::select! {
                        biased;
                        () = self.stopped() => break,
                        pass = forward::reconcile(&self.adb, &wanted, &self.local, lost, &mut links, &self.ownership) => pass,
                    };
                    match pass {
                        Ok(pass) => {
                            retry = self.pace.poll;
                            misses = 0;
                            let message = pass
                                .errors
                                .iter()
                                .map(|e| format!("{e:#}"))
                                .collect::<Vec<_>>()
                                .join("; ");
                            if !message.is_empty() && last_error.as_ref() != Some(&message) {
                                log::warn!("Car Thing forwarding: {message}");
                            }
                            last_error = (!message.is_empty()).then_some(message);
                            note_denied(&pass.listing, &mut denied);
                            self.publish(&links.bound);
                            for serial in &pass.attached {
                                log::info!("Car Thing {serial}: forwarding to {}", self.local);
                                let (attachment, detached) = oneshot::channel();
                                attachments.insert(serial.clone(), attachment);
                                self.spawn(self.clone().attached(serial.clone(), detached));
                            }
                            self.note_listing(&pass.listing);
                            let wait = if pass.settled {
                                self.pace.relist
                            } else {
                                Duration::ZERO
                            };
                            listed = Some(Listed {
                                listing: pass.listing,
                                wanted: wanted.clone(),
                                next: Instant::now() + wait,
                            });
                        }
                        Err(error) => {
                            let message = format!("{error:#}");
                            if last_error.as_ref() != Some(&message) {
                                log::warn!("Car Thing forwarding: {message}");
                            }
                            last_error = Some(message);
                            stuck.interrupted();
                            misses += 1;
                            if misses > LIST_MISSES {
                                links.bound.clear();
                                delay = retry;
                                retry = (retry * 2).min(self.pace.max_retry);
                            }
                        }
                    }
                }
                if let Some(Listed { listing, .. }) = &mut listed {
                    for entry in listing.car_things() {
                        if pending.contains_key(&entry.serial)
                            && self.recovery_due(&entry.serial, entry.transport)
                        {
                            self.spawn(self.clone().recover(entry.serial.clone()));
                        }
                    }
                    let expected = wanted.iter().chain(pending.keys());
                    tokio::select! {
                        biased;
                        () = self.stopped() => break,
                        () = stuck.check(listing, expected, Instant::now()) => {}
                    }
                    listing.restarted = false;
                }
            }
            self.publish(&links.bound);
            attachments.retain(|serial, _| links.bound.contains_key(serial));
            list_changed = tokio::select! {
                () = self.stopped() => break,
                () = sleep(delay) => false,
                () = server.list_changed() => true,
            };
        }
        self.bound.send_replace(Bound::new());
    }

    fn publish(&self, bound: &Bound) {
        self.bound.send_if_modified(|current| {
            let changed = current != bound;
            if changed {
                current.clone_from(bound);
            }
            changed
        });
    }

    async fn attached(self: Arc<Self>, serial: String, mut detached: oneshot::Receiver<()>) {
        self.sync_clock(&serial).await;
        self.check_install(&serial).await;
        let level = self.settings.borrow().brightness;
        self.apply_brightness(&serial, level, true).await;
        self.send_backlight(&serial).await;
        loop {
            tokio::select! {
                biased;
                () = self.stopped() => return,
                _ = &mut detached => return,
                () = sleep(self.pace.clock_resync) => {}
            }
            self.sync_clock(&serial).await;
        }
    }

    pub async fn sync_clock(&self, serial: &str) -> bool {
        let Some(_guard) = self.lock().await else {
            return false;
        };
        let command = clock_command(now());
        let result = timeout(CLOCK_LIMIT, self.adb.shell(serial, &command, CLOCK_TIMEOUT)).await;
        match result {
            Ok(Ok(text)) if parse_epoch(&text).is_some() => true,
            Ok(Ok(text)) => {
                log::warn!("Car Thing {serial}: clock not set: {}", text.trim());
                false
            }
            Ok(Err(error)) => {
                log::warn!("Car Thing {serial}: clock not set: {error:#}");
                false
            }
            Err(_) => {
                log::warn!("Car Thing {serial}: clock not set: timed out");
                false
            }
        }
    }

    async fn check_install(&self, serial: &str) {
        let Some(_guard) = self.lock().await else {
            return;
        };
        let held = match self.installer.lock(serial, &self.shutdown).await {
            Ok(held) => held,
            Err(error) => {
                log::warn!("Car Thing {serial}: could not check the install: {error:#}");
                return;
            }
        };
        let Some(credential) = self
            .store
            .devices()
            .ok()
            .and_then(|mut devices| devices.remove(serial))
        else {
            return;
        };
        let key = match &credential {
            Credential::Key(secret) => Some(secret),
            Credential::Pending | Credential::Legacy => None,
        };
        let mut probe = match timeout(PROBE_LIMIT, self.installer.probe(serial, key)).await {
            Ok(Ok(probe)) => probe,
            Ok(Err(error)) => {
                log::warn!("Car Thing {serial}: could not check the install: {error:#}");
                return;
            }
            Err(_) => {
                log::warn!("Car Thing {serial}: could not check the install: timed out");
                return;
            }
        };
        let device = self.settings.borrow().clone();
        let timings = Timings::from_settings(&device);
        let outdated = probe.current == Some(false);
        if outdated && self.refreshed(serial) {
            probe.current = None;
        }
        let repair = damage(&probe, key.is_some(), timings);
        if !device.auto_repair
            && let Some((kind, reason)) = repair
        {
            log::warn!("Car Thing {serial}: {}", advice(&probe, kind, reason));
        }
        let Some((kind, reason)) = repair
            .filter(|_| device.auto_repair)
            .or_else(|| retimed(&probe, timings))
        else {
            return;
        };
        log::warn!(
            "Car Thing {serial}: {reason}; reinstalling the {}",
            kind.name()
        );
        let installing = self.installing_now(serial);
        let result = self
            .installer
            .run_locked(&held, kind, true, &self.shutdown)
            .await;
        drop(installing);
        self.refresh_enrolled();
        match result {
            Ok(done) => {
                if outdated {
                    self.note_refreshed(serial);
                }
                log::info!("Car Thing {serial}: {} reinstalled", kind.name());
                for warning in done.warnings {
                    log::warn!("Car Thing {serial}: {warning}");
                }
            }
            Err(error) => log::warn!(
                "Car Thing {serial}: reinstalling the {} failed, will try again the next time \
                 it is plugged in: {error:#}",
                kind.name()
            ),
        }
    }

    fn refreshed(&self, serial: &str) -> bool {
        guard(&self.refreshed).contains(serial)
    }

    fn note_refreshed(&self, serial: &str) {
        guard(&self.refreshed).insert(serial.to_owned());
    }

    fn recovery_due(&self, serial: &str, transport: Option<u64>) -> bool {
        let fresh = || Attempt {
            transport,
            running: false,
            next: Instant::now(),
            delay: self.pace.poll,
        };
        let mut recoveries = guard(&self.recoveries);
        let attempt = recoveries.entry(serial.to_owned()).or_insert_with(fresh);
        if !attempt.running && attempt.transport != transport {
            *attempt = fresh();
        }
        if attempt.running || Instant::now() < attempt.next {
            return false;
        }
        attempt.running = true;
        true
    }

    fn recovery_ended(&self, serial: &str, failed: bool) {
        let mut recoveries = guard(&self.recoveries);
        if !failed {
            recoveries.remove(serial);
        } else if let Some(attempt) = recoveries.get_mut(serial) {
            attempt.running = false;
            attempt.next = Instant::now() + attempt.delay;
            attempt.delay = (attempt.delay * 2).min(RECOVER_RETRY_MAX);
        }
    }

    async fn recover(self: Arc<Self>, serial: String) {
        let Some(_guard) = self.lock().await else {
            return;
        };
        let recovery = self.installer.recover(&serial).await;
        self.recovery_ended(&serial, recovery.is_err());
        match recovery {
            Ok(Recovery::Recovered) => {
                log::info!("Car Thing {serial}: recovered an interrupted install");
                if self.bound.borrow().contains_key(&serial) {
                    self.send_backlight(&serial).await;
                }
            }
            Ok(Recovery::OtherSlot(message)) => log::warn!("Car Thing {serial}: {message}"),
            Ok(Recovery::OtherFirmware) => log::warn!(
                "Car Thing {serial}: it runs other firmware now, so the interrupted install is \
                 forgotten"
            ),
            Ok(Recovery::Nothing | Recovery::Busy) => {}
            Err(error) => {
                log::warn!(
                    "Car Thing {serial}: recovering an interrupted install failed, will try \
                     again: {error:#}"
                )
            }
        }
    }

    async fn backlight_worker(self: Arc<Self>) {
        let mut wanted = self.backlight.subscribe();
        loop {
            tokio::select! {
                () = self.stopped() => return,
                changed = wanted.changed() => if changed.is_err() { return },
            }
            wanted.borrow_and_update();
            let _job = self.counted();
            for serial in self.forwarding() {
                self.send_backlight(&serial).await;
            }
        }
    }

    async fn send_backlight(&self, serial: &str) {
        let _screen = self.screen.lock().await;
        let Some(on) = *self.backlight.borrow() else {
            return;
        };
        let level = self.settings.borrow().brightness;
        let command = if on && self.control && level > 0 {
            self.installer.layout.backlight_level(level)
        } else {
            self.installer.layout.backlight(on)
        };
        if let Err(error) = self.adb.shell(serial, &command, BACKLIGHT_TIMEOUT).await {
            log::warn!("Car Thing {serial}: backlight not set: {error:#}");
        }
    }

    fn dimmed(&self) -> bool {
        *self.backlight.borrow() == Some(false)
    }

    async fn apply_brightness(&self, serial: &str, percent: u32, on_attach: bool) {
        if !self.control || !self.store.enrolled().is_ok_and(|set| set.contains(serial)) {
            return;
        }
        let Some(_guard) = self.lock().await else {
            return;
        };
        if percent > 0 {
            self.update_old_sleepd(serial).await;
        }
        let _screen = self.screen.lock().await;
        let requested = *self.backlight.borrow();
        let dimmed = requested == Some(false);
        let script = if on_attach && dimmed {
            self.installer.layout.save_brightness(percent)
        } else if on_attach && percent == 0 {
            self.installer.layout.release_brightness()
        } else if on_attach && requested.is_none() {
            self.installer.layout.attach_brightness(percent)
        } else {
            self.installer.layout.set_brightness(percent)
        };
        match self.adb.shell(serial, &script, BACKLIGHT_TIMEOUT).await {
            Ok(_) => log::debug!("Car Thing {serial}: brightness set to {percent}%"),
            Err(error) => log::warn!("Car Thing {serial}: brightness not set: {error:#}"),
        }
    }

    async fn update_old_sleepd(&self, serial: &str) {
        if self.refreshed(serial) {
            return;
        }
        let check = self.installer.layout.sleepd_outdated();
        match self.adb.shell(serial, &check, BACKLIGHT_TIMEOUT).await {
            Ok(text) if text.trim() == OUTDATED => {}
            Ok(_) => return,
            Err(error) => {
                log::warn!("Car Thing {serial}: could not check the sleep daemon: {error:#}");
                return;
            }
        }
        let kind = Kind::Sleepd(Timings::from_settings(&self.settings.borrow()));
        let _installing = self.installing_now(serial);
        match self.installer.run(serial, kind, &self.shutdown).await {
            Ok(_) => {
                self.note_refreshed(serial);
                log::info!("Car Thing {serial}: sleep daemon updated to keep the brightness");
            }
            Err(error) => {
                log::warn!("Car Thing {serial}: updating the sleep daemon failed: {error:#}");
            }
        }
    }

    async fn brightness_worker(self: Arc<Self>) {
        if !self.control {
            return;
        }
        let mut settings = self.settings.clone();
        let mut applied = settings.borrow_and_update().brightness;
        let mut preview = None;
        loop {
            tokio::select! {
                () = self.stopped() => return,
                changed = settings.changed() => if changed.is_err() { return },
                () = sleep_until(preview.unwrap_or_else(Instant::now).into()), if preview.is_some() => {
                    preview = None;
                    if self.dimmed() {
                        let _job = self.counted();
                        for serial in self.forwarding() {
                            self.send_backlight(&serial).await;
                        }
                    }
                    continue;
                }
            }
            loop {
                tokio::select! {
                    () = self.stopped() => return,
                    () = sleep(self.pace.brightness_debounce) => break,
                    changed = settings.changed() => if changed.is_err() { return },
                }
            }
            let wanted = settings.borrow_and_update().brightness;
            if wanted == applied {
                continue;
            }
            applied = wanted;
            let _job = self.counted();
            for serial in self.forwarding() {
                self.apply_brightness(&serial, wanted, false).await;
            }
            preview = self.dimmed().then(|| Instant::now() + self.pace.preview);
        }
    }

    fn require_enrolled(&self, serial: &str) -> Result<()> {
        ensure!(
            self.store.enrolled()?.contains(serial),
            "Car Thing {serial} is not enrolled; run tuxthing setup first"
        );
        Ok(())
    }

    async fn info(self: &Arc<Self>, serial: String) -> Result<Value> {
        self.require_enrolled(&serial)?;
        let _guard = timeout(INFO_WAIT, self.busy.clone().lock_owned())
            .await
            .map_err(|_| anyhow!(BUSY))?;
        let script = self.installer.layout.info();
        let text = timeout(INFO_LIMIT, self.adb.shell(&serial, &script, INFO_TIMEOUT))
            .await
            .map_err(|_| anyhow!("the Car Thing did not answer in time"))??;
        Ok(parse_info(&text).to_json(&serial))
    }

    async fn gone(&self, serial: &str) -> bool {
        let deadline = Instant::now() + self.pace.power_wait;
        loop {
            match self.adb.devices().await {
                Ok(listing) if listing.find(serial).is_none() => return true,
                Ok(_) | Err(_) => {}
            }
            if Instant::now() >= deadline {
                return false;
            }
            sleep(POWER_GONE_POLL).await;
        }
    }

    async fn power(self: &Arc<Self>, serial: String, power: Power) -> Result<Value> {
        ensure!(self.control, READ_ONLY);
        self.require_enrolled(&serial)?;
        let _guard = self
            .busy
            .clone()
            .try_lock_owned()
            .map_err(|_| anyhow!(BUSY))?;
        let _held = self
            .store
            .try_lock_install(&serial)?
            .ok_or_else(|| anyhow!(BUSY))?;
        log::info!("Car Thing {serial}: {} requested", power.verb());
        let script = self.installer.layout.power(power);
        let sent = timeout(POWER_LIMIT, self.adb.shell(&serial, &script, POWER_TIMEOUT)).await;
        match sent {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                if !self.gone(&serial).await {
                    return Err(error.context(format!("the Car Thing did not {}", power.verb())));
                }
            }
            Err(_) => {
                if !self.gone(&serial).await {
                    bail!("the Car Thing did not {} in time", power.verb());
                }
            }
        }
        Ok(json!({"serial": serial}))
    }

    async fn sleepd_worker(self: Arc<Self>) {
        let mut settings = self.settings.clone();
        let mut applied = Timings::from_settings(&settings.borrow_and_update());
        loop {
            tokio::select! {
                () = self.stopped() => return,
                changed = settings.changed() => if changed.is_err() { return },
            }
            loop {
                tokio::select! {
                    () = self.stopped() => return,
                    () = sleep(self.pace.sleepd_debounce) => break,
                    changed = settings.changed() => if changed.is_err() { return },
                }
            }
            let wanted = Timings::from_settings(&settings.borrow_and_update());
            if wanted == applied {
                continue;
            }
            applied = wanted;
            let _job = self.counted();
            let enrolled = self.store.enrolled().unwrap_or_default();
            for serial in self.forwarding() {
                if !enrolled.contains(&serial) {
                    continue;
                }
                let Some(_guard) = self.lock().await else {
                    return;
                };
                let _installing = self.installing_now(&serial);
                match self
                    .installer
                    .run(&serial, Kind::Sleepd(wanted), &self.shutdown)
                    .await
                {
                    Ok(_) => log::info!("Car Thing {serial}: sleep daemon updated"),
                    Err(error) => {
                        log::warn!(
                            "Car Thing {serial}: updating the sleep daemon failed: {error:#}"
                        )
                    }
                }
                self.send_backlight(&serial).await;
            }
        }
    }

    fn forget(&self, serial: &str) -> Result<bool> {
        if self.store.forget(serial)? {
            return Ok(true);
        }
        let _held = self.store.try_lock_install(serial)?.ok_or_else(|| {
            anyhow!(
                "an install is running on Car Thing {serial} and will enroll it; forget it when \
                 the install is done"
            )
        })?;
        self.store.forget(serial)
    }

    fn serial_arg(args: &Value) -> Result<String> {
        let serial = args
            .get("serial")
            .and_then(Value::as_str)
            .context("missing \"serial\"")?;
        anyhow::ensure!(valid_serial(serial), "invalid serial {serial:?}");
        Ok(serial.to_owned())
    }

    fn note_listing(&self, listing: &Listing) {
        *guard(&self.recent) = Some((Instant::now(), listing.clone()));
    }

    async fn recent_listing(&self) -> Result<Listing> {
        if let Some((at, listing)) = &*guard(&self.recent)
            && at.elapsed() < RECENT_LIST
        {
            return Ok(listing.clone());
        }
        let listing = self.adb.devices().await?;
        self.note_listing(&listing);
        Ok(listing)
    }

    async fn list(&self) -> Result<Value> {
        let listing = self.recent_listing().await?;
        let credentials = self.store.devices()?;
        let enrolled: Vec<&String> = credentials.keys().collect();
        let needs_reinstall: Vec<&String> = credentials
            .iter()
            .filter(|(_, credential)| credential.needs_install())
            .map(|(serial, _)| serial)
            .collect();
        let bound = self.forwarding();
        let devices: Vec<Value> = listing
            .car_things()
            .map(|entry| {
                json!({
                    "serial": entry.serial,
                    "enrolled": credentials.contains_key(&entry.serial),
                    "forwarding": bound.contains(&entry.serial),
                    "needsReinstall": credentials
                        .get(&entry.serial)
                        .is_some_and(Credential::needs_install),
                })
            })
            .collect();
        let others: Vec<Value> = listing
            .entries
            .iter()
            .filter(|entry| listing.find(&entry.serial).is_none())
            .map(|entry| json!({"serial": entry.serial, "state": entry.state}))
            .collect();
        Ok(json!({
            "devices": devices,
            "enrolled": enrolled,
            "needsReinstall": needs_reinstall,
            "other": others,
        }))
    }

    async fn job(self: &Arc<Self>, serial: String, kind: Kind) -> Result<Value> {
        let guard = self
            .busy
            .clone()
            .try_lock_owned()
            .map_err(|_| anyhow!(BUSY))?;
        let held = self
            .store
            .try_lock_install(&serial)?
            .ok_or_else(|| anyhow!(BUSY))?;
        let enrolled = self.store.enrolled()?.contains(&serial);
        let (reply, result) = oneshot::channel();
        let manager = self.clone();
        self.spawn(async move {
            log::info!(
                "Car Thing {serial}: {} requested over the admin channel",
                kind.name()
            );
            let installing = manager.installing_now(&serial);
            let done = manager
                .installer
                .run_locked(&held, kind, enrolled, &manager.shutdown)
                .await;
            drop(held);
            drop(installing);
            if kind != Kind::Uninstall && manager.bound.borrow().contains_key(&serial) {
                manager.send_backlight(&serial).await;
            }
            match &done {
                Ok(done) => {
                    log::info!("Car Thing {serial}: {} done", kind.name());
                    for warning in &done.warnings {
                        log::warn!("Car Thing {serial}: {warning}");
                    }
                }
                Err(error) => log::warn!("Car Thing {serial}: {} failed: {error:#}", kind.name()),
            }
            let done = done.map(|done| json!({"serial": serial, "warnings": done.warnings}));
            manager.refresh_enrolled();
            drop(guard);
            let _ = reply.send(done);
        });
        result.await.context("the operation was abandoned")?
    }

    pub async fn admin(self: &Arc<Self>, op: &str, args: Value) -> Result<Value> {
        match op {
            "device.list" => self.list().await,
            "device.enroll" => {
                let serial = Self::serial_arg(&args)?;
                let listing = self.adb.devices().await?;
                if listing.find(&serial).is_none() {
                    bail!(
                        "Car Thing {serial} is not connected (adb devices: {})",
                        describe(&listing)
                    );
                }
                let changed = self.store.enroll(&serial)?;
                self.refresh_enrolled();
                Ok(json!({"serial": serial, "enrolled": true, "changed": changed}))
            }
            "device.forget" => {
                let serial = Self::serial_arg(&args)?;
                let changed = self.forget(&serial)?;
                self.refresh_enrolled();
                Ok(json!({
                    "serial": serial,
                    "enrolled": false,
                    "changed": changed,
                    "forwardingUntilReplug": self.bound.borrow().contains_key(&serial),
                }))
            }
            "device.install" => {
                let serial = Self::serial_arg(&args)?;
                let timings = Timings::from_settings(&self.settings.borrow());
                let kind = match args.get("part").and_then(Value::as_str) {
                    None | Some("loader") => Kind::Loader(timings),
                    Some("sleepd") => Kind::Sleepd(timings),
                    Some(other) => bail!("unknown part {other:?}; use \"loader\" or \"sleepd\""),
                };
                self.job(serial, kind).await
            }
            "device.uninstall" => {
                let serial = Self::serial_arg(&args)?;
                self.job(serial, Kind::Uninstall).await
            }
            "device.info" => self.info(Self::serial_arg(&args)?).await,
            "device.reboot" => self.power(Self::serial_arg(&args)?, Power::Reboot).await,
            "device.poweroff" => self.power(Self::serial_arg(&args)?, Power::Off).await,
            _ => bail!("Unknown operation {op:?}"),
        }
    }
}

fn damage(probe: &Probe, keyed: bool, timings: Timings) -> Option<(Kind, &'static str)> {
    match (probe.loader, probe.key, keyed) {
        (true, true, _) if probe.sleepd && probe.current != Some(false) => None,
        (true, true, _) if probe.sleepd => Some((
            Kind::Sleepd(timings),
            "its sleep daemon is from another TuxThing version",
        )),
        (true, true, _) => Some((Kind::Sleepd(timings), "its sleep daemon is missing")),
        (false, _, _) => Some((
            Kind::Loader(timings),
            "the TuxThing loader is missing (it may have switched system slots)",
        )),
        (true, _, false) => Some((Kind::Loader(timings), "it has no device key yet")),
        (true, false, true) => Some((
            Kind::Loader(timings),
            "its loader carries another device key",
        )),
    }
}

fn retimed(probe: &Probe, timings: Timings) -> Option<(Kind, &'static str)> {
    (probe.sleepd
        && (probe.lacks_dim_time || probe.timings.is_some_and(|installed| installed != timings)))
    .then_some((
        Kind::Sleepd(timings),
        "its sleep timings differ from the settings",
    ))
}

fn advice(probe: &Probe, kind: Kind, reason: &str) -> String {
    let command = match kind {
        Kind::Sleepd(_) => "tuxthing install-sleepd",
        Kind::Loader(_) | Kind::Uninstall => "tuxthing install-loader",
    };
    let effect = if probe.loader && !probe.key {
        "; its screen can stay on Disconnected until then"
    } else {
        ""
    };
    format!(
        "{reason}, and auto_repair is off. Install it again from the desktop app (Settings, Car \
         Thing) or with {command}{effect}"
    )
}

fn note_denied(listing: &Listing, denied: &mut BTreeSet<String>) -> Vec<String> {
    let now: BTreeSet<String> = listing
        .entries
        .iter()
        .filter(|entry| entry.state == NO_PERMISSIONS)
        .map(|entry| entry.serial.clone())
        .collect();
    let new: Vec<String> = now.difference(denied).cloned().collect();
    for serial in &new {
        log::warn!(
            "Car Thing: adb has no permission for USB device {serial}. {}",
            doctor::no_permission_fix(Os::current())
        );
    }
    *denied = now;
    new
}

#[cfg(all(test, unix))]
mod tests;
