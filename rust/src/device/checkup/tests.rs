use super::*;
use crate::device::{
    fake::Fake,
    install::{Installer, Kind, Timings},
    key::Secret,
    store::tests::Scratch,
};
use serde_json::json;
use tokio::sync::watch;
use tuxthing::doctor::{self, Channel, Check, Devices, Facts, Link, Os, Server, Settings};

const SERIAL: &str = "SB1";
const WINDOW: Window = Window {
    before_ms: 1_766_100_000_200,
    after_ms: 1_766_100_001_900,
};

struct Bench {
    fake: Arc<Fake>,
    store: Store,
    checkup: Checkup,
    _state: Scratch,
}

fn bench(name: &str) -> Bench {
    let fake = Fake::new(name);
    fake.plug(SERIAL, true);
    let state = Scratch::new(&format!("{name}-state"));
    let store = Store::new(&state.0);
    let checkup = Checkup::new(
        fake.adb(),
        store.clone(),
        Layout::under(&fake.root),
        Some(Arc::new(Mutex::new(()))),
    );
    Bench {
        fake,
        store,
        checkup,
        _state: state,
    }
}

impl Bench {
    async fn install(&self) {
        let installer = Installer {
            adb: self.fake.adb(),
            store: self.store.clone(),
            layout: Layout::under(&self.fake.root),
            verbose: false,
        };
        installer
            .run(
                SERIAL,
                Kind::Loader(Timings::default()),
                &watch::channel(false).1,
            )
            .await
            .unwrap();
    }

    async fn read(&self) -> Installed {
        let before = self.fake.shells().len();
        let probe = self.checkup.probe(SERIAL).await;
        let shells = self.fake.shells();
        assert_eq!(shells.len(), before + 1, "one adb shell per doctor run");
        match probe {
            Probe::Read(installed) => installed,
            other => panic!("{other:?}"),
        }
    }

    async fn checks(&self) -> Vec<Check> {
        let probe = self.checkup.probe(SERIAL).await;
        doctor::evaluate(&Facts {
            os: Os::Linux,
            port: 8781,
            adb: Some("/usr/bin/adb".into()),
            pactl: Some("/usr/bin/pactl".into()),
            wpctl: None,
            package_manager: None,
            udev_rule: None,
            system_adb_rule: None,
            unit: None,
            old_unit: Vec::new(),
            server: Server::Answering,
            channel: Channel::ThisRequest(Link::from_status(&json!({
                "forwarding": [SERIAL],
                "enrolled": self.checkup.enrolled(),
                "device": true,
            }))),
            config_path: "/tmp/config.toml".into(),
            settings: Settings::Missing,
            devices: Devices::Listed(doctor::parse_devices(&format!(
                "{SERIAL} device product:spotify-car-thing model:Car_Thing\n"
            ))),
            stored: self.checkup.enrolled(),
            state_dir: None,
            probe: Some(probe),
        })
    }
}

fn find<'a>(checks: &'a [Check], name: &str) -> &'a Check {
    checks
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no {name} in {checks:#?}"))
}

#[test]
fn parses_the_key_value_answer() {
    let installed = parse(
        "loader=yes\n\
         loader_key=00ff\n\
         sleepd=yes\n\
         state.tuxthing-sleepd=RUNNING\n\
         state.superbird=STOPPED\n\
         state.swupdate=BACKOFF\n\
         state.bluetoothd=EXITED\n\
         state.chromium=RUNNING\n\
         program.superbird=yes\n\
         autostart.superbird=false\n\
         program.swupdate=yes\n\
         autostart.swupdate=Off\n\
         program.bluetoothd=yes\n\
         program.chromium=yes\n\
         autostart.chromium=true\n\
         root=ro,relatime,errors=remount-ro\n\
         slot=_b\n\
         clock=1766100001\n",
        WINDOW,
    )
    .unwrap();
    assert_eq!(
        installed,
        Installed {
            loader: true,
            loader_key: Some("00ff".into()),
            service_key: None,
            slot: Some("_b".into()),
            sleepd: true,
            supervisor: true,
            sleepd_state: Some("RUNNING".into()),
            stock_running: vec!["swupdate".into()],
            stock_autostart: vec!["bluetoothd".into()],
            root: Some("ro,relatime,errors=remount-ro".into()),
            clock_skew: Some(0),
        }
    );
}

#[test]
fn rejects_odd_values_and_answers_without_the_install_lines() {
    let installed = parse(
        "loader=no\nsleepd=no\nloader_key=\nslot=_c\nroot=ro with space\n\
         state.bad name=RUNNING\nstate.superbird=running\nclock=soon\nnoise\n",
        WINDOW,
    )
    .unwrap();
    assert_eq!(installed, Installed::default());
    assert_eq!(
        parse("loader=no\nsleepd=yes\nloader_key=zz\n", WINDOW)
            .unwrap()
            .loader_key,
        None
    );
    let error = parse("sh: supervisorctl: not found\n", WINDOW).unwrap_err();
    assert!(format!("{error}").contains("unreadable answer: sh: supervisorctl"));
    assert!(parse("loader=yes\n", WINDOW).is_err());
}

