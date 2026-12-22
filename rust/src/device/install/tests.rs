use super::*;
use crate::device::{
    fake::{Fail, Fake},
    store::{Credential, tests::Scratch},
};
use std::sync::Arc;

const SERIAL: &str = "SB1";
const TIMINGS: Timings = Timings {
    sleep_after_s: 600,
    wake_for_s: 15,
};

struct Bench {
    fake: Arc<Fake>,
    installer: Installer,
    _state: Scratch,
}

fn bench(name: &str) -> Bench {
    let fake = Fake::new(name);
    fake.plug(SERIAL, true);
    let state = Scratch::new(&format!("{name}-state"));
    let installer = Installer {
        adb: fake.adb(),
        store: Store::new(&state.0),
        layout: Layout::under(&fake.root),
        verbose: false,
    };
    Bench {
        fake,
        installer,
        _state: state,
    }
}

fn never() -> watch::Receiver<bool> {
    watch::channel(false).1
}

fn stored_key(store: &Store) -> Option<Secret> {
    match store.devices().unwrap().remove(SERIAL) {
        Some(Credential::Key(secret)) => Some(secret),
        _ => None,
    }
}

fn carries(fake: &Fake, secret: &Secret) -> bool {
    fake.read(WEBAPP_INDEX).is_some_and(|html| {
        html.contains(&format!("var KEY = '{}';", secret.hex()))
            && html.contains(&key_id_tag(&secret.id()))
    })
}

fn installed(fake: &Fake) -> bool {
    fake.read(WEBAPP_INDEX)
        .is_some_and(|html| html.contains(LOADER_MARK) && html.contains("var PORT = 8780;"))
        && fake
            .read(SLEEPD_REMOTE)
            .is_some_and(|script| script.contains("SLEEP_AFTER:-600}"))
        && fake.read(SLEEPD_CONF_REMOTE).is_some()
}

const WEBAPP_INDEX: &str = "/usr/share/qt-superbird-app/webapp/index.html";

fn clean(fake: &Fake) -> bool {
    !fake.path(STAGE).exists() && !fake.path(BACKUP).exists()
}

#[test]
fn renders_the_device_port_key_and_timings_explicitly() {
    let secret = Secret::generate().unwrap();
    let loader = render_loader(&secret).unwrap();
    assert!(loader.contains("var PORT = 8780;"));
    assert!(loader.contains(&format!("var KEY = '{}';", secret.hex())));
    assert!(loader.contains(&format!(
        "<meta name=\"tuxthing-key\" content=\"{}\">",
        secret.id()
    )));
    assert!(loader.contains("'/?device=1' + (KEY ? '#k=' + KEY : '')"));
    assert!(!loader.contains(LOADER_KEY) && !loader.contains(LOADER_KEY_ID));
    assert!(!loader.contains('\r'));
    assert_ne!(render_loader(&Secret::generate().unwrap()).unwrap(), loader);
    assert!(replace_once("a a", "a", "b").is_err());
    assert!(replace_once("a", "c", "b").is_err());
    let script = render_sleepd(TIMINGS).unwrap();
    assert!(script.contains("TUXTHING_PORT=\"${TUXTHING_PORT:-8780}\""));
    assert!(script.contains("SLEEP_AFTER=\"${SLEEP_AFTER:-600}\""));
    assert!(script.contains("WAKE_FOR=\"${WAKE_FOR:-15}\""));
    assert!(!script.contains(":-1800}"));
    let zero = render_sleepd(Timings {
        sleep_after_s: 0,
        wake_for_s: 0,
    })
    .unwrap();
    assert!(zero.contains("SLEEP_AFTER=\"${SLEEP_AFTER:-0}\""));
    assert!(zero.contains("WAKE_FOR=\"${WAKE_FOR:-1}\""));
    assert!(set_default("A=1;\nA=2;\n", "A=", ";", 3).is_err());
    assert!(set_default("B=1;\n", "A=", ";", 3).is_err());
}

#[test]
fn timings_follow_the_settings() {
    let device = config::Device {
        sleep_after_min: 10,
        wake_for_s: 0,
        auto_repair: true,
        brightness: 0,
    };
    assert_eq!(
        Timings::from_settings(&device),
        Timings {
            sleep_after_s: 600,
            wake_for_s: 1
        }
    );
}

#[test]
fn autostart_edits_are_range_limited_and_refuse_protected_programs() {
    let layout = Layout::default();
    let sed = layout.autostart("superbird", false).unwrap();
    assert_eq!(
        sed,
        "sed -i '/^\\[program:superbird\\]/,/^\\[/ \
         s/^autostart[[:space:]]*=[[:space:]]*true[[:space:]]*$/autostart=false/' \
         /etc/supervisord.conf"
    );
    for program in [
        "chromium",
        "backlight",
        "tuxthing-sleepd",
        "a b",
        "x;rm",
        "",
    ] {
        assert!(layout.autostart(program, false).is_err(), "{program}");
    }
}

