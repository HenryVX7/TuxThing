use super::*;
use crate::device::{
    adb::Output,
    fake::Fake,
    install::Layout,
    key::Secret,
    store::{Mount, Pending, Phase, tests::Scratch},
};
use std::sync::Mutex as StdMutex;

const SERIAL: &str = "SB1";

struct Bench {
    fake: Arc<Fake>,
    manager: Arc<Manager>,
    store: Store,
    stop: watch::Sender<bool>,
    settings: watch::Sender<config::Device>,
    shells: Arc<StdMutex<Vec<String>>>,
    _state: Scratch,
}

fn ok(stdout: &str) -> Output {
    Output {
        success: true,
        stdout: stdout.into(),
        stderr: String::new(),
    }
}

fn probe_answer(script: &str) -> &'static str {
    if script.contains("echo key=1") {
        "loader=1\nsleepd=1\nkey=1\n"
    } else {
        "loader=1\nsleepd=1\n"
    }
}

fn bench(name: &str, serial: Option<&str>, dash: bool) -> Bench {
    let fake = Fake::new(name);
    let state = Scratch::new(&format!("{name}-state"));
    let store = Store::new(&state.0);
    let (stop, shutdown) = watch::channel(false);
    let (settings, device) = watch::channel(config::Values::default().device);
    let shells = Arc::new(StdMutex::new(Vec::new()));
    let seen = shells.clone();
    {
        let mut state = fake.state();
        state.run_shell = dash;
        state.hook = Some(Box::new(move |_, script| {
            seen.lock().unwrap().push(script.to_owned());
            if script.starts_with("{ date -u -s @") {
                return Some(ok("1766100000\n"));
            }
            if !dash && script.contains("echo loader=1") {
                return Some(ok(probe_answer(script)));
            }
            None
        }));
    }
    let manager = Manager::new(Setup {
        adb: fake.adb(),
        store: store.clone(),
        serial: serial.map(str::to_owned),
        port: 9876,
        track: false,
        pace: Pace {
            poll: Duration::from_millis(20),
            max_retry: Duration::from_millis(80),
            clock_resync: Duration::from_millis(300),
            sleepd_debounce: Duration::from_millis(30),
        },
        settings: device,
        shutdown,
    })
    .with_installer(Installer {
        adb: fake.adb(),
        store: store.clone(),
        layout: Layout::under(&fake.root),
        verbose: false,
    });
    Bench {
        fake,
        manager,
        store,
        stop,
        settings,
        shells,
        _state: state,
    }
}

impl Bench {
    fn start(&self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.manager.clone().run())
    }

    fn count(&self, needle: &str) -> usize {
        self.shells
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.contains(needle))
            .count()
    }

    async fn until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        for _ in 0..500 {
            if check(self) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    async fn finish(self, task: tokio::task::JoinHandle<()>) -> Self {
        self.stop.send_replace(true);
        timeout(Duration::from_secs(10), task)
            .await
            .expect("manager stops")
            .unwrap();
        self
    }
}

fn reverses(fake: &Fake) -> usize {
    fake.state()
        .calls
        .iter()
        .filter(|c| c.get(2).is_some_and(|a| a == "reverse"))
        .count()
}

#[tokio::test]
async fn recognition_alone_is_not_enough() {
    let b = bench("unknown", None, false);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    sleep(Duration::from_millis(150)).await;
    assert!(!b.manager.accepts_device_port());
    let b = b.finish(task).await;
    assert_eq!(reverses(&b.fake), 0);
    assert!(b.fake.state().calls.is_empty(), "no adb traffic at all");
}

