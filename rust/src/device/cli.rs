use std::{collections::BTreeSet, net::Ipv4Addr, sync::OnceLock, time::Duration};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::{sync::watch, time::sleep};
use tuxthing::{admin, config};

use super::{
    adb::{Adb, Listing, NO_PERMISSIONS},
    install::{Cancelled, Done, Installer, Kind, STOCK_DAEMONS, Timings, WrongFirmware, describe},
    store::Store,
};
use crate::doctor::masked;

const WAIT_POLL: Duration = Duration::from_secs(1);
const FIRST_SETUP_AFTER: Duration = Duration::from_secs(15);
const NEW_CAR_THING: &str = "https://github.com/HenryVX7/TuxThing#new-car-thing";
const VERIFY_WAIT: Duration = Duration::from_secs(25);
const FORWARD_WAIT: Duration = Duration::from_secs(10);
const SERVICE_INSTALL_WAIT: Duration = Duration::from_secs(180);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Setup { serial: Option<String>, wait: bool },
    InstallLoader { serial: Option<String> },
    InstallSleepd { serial: Option<String> },
    UninstallDevice { serial: Option<String> },
}

#[derive(Default)]
struct Out {
    chosen: OnceLock<String>,
}

impl Out {
    fn chose(&self, serial: &str) {
        let _ = self.chosen.set(serial.to_owned());
    }

    fn shorten(&self, message: &str) -> String {
        match self.chosen.get() {
            Some(serial) => message.replace(serial.as_str(), &masked(serial)),
            None => message.to_owned(),
        }
    }

    fn ok(&self, message: &str) {
        println!("  [ OK ] {}", self.shorten(message));
    }

    fn fail(&self, message: &str) {
        println!("  [FAIL] {}", self.shorten(message));
    }

    fn warn(&self, message: &str) {
        println!("  [WARN] {}", self.shorten(message));
    }

    fn info(&self, message: &str) {
        println!("         {}", self.shorten(message));
    }
}

fn timings() -> Timings {
    match config::Settings::load(config::config_path()) {
        Ok(settings) => Timings::from_settings(&settings.values().car_thing()),
        Err(_) => Timings::default(),
    }
}

fn cancelled(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<Cancelled>())
}

async fn answer_port(port: u16) -> Option<tokio::task::JoinHandle<()>> {
    if !cfg!(windows) || port == 0 {
        return None;
    }
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .ok()?;
    Some(tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    }))
}

fn hints(listing: &Listing, shown: &mut BTreeSet<String>, out: &Out) {
    for entry in &listing.entries {
        let hint = match entry.state.as_str() {
            NO_PERMISSIONS => {
                "adb sees a device but has no permission (udev rule missing, or plugged in before \
                 login); replug the Car Thing"
                    .to_owned()
            }
            "unauthorized" | "offline" => {
                format!("Device {} is {}; waiting", entry.serial, entry.state)
            }
            _ => continue,
        };
        if shown.insert(hint.clone()) {
            out.info(&hint);
        }
    }
}

fn first_setup_hint(waited: Duration, store: &Store) -> Option<String> {
    (waited >= FIRST_SETUP_AFTER && store.enrolled().is_ok_and(|known| known.is_empty())).then(
        || {
            format!(
                "Still running Spotify's software? It needs other firmware first: {NEW_CAR_THING}"
            )
        },
    )
}

async fn wait_for_device(
    adb: &Adb,
    store: &Store,
    serial: Option<&str>,
    wait: bool,
    cancel: &mut watch::Receiver<bool>,
    out: &Out,
) -> Result<Option<String>> {
    let mut shown = BTreeSet::new();
    let started = tokio::time::Instant::now();
    loop {
        match adb.devices().await {
            Err(error) => {
                if shown.insert("adb".into()) {
                    out.info(&format!("adb isn't responding yet ({error:#}); retrying"));
                }
            }
            Ok(listing) => {
                let found = listing.car_things().count();
                if serial.is_some_and(|serial| listing.find(serial).is_some())
                    || (serial.is_none() && found > 0)
                {
                    let chosen = pick(&listing, serial)?;
                    out.ok(&format!("Car Thing connected ({chosen})"));
                    return Ok(Some(chosen));
                }
                hints(&listing, &mut shown, out);
            }
        }
        if !wait {
            out.warn("No Car Thing connected; skipped the device steps");
            out.info("Plug it in, then run: tuxthing setup");
            return Ok(None);
        }
        if shown.insert("wait".into()) {
            out.info("Waiting for the Car Thing; plug it into a USB port (Ctrl+C to cancel)");
        }
        if let Some(hint) = first_setup_hint(started.elapsed(), store)
            && shown.insert(hint.clone())
        {
            out.info(&hint);
        }
        tokio::select! {
            _ = cancel.wait_for(|stop| *stop) => return Err(Cancelled.into()),
            () = sleep(WAIT_POLL) => {}
        }
    }
}