#[test]
fn reads_probes_and_mount_states() {
    assert_eq!(
        parse_probe("loader=1\nsleepd=0\n"),
        Some(Probe {
            loader: true,
            sleepd: false,
            key: false,
            timings: None,
            current: None,
        })
    );
    assert!(parse_probe("loader=1\nsleepd=1\nkey=1\n").unwrap().key);
    assert!(!parse_probe("loader=1\nsleepd=1\nkey=0\n").unwrap().key);
    let secret = Secret::generate().unwrap();
    let probe = Layout::default().probe(Some(&secret.id()));
    assert!(probe.contains(&secret.id()) && !probe.contains(&secret.hex()));
    assert!(!Layout::default().probe(None).contains("key="));
    assert_eq!(parse_probe("loader=1\n"), None);
    assert_eq!(parse_mount("ro,relatime\n"), Mount::Ro);
    assert_eq!(parse_mount("rw,relatime"), Mount::Rw);
    assert_eq!(parse_mount("rw"), Mount::Rw);
    assert_eq!(parse_mount(""), Mount::Ro);
    assert_eq!(parse_mount("rwx"), Mount::Ro);
    assert_eq!(
        parse_boot("ro,relatime\nslot=_b\n"),
        Boot {
            mount: Mount::Ro,
            slot: Some("_b".into())
        }
    );
    assert_eq!(parse_boot("rw\n").slot, None);
    assert_eq!(parse_boot("rw\n").mount, Mount::Rw);
    assert_eq!(parse_boot("ro\nslot=_b;rm\n").slot, None);
    assert_eq!(other_slot(Some("_a"), Some("_a")), None);
    assert_eq!(other_slot(None, Some("_a")), None);
    assert_eq!(other_slot(Some("_b"), None), None);
    let message = other_slot(Some("_b"), Some("_a")).unwrap();
    assert!(
        message.contains("booted the other system slot (_a)")
            && message.contains("remains on slot _b, which TuxThing leaves alone"),
        "{message}"
    );
}

async fn interrupted_then_other_slot(name: &str) -> Bench {
    let b = bench(name);
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    {
        let mut state = b.fake.state();
        state.fail = Some((state.count + 7, Fail::Before));
        state.unplug_on_fail = true;
    }
    let error = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("reconnected"), "{error:#}");
    let journal = b.installer.store.pending(SERIAL).unwrap().unwrap();
    assert_eq!(journal.slot.as_deref(), Some("_a"));
    b.fake.state().fail = None;
    b.fake.stock();
    b.fake.boot_slot("_b");
    b.fake.plug(SERIAL, true);
    b
}

#[tokio::test]
async fn recovery_on_the_other_slot_reports_it_and_touches_nothing() {
    let b = interrupted_then_other_slot("other-slot").await;
    let original = b.fake.snapshot();
    let before = b.fake.shells().len();
    let recovery = b.installer.recover(SERIAL).await.unwrap();
    let Recovery::OtherSlot(message) = recovery else {
        panic!("{recovery:?}");
    };
    assert!(
        message.contains("(_b)") && message.contains("remains on slot _a"),
        "{message}"
    );
    let shells = b.fake.shells()[before..].to_vec();
    assert_eq!(shells.len(), 1, "only the slot is read: {shells:#?}");
    assert!(shells[0].contains("/proc/cmdline"));
    assert_eq!(b.fake.snapshot(), original);
    assert!(b.fake.mounted_ro());
    assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None);
    assert_eq!(
        b.installer.recover(SERIAL).await.unwrap(),
        Recovery::Nothing
    );
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    assert!(installed(&b.fake) && clean(&b.fake) && b.fake.mounted_ro());
}

#[tokio::test]
async fn an_install_on_the_other_slot_reports_the_interrupted_one_and_proceeds() {
    let b = interrupted_then_other_slot("other-slot-install").await;
    let done = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    let warnings = done.warnings.join("\n");
    assert!(
        warnings.contains("remains on slot _a, which TuxThing leaves alone"),
        "{warnings}"
    );
    assert!(installed(&b.fake) && clean(&b.fake) && b.fake.mounted_ro());
    assert!(b.fake.sleepd_running());
    assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None);
    let secret = stored_key(&b.installer.store).unwrap();
    assert!(carries(&b.fake, &secret));
}