#[test]
fn clock_skew_counts_only_what_lies_outside_the_adb_call() {
    for (device, skew) in [
        (1_766_100_000, 0),
        (1_766_100_001, 0),
        (1_766_099_997, -3),
        (1_766_100_005, 4),
        (0, -1_766_100_000),
    ] {
        assert_eq!(WINDOW.skew(device), skew, "{device}");
    }
}

#[tokio::test]
async fn a_stock_car_thing_fails_every_install_check() {
    let b = bench("checkup-stock");
    b.store.enroll(SERIAL).unwrap();
    let installed = b.read().await;
    assert!(!installed.loader && !installed.sleepd && installed.supervisor);
    assert_eq!(installed.sleepd_state, None);
    assert_eq!(installed.stock_running, STOCK_DAEMONS);
    assert_eq!(installed.stock_autostart, STOCK_DAEMONS);
    assert_eq!(installed.root.as_deref(), Some("ro,relatime"));
    assert!(installed.clock_skew.is_some_and(|s| s.abs() <= 1));
    let checks = b.checks().await;
    assert_eq!(
        find(&checks, "loader").detail,
        "Car Thing is back on its stock software (system slot _a)"
    );
    assert!(!find(&checks, "sleepd").ok);
    assert!(!find(&checks, "stock_daemons").ok);
    assert!(find(&checks, "root_fs").ok);
    assert!(find(&checks, "clock").ok);
    let calls = b.fake.state().calls.clone();
    assert!(
        calls.iter().all(|call| !call.contains(&"reverse".into())),
        "{calls:?}"
    );
}

#[tokio::test]
async fn an_upgrade_over_a_running_install_still_passes_every_check() {
    let b = bench("checkup-upgrade");
    b.install().await;
    b.install().await;
    assert!(b.fake.sleepd_running());
    let installed = b.read().await;
    assert_eq!(installed.sleepd_state.as_deref(), Some("RUNNING"));
    assert_eq!(installed.root.as_deref(), Some("ro,relatime"));
    assert!(installed.stock_running.is_empty());
    let checks = b.checks().await;
    for name in ["loader", "sleepd", "stock_daemons", "root_fs", "clock"] {
        let check = find(&checks, name);
        assert!(check.ok && check.fix.is_none(), "{check:?}");
    }
    assert_eq!(
        b.fake.read("/run/supervisor/backlight").as_deref(),
        Some("RUNNING\n"),
        "stopping the daemon turned the backlight on"
    );
}

#[tokio::test]
async fn an_installed_car_thing_passes_and_drift_is_caught() {
    let b = bench("checkup-installed");
    b.install().await;
    let installed = b.read().await;
    assert!(installed.loader && installed.sleepd);
    assert_eq!(installed.sleepd_state.as_deref(), Some("RUNNING"));
    assert!(installed.stock_running.is_empty());
    assert!(installed.stock_autostart.is_empty());
    assert!(installed.loader_key.is_some());
    assert_eq!(installed.loader_key, installed.service_key);
    let checks = b.checks().await;
    for name in [
        "car_thing",
        "forwarding",
        "device_key",
        "loader",
        "sleepd",
        "stock_daemons",
        "root_fs",
        "clock",
        "screen",
    ] {
        let check = find(&checks, name);
        assert!(check.ok && check.fix.is_none(), "{check:?}");
    }

    b.store
        .enroll_with_key(SERIAL, &Secret::generate().unwrap())
        .unwrap();
    std::fs::write(
        b.fake.path("/proc/mounts"),
        "/dev/root / ext4 rw,relatime 0 0\n",
    )
    .unwrap();
    std::fs::write(b.fake.path("/run/supervisor/tuxthing-sleepd"), "FATAL\n").unwrap();
    std::fs::write(b.fake.path("/run/supervisor/superbird"), "RUNNING\n").unwrap();
    let conf = b.fake.read("/etc/supervisord.conf").unwrap();
    std::fs::write(
        b.fake.path("/etc/supervisord.conf"),
        conf.replacen("autostart=false", "autostart = true ", 1),
    )
    .unwrap();
    let checks = b.checks().await;
    assert!(
        find(&checks, "loader")
            .detail
            .contains("another device key")
    );
    assert_eq!(find(&checks, "sleepd").detail, "Sleep daemon is FATAL");
    assert!(
        find(&checks, "stock_daemons")
            .detail
            .starts_with("Stock daemons running: superbird")
    );
    assert!(!find(&checks, "root_fs").ok);
    let installed = b.read().await;
    assert_eq!(installed.stock_autostart, ["superbird"]);

    std::fs::remove_file(b.fake.path("/etc/supervisor.d/tuxthing-sleepd.conf")).unwrap();
    assert!(!b.read().await.sleepd);
}

#[tokio::test]
async fn waits_briefly_for_other_device_work_and_reports_adb_errors() {
    let b = bench("checkup-busy");
    let busy = b.checkup.busy.clone().unwrap();
    let held = busy.lock_owned().await;
    assert_eq!(b.checkup.probe(SERIAL).await, Probe::Busy);
    assert!(b.fake.shells().is_empty(), "nothing ran on the device");
    drop(held);
    b.fake.unplug(SERIAL);
    match b.checkup.probe(SERIAL).await {
        Probe::Failed(error) => assert!(error.contains("not found"), "{error}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        b.checkup.probe("-s").await,
        Probe::Failed(error) if error.contains("invalid serial")
    ));
}