async fn service_status() -> Option<Value> {
    let endpoint = admin::default_endpoint().ok()?;
    admin::call(&endpoint, "status", json!({}), Duration::from_secs(3))
        .await
        .ok()
}

fn service_dir(status: &Value) -> Option<&str> {
    status["stateDir"].as_str().filter(|dir| !dir.is_empty())
}

fn service_installing(status: &Value, serial: &str) -> bool {
    status["installing"]
        .as_array()
        .is_some_and(|serials| serials.iter().any(|s| s == serial))
}

pub async fn service_store() -> Store {
    match service_status().await.as_ref().and_then(service_dir) {
        Some(dir) => Store::new(dir),
        None => Store::default_location(),
    }
}

async fn wait_for_service(serial: &str, cancel: &watch::Receiver<bool>, out: &Out) -> Result<()> {
    let deadline = tokio::time::Instant::now() + SERVICE_INSTALL_WAIT;
    let mut cancel = cancel.clone();
    let mut told = false;
    while service_status()
        .await
        .is_some_and(|status| service_installing(&status, serial))
    {
        if tokio::time::Instant::now() >= deadline {
            bail!("the service is still installing on Car Thing {serial}; try again in a minute");
        }
        if !told {
            out.info("The service is installing on this Car Thing; waiting");
            told = true;
        }
        tokio::select! {
            _ = cancel.wait_for(|stop| *stop) => return Err(Cancelled.into()),
            () = sleep(WAIT_POLL) => {}
        }
    }
    Ok(())
}