#[tokio::test]
async fn installs_the_loader_through_a_staged_swap() {
    let b = bench("loader");
    let done = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    let fake = &b.fake;
    assert!(installed(fake));
    assert!(!fake.path("/usr/share/qt-superbird-app/webapp/img").exists());
    assert!(clean(fake));
    assert!(fake.mounted_ro());
    let conf = fake.read(SUPERVISORD_CONF).unwrap();
    assert_eq!(conf.matches("autostart=false").count(), 3);
    assert!(conf.contains("[program:chromium]\ncommand=/usr/bin/chromium\nautostart=true"));
    let supervisor = fake.read("/supervisorctl.log").unwrap();
    assert_eq!(
        supervisor.lines().collect::<Vec<_>>(),
        [
            "stop tuxthing-sleepd",
            "status tuxthing-sleepd",
            "reread",
            "update",
            "restart tuxthing-sleepd",
            "start backlight",
            "stop superbird",
            "stop swupdate",
            "stop bluetoothd",
            "restart chromium",
        ]
    );
    let secret = stored_key(&b.installer.store).expect("a device key is stored");
    let probe = b.installer.probe(SERIAL, Some(&secret)).await.unwrap();
    assert_eq!(probe.timings, Some(TIMINGS));
    assert_eq!(probe.current, Some(true));
    assert!(carries(fake, &secret));
    assert!(
        !b.fake
            .state()
            .calls
            .iter()
            .flatten()
            .any(|arg| arg.contains(&secret.hex())),
        "the key never appears in an adb command line"
    );
    assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None);
    let mode = std::fs::metadata(fake.path(SLEEPD_REMOTE))
        .unwrap()
        .permissions();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(mode.mode() & 0o777, 0o755);
}

#[tokio::test]
async fn each_loader_install_writes_a_fresh_key_and_upgrades_legacy_enrollment() {
    let b = bench("rotate");
    std::fs::write(
        b._state.0.join("enrolled-devices.json"),
        format!(r#"{{"version": 1, "serials": ["{SERIAL}"]}}"#),
    )
    .unwrap();
    assert_eq!(
        b.installer.store.devices().unwrap()[SERIAL],
        Credential::Legacy
    );
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    let first = stored_key(&b.installer.store).unwrap();
    b.installer
        .run(SERIAL, Kind::Sleepd(TIMINGS), &never())
        .await
        .unwrap();
    assert_eq!(stored_key(&b.installer.store), Some(first.clone()));
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    let second = stored_key(&b.installer.store).unwrap();
    assert_ne!(first, second);
    assert!(carries(&b.fake, &second) && !carries(&b.fake, &first));
    let probe = b.installer.probe(SERIAL, Some(&second)).await.unwrap();
    assert!(probe.loader && probe.key);
    assert!(!b.installer.probe(SERIAL, Some(&first)).await.unwrap().key);
    assert!(!b.installer.probe(SERIAL, None).await.unwrap().key);
}

#[tokio::test]
async fn every_command_names_the_chosen_serial_and_survives_reordering() {
    let b = bench("reorder");
    b.fake.plug("SB0", true);
    b.fake.plug("PHONE", false);
    let fake = b.fake.clone();
    let reorder = tokio::spawn(async move {
        for _ in 0..200 {
            {
                let mut state = fake.state();
                state.devices.rotate_left(1);
            }
            tokio::task::yield_now().await;
        }
    });
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    reorder.await.unwrap();
    let calls = b.fake.state().calls.clone();
    for call in calls
        .iter()
        .filter(|c| c[0] != "devices" && c[0] != "start-server")
    {
        assert_eq!(&call[..2], ["-s", SERIAL], "{call:?}");
    }
}

#[tokio::test]
async fn refuses_an_unknown_or_missing_serial_without_touching_anything() {
    let b = bench("missing");
    b.fake.plug("PHONE", false);
    for serial in ["SB9", "PHONE"] {
        let error = b
            .installer
            .run(serial, Kind::Loader(TIMINGS), &never())
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("not connected"), "{error:#}");
    }
    assert!(b.fake.shells().is_empty());
}

#[tokio::test]
async fn disconnecting_the_device_stops_the_install() {
    let b = bench("disconnect");
    let original = b.fake.snapshot();
    {
        let mut state = b.fake.state();
        state.fail = Some((5, Fail::Before));
        state.unplug_on_fail = true;
    }
    let error = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("reconnected"), "{error:#}");
    let journal = b.installer.store.pending(SERIAL).unwrap().unwrap();
    assert_eq!(journal.slot.as_deref(), Some("_a"));
    b.fake.plug(SERIAL, true);
    b.fake.reboot();
    assert_eq!(
        b.installer.recover(SERIAL).await.unwrap(),
        Recovery::Recovered
    );
    assert_eq!(b.fake.snapshot(), original);
    assert!(b.fake.mounted_ro());
    assert!(!b.installer.store.enrolled().unwrap().contains(SERIAL));
}

#[tokio::test]
async fn cancellation_rolls_back_and_restores_the_mount() {
    let b = bench("cancel");
    let original = b.fake.snapshot();
    let (stop, cancel) = watch::channel(false);
    b.fake.state().hook = Some(Box::new(move |_, script| {
        if script.starts_with("rm -rf ") && script.contains("mkdir -p") {
            stop.send_replace(true);
        }
        None
    }));
    let error = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &cancel)
        .await
        .unwrap_err();
    assert!(error.chain().any(|e| e.is::<Cancelled>()), "{error:#}");
    assert_eq!(b.fake.snapshot(), original);
    assert!(b.fake.mounted_ro());
    assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None);
}