#[tokio::test]
async fn enrolled_devices_forward_and_get_the_clock_without_a_flag() {
    let b = bench("enrolled", None, true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    let reply = b
        .manager
        .admin("device.enroll", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(reply["changed"], true);
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    assert!(b.manager.accepts_device_port());
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    b.until("key written", |b| b.manager.needs_reinstall().is_empty())
        .await;
    b.until("resync", |b| b.count("date -u -s @") >= 2).await;
    b.fake.unplug(SERIAL);
    b.until("unplug", |b| b.manager.forwarding().is_empty())
        .await;
    let clocks = b.count("date -u -s @");
    sleep(Duration::from_millis(700)).await;
    assert_eq!(b.count("date -u -s @"), clocks, "no resync after unplug");
    let b = b.finish(task).await;
    assert_eq!(reverses(&b.fake), 1);
}

#[tokio::test]
async fn a_flagged_serial_is_forwarded_but_never_repaired() {
    let b = bench("flagged", Some(SERIAL), true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    sleep(Duration::from_millis(100)).await;
    let b = b.finish(task).await;
    assert_eq!(b.count("echo loader=1"), 0);
    assert!(b.fake.read("/etc/tuxthing-sleepd.sh").is_none());
}

#[tokio::test]
async fn an_enrolled_device_back_on_stock_software_is_repaired() {
    let b = bench("repair", None, true);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.until("reinstall", |b| {
        b.fake
            .read("/usr/share/qt-superbird-app/webapp/index.html")
            .is_some_and(|html| html.contains("tuxthing loader"))
    })
    .await;
    b.until("journal", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    b.until("settling", |b| b.manager.installing() == [SERIAL])
        .await;
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro());
    assert!(b.count("date -u -s @") >= 1);
}

#[tokio::test]
async fn auto_repair_off_still_sets_the_clock() {
    let b = bench("no-repair", None, true);
    b.settings.send_modify(|d| d.auto_repair = false);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    sleep(Duration::from_millis(100)).await;
    let b = b.finish(task).await;
    assert_eq!(b.count("echo loader=1"), 0);
}

#[tokio::test]
async fn a_failing_clock_does_not_block_forwarding_or_repair() {
    let b = bench("clock-fails", None, false);
    b.fake.state().hook = Some(Box::new({
        let seen = b.shells.clone();
        move |_, script| {
            seen.lock().unwrap().push(script.to_owned());
            if script.starts_with("{ date") {
                return Some(Output {
                    success: false,
                    stdout: String::new(),
                    stderr: "date: can't set date".into(),
                });
            }
            script
                .contains("echo loader=1")
                .then(|| ok(probe_answer(script)))
        }
    }));
    b.fake.plug(SERIAL, true);
    b.store
        .enroll_with_key(SERIAL, &Secret::generate().unwrap())
        .unwrap();
    let task = b.start();
    b.until("probe", |b| b.count("echo loader=1") == 1).await;
    assert_eq!(b.manager.forwarding(), [SERIAL]);
    b.finish(task).await;
}

#[tokio::test]
async fn backlight_requests_never_wait_and_only_the_latest_is_applied() {
    let b = bench("backlight", Some(SERIAL), false);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    b.fake.state().shell_delay = Duration::from_millis(300);
    b.manager.set_backlight(false);
    b.until("first", |b| b.count("supervisorctl stop backlight") == 1)
        .await;
    let started = std::time::Instant::now();
    for on in [true, false, true, false, true] {
        b.manager.set_backlight(on);
    }
    assert!(started.elapsed() < Duration::from_millis(50));
    b.until("latest", |b| b.count("supervisorctl start backlight") == 1)
        .await;
    sleep(Duration::from_millis(700)).await;
    let b = b.finish(task).await;
    assert_eq!(b.count("supervisorctl stop backlight"), 1);
    assert_eq!(b.count("supervisorctl start backlight"), 1);
}

#[tokio::test]
async fn an_interrupted_install_is_recovered_after_reconnecting() {
    let b = bench("recover", None, true);
    b.fake.plug(SERIAL, true);
    let interrupted = Pending {
        transport: Some(99),
        mount: Mount::Ro,
        phase: Phase::Installing,
        slot: Some("_a".into()),
    };
    std::fs::create_dir_all(b.fake.path("/usr/share/qt-superbird-app/tuxthing-stage")).unwrap();
    b.store.set_pending(SERIAL, interrupted.clone()).unwrap();
    let task = b.start();
    b.until("recovered", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    assert!(
        !b.fake
            .path("/usr/share/qt-superbird-app/tuxthing-stage")
            .exists()
    );
    assert_eq!(reverses(&b.fake), 0, "recovery does not enroll or forward");
    b.finish(task).await;
}

#[tokio::test]
async fn an_install_left_on_the_other_slot_is_not_recovered() {
    let b = bench("recover-other-slot", None, true);
    b.fake.plug(SERIAL, true);
    std::fs::create_dir_all(b.fake.path("/usr/share/qt-superbird-app/tuxthing-stage")).unwrap();
    b.store
        .set_pending(
            SERIAL,
            Pending {
                transport: Some(99),
                mount: Mount::Ro,
                phase: Phase::Installing,
                slot: Some("_b".into()),
            },
        )
        .unwrap();
    let task = b.start();
    b.until("journal cleared", |b| {
        b.store.pending(SERIAL).unwrap().is_none()
    })
    .await;
    let b = b.finish(task).await;
    assert!(
        b.fake
            .path("/usr/share/qt-superbird-app/tuxthing-stage")
            .exists(),
        "nothing on the booted slot is touched for the other one"
    );
    assert_eq!(b.count("remount"), 0);
}

#[tokio::test]
async fn an_install_still_running_on_the_same_connection_is_left_alone() {
    let b = bench("in-progress", None, true);
    b.fake.plug(SERIAL, true);
    b.store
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
    let task = b.start();
    sleep(Duration::from_millis(200)).await;
    let b = b.finish(task).await;
    assert!(b.store.pending(SERIAL).unwrap().is_some());
    assert!(b.shells.lock().unwrap().is_empty());
}

#[tokio::test]
async fn admin_operations() {
    let b = bench("admin", None, true);
    b.fake.plug(SERIAL, true);
    b.fake.plug("PHONE", false);
    let task = b.start();
    let list = b.manager.admin("device.list", json!({})).await.unwrap();
    assert_eq!(
        list["devices"],
        json!([{"serial": SERIAL, "enrolled": false, "forwarding": false, "needsReinstall": false}])
    );
    assert_eq!(
        list["other"],
        json!([{"serial": "PHONE", "state": "device"}])
    );
    assert!(
        b.manager
            .admin("device.enroll", json!({"serial": "PHONE"}))
            .await
            .is_err()
    );
    assert!(
        b.manager
            .admin("device.install", json!({"serial": SERIAL, "part": "x"}))
            .await
            .is_err()
    );
    assert!(
        b.manager
            .admin("device.install", json!({"serial": "-s"}))
            .await
            .is_err()
    );
    let guard = b.manager.busy.clone().try_lock_owned().unwrap();
    let busy = b
        .manager
        .admin("device.install", json!({"serial": SERIAL}))
        .await
        .unwrap_err();
    assert!(format!("{busy:#}").contains("another Car Thing operation"));
    drop(guard);
    assert!(b.manager.installing().is_empty());
    let done = b
        .manager
        .admin("device.install", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(done["warnings"], json!([]));
    assert_eq!(b.manager.installing(), [SERIAL]);
    assert!(b.store.enrolled().unwrap().contains(SERIAL));
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    let list = b.manager.admin("device.list", json!({})).await.unwrap();
    assert_eq!(
        list["devices"],
        json!([{"serial": SERIAL, "enrolled": true, "forwarding": true, "needsReinstall": false}])
    );
    assert_eq!(list["needsReinstall"], json!([]));
    let forgot = b
        .manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(forgot["forwardingUntilReplug"], true);
    b.until("forgotten", |b| b.manager.forwarding().is_empty())
        .await;
    b.manager
        .admin("device.uninstall", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert!(b.fake.read("/etc/tuxthing-sleepd.sh").is_none());
    assert!(b.manager.admin("device.nope", json!({})).await.is_err());
    b.finish(task).await;
}

fn serve_probes(b: &Bench) {
    let manager = Arc::downgrade(&b.manager);
    b.fake.listen("tcp:9876", move |path| {
        let nonce = path.strip_prefix(crate::device::PROBE_PATH).unwrap_or("");
        manager
            .upgrade()
            .is_some_and(|manager| manager.answer_ownership_probe(nonce))
    });
}

fn probes(b: &Bench) -> usize {
    b.fake
        .shells()
        .iter()
        .filter(|s| s.starts_with("wget "))
        .count()
}

#[tokio::test]
async fn a_restarted_service_takes_over_its_own_leftover_mapping() {
    let b = bench("restart-leftover", None, true);
    b.fake.plug(SERIAL, true);
    b.fake.map(SERIAL, "tcp:9876");
    b.store
        .enroll_with_key(SERIAL, &Secret::generate().unwrap())
        .unwrap();
    serve_probes(&b);
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    assert_eq!(probes(&b), 1);
    let b = b.finish(task).await;
    assert_eq!(reverses(&b.fake), 1);
}

#[tokio::test]
async fn a_mapping_owned_by_another_service_is_not_claimed() {
    let b = bench("restart-other", None, true);
    b.fake.plug(SERIAL, true);
    b.fake.map(SERIAL, "tcp:8780");
    b.fake.listen("tcp:8780", |_| false);
    b.store
        .enroll_with_key(SERIAL, &Secret::generate().unwrap())
        .unwrap();
    serve_probes(&b);
    let task = b.start();
    b.until("probed", |b| probes(b) == 1).await;
    let polls = |b: &Bench| {
        b.fake
            .state()
            .calls
            .iter()
            .filter(|c| c[0] == "devices")
            .count()
    };
    let seen = polls(&b);
    b.until("more polls", |b| polls(b) >= seen + 5).await;
    assert_eq!(probes(&b), 1, "not probed again on every poll");
    assert_eq!(reverses(&b.fake), 1, "not re-reversed on every poll");
    assert!(b.manager.forwarding().is_empty());
    assert_eq!(b.count("date -u -s @"), 0);
    b.finish(task).await;
}

#[tokio::test]
async fn forget_then_enroll_again_forwards_without_a_replug_or_probe() {
    let b = bench("forget-enroll", None, true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.manager
        .admin("device.enroll", json!({"serial": SERIAL}))
        .await
        .unwrap();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    b.manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    b.until("forgotten", |b| b.manager.forwarding().is_empty())
        .await;
    b.manager
        .admin("device.enroll", json!({"serial": SERIAL}))
        .await
        .unwrap();
    b.until("forwarding again", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.until("clock again", |b| b.count("date -u -s @") >= 2)
        .await;
    assert_eq!(probes(&b), 0);
    b.finish(task).await;
}

#[tokio::test]
async fn timing_changes_update_the_sleep_daemon_on_enrolled_devices() {
    let b = bench("timings", None, true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.manager
        .admin("device.install", json!({"serial": SERIAL}))
        .await
        .unwrap();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.settings.send_modify(|d| d.sleep_after_min = 5);
    b.settings.send_modify(|d| d.sleep_after_min = 7);
    b.until("pushed", |b| {
        b.fake
            .read("/etc/tuxthing-sleepd.sh")
            .is_some_and(|s| s.contains("SLEEP_AFTER:-420}"))
    })
    .await;
    b.finish(task).await;
}

fn key_of(store: &Store) -> Secret {
    match store.devices().unwrap().remove(SERIAL) {
        Some(Credential::Key(secret)) => secret,
        other => panic!("no key stored: {other:?}"),
    }
}

#[tokio::test]
async fn device_rights_need_the_enrolled_key_and_forgetting_revokes_them() {
    let b = bench("rights", None, true);
    b.fake.plug(SERIAL, true);
    let secret = Secret::generate().unwrap();
    b.store.enroll_with_key(SERIAL, &secret).unwrap();
    b.manager.refresh_enrolled();
    let right = b.manager.client(Some(secret.hex()));
    let missing = b.manager.client(None);
    let wrong = b.manager.client(Some(Secret::generate().unwrap().hex()));
    assert!(right.authorized());
    assert!(!missing.authorized() && !wrong.authorized());
    assert!(b.manager.connected());
    drop(right);
    assert!(!b.manager.connected());
    let right = b.manager.client(Some(secret.hex()));
    assert!(b.manager.connected());
    b.manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert!(!right.authorized());
    assert!(!b.manager.connected());
    b.store.enroll(SERIAL).unwrap();
    b.manager.refresh_enrolled();
    assert!(!right.authorized() && !missing.authorized());
    assert_eq!(b.manager.needs_reinstall(), [SERIAL]);
}

#[tokio::test]
async fn a_flagged_serial_is_not_credentialed_unless_enrolled() {
    let b = bench("flag-rights", Some(SERIAL), true);
    let anyone = b.manager.client(None);
    assert!(anyone.authorized());
    b.manager.refresh_enrolled();
    assert!(anyone.authorized());
    let secret = Secret::generate().unwrap();
    b.store.enroll_with_key(SERIAL, &secret).unwrap();
    b.manager.refresh_enrolled();
    assert!(!anyone.authorized());
    assert!(b.manager.client(Some(secret.hex())).authorized());
}

#[tokio::test]
async fn legacy_enrollment_keeps_working_until_auto_repair_writes_a_key() {
    let b = bench("migrate", None, true);
    b.fake.plug(SERIAL, true);
    b.manager
        .installer
        .run(
            SERIAL,
            Kind::Loader(Timings::default()),
            &b.manager.shutdown,
        )
        .await
        .unwrap();
    let old = key_of(&b.store);
    std::fs::write(
        b._state.0.join("enrolled-devices.json"),
        format!(r#"{{"version": 1, "serials": ["{SERIAL}"]}}"#),
    )
    .unwrap();
    b.settings.send_modify(|d| d.auto_repair = false);
    b.manager.refresh_enrolled();
    let legacy = b.manager.client(None);
    assert!(legacy.authorized());
    assert_eq!(b.manager.needs_reinstall(), [SERIAL]);
    let list = b.manager.admin("device.list", json!({})).await.unwrap();
    assert_eq!(list["devices"][0]["needsReinstall"], true);
    assert_eq!(list["needsReinstall"], json!([SERIAL]));
    b.settings.send_modify(|d| d.auto_repair = true);
    let task = b.start();
    b.until("key written", |b| b.manager.needs_reinstall().is_empty())
        .await;
    let b = b.finish(task).await;
    let new = key_of(&b.store);
    assert_ne!(new, old);
    assert!(
        b.fake
            .read("/usr/share/qt-superbird-app/webapp/index.html")
            .unwrap()
            .contains(&new.hex())
    );
    assert!(!legacy.authorized());
    assert!(b.manager.client(Some(new.hex())).authorized());
}

#[tokio::test]
async fn a_loader_with_the_current_key_is_not_reinstalled() {
    let b = bench("keyed", None, true);
    b.fake.plug(SERIAL, true);
    b.manager
        .installer
        .run(
            SERIAL,
            Kind::Loader(Timings::default()),
            &b.manager.shutdown,
        )
        .await
        .unwrap();
    let key = key_of(&b.store);
    std::fs::remove_file(b.fake.path("/supervisorctl.log")).unwrap();
    b.shells.lock().unwrap().clear();
    let task = b.start();
    b.until("probe", |b| b.count("echo key=1") == 1).await;
    sleep(Duration::from_millis(150)).await;
    let b = b.finish(task).await;
    assert_eq!(key_of(&b.store), key);
    assert!(b.fake.read("/supervisorctl.log").is_none());
}

#[test]
fn missing_adb_permissions_are_reported_once_per_device() {
    let mut denied = BTreeSet::new();
    let denied_one = Listing::parse(
        "SB1 no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-1\n",
    );
    assert_eq!(note_denied(&denied_one, &mut denied), [SERIAL]);
    assert!(note_denied(&denied_one, &mut denied).is_empty());
    assert!(note_denied(&Listing::parse(""), &mut denied).is_empty());
    assert_eq!(note_denied(&denied_one, &mut denied), [SERIAL]);
}

#[test]
fn clock_commands_match_the_busybox_forms() {
    assert_eq!(
        clock_command(1766100000),
        "{ date -u -s @1766100000 || date -u -D %s -s 1766100000; } >/dev/null 2>&1 || exit 3; \
         hwclock -w -u >/dev/null 2>&1; date +%s"
    );
    assert_eq!(parse_epoch("1766100000\n"), Some(1766100000));
    assert_eq!(parse_epoch("noise\n 1766100000 \n"), Some(1766100000));
    assert_eq!(parse_epoch("17661\n"), None);
    assert_eq!(parse_epoch(""), None);
}