async fn verify(out: &Out) {
    let endpoint = match admin::default_endpoint() {
        Ok(endpoint) => endpoint,
        Err(error) => {
            out.warn(&format!("Can't reach the service to verify: {error:#}"));
            return;
        }
    };
    let deadline = tokio::time::Instant::now() + VERIFY_WAIT;
    loop {
        match admin::call(&endpoint, "status", json!({}), Duration::from_secs(3)).await {
            Ok(status) if status["device"] == Value::Bool(true) => {
                out.ok("The Car Thing screen is connected to the service");
                return;
            }
            Ok(_) => {}
            Err(admin::ClientError::Offline(_)) => {
                out.warn("The TuxThing service isn't running; start it to use the Car Thing");
                return;
            }
            Err(error) => {
                out.warn(&format!("Couldn't ask the service: {error}"));
                return;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            out.warn("Car Thing screen not connected yet; check the desktop app in a few seconds");
            return;
        }
        sleep(WAIT_POLL).await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Forwarded {
    Yes,
    NotYet,
    Offline,
    Unknown(String),
}

async fn forwarded(serial: &str) -> Forwarded {
    let endpoint = match admin::default_endpoint() {
        Ok(endpoint) => endpoint,
        Err(error) => return Forwarded::Unknown(format!("{error:#}")),
    };
    let deadline = tokio::time::Instant::now() + FORWARD_WAIT;
    loop {
        match admin::call(&endpoint, "status", json!({}), Duration::from_secs(3)).await {
            Ok(status) if forwards(&status, serial) => return Forwarded::Yes,
            Ok(_) => {}
            Err(admin::ClientError::Offline(_)) => return Forwarded::Offline,
            Err(error) => return Forwarded::Unknown(error.to_string()),
        }
        if tokio::time::Instant::now() >= deadline {
            return Forwarded::NotYet;
        }
        sleep(WAIT_POLL).await;
    }
}

fn forwards(status: &Value, serial: &str) -> bool {
    status["forwarding"]
        .as_array()
        .is_some_and(|serials| serials.iter().any(|s| s == serial))
}

fn forwarding_line(out: &Out, serial: &str, forwarded: Forwarded) {
    match forwarded {
        Forwarded::Yes => out.ok(&format!("{serial} enrolled and forwarded by the service")),
        Forwarded::Offline => out.warn(&format!(
            "{serial} enrolled, but the TuxThing service isn't running; it forwards the Car \
             Thing once it starts"
        )),
        Forwarded::NotYet => {
            out.warn(&format!(
                "{serial} enrolled, but the service hasn't confirmed forwarding to it"
            ));
            out.info(
                "Port 8780 on the Car Thing may still be forwarded elsewhere (an older TuxThing that \
                 is still running, or this service on another port). Run: tuxthing doctor",
            );
        }
        Forwarded::Unknown(error) => out.warn(&format!(
            "{serial} enrolled; couldn't ask the service whether it forwards it ({error})"
        )),
    }
}

fn report(out: &Out, done: &Done) {
    for warning in &done.warnings {
        out.warn(warning);
    }
}

async fn install(
    installer: &Installer,
    serial: &str,
    kind: Kind,
    cancel: &watch::Receiver<bool>,
    out: &Out,
) -> Result<()> {
    out.chose(serial);
    wait_for_service(serial, cancel, out).await?;
    let held = match installer.store.try_lock_install(serial)? {
        Some(held) => held,
        None => {
            out.info("Another TuxThing process is installing on this Car Thing; waiting");
            installer.lock(serial, cancel).await?
        }
    };
    let done = installer
        .run_locked(
            &held,
            kind,
            installer.store.enrolled()?.contains(serial),
            cancel,
        )
        .await?;
    drop(held);
    report(out, &done);
    match kind {
        Kind::Loader(timings) => {
            out.ok("Loader page installed (the screen opens TuxThing when the PC is reachable)");
            sleepd_line(out, timings);
            out.ok(&format!(
                "Unused stock daemons disabled ({})",
                STOCK_DAEMONS.join(", ")
            ));
            forwarding_line(out, serial, forwarded(serial).await);
        }
        Kind::Sleepd(timings) => sleepd_line(out, timings),
        Kind::Uninstall => {
            out.ok("Stock daemons restored and the sleep daemon removed (loader left in place)");
            out.ok(&format!("{serial} is no longer enrolled"));
        }
    }
    Ok(())
}

fn sleepd_line(out: &Out, timings: Timings) {
    let after = if timings.sleep_after_s == 0 {
        "never sleeps".to_owned()
    } else {
        format!(
            "screen off after {} min without the PC; a touch or button wakes it for {} s",
            timings.sleep_after_s / 60,
            timings.wake_for_s
        )
    };
    out.ok(&format!("Sleep daemon installed ({after})"));
}

async fn single(
    adb: &Adb,
    installer: &Installer,
    serial: Option<String>,
    kind: Kind,
    cancel: &watch::Receiver<bool>,
    out: &Out,
) -> Result<i32> {
    let listing = adb.devices().await?;
    let serial = pick(&listing, serial.as_deref())?;
    install(installer, &serial, kind, cancel, out).await?;
    Ok(0)
}

pub async fn run(command: Command, port: u16) -> i32 {
    let (stop, mut cancel) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            stop.send_replace(true);
        }
    });
    let _answer = answer_port(port).await;
    let out = Out::default();
    let adb = Adb::platform();
    let installer = Installer::new(adb.clone(), service_store().await, true);
    let result = async {
        match command {
            Command::Setup { serial, wait } => {
                println!("== Car Thing");
                let Some(serial) = wait_for_device(
                    &adb,
                    &installer.store,
                    serial.as_deref(),
                    wait,
                    &mut cancel,
                    &out,
                )
                .await?
                else {
                    return Ok(1);
                };
                out.info("Installing on the Car Thing (takes about 10 s; the screen restarts)");
                install(&installer, &serial, Kind::Loader(timings()), &cancel, &out).await?;
                println!("== Verifying");
                verify(&out).await;
                Ok(0)
            }
            Command::InstallLoader { serial } => {
                single(
                    &adb,
                    &installer,
                    serial,
                    Kind::Loader(timings()),
                    &cancel,
                    &out,
                )
                .await
            }
            Command::InstallSleepd { serial } => {
                single(
                    &adb,
                    &installer,
                    serial,
                    Kind::Sleepd(timings()),
                    &cancel,
                    &out,
                )
                .await
            }
            Command::UninstallDevice { serial } => {
                single(&adb, &installer, serial, Kind::Uninstall, &cancel, &out).await
            }
        }
    }
    .await;
    match result {
        Ok(code) => code,
        Err(error) if cancelled(&error) => {
            out.fail(&format!("Cancelled: {error:#}"));
            130
        }
        Err(error) => {
            out.fail(&format!("{error:#}"));
            if error.is::<WrongFirmware>() {
                out.info(&format!("How to flash it: {NEW_CAR_THING}"));
            }
            1
        }
    }
}