#[tokio::test]
async fn cancelling_a_slow_push_stops_it_at_once_and_rolls_back() {
    let b = bench("cancel-push");
    let original = b.fake.snapshot();
    b.fake.state().push_delay = Duration::from_secs(60);
    let (stop, cancel) = watch::channel(false);
    let started = std::time::Instant::now();
    let fake = b.fake.clone();
    let interrupt = tokio::spawn(async move {
        while !fake
            .state()
            .calls
            .iter()
            .any(|c| c.get(2).is_some_and(|a| a == "push"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send_replace(true);
        stop
    });
    let error = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &cancel)
        .await
        .unwrap_err();
    drop(interrupt.await.unwrap());
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert!(error.chain().any(|e| e.is::<Cancelled>()), "{error:#}");
    let message = format!("{error:#}");
    assert!(message.starts_with("Rolled back"), "{message}");
    assert!(!message.contains("pushing"), "{message}");
    assert_eq!(b.fake.snapshot(), original);
    assert!(b.fake.mounted_ro());
    assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None);
}

#[tokio::test]
async fn a_busy_root_is_remounted_read_only_after_a_few_tries() {
    let b = bench("busy-ro");
    std::fs::write(b.fake.path("/mount-busy"), "2").unwrap();
    let done = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    assert!(b.fake.mounted_ro());
    assert_eq!(
        b.fake.shells().iter().filter(|s| *s == READ_ONLY).count(),
        4,
        "two refused, then one after the prepare and one after the commit"
    );
}

#[tokio::test]
async fn a_root_that_stays_busy_is_reported_with_the_device_error() {
    let b = bench("busy-forever");
    std::fs::write(b.fake.path("/mount-busy"), "99").unwrap();
    let done = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    let warnings = done.warnings.join("\n");
    assert!(warnings.contains("Device or resource busy"), "{warnings}");
    assert!(
        warnings.contains("retried when the Car Thing is reconnected"),
        "{warnings}"
    );
    assert!(!b.fake.mounted_ro());
}

#[tokio::test]
async fn an_upgrade_stops_the_sleep_daemon_so_the_root_can_go_read_only() {
    let b = bench("sleepd-busy");
    b.installer
        .run(SERIAL, Kind::Loader(Timings::default()), &never())
        .await
        .unwrap();
    assert!(b.fake.sleepd_running());
    std::fs::write(b.fake.path("/supervisorctl.log"), "").unwrap();
    let before = b.fake.shells().len();
    let done = b
        .installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    assert!(installed(&b.fake) && clean(&b.fake) && b.fake.mounted_ro());
    assert!(b.fake.sleepd_running());
    let shells = &b.fake.shells()[before..];
    let at = |wanted: &str| {
        shells
            .iter()
            .position(|s| s.contains(wanted))
            .unwrap_or_else(|| panic!("{wanted} in {shells:#?}"))
    };
    assert!(at("supervisorctl stop tuxthing-sleepd") < at("mv -f"));
    assert!(at(READ_ONLY) < at("supervisorctl restart tuxthing-sleepd"));
    assert_eq!(
        shells.iter().filter(|s| *s == READ_ONLY).count(),
        2,
        "no busy retries"
    );
    let supervisor = b.fake.read("/supervisorctl.log").unwrap();
    let lines: Vec<_> = supervisor.lines().collect();
    assert_eq!(
        &lines[..3],
        [
            "stop tuxthing-sleepd",
            "start backlight",
            "status tuxthing-sleepd"
        ],
        "the daemon's exit turns the backlight on"
    );
}

#[tokio::test]
async fn a_writable_root_is_left_writable() {
    let b = bench("rw");
    std::fs::write(
        b.fake.path("/proc/mounts"),
        "/dev/root / ext4 rw,relatime 0 0\n",
    )
    .unwrap();
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    assert!(!b.fake.shells().iter().any(|s| s == READ_ONLY));
    assert!(!b.fake.mounted_ro());
}

#[tokio::test]
async fn legacy_ctp_sleepd_is_removed_before_supervisor_update() {
    let b = bench("legacy");
    for path in LEGACY_FILES {
        std::fs::create_dir_all(b.fake.path(path).parent().unwrap()).unwrap();
        std::fs::write(b.fake.path(path), "old").unwrap();
    }
    b.installer
        .run(SERIAL, Kind::Sleepd(TIMINGS), &never())
        .await
        .unwrap();
    for path in LEGACY_FILES {
        assert!(!b.fake.path(path).exists(), "{path}");
    }
    let shells = b.fake.shells();
    let legacy = shells
        .iter()
        .position(|s| s.contains("ctp-sleepd.sh"))
        .unwrap();
    let update = shells
        .iter()
        .position(|s| s.starts_with("supervisorctl reread"))
        .unwrap();
    assert!(legacy < update);
    assert!(!b.fake.read(WEBAPP_INDEX).unwrap().contains(LOADER_MARK));
}

