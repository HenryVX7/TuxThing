use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::{
        Arc, Mutex as StdMutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, OwnedMutexGuard, oneshot, watch},
    time::{sleep, timeout},
};
use tuxthing::{
    config,
    doctor::{self, Os},
};

use super::{
    adb::{Adb, Listing, NO_PERMISSIONS, ServerWatch, valid_serial},
    checkup::Checkup,
    forward::{self, Bound, Links},
    install::{Installer, Kind, Recovery, Timings, describe},
    key::{Tag, Verifier},
    ownership::Ownership,
    store::{Credential, Store},
};

const CLOCK_TIMEOUT: Duration = Duration::from_secs(5);
const CLOCK_LIMIT: Duration = Duration::from_secs(10);
const PROBE_LIMIT: Duration = Duration::from_secs(15);
const BACKLIGHT_TIMEOUT: Duration = Duration::from_secs(10);
const DRAIN: Duration = Duration::from_secs(60);
const SETTLE: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
pub struct Pace {
    pub poll: Duration,
    pub max_retry: Duration,
    pub clock_resync: Duration,
    pub sleepd_debounce: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(2),
            max_retry: Duration::from_secs(30),
            clock_resync: Duration::from_secs(4 * 3600),
            sleepd_debounce: Duration::from_millis(1500),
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

struct Access {
    tags: Vec<Tag>,
    open: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub struct Manager {
    adb: Adb,
    installer: Installer,
    store: Store,
    serial: Option<String>,
    local: String,
    track: bool,
    pace: Pace,
    settings: watch::Receiver<config::Device>,
    bound: watch::Sender<Bound>,
    enrolled: watch::Sender<BTreeMap<String, Credential>>,
    verifier: Verifier,
    ownership: Ownership,
    access: StdMutex<Access>,
    configured: AtomicBool,
    clients: StdMutex<BTreeMap<u64, Option<String>>>,
    next_client: AtomicU64,
    backlight: watch::Sender<Option<bool>>,
    busy: Arc<Mutex<()>>,
    installs: StdMutex<BTreeMap<String, Option<Instant>>>,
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
    pub fn authorized(&self) -> bool {
        let presented = guard(&self.manager.clients)
            .get(&self.id)
            .cloned()
            .flatten();
        self.manager.authorized(presented.as_deref())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        guard(&self.manager.clients).remove(&self.id);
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
    pub store: Store,
    pub serial: Option<String>,
    pub port: u16,
    pub track: bool,
    pub pace: Pace,
    pub settings: watch::Receiver<config::Device>,
    pub shutdown: watch::Receiver<bool>,
}

impl Manager {
    pub fn new(setup: Setup) -> Arc<Self> {
        let installer = Installer::new(setup.adb.clone(), setup.store.clone(), true);
        Arc::new(Self {
            adb: setup.adb,
            installer,
            store: setup.store,
            configured: AtomicBool::new(setup.serial.is_some()),
            access: StdMutex::new(Access {
                tags: Vec::new(),
                open: setup.serial.is_some(),
            }),
            serial: setup.serial,
            local: format!("tcp:{}", setup.port),
            track: setup.track,
            pace: setup.pace,
            settings: setup.settings,
            bound: watch::Sender::new(Bound::new()),
            enrolled: watch::Sender::new(BTreeMap::new()),
            verifier: Verifier::new(),
            ownership: Ownership::default(),
            clients: StdMutex::new(BTreeMap::new()),
            next_client: AtomicU64::new(1),
            backlight: watch::Sender::new(None),
            busy: Arc::new(Mutex::new(())),
            installs: StdMutex::new(BTreeMap::new()),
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

    fn authorized(&self, presented: Option<&str>) -> bool {
        let access = guard(&self.access);
        if access.open {
            return true;
        }
        let Some(presented) = presented else {
            return false;
        };
        access.tags.iter().fold(false, |found, tag| {
            self.verifier.matches(presented, tag) | found
        })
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
        let changed = self.enrolled.send_if_modified(|current| {
            let changed = current != devices;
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
        let access = Access {
            tags: devices
                .values()
                .filter_map(|credential| match credential {
                    Credential::Key(secret) => Some(self.verifier.tag(secret)),
                    Credential::Pending | Credential::Legacy => None,
                })
                .collect(),
            open: unenrolled_flag
                || devices
                    .values()
                    .any(|credential| *credential == Credential::Legacy),
        };
        *guard(&self.access) = access;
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

    fn spawn(self: &Arc<Self>, work: impl Future<Output = ()> + Send + 'static) {
        self.jobs.send_modify(|count| *count += 1);
        let job = Job(self.clone());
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
            guard = self.busy.clone().lock_owned() => Some(guard),
            () = self.stopped() => None,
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
        let mut recovered = BTreeSet::new();
        let mut retry = self.pace.poll;
        let mut store_error = None;
        let mut last_error = None;
        let mut denied = BTreeSet::new();
        while !self.stopping() {
            let wanted: BTreeSet<String> = self
                .wanted(&mut store_error)
                .into_iter()
                .filter(|serial| valid_serial(serial))
                .collect();
            self.configured.store(!wanted.is_empty(), Ordering::Relaxed);
            let pending = self.store.pending_all().unwrap_or_default();
            let mut delay = self.pace.poll;
            if wanted.is_empty() && pending.is_empty() {
                server.stop();
                links.bound.clear();
            } else {
                let lost = self.track
                    && tokio::select! {
                        biased;
                        () = self.stopped() => break,
                        lost = server.lost(&self.adb) => lost,
                    };
                let pass = tokio::select! {
                    biased;
                    () = self.stopped() => break,
                    pass = forward::reconcile(&self.adb, &wanted, &self.local, lost, &mut links, &self.ownership) => pass,
                };
                match pass {
                    Ok(pass) => {
                        retry = self.pace.poll;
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
                        for serial in &pass.attached {
                            log::info!("Car Thing {serial}: forwarding to {}", self.local);
                            let transport = links.bound.get(serial).copied().flatten();
                            self.spawn(self.clone().attached(serial.clone(), transport));
                        }
                        for entry in pass.listing.car_things() {
                            if let Some(journal) = pending.get(&entry.serial)
                                && journal.transport.is_some()
                                && journal.transport != entry.transport
                                && recovered.insert((entry.serial.clone(), entry.transport))
                            {
                                self.spawn(self.clone().recover(entry.serial.clone()));
                            }
                        }
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        if last_error.as_ref() != Some(&message) {
                            log::warn!("Car Thing forwarding: {message}");
                        }
                        last_error = Some(message);
                        links.bound.clear();
                        delay = retry;
                        retry = (retry * 2).min(self.pace.max_retry);
                    }
                }
            }
            self.bound.send_if_modified(|current| {
                let changed = *current != links.bound;
                if changed {
                    *current = links.bound.clone();
                }
                changed
            });
            tokio::select! {
                () = self.stopped() => break,
                () = sleep(delay) => {}
            }
        }
        self.bound.send_replace(Bound::new());
    }

    fn still_bound(&self, serial: &str, transport: Option<u64>) -> bool {
        self.bound.borrow().get(serial) == Some(&transport)
    }

    async fn attached(self: Arc<Self>, serial: String, transport: Option<u64>) {
        self.sync_clock(&serial).await;
        self.repair(&serial).await;
        loop {
            tokio::select! {
                () = self.stopped() => return,
                () = sleep(self.pace.clock_resync) => {}
            }
            if !self.still_bound(&serial, transport) {
                return;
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

    async fn repair(&self, serial: &str) {
        let device = self.settings.borrow().clone();
        if !device.auto_repair {
            return;
        }
        let Some(_guard) = self.lock().await else {
            return;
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
        let probe = match timeout(PROBE_LIMIT, self.installer.probe(serial, key)).await {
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
        let reason = match (probe.loader, probe.key, key.is_some()) {
            (true, true, _) => return,
            (false, _, _) => "the TuxThing loader is missing (it may have switched system slots)",
            (true, _, false) => "it has no device key yet",
            (true, false, true) => "its loader carries another device key",
        };
        log::warn!("Car Thing {serial}: {reason}; reinstalling");
        let kind = Kind::Loader(Timings::from_settings(&device));
        let installing = self.installing_now(serial);
        let result = self.installer.run(serial, kind, &self.shutdown).await;
        drop(installing);
        self.refresh_enrolled();
        match result {
            Ok(done) => {
                log::info!("Car Thing {serial}: TuxThing reinstalled");
                for warning in done.warnings {
                    log::warn!("Car Thing {serial}: {warning}");
                }
            }
            Err(error) => log::warn!(
                "Car Thing {serial}: reinstalling failed, will try again the next time it is \
                 plugged in: {error:#}"
            ),
        }
    }

    async fn recover(self: Arc<Self>, serial: String) {
        let Some(_guard) = self.lock().await else {
            return;
        };
        match self.installer.recover(&serial).await {
            Ok(Recovery::Recovered) => {
                log::info!("Car Thing {serial}: recovered an interrupted install")
            }
            Ok(Recovery::OtherSlot(message)) => log::warn!("Car Thing {serial}: {message}"),
            Ok(Recovery::Nothing) => {}
            Err(error) => {
                log::warn!(
                    "Car Thing {serial}: recovering an interrupted install failed: {error:#}"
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
            let Some(on) = *wanted.borrow_and_update() else {
                continue;
            };
            let command = self.installer.layout.backlight(on);
            for serial in self.forwarding() {
                if let Err(error) = self.adb.shell(&serial, &command, BACKLIGHT_TIMEOUT).await {
                    log::warn!("Car Thing {serial}: backlight not set: {error:#}");
                }
            }
        }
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
            }
        }
    }

    fn serial_arg(args: &Value) -> Result<String> {
        let serial = args
            .get("serial")
            .and_then(Value::as_str)
            .context("missing \"serial\"")?;
        anyhow::ensure!(valid_serial(serial), "invalid serial {serial:?}");
        Ok(serial.to_owned())
    }

    async fn list(&self) -> Result<Value> {
        let listing = self.adb.devices().await?;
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
        let guard =
            self.busy.clone().try_lock_owned().map_err(|_| {
                anyhow!("another Car Thing operation is running; try again shortly")
            })?;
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
                .run(&serial, kind, &manager.shutdown)
                .await;
            drop(installing);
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
                let changed = self.store.forget(&serial)?;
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
            _ => bail!("Unknown operation {op:?}"),
        }
    }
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