pub fn pick(listing: &Listing, serial: Option<&str>) -> Result<String> {
    if let Some(serial) = serial {
        return listing
            .find(serial)
            .map(|entry| entry.serial.clone())
            .with_context(|| {
                format!(
                    "Car Thing {serial} is not connected (adb devices: {})",
                    describe(listing)
                )
            });
    }
    let found: Vec<_> = listing.car_things().map(|e| e.serial.clone()).collect();
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => bail!(
            "no Car Thing found over adb (adb devices: {})",
            describe(listing)
        ),
        _ => bail!(
            "more than one Car Thing is connected ({}); choose one with --serial",
            found.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::store::tests::Scratch;

    #[test]
    fn the_serial_is_whole_until_a_car_thing_is_chosen() {
        let out = Out::default();
        let text = "adb -s ABCD1234EF shell: device 'ABCD1234EF' not found";
        assert_eq!(out.shorten(text), text);
        out.chose("ABCD1234EF");
        assert_eq!(
            out.shorten(text),
            "adb -s …34EF shell: device '…34EF' not found"
        );
    }

    #[test]
    fn a_long_first_wait_points_to_the_firmware_steps() {
        let state = Scratch::new("first-setup");
        let store = Store::new(&state.0);
        let early = FIRST_SETUP_AFTER - Duration::from_millis(1);
        assert_eq!(first_setup_hint(early, &store), None);
        let hint = first_setup_hint(FIRST_SETUP_AFTER, &store).unwrap();
        assert!(hint.contains(NEW_CAR_THING), "{hint}");
        store.enroll("SB1").unwrap();
        assert_eq!(first_setup_hint(FIRST_SETUP_AFTER, &store), None);
    }

    #[test]
    fn the_firmware_steps_exist_in_the_readme() {
        let readme = include_str!("../../../README.md");
        assert!(readme.lines().any(|line| line == "## New Car Thing"));
        assert!(NEW_CAR_THING.ends_with("#new-car-thing"));
    }

    #[test]
    fn the_service_status_names_its_key_store_and_running_installs() {
        let status = json!({"stateDir": "/home/u/.local/state/tuxthing", "installing": ["SB1"]});
        assert_eq!(service_dir(&status), Some("/home/u/.local/state/tuxthing"));
        assert_eq!(service_dir(&json!({"stateDir": ""})), None);
        assert_eq!(service_dir(&json!({})), None);
        assert!(service_installing(&status, "SB1"));
        assert!(!service_installing(&status, "SB2"));
        assert!(!service_installing(&json!({}), "SB1"));
    }

    #[test]
    fn forwarding_is_read_from_the_service_status() {
        let status = json!({"forwarding": ["SB1"], "enrolled": ["SB1", "SB2"]});
        assert!(forwards(&status, "SB1"));
        assert!(!forwards(&status, "SB2"));
        assert!(!forwards(&json!({}), "SB1"));
    }

    #[test]
    fn picks_the_named_or_only_car_thing() {
        let one = Listing::parse("SB1 device model:Car_Thing\nPHONE device model:Bar\n");
        assert_eq!(pick(&one, None).unwrap(), "SB1");
        assert_eq!(pick(&one, Some("SB1")).unwrap(), "SB1");
        assert!(pick(&one, Some("PHONE")).is_err());
        let two = Listing::parse("SB1 device model:Car_Thing\nSB2 device model:Car_Thing\n");
        let error = pick(&two, None).unwrap_err().to_string();
        assert!(
            error.contains("SB1, SB2") && error.contains("--serial"),
            "{error}"
        );
        assert_eq!(pick(&two, Some("SB2")).unwrap(), "SB2");
        let none = Listing::parse("SB3 unauthorized\n");
        let error = pick(&none, None).unwrap_err().to_string();
        assert!(error.contains("SB3 (unauthorized)"), "{error}");
    }
}