#[tokio::test]
async fn uninstall_restores_stock_daemons_and_keeps_the_loader() {
    let b = bench("uninstall");
    b.installer
        .run(SERIAL, Kind::Loader(TIMINGS), &never())
        .await
        .unwrap();
    std::fs::write(b.fake.path("/supervisorctl.log"), "").unwrap();
    b.installer
        .run(SERIAL, Kind::Uninstall, &never())
        .await
        .unwrap();
    let fake = &b.fake;
    assert_eq!(
        fake.read(SUPERVISORD_CONF).unwrap(),
        crate::device::fake::SUPERVISORD
    );
    assert!(fake.read(SLEEPD_REMOTE).is_none());
    assert!(fake.read(SLEEPD_CONF_REMOTE).is_none());
    assert!(fake.read(WEBAPP_INDEX).unwrap().contains(LOADER_MARK));
    assert!(clean(fake) && fake.mounted_ro());
    assert!(!fake.sleepd_running());
    assert!(!b.installer.store.enrolled().unwrap().contains(SERIAL));
    let supervisor = fake.read("/supervisorctl.log").unwrap();
    assert_eq!(
        supervisor.lines().collect::<Vec<_>>(),
        [
            "stop tuxthing-sleepd",
            "start backlight",
            "status tuxthing-sleepd",
            "reread",
            "update",
            "start backlight",
            "start superbird",
            "start swupdate",
            "start bluetoothd",
        ]
    );
}

#[tokio::test]
async fn never_lists_or_removes_reverse_mappings() {
    let b = bench("never-list");
    for kind in [
        Kind::Loader(TIMINGS),
        Kind::Sleepd(TIMINGS),
        Kind::Uninstall,
    ] {
        b.installer.run(SERIAL, kind, &never()).await.unwrap();
    }
    assert!(
        !b.fake
            .state()
            .calls
            .iter()
            .any(|call| call.iter().any(|a| a == "reverse"))
    );
}

async fn interrupted(kind: Kind, prepare: Option<Kind>) {
    let probe = bench("count");
    if let Some(first) = prepare {
        probe.installer.run(SERIAL, first, &never()).await.unwrap();
    }
    let before = probe.fake.state().count;
    probe.installer.run(SERIAL, kind, &never()).await.unwrap();
    let steps = probe.fake.state().count - before;
    assert!(steps > 5);
    for mode in [Fail::Before, Fail::After] {
        for unplug in [false, true] {
            for at in 0..steps {
                let b = bench("matrix");
                if let Some(first) = prepare {
                    b.installer.run(SERIAL, first, &never()).await.unwrap();
                    std::fs::remove_file(b.fake.path("/supervisorctl.log")).unwrap();
                }
                let original = b.fake.snapshot();
                let enrolled = b.installer.store.devices().unwrap();
                {
                    let mut state = b.fake.state();
                    state.fail = Some((state.count + at, mode));
                    state.unplug_on_fail = unplug;
                }
                let result = b.installer.run(SERIAL, kind, &never()).await;
                let case = format!("{kind:?} step {at} {mode:?} unplug={unplug}: {result:?}");
                if unplug {
                    b.fake.plug(SERIAL, true);
                    b.fake.reboot();
                } else {
                    assert!(b.fake.mounted_ro(), "{case}");
                }
                b.installer.recover(SERIAL).await.unwrap();
                assert!(b.fake.mounted_ro(), "{case}");
                assert!(clean(&b.fake), "{case}");
                assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None, "{case}");
                assert_eq!(
                    b.fake.sleepd_running(),
                    b.fake.sleepd_installed(),
                    "{case}: the sleep daemon runs whenever it is installed"
                );
                let after = b.fake.snapshot();
                match &result {
                    Err(_) => {
                        assert_eq!(after, original, "{case}");
                        assert_eq!(b.installer.store.devices().unwrap(), enrolled, "{case}");
                    }
                    Ok(_) => assert_ne!(after, original, "{case}"),
                }
                if let Some(secret) = stored_key(&b.installer.store) {
                    assert!(
                        carries(&b.fake, &secret),
                        "{case}: stored key not on the device"
                    );
                }
                if let (Err(error), false) = (&result, unplug) {
                    assert!(!format!("{error:#}").contains("reconnected"), "{case}");
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_any_loader_step_is_recoverable() {
    interrupted(Kind::Loader(TIMINGS), None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_any_upgrade_step_is_recoverable() {
    interrupted(
        Kind::Loader(TIMINGS),
        Some(Kind::Loader(Timings::default())),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_any_sleep_daemon_step_is_recoverable() {
    interrupted(
        Kind::Sleepd(TIMINGS),
        Some(Kind::Loader(Timings::default())),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_any_uninstall_step_is_recoverable() {
    interrupted(Kind::Uninstall, Some(Kind::Loader(TIMINGS))).await;
}

fn sleepd_wake(level_file: Option<&str>) -> (String, String) {
    use std::process::Command;
    let scratch = Scratch::new("sleepd-wake");
    let dir = &scratch.0;
    std::fs::create_dir_all(dir.join("bl")).unwrap();
    std::fs::write(dir.join("bl/brightness"), "0\n").unwrap();
    std::fs::write(dir.join("bl/bl_power"), "4\n").unwrap();
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(
        dir.join("bin/supervisorctl"),
        format!("#!/bin/sh\necho \"$*\" >> {}/calls\n", dir.display()),
    )
    .unwrap();
    std::fs::set_permissions(
        dir.join("bin/supervisorctl"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    if let Some(text) = level_file {
        std::fs::write(dir.join("level"), text).unwrap();
    }
    let script = include_str!("../../../../device/sleepd/tuxthing-sleepd.sh");
    let start = script.find("chosen_level() {").unwrap();
    let end = script.find("# Saved clock value").unwrap();
    let functions = &script[start..end];
    let program = format!(
        "BRIGHTNESS_FILE={d}/level\nBACKLIGHT_DIR={d}/bl\nBACKLIGHT_PROGRAM=backlight\n\
         DARK_FLAG={d}/dark\nPATH={d}/bin:$PATH\n{functions}\nbl_on\n",
        d = dir.display()
    );
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(&program)
        .status()
        .unwrap();
    assert!(status.success());
    (
        std::fs::read_to_string(dir.join("bl/brightness")).unwrap(),
        std::fs::read_to_string(dir.join("calls")).unwrap_or_default(),
    )
}

#[test]
fn waking_the_screen_restores_the_chosen_level_and_leaves_the_light_sensor_stopped() {
    let (brightness, calls) = sleepd_wake(Some("128\n"));
    assert_eq!(brightness, "128\n");
    assert_eq!(calls, "stop backlight\n");
}

#[test]
fn waking_the_screen_without_a_chosen_level_starts_the_light_sensor() {
    for text in [None, Some(""), Some("abc\n"), Some("0\n"), Some("9999\n")] {
        let (brightness, calls) = sleepd_wake(text);
        assert_eq!(brightness, "0\n", "{text:?}");
        assert_eq!(calls, "start backlight\n", "{text:?}");
    }
}

const HOLDER_DIR: &str = "TUXTHING_TEST_LOCK_HOLDER";

#[tokio::test]
async fn lock_holder_process() {
    let Some(dir) = std::env::var_os(HOLDER_DIR) else {
        return;
    };
    let _held = Store::new(dir).try_lock_install(SERIAL).unwrap().unwrap();
    let child = crate::device::adb::command(&["push"]).spawn().unwrap();
    println!("\nholding {}", child.id().unwrap());
    tokio::time::sleep(Duration::from_secs(60)).await;
}

fn alive(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").starts_with(" Z"))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_killed_installer_frees_its_lock_and_takes_its_adb_command_with_it() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    let b = bench("killed-holder");
    let bin = b._state.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("adb"), "#!/bin/sh\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(bin.join("adb"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut holder = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "device::install::tests::lock_holder_process",
            "--exact",
            "--nocapture",
        ])
        .env(HOLDER_DIR, &b._state.0)
        .env("PATH", path)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let adb = BufReader::new(holder.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("holding ").map(str::to_owned))
        .expect("the holder reports its adb command");
    assert!(alive(&adb));
    b.installer
        .store
        .set_pending(
            SERIAL,
            Pending {
                transport: Some(1),
                mount: Mount::Ro,
                phase: Phase::Installing,
                slot: None,
            },
        )
        .unwrap();
    assert_eq!(b.installer.recover(SERIAL).await.unwrap(), Recovery::Busy);
    assert!(b.fake.shells().is_empty());
    holder.kill().unwrap();
    holder.wait().unwrap();
    let mut recovery = Recovery::Busy;
    for _ in 0..100 {
        if !alive(&adb) {
            recovery = b.installer.recover(SERIAL).await.unwrap();
            if recovery != Recovery::Busy {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(&adb), "the orphaned adb command is gone");
    assert_eq!(recovery, Recovery::Recovered);
}

async fn killed_at<T>(fake: &Fake, step: usize, mode: Fail, work: impl Future<Output = T>) -> bool {
    {
        let mut state = fake.state();
        state.hung = false;
        state.hang = Some((state.count + step, mode));
    }
    let hung = async {
        while !fake.state().hung {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let killed = tokio::select! {
        biased;
        () = hung => true,
        _ = work => false,
    };
    fake.state().hang = None;
    killed
}

fn assert_whole(b: &Bench, original: &[(String, Vec<u8>)], enrolled: bool, case: &str) {
    assert!(b.fake.mounted_ro(), "{case}");
    assert!(clean(&b.fake), "{case}");
    assert_eq!(b.installer.store.pending(SERIAL).unwrap(), None, "{case}");
    assert_eq!(
        b.fake.sleepd_running(),
        b.fake.sleepd_installed(),
        "{case}: the sleep daemon runs whenever it is installed"
    );
    let devices = b.installer.store.devices().unwrap();
    if b.fake.snapshot() == original {
        assert_eq!(devices.contains_key(SERIAL), enrolled, "{case}");
    } else {
        assert_eq!(
            devices.contains_key(SERIAL),
            b.fake.sleepd_installed(),
            "{case}"
        );
    }
    if let Some(secret) = stored_key(&b.installer.store) {
        assert!(
            carries(&b.fake, &secret),
            "{case}: stored key not on the device"
        );
    }
}

async fn killed(kind: Kind, prepare: Option<Kind>) {
    for (mode, reboot) in [(Fail::Before, false), (Fail::After, true)] {
        for at in 0.. {
            let b = bench("killed");
            if let Some(first) = prepare {
                b.installer.run(SERIAL, first, &never()).await.unwrap();
            }
            let original = b.fake.snapshot();
            let cancel = never();
            let run = b.installer.run(SERIAL, kind, &cancel);
            if !killed_at(&b.fake, at, mode, run).await {
                assert!(at > 5);
                break;
            }
            if reboot {
                b.fake.reboot();
            }
            let case = format!("{kind:?} step {at} {mode:?} reboot={reboot}");
            b.installer.recover(SERIAL).await.unwrap();
            assert_whole(&b, &original, prepare.is_some(), &case);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn being_killed_at_any_loader_step_is_recoverable() {
    killed(Kind::Loader(TIMINGS), None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn being_killed_at_any_upgrade_step_is_recoverable() {
    killed(
        Kind::Loader(TIMINGS),
        Some(Kind::Loader(Timings::default())),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn being_killed_at_any_sleep_daemon_step_is_recoverable() {
    killed(
        Kind::Sleepd(TIMINGS),
        Some(Kind::Loader(Timings::default())),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn being_killed_at_any_uninstall_step_is_recoverable() {
    killed(Kind::Uninstall, Some(Kind::Loader(TIMINGS))).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn being_killed_during_the_recovery_or_the_next_install_is_recoverable() {
    let steps = {
        let b = bench("killed-steps");
        let before = b.fake.state().count;
        b.installer
            .run(SERIAL, Kind::Loader(TIMINGS), &never())
            .await
            .unwrap();
        b.fake.state().count - before
    };
    for first in [8, steps - 5, steps - 2] {
        for install in [false, true] {
            for at in 0..12 {
                let b = bench("killed-twice");
                b.installer
                    .run(SERIAL, Kind::Loader(Timings::default()), &never())
                    .await
                    .unwrap();
                let original = b.fake.snapshot();
                let cancel = never();
                let run = b.installer.run(SERIAL, Kind::Loader(TIMINGS), &cancel);
                assert!(killed_at(&b.fake, first, Fail::After, run).await);
                let case = format!("step {first}, then install={install} step {at}");
                if install {
                    let again = b.installer.run(SERIAL, Kind::Sleepd(TIMINGS), &cancel);
                    killed_at(&b.fake, at, Fail::After, again).await;
                } else {
                    killed_at(&b.fake, at, Fail::After, b.installer.recover(SERIAL)).await;
                }
                b.installer.recover(SERIAL).await.unwrap();
                assert_whole(&b, &original, true, &case);
            }
        }
    }
}

#[tokio::test]
async fn retrying_a_recovery_that_only_lacks_the_remount_leaves_the_screen_alone() {
    let b = bench("retry-remount");
    b.installer
        .run(SERIAL, Kind::Loader(Timings::default()), &never())
        .await
        .unwrap();
    let cancel = never();
    let run = b.installer.run(SERIAL, Kind::Loader(TIMINGS), &cancel);
    assert!(killed_at(&b.fake, 8, Fail::After, run).await);
    std::fs::write(b.fake.path("/mount-busy"), "7").unwrap();
    std::fs::write(b.fake.path("/supervisorctl.log"), "").unwrap();
    assert!(b.installer.recover(SERIAL).await.is_err());
    assert_eq!(
        b.installer.recover(SERIAL).await.unwrap(),
        Recovery::Recovered
    );
    assert!(b.fake.mounted_ro() && b.fake.sleepd_running());
    let log = b.fake.read("/supervisorctl.log").unwrap();
    assert_eq!(log.matches("restart chromium").count(), 1, "{log}");
}

struct Daemon {
    scratch: Scratch,
    child: std::process::Child,
}

impl Daemon {
    fn start(name: &str, reachable: bool, sleep_after: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new(name);
        let dir = &scratch.0;
        for folder in ["bl", "bin", "state"] {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
        }
        for (file, text) in [
            ("bl/brightness", "128\n"),
            ("bl/bl_power", "0\n"),
            ("level", "128\n"),
            ("skew", "0\n"),
            ("checks", ""),
            ("chromium", "chromium STOPPED\n"),
            ("uptime", "10.00 5.00\n"),
        ] {
            std::fs::write(dir.join(file), text).unwrap();
        }
        for (stub, text) in [
            (
                "date",
                "#!/bin/sh\n[ \"$1\" = +%s ] || exit 1\n\
                 echo $(( $(/bin/date +%s) + $(cat \"$TEST_DIR/skew\") ))\n",
            ),
            (
                "wget",
                "#!/bin/sh\necho x >> \"$TEST_DIR/checks\"\n\
                 if [ -f \"$TEST_DIR/step\" ]; then mv \"$TEST_DIR/step\" \"$TEST_DIR/skew\"; fi\n\
                 [ -f \"$TEST_DIR/reachable\" ]\n",
            ),
            (
                "supervisorctl",
                "#!/bin/sh\n[ \"$1\" != status ] || cat \"$TEST_DIR/chromium\"\nexit 0\n",
            ),
            ("phb", "#!/bin/sh\necho \"$*\" >> \"$TEST_DIR/phb\"\n"),
        ] {
            let path = dir.join("bin").join(stub);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if reachable {
            std::fs::write(dir.join("reachable"), "").unwrap();
        }
        let script = dir.join("sleepd.sh");
        std::fs::write(&script, render_sleepd(TIMINGS).unwrap()).unwrap();
        let shell = ["/usr/bin/dash", "/bin/sh"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists())
            .unwrap();
        let child = std::process::Command::new(shell)
            .arg(&script)
            .env(
                "PATH",
                format!("{}/bin:{}", dir.display(), std::env::var("PATH").unwrap()),
            )
            .env("TEST_DIR", dir)
            .env("BACKLIGHT_DIR", dir.join("bl"))
            .env("BRIGHTNESS_FILE", dir.join("level"))
            .env("CLOCK_FILE", dir.join("clock"))
            .env("STATE_DIR", dir.join("state"))
            .env("MISC_DEVICE", "misc")
            .env("UPTIME_FILE", dir.join("uptime"))
            .env("INPUT_GLOB", dir.join("no-input"))
            .env("TICK", "0.02")
            .env("CHECK_EVERY", "1")
            .env("SLEEP_AFTER", sleep_after.to_string())
            .stdout(std::fs::File::create(dir.join("log")).unwrap())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Self { scratch, child };
        daemon.until("the first check", |d| d.checks() >= 1);
        daemon
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.scratch.0.join(file)).unwrap_or_default()
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.scratch.0.join(file), text).unwrap();
    }

    fn checks(&self) -> usize {
        self.read("checks").lines().count()
    }

    fn until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        for _ in 0..500 {
            if check(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}: {}", self.read("log"));
    }

    fn more_checks(&self, count: usize) {
        let seen = self.checks();
        self.until("more checks", |d| d.checks() >= seen + count);
    }

    fn touch(&self) {
        self.write("state/tuxthing-sleepd.input", "x\n");
        self.until("the input", |d| {
            d.read("state/tuxthing-sleepd.input").is_empty()
        });
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_sleep_daemon_names_its_build_and_the_dim_level_of_the_service() {
    let script = render_sleepd(TIMINGS).unwrap();
    assert_eq!(script.matches(&sleepd_build()).count(), 1);
    assert!(!script.contains(SLEEPD_BUILD));
    assert!(script.contains(&format!("\nBACKLIGHT_DIM={BACKLIGHT_DIM}\n")));
}

#[test]
fn a_clock_step_during_the_health_check_does_not_put_the_screen_to_sleep() {
    let daemon = Daemon::start("sleepd-step", false, 600);
    daemon.write("step", "3600\n");
    daemon.until("the step", |d| d.read("log").contains("clock stepped by"));
    daemon.more_checks(2);
    let log = daemon.read("log");
    assert!(!log.contains("sleeping"), "{log}");
    assert_eq!(daemon.read("bl/brightness"), "128\n");
}

#[test]
fn a_touch_lights_a_dimmed_screen_only_while_the_pc_is_unreachable() {
    let daemon = Daemon::start("sleepd-dimmed", true, 0);
    daemon.write("bl/brightness", "243\n");
    daemon.touch();
    daemon.more_checks(2);
    assert_eq!(daemon.read("bl/brightness"), "243\n", "the page wakes it");
    std::fs::remove_file(daemon.scratch.0.join("reachable")).unwrap();
    daemon.more_checks(2);
    assert_eq!(daemon.read("bl/brightness"), "243\n", "no touch, no light");
    daemon.touch();
    daemon.until("light", |d| d.read("bl/brightness") == "128\n");
    daemon.write("reachable", "");
    daemon.more_checks(2);
    daemon.write("bl/brightness", "243\n");
    std::fs::remove_file(daemon.scratch.0.join("reachable")).unwrap();
    daemon.touch();
    daemon.until("light again", |d| d.read("bl/brightness") == "128\n");
    assert!(!daemon.read("log").contains("sleeping"));
}

#[test]
fn a_boot_is_marked_as_good_once_and_only_when_chromium_runs() {
    let daemon = Daemon::start("sleepd-boot", true, 0);
    daemon.more_checks(1);
    assert_eq!(daemon.read("phb"), "", "too early");
    daemon.write("uptime", "61.00 5.00\n");
    daemon.more_checks(1);
    assert_eq!(daemon.read("phb"), "", "no Chromium");
    daemon.write("chromium", "chromium RUNNING pid 1\n");
    daemon.write("uptime", "125.00 5.00\n");
    daemon.until("the mark", |d| {
        d.read("log").contains("boot marked as good")
    });
    daemon.write("uptime", "500.00 5.00\n");
    daemon.more_checks(2);
    assert_eq!(daemon.read("phb"), "-r 1 misc\n");
}
