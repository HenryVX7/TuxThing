use super::*;
use crate::device::{
    adb::Output,
    fake::{Fail, Fake},
    install::Layout,
    key::Secret,
    store::{Mount, Pending, Phase, tests::Scratch},
    stuck::tests::kills,
};
use std::sync::Mutex as StdMutex;

const SERIAL: &str = "SB1";
const NEVER: Duration = Duration::from_secs(3600);

struct Bench {
    fake: Arc<Fake>,
    usb: Usb,
    manager: Arc<Manager>,
    store: Store,
    stop: watch::Sender<bool>,
    settings: watch::Sender<config::CarThing>,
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
    bench_with(name, serial, dash, true)
}

fn bench_with(name: &str, serial: Option<&str>, dash: bool, control: bool) -> Bench {
    bench_paced(name, serial, dash, control, None)
}

fn tracked(name: &str, relist: Duration) -> Bench {
    bench_paced(name, None, true, true, Some(relist))
}

fn bench_paced(
    name: &str,
    serial: Option<&str>,
    dash: bool,
    control: bool,
    tracked: Option<Duration>,
) -> Bench {
    let fake = Fake::new(name);
    let state = Scratch::new(&format!("{name}-state"));
    let store = Store::new(&state.0);
    let usb = Usb::under(&state.0.join("usb"));
    let (stop, shutdown) = watch::channel(false);
    let (settings, device) = watch::channel(config::Values::default().car_thing());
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
        usb: Some(usb.clone()),
        store: store.clone(),
        serial: serial.map(str::to_owned),
        port: 9876,
        track: tracked.is_some(),
        control,
        pace: Pace {
            poll: Duration::from_millis(20),
            relist: tracked.unwrap_or_default(),
            max_retry: Duration::from_millis(80),
            clock_resync: match tracked {
                Some(_) => NEVER,
                None => Duration::from_millis(300),
            },
            sleepd_debounce: Duration::from_millis(30),
            brightness_debounce: Duration::from_millis(30),
            preview: Duration::from_millis(600),
            power_wait: Duration::from_millis(80),
            stuck_wait: Duration::from_millis(100),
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
        usb,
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

fn list_failures(b: &Bench, count: usize) {
    b.fake.state().list_failures = count;
}

#[tokio::test]
async fn a_failed_device_list_is_not_an_unplug() {
    let b = bench("list-fails", Some(SERIAL), true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    for _ in 0..3 {
        list_failures(&b, 1);
        b.until("failed list", |b| b.fake.state().list_failures == 0)
            .await;
        let listed = b.lists();
        b.until("a good list", |b| b.lists() >= listed + 2).await;
        assert_eq!(b.manager.forwarding(), [SERIAL]);
    }
    assert_eq!(reverses(&b.fake), 1, "not attached again");
    b.fake.unplug(SERIAL);
    b.until("unplug", |b| b.manager.forwarding().is_empty())
        .await;
    b.fake.plug(SERIAL, true);
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    list_failures(&b, 1000);
    b.until("adb gone", |b| b.manager.forwarding().is_empty())
        .await;
    list_failures(&b, 0);
    b.finish(task).await;
}

#[tokio::test]
async fn a_car_thing_adb_lost_is_forwarded_again_after_a_server_restart() {
    let b = bench("adb-stuck", Some(SERIAL), true);
    b.fake.plug(SERIAL, true);
    b.usb.plug(SERIAL, 34);
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.fake.state().unlisted.insert(SERIAL.into());
    b.until("adb loses it", |b| b.manager.forwarding().is_empty())
        .await;
    b.until("forwarding again", |b| b.manager.forwarding() == [SERIAL])
        .await;
    let b = b.finish(task).await;
    assert_eq!(kills(&b.fake), 1);
}

#[tokio::test]
async fn a_connection_has_one_clock_task_however_often_it_is_attached() {
    let b = bench("one-attachment", Some(SERIAL), true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    for _ in 0..4 {
        let seen = reverses(&b.fake);
        b.fake.state().restarted = true;
        b.until("attached again", |b| reverses(&b.fake) > seen)
            .await;
        b.fake.state().restarted = false;
    }
    b.until("one task left", |b| *b.manager.jobs.borrow() == 1)
        .await;
    b.finish(task).await;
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
    assert_eq!(pushes(&b), 0);
    assert!(!b.fake.sleepd_installed());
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
    b.manager.set_backlight(true);
    let task = b.start();
    b.until("the attach work", |b| {
        b.count("supervisorctl start backlight") == 1
    })
    .await;
    b.fake.state().shell_delay = Duration::from_millis(300);
    b.manager.set_backlight(false);
    b.until("first", |b| b.count("supervisorctl stop backlight") == 1)
        .await;
    let started = std::time::Instant::now();
    for on in [true, false, true, false, true] {
        b.manager.set_backlight(on);
    }
    assert!(started.elapsed() < Duration::from_millis(50));
    b.until("latest", |b| b.count("supervisorctl start backlight") == 2)
        .await;
    sleep(Duration::from_millis(700)).await;
    let b = b.finish(task).await;
    assert_eq!(b.count("supervisorctl stop backlight"), 1);
    assert_eq!(b.count("supervisorctl start backlight"), 2);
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
async fn an_install_running_in_another_process_is_left_alone_until_it_ends() {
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
    let held = b.store.try_lock_install(SERIAL).unwrap().unwrap();
    let task = b.start();
    sleep(Duration::from_millis(200)).await;
    assert!(b.store.pending(SERIAL).unwrap().is_some());
    assert!(b.shells.lock().unwrap().is_empty());
    drop(held);
    b.until("recovered", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    b.finish(task).await;
}

async fn stopped_during_a_push(name: &str, old: bool, change: impl Fn(&mut config::CarThing)) {
    let b = bench(name, None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    if old {
        let path = b.fake.path("/etc/tuxthing-sleepd.sh");
        std::fs::write(&path, "#!/bin/sh\necho old\n").unwrap();
        b.settings.send_modify(|d| d.auto_repair = false);
    }
    let task = b.start();
    b.until("probed", |b| b.count("echo key=1") >= 2).await;
    sleep(Duration::from_millis(300)).await;
    b.fake.state().push_delay = Duration::from_secs(30);
    let before = pushes(&b);
    b.settings.send_modify(|d| change(d));
    b.until("push", |b| pushes(b) > before).await;
    b.fake.state().shell_delay = Duration::from_millis(100);
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro());
    assert!(b.fake.sleepd_running());
    assert_eq!(b.store.pending(SERIAL).unwrap(), None);
}

#[tokio::test]
async fn stopping_during_a_timing_update_waits_for_the_rollback() {
    stopped_during_a_push("stop-timing", false, |d| d.sleep_after_min = 7).await;
}

#[tokio::test]
async fn stopping_during_a_brightness_update_waits_for_the_rollback() {
    stopped_during_a_push("stop-brightness", true, |d| d.brightness = 50).await;
}

#[tokio::test]
async fn stopping_waits_for_a_backlight_command() {
    let b = bench("stop-backlight", Some(SERIAL), true);
    b.fake.plug(SERIAL, true);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") == 1).await;
    sleep(Duration::from_millis(100)).await;
    b.fake.state().shell_delay = Duration::from_millis(400);
    let before = b.fake.shells().len();
    b.manager.set_backlight(false);
    b.until("dim", |b| b.fake.shells().len() > before).await;
    let b = b.finish(task).await;
    assert_eq!(
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .as_deref(),
        Some("243\n")
    );
}

#[tokio::test]
async fn forgetting_during_an_auto_repair_sticks() {
    let b = bench("forget-repair", None, true);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    b.fake.state().push_delay = Duration::from_millis(300);
    let task = b.start();
    b.until("push", |b| pushes(b) > 0).await;
    let forgot = b
        .manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(forgot["enrolled"], false);
    b.until("install done", |b| {
        b.count("tuxthing-backup/.complete && rm -rf") > 0 && b.manager.busy.try_lock().is_ok()
    })
    .await;
    assert!(b.store.enrolled().unwrap().is_empty());
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro() && b.store.pending(SERIAL).unwrap().is_none());
}

#[tokio::test]
async fn forgetting_during_a_first_install_is_refused() {
    let b = bench("forget-first", None, true);
    b.fake.plug(SERIAL, true);
    b.fake.state().push_delay = Duration::from_millis(300);
    let task = b.start();
    let manager = b.manager.clone();
    let install = tokio::spawn(async move {
        manager
            .admin("device.install", json!({"serial": SERIAL}))
            .await
    });
    b.until("push", |b| pushes(b) > 0).await;
    let forget = b
        .manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await;
    install.await.unwrap().unwrap();
    assert!(b.store.enrolled().unwrap().contains(SERIAL));
    let error = forget.expect_err("the install enrolls it, so it is not forgotten");
    assert!(
        format!("{error:#}").contains("an install is running"),
        "{error:#}"
    );
    b.finish(task).await;
}

#[tokio::test]
async fn another_key_without_auto_repair_is_logged_once_per_attach() {
    const OTHER_PC: &str = "SBOTHERPC";
    tuxthing::logs::init();
    let b = bench("other-key-log", None, true);
    b.fake.plug(OTHER_PC, true);
    let (_keep, never) = watch::channel(false);
    let kind = Kind::Loader(Timings::from_settings(&b.settings.borrow()));
    let installer = b.manager.installer.clone();
    installer.run(OTHER_PC, kind, &never).await.unwrap();
    b.store
        .enroll_with_key(OTHER_PC, &Secret::generate().unwrap())
        .unwrap();
    b.settings.send_modify(|d| d.auto_repair = false);
    let logged = || {
        let (lines, _) = tuxthing::logs::buffer().tail(1000, usize::MAX);
        lines
            .into_iter()
            .filter(|line| line.contains("ERPC") && line.contains("another device key"))
            .collect::<Vec<_>>()
    };
    let task = b.start();
    b.until("the first attach", |_| logged().len() == 1).await;
    assert!(logged()[0].contains("tuxthing install-loader"));
    sleep(Duration::from_millis(400)).await;
    assert_eq!(logged().len(), 1, "not repeated on every poll");
    b.fake.plug(OTHER_PC, true);
    b.until("the second attach", |_| logged().len() == 2).await;
    let b = b.finish(task).await;
    assert_eq!(pushes(&b), 3, "nothing is reinstalled");
}

#[tokio::test]
async fn a_daemon_that_always_looks_outdated_is_reinstalled_once_per_run() {
    let b = bench("always-outdated", None, true);
    b.fake.plug(SERIAL, true);
    std::fs::write(b.fake.path("/grep-blind"), "").unwrap();
    installed_key(&b).await;
    let task = b.start();
    b.until("reinstall", |b| pushes(b) == 3 + 2).await;
    for level in [20, 40] {
        let probes = b.count("echo key=1");
        b.fake.plug(SERIAL, true);
        b.until("attach", |b| b.count("echo key=1") > probes).await;
        b.settings.send_modify(|d| d.brightness = level);
        sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(pushes(&b), 3 + 2);
    b.settings.send_modify(|d| d.sleep_after_min = 5);
    b.until("timings still arrive", |b| {
        b.fake
            .read("/etc/tuxthing-sleepd.sh")
            .is_some_and(|script| script.contains("SLEEP_AFTER:-300}"))
    })
    .await;
    b.until("idle", |b| b.manager.busy.try_lock().is_ok()).await;
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro() && b.fake.sleepd_running());
}

#[tokio::test]
async fn a_failed_recovery_is_tried_again_on_the_same_connection() {
    let b = bench("recover-retry", None, true);
    b.fake.plug(SERIAL, true);
    b.store
        .set_pending(
            SERIAL,
            Pending {
                transport: None,
                mount: Mount::Ro,
                phase: Phase::Installing,
                slot: None,
            },
        )
        .unwrap();
    let refused = Arc::new(StdMutex::new(0));
    let seen = refused.clone();
    b.fake.state().hook = Some(Box::new(move |_, script| {
        let mut refused = seen.lock().unwrap();
        (script.contains("remount,rw") && *refused < 2).then(|| {
            *refused += 1;
            Output {
                success: false,
                stdout: String::new(),
                stderr: "closed".into(),
            }
        })
    }));
    let task = b.start();
    b.until("recovered", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    assert_eq!(*refused.lock().unwrap(), 2);
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro());
}

#[tokio::test]
async fn auto_repair_waits_for_an_install_by_another_process_and_then_accepts_it() {
    let b = bench("repair-waits", None, true);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    let held = b.store.try_lock_install(SERIAL).unwrap().unwrap();
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") >= 1).await;
    sleep(Duration::from_millis(150)).await;
    assert_eq!(pushes(&b), 0);
    for op in ["device.install", "device.uninstall", "device.reboot"] {
        let busy = b
            .manager
            .admin(op, json!({"serial": SERIAL}))
            .await
            .unwrap_err();
        assert!(
            format!("{busy:#}").contains("another Car Thing operation"),
            "{op}: {busy:#}"
        );
    }
    let (_keep, never) = watch::channel(false);
    let kind = Kind::Loader(Timings::from_settings(&b.settings.borrow()));
    let other = b.manager.installer.clone();
    other.run_locked(&held, kind, true, &never).await.unwrap();
    let key = key_of(&b.store);
    let pushed = pushes(&b);
    drop(held);
    b.until("probe", |b| b.count("echo key=1") >= 2).await;
    sleep(Duration::from_millis(200)).await;
    let b = b.finish(task).await;
    assert_eq!(key_of(&b.store), key);
    assert_eq!(pushes(&b), pushed);
}

fn pushes(b: &Bench) -> usize {
    b.fake
        .state()
        .calls
        .iter()
        .filter(|c| c.get(2).is_some_and(|a| a == "push"))
        .count()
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
    assert!(b.manager.working().is_empty());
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
    b.until("attach work done", |b| *b.manager.jobs.borrow() == 0)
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

fn gate(b: &Bench, key: Option<&Secret>) -> Gate {
    let mut gate = b.manager.gate();
    gate.hello(key.map(Secret::hex));
    gate
}

#[tokio::test]
async fn forgetting_one_of_two_devices_shuts_out_only_its_page() {
    let b = bench("gate-two", None, true);
    let (one, two) = (Secret::generate().unwrap(), Secret::generate().unwrap());
    b.store.enroll_with_key(SERIAL, &one).unwrap();
    b.store.enroll_with_key("SB2", &two).unwrap();
    b.manager.refresh_enrolled();
    let mut first = gate(&b, Some(&one));
    let second = gate(&b, Some(&two));
    assert!(first.admitted() && second.admitted());
    assert!(!gate(&b, None).admitted());
    assert!(!gate(&b, Some(&Secret::generate().unwrap())).admitted());
    first.changed.mark_unchanged();
    b.manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    timeout(Duration::from_secs(1), first.changed())
        .await
        .expect("an open page is told at once");
    assert!(!first.admitted() && !gate(&b, Some(&one)).admitted());
    assert!(second.admitted() && gate(&b, Some(&two)).admitted());
    b.manager
        .admin("device.forget", json!({"serial": "SB2"}))
        .await
        .unwrap();
    assert!(!second.admitted() && !gate(&b, None).admitted());
    assert!(!b.manager.accepts_device_port());
}

#[tokio::test]
async fn keyless_enrollments_keep_admitting_pages_without_a_key() {
    let b = bench("gate-legacy", None, true);
    std::fs::write(
        b._state.0.join("enrolled-devices.json"),
        r#"{"version": 1, "serials": ["SB2"]}"#,
    )
    .unwrap();
    let secret = Secret::generate().unwrap();
    b.store.enroll_with_key(SERIAL, &secret).unwrap();
    b.manager.refresh_enrolled();
    let keyed = gate(&b, Some(&secret));
    let legacy = gate(&b, None);
    assert!(keyed.admitted() && legacy.admitted() && legacy.authorized());
    b.manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert!(!keyed.admitted(), "the forgotten device's open page closes");
    assert!(
        gate(&b, None).admitted(),
        "the legacy device still connects"
    );
    b.store.forget("SB2").unwrap();
    enroll(&b);
    let waiting = gate(&b, None);
    assert!(waiting.admitted() && !waiting.authorized());
    b.store.enroll_with_key("SB2", &secret).unwrap();
    b.manager.refresh_enrolled();
    assert!(!waiting.admitted(), "a keyed device is enrolled as well");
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

fn enroll(b: &Bench) {
    b.store.enroll(SERIAL).unwrap();
    b.manager.refresh_enrolled();
}

#[tokio::test]
async fn device_info_reads_firmware_identifiers_and_brightness() {
    let b = bench("info", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    let info = b
        .manager
        .admin("device.info", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(info["serial"], SERIAL);
    assert_eq!(info["firmware"], "v8.9.2-release");
    assert_eq!(info["usid"], "ABCD1234EF");
    assert_eq!(info["btMac"], "aa:bb:cc:dd:ee:ff");
    assert_eq!(info["slot"], "_a");
    assert_eq!(info["brightness"]["raw"], 108);
    assert_eq!(info["brightness"]["percent"], 55);
    assert_eq!(info["brightness"]["auto"], true);
}

#[tokio::test]
async fn device_info_and_power_need_an_enrolled_car_thing() {
    let b = bench("info-unenrolled", None, true);
    b.fake.plug(SERIAL, true);
    for op in ["device.info", "device.reboot", "device.poweroff"] {
        let error = b
            .manager
            .admin(op, json!({"serial": SERIAL}))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("not enrolled"),
            "{op}: {error:#}"
        );
    }
    assert!(b.fake.read("/power.log").is_none());
}

#[tokio::test]
async fn reboot_and_power_off_run_on_the_enrolled_device() {
    let b = bench("power", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    b.manager
        .admin("device.reboot", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(b.fake.read("/power.log").as_deref(), Some("reboot\n"));
    b.manager
        .admin("device.poweroff", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(
        b.fake.read("/power.log").as_deref(),
        Some("reboot\npoweroff\n")
    );
}

#[tokio::test]
async fn a_power_command_that_leaves_the_device_attached_is_an_error() {
    let b = bench("power-fails", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    b.fake.state().hook = Some(Box::new(|_, script| {
        script.contains("poweroff").then(|| Output {
            success: false,
            stdout: String::new(),
            stderr: "closed".into(),
        })
    }));
    let error = b
        .manager
        .admin("device.poweroff", json!({"serial": SERIAL}))
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("did not power off"),
        "{error:#}"
    );
}

#[tokio::test]
async fn a_power_command_that_drops_adb_counts_when_the_device_disappears() {
    let b = bench("power-gone", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    {
        let mut state = b.fake.state();
        state.fail = Some((state.count, Fail::Before));
        state.unplug_on_fail = true;
    }
    b.manager
        .admin("device.reboot", json!({"serial": SERIAL}))
        .await
        .unwrap();
}

#[tokio::test]
async fn read_only_refuses_power_commands_and_brightness_changes() {
    let b = bench_with("power-readonly", None, true, false);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    for op in ["device.reboot", "device.poweroff"] {
        let error = b
            .manager
            .admin(op, json!({"serial": SERIAL}))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("read-only"),
            "{op}: {error:#}"
        );
    }
    assert!(b.fake.read("/power.log").is_none());
    let info = b
        .manager
        .admin("device.info", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert_eq!(info["firmware"], "v8.9.2-release");
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.settings.send_modify(|d| d.brightness = 60);
    sleep(Duration::from_millis(250)).await;
    let b = b.finish(task).await;
    assert!(b.fake.read("/var/lib/tuxthing/brightness").is_none());
}

#[tokio::test]
async fn a_brightness_setting_is_applied_now_and_after_every_attach() {
    let b = bench("brightness", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    b.settings.send_modify(|d| d.brightness = 50);
    let task = b.start();
    b.until("applied on attach", |b| {
        b.fake.read("/var/lib/tuxthing/brightness").as_deref() == Some("119\n")
            && b.fake
                .read("/sys/class/backlight/aml-bl/brightness")
                .as_deref()
                == Some("119\n")
    })
    .await;
    b.until("the sensor stopped", |b| {
        b.fake
            .read("/supervisorctl.log")
            .is_some_and(|log| log.contains("stop backlight"))
    })
    .await;
    b.settings.send_modify(|d| d.brightness = 100);
    b.until("changed", |b| {
        b.fake.read("/var/lib/tuxthing/brightness").as_deref() == Some("1\n")
    })
    .await;
    b.settings.send_modify(|d| d.brightness = 0);
    b.until("auto", |b| {
        b.fake.read("/var/lib/tuxthing/brightness").is_none()
            && b.fake
                .read("/supervisorctl.log")
                .is_some_and(|log| log.trim_end().ends_with("start backlight"))
    })
    .await;
    b.finish(task).await;
}

#[tokio::test]
async fn automatic_brightness_leaves_an_untouched_device_alone() {
    let b = bench("brightness-auto", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") >= 1).await;
    sleep(Duration::from_millis(150)).await;
    let b = b.finish(task).await;
    assert!(b.fake.read("/var/lib/tuxthing/brightness").is_none());
    assert_eq!(
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .as_deref(),
        Some("108\n")
    );
}

#[tokio::test]
async fn the_idle_dim_returns_to_the_chosen_level_not_to_automatic() {
    let b = bench("brightness-dim", None, true);
    b.fake.plug(SERIAL, true);
    enroll(&b);
    b.settings.send_modify(|d| d.brightness = 20);
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.until("applied", |b| {
        b.fake.read("/var/lib/tuxthing/brightness").as_deref() == Some("190\n")
    })
    .await;
    b.manager.set_backlight(false);
    b.until("dimmed", |b| {
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .as_deref()
            == Some("243\n")
    })
    .await;
    b.manager.set_backlight(true);
    b.until("restored", |b| {
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .as_deref()
            == Some("190\n")
    })
    .await;
    b.finish(task).await;
}

#[tokio::test]
async fn choosing_a_level_updates_a_sleep_daemon_that_would_ignore_it() {
    let b = bench("brightness-old-sleepd", None, true);
    b.fake.plug(SERIAL, true);
    b.manager
        .admin("device.install", json!({"serial": SERIAL}))
        .await
        .unwrap();
    let script = b.fake.path("/etc/tuxthing-sleepd.sh");
    std::fs::write(&script, "#!/bin/sh\necho old\n").unwrap();
    b.settings.send_modify(|d| d.auto_repair = false);
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") >= 1).await;
    sleep(Duration::from_millis(150)).await;
    assert!(
        std::fs::read_to_string(&script)
            .unwrap()
            .contains("echo old")
    );
    b.settings.send_modify(|d| d.brightness = 50);
    b.until("level", |b| {
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .as_deref()
            == Some("119\n")
    })
    .await;
    assert!(
        std::fs::read_to_string(&script)
            .unwrap()
            .contains("BRIGHTNESS_FILE=")
    );
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro());
}

async fn installed_key(b: &Bench) {
    let kind = Kind::Loader(Timings::from_settings(&b.manager.settings.borrow()));
    let (_keep, never) = watch::channel(false);
    b.manager.installer.run(SERIAL, kind, &never).await.unwrap();
    assert!(b.fake.sleepd_running() && b.fake.mounted_ro());
}

#[tokio::test]
async fn an_install_killed_with_its_process_is_recovered_on_the_same_connection() {
    let b = bench("rel-killed", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    b.fake.state().push_delay = Duration::from_secs(30);
    let installer = b.manager.installer.clone();
    let run = tokio::spawn(async move {
        let (_keep, never) = watch::channel(false);
        let _ = installer
            .run(SERIAL, Kind::Loader(Timings::default()), &never)
            .await;
    });
    let before = pushes(&b);
    b.until("push", |b| pushes(b) > before).await;
    run.abort();
    let _ = run.await;
    b.fake.state().push_delay = Duration::ZERO;
    let task = b.start();
    b.until("recovered", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    let b = b.finish(task).await;
    assert!(b.fake.mounted_ro() && b.fake.sleepd_running());
}

#[tokio::test]
async fn a_dimmed_screen_stays_dimmed_after_a_reattach() {
    let b = bench("rel-dim", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    b.settings.send_modify(|d| d.brightness = 50);
    let task = b.start();
    let level = |b: &Bench| {
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .unwrap()
    };
    b.until("applied", |b| level(b) == "119\n").await;
    b.manager.set_backlight(false);
    b.until("dimmed", |b| level(b) == "243\n").await;
    b.fake.plug(SERIAL, true);
    b.until("reattached", |b| {
        b.fake.state().mappings.contains_key(SERIAL)
    })
    .await;
    b.manager.set_backlight(false);
    sleep(Duration::from_millis(1500)).await;
    b.settings.send_modify(|d| d.brightness = 100);
    b.until("lit by the slider", |b| level(b) == "1\n").await;
    let lit = b.count("echo \"$raw\" > ");
    b.fake.plug(SERIAL, true);
    b.until("dimmed again", |b| level(b) == "243\n").await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(b.count("supervisorctl stop $p"), 2, "no attach lit it");
    assert!(b.count("echo \"$raw\" > ") > lit, "the level is saved");
    let b = b.finish(task).await;
    assert_eq!(level(&b), "243\n");
    assert_eq!(
        b.fake.read("/var/lib/tuxthing/brightness").as_deref(),
        Some("1\n")
    );
}

#[tokio::test]
async fn a_restarted_service_leaves_a_dimmed_screen_dimmed() {
    let b = bench("rel-dim-restart", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let level = b.fake.path("/sys/class/backlight/aml-bl/brightness");
    std::fs::write(&level, "243\n").unwrap();
    b.settings.send_modify(|d| d.brightness = 50);
    let task = b.start();
    b.until("saved", |b| {
        b.fake.read("/var/lib/tuxthing/brightness").as_deref() == Some("119\n")
    })
    .await;
    sleep(Duration::from_millis(200)).await;
    assert_eq!(std::fs::read_to_string(&level).unwrap(), "243\n");
    b.manager.set_backlight(true);
    b.until("lit", |_| {
        std::fs::read_to_string(&level).unwrap() == "119\n"
    })
    .await;
    b.finish(task).await;
}

async fn dimmed_bench(name: &str) -> (Bench, tokio::task::JoinHandle<()>) {
    let b = bench(name, None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let task = b.start();
    b.until("attach work done", |b| {
        b.count("bl_power") > 0 && b.manager.busy.try_lock().is_ok()
    })
    .await;
    b.manager.set_backlight(false);
    b.until("dimmed", sensor_stopped).await;
    (b, task)
}

fn sensor_stopped(b: &Bench) -> bool {
    b.fake.read("/run/supervisor/backlight").unwrap() == "STOPPED\n"
}

fn restarts(b: &Bench) -> usize {
    b.fake
        .read("/supervisorctl.log")
        .unwrap()
        .lines()
        .filter(|line| *line == "restart tuxthing-sleepd")
        .count()
}

#[tokio::test]
async fn new_timings_leave_a_dimmed_screen_dimmed() {
    let (b, task) = dimmed_bench("dim-timings").await;
    let before = restarts(&b);
    b.settings.send_modify(|d| d.sleep_after_min = 5);
    b.until("the daemon restarts", |b| restarts(b) > before)
        .await;
    b.until("dimmed again", sensor_stopped).await;
    b.until("idle", |b| b.manager.busy.try_lock().is_ok()).await;
    let b = b.finish(task).await;
    assert!(sensor_stopped(&b));
}

#[tokio::test]
async fn an_install_leaves_a_dimmed_screen_dimmed_and_an_uninstall_lights_it() {
    let (b, task) = dimmed_bench("dim-install").await;
    for part in ["sleepd", "loader"] {
        b.manager
            .admin("device.install", json!({"serial": SERIAL, "part": part}))
            .await
            .unwrap();
        assert!(sensor_stopped(&b), "{part}");
    }
    {
        let mut state = b.fake.state();
        state.fail = Some((state.count + 8, Fail::Before));
    }
    b.manager
        .admin("device.install", json!({"serial": SERIAL}))
        .await
        .unwrap_err();
    assert!(sensor_stopped(&b), "a failed install");
    b.manager
        .admin("device.uninstall", json!({"serial": SERIAL}))
        .await
        .unwrap();
    assert!(!sensor_stopped(&b), "the stock software gets a lit screen");
    b.finish(task).await;
}

#[tokio::test]
async fn a_recovered_install_leaves_a_dimmed_screen_dimmed() {
    let (b, task) = dimmed_bench("dim-recover").await;
    let before = b.count("supervisorctl restart tuxthing-sleepd");
    b.store
        .set_pending(
            SERIAL,
            Pending {
                transport: None,
                mount: Mount::Ro,
                phase: Phase::Installing,
                slot: None,
            },
        )
        .unwrap();
    b.until("the daemon restarts", |b| {
        b.count("supervisorctl restart tuxthing-sleepd") > before
            && b.store.pending(SERIAL).unwrap().is_none()
    })
    .await;
    b.until("dimmed again", sensor_stopped).await;
    b.finish(task).await;
}

#[tokio::test]
async fn a_brightness_change_lights_a_dimmed_screen_only_for_a_moment() {
    let b = bench("rel-dim-preview", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    b.settings.send_modify(|d| d.brightness = 50);
    let task = b.start();
    let level = |b: &Bench| {
        b.fake
            .read("/sys/class/backlight/aml-bl/brightness")
            .unwrap()
    };
    let sensor = |b: &Bench| b.fake.read("/run/supervisor/backlight").unwrap();
    b.until("applied", |b| level(b) == "119\n").await;
    b.manager.set_backlight(false);
    b.until("dimmed", |b| level(b) == "243\n").await;
    b.settings.send_modify(|d| d.brightness = 100);
    b.until("lit by the slider", |b| level(b) == "1\n").await;
    b.until("dimmed again", |b| level(b) == "243\n").await;
    b.settings.send_modify(|d| d.brightness = 0);
    b.until("lit by the sensor", |b| sensor(b) == "RUNNING\n")
        .await;
    b.until("sensor stopped again", |b| sensor(b) == "STOPPED\n")
        .await;
    b.settings.send_modify(|d| d.brightness = 100);
    b.until("lit once more", |b| level(b) == "1\n").await;
    b.manager.set_backlight(true);
    sleep(Duration::from_millis(900)).await;
    let b = b.finish(task).await;
    assert_eq!(level(&b), "1\n", "a woken screen stays lit");
}

#[tokio::test]
async fn device_info_waits_for_a_short_operation() {
    let b = bench("info-waits", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    let guard = b.manager.busy.clone().lock_owned().await;
    tokio::spawn(async move {
        sleep(Duration::from_millis(200)).await;
        drop(guard);
    });
    b.manager
        .admin("device.info", json!({"serial": SERIAL}))
        .await
        .unwrap();
    b.finish(task).await;
}

#[tokio::test]
async fn a_backlight_request_before_forwarding_is_applied_on_attach() {
    let b = bench("rel-early", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    b.fake.unplug(SERIAL);
    std::fs::write(
        b.fake.path("/sys/class/backlight/aml-bl/brightness"),
        "243\n",
    )
    .unwrap();
    std::fs::write(b.fake.path("/run/supervisor/backlight"), "STOPPED\n").unwrap();
    let task = b.start();
    sleep(Duration::from_millis(100)).await;
    b.manager.set_backlight(true);
    sleep(Duration::from_millis(100)).await;
    b.fake.plug(SERIAL, true);
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    sleep(Duration::from_millis(1000)).await;
    let b = b.finish(task).await;
    assert_eq!(
        b.fake.read("/run/supervisor/backlight").unwrap(),
        "RUNNING\n"
    );
}

#[tokio::test]
async fn timings_changed_while_unplugged_reach_the_device_even_without_auto_repair() {
    let b = bench("rel-timings", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let task = b.start();
    b.until("clock", |b| b.count("date -u -s @") >= 1).await;
    b.fake.unplug(SERIAL);
    b.until("unplugged", |b| b.manager.forwarding().is_empty())
        .await;
    b.settings.send_modify(|d| {
        d.sleep_after_min = 5;
        d.auto_repair = false;
    });
    sleep(Duration::from_millis(200)).await;
    b.fake.plug(SERIAL, true);
    b.until("the new timings", |b| {
        b.fake
            .read("/etc/tuxthing-sleepd.sh")
            .is_some_and(|script| script.contains("SLEEP_AFTER:-300}"))
    })
    .await;
    b.finish(task).await;
}

#[tokio::test]
async fn a_changed_dim_time_reaches_the_sleep_daemon() {
    let b = bench("dim-time", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let task = b.start();
    let dims_after = |b: &Bench, seconds: u32| {
        b.fake
            .read("/etc/tuxthing-sleepd.sh")
            .is_some_and(|script| script.contains(&format!("DIM_AFTER:-{seconds}}}")))
    };
    b.until("clock", |b| b.count("date -u -s @") >= 1).await;
    b.settings.send_modify(|d| d.dim_min = 3);
    b.until("the new dim time", |b| dims_after(b, 180)).await;
    b.until("journal", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    b.fake.unplug(SERIAL);
    b.until("unplugged", |b| b.manager.forwarding().is_empty())
        .await;
    b.settings.send_modify(|d| {
        d.dim_min = 0;
        d.auto_repair = false;
    });
    sleep(Duration::from_millis(200)).await;
    b.fake.plug(SERIAL, true);
    b.until("no dimming", |b| dims_after(b, 0)).await;
    b.finish(task).await;
}

#[tokio::test]
async fn a_sleep_daemon_without_a_dim_time_is_replaced_even_without_auto_repair() {
    let b = bench("no-dim-time", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let path = b.fake.path("/etc/tuxthing-sleepd.sh");
    let current = std::fs::read_to_string(&path).unwrap();
    let old: String = current
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("DIM_AFTER="))
        .collect();
    assert_ne!(old, current);
    std::fs::write(&path, old).unwrap();
    b.settings.send_modify(|d| d.auto_repair = false);
    let task = b.start();
    b.until("the daemon with a dim time", |b| {
        b.fake.read("/etc/tuxthing-sleepd.sh").as_ref() == Some(&current)
            && b.store.pending(SERIAL).unwrap().is_none()
    })
    .await;
    b.finish(task).await;
}

#[tokio::test]
async fn a_sleep_daemon_from_another_version_is_replaced_once_on_attach() {
    let b = bench("sleepd-version", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let key = key_of(&b.store);
    let path = b.fake.path("/etc/tuxthing-sleepd.sh");
    let current = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, current.replace("SLEEPD_BUILD='", "SLEEPD_BUILD='0")).unwrap();
    let task = b.start();
    b.until("daemon", |b| {
        b.fake.read("/etc/tuxthing-sleepd.sh").as_ref() == Some(&current)
            && b.store.pending(SERIAL).unwrap().is_none()
    })
    .await;
    b.fake.plug(SERIAL, true);
    let probes = b.count("echo key=1");
    b.until("next attach", |b| b.count("echo key=1") > probes)
        .await;
    sleep(Duration::from_millis(150)).await;
    let b = b.finish(task).await;
    assert_eq!(key_of(&b.store), key);
    assert_eq!(pushes(&b), 3 + 2);
}

#[tokio::test]
async fn a_missing_sleep_daemon_is_put_back_on_attach() {
    let b = bench("sleepd-missing", None, true);
    b.fake.plug(SERIAL, true);
    installed_key(&b).await;
    let key = key_of(&b.store);
    std::fs::remove_file(b.fake.path("/etc/tuxthing-sleepd.sh")).unwrap();
    std::fs::remove_file(b.fake.path("/etc/supervisor.d/tuxthing-sleepd.conf")).unwrap();
    b.fake.reboot();
    assert!(!b.fake.sleepd_running());
    let task = b.start();
    b.until("daemon", |b| {
        b.fake.sleepd_running() && b.store.pending(SERIAL).unwrap().is_none()
    })
    .await;
    b.until("done", |b| b.manager.busy.try_lock().is_ok()).await;
    let b = b.finish(task).await;
    assert_eq!(key_of(&b.store), key, "the loader is left alone");
    assert!(b.fake.mounted_ro());
    assert_eq!(pushes(&b), 3 + 2, "one sleep daemon install");
}

#[tokio::test]
async fn an_install_is_work_only_while_it_runs() {
    let b = bench("working", None, true);
    let install = b.manager.installing_now(SERIAL);
    assert_eq!(b.manager.working(), [SERIAL]);
    assert_eq!(b.manager.installing(), [SERIAL]);
    drop(install);
    assert!(b.manager.working().is_empty());
    assert_eq!(b.manager.installing(), [SERIAL]);
}

#[tokio::test]
async fn forgetting_during_the_attach_check_sticks() {
    let b = bench("forget-probe", None, true);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    b.fake.state().shell_delay = Duration::from_millis(100);
    let task = b.start();
    b.until("attach check", |b| b.count("echo loader=1") > 0)
        .await;
    b.manager
        .admin("device.forget", json!({"serial": SERIAL}))
        .await
        .unwrap();
    b.until("install done", |b| {
        b.count("tuxthing-backup/.complete && rm -rf") > 0 && b.manager.busy.try_lock().is_ok()
    })
    .await;
    assert!(b.store.enrolled().unwrap().is_empty());
    b.finish(task).await;
}

impl Bench {
    fn adb_calls(&self) -> Vec<Vec<String>> {
        self.fake.state().calls.clone()
    }

    fn lists(&self) -> usize {
        self.adb_calls()
            .iter()
            .filter(|call| call[0] == "devices")
            .count()
    }

    async fn polls(&self, count: usize) {
        for _ in 0..count {
            let key = Secret::generate().unwrap();
            self.store.enroll_with_key(SERIAL, &key).unwrap();
            let stored = Credential::Key(key);
            self.until("a poll", |b| {
                b.manager.enrolled.borrow().get(SERIAL) == Some(&stored)
            })
            .await;
        }
    }

    async fn idle(&self) {
        for _ in 0..50 {
            let before = self.adb_calls().len();
            self.polls(5).await;
            if self.adb_calls().len() == before {
                return;
            }
        }
        panic!("still running adb on every poll: {:?}", self.adb_calls());
    }
}

#[tokio::test]
async fn an_idle_attached_device_costs_no_adb_calls() {
    let b = tracked("idle-attached", NEVER);
    b.settings.send_modify(|d| d.auto_repair = false);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.until("the attach work", |b| {
        b.count("echo loader=1") == 1 && b.manager.busy.try_lock().is_ok()
    })
    .await;
    b.idle().await;
    let calls = b.adb_calls();
    b.polls(10).await;
    assert_eq!(b.adb_calls(), calls);
    b.fake.unplug(SERIAL);
    b.until("the unplug", |b| b.manager.forwarding().is_empty())
        .await;
    b.fake.plug(SERIAL, true);
    b.until("the replug", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.finish(task).await;
}

#[tokio::test]
async fn an_idle_unplugged_device_costs_no_adb_calls() {
    let b = tracked("idle-unplugged", NEVER);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.idle().await;
    let calls = b.adb_calls();
    assert!(calls.iter().any(|call| call[0] == "devices"));
    b.polls(10).await;
    assert_eq!(b.adb_calls(), calls);
    b.fake.plug(SERIAL, true);
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.finish(task).await;
}

#[tokio::test]
async fn a_change_the_tracker_missed_is_found_by_the_safety_listing() {
    let b = tracked("missed-change", Duration::from_millis(200));
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.fake.state().unlisted.insert(SERIAL.into());
    b.until("the loss", |b| b.manager.forwarding().is_empty())
        .await;
    b.finish(task).await;
}

#[tokio::test]
async fn a_tracked_car_thing_adb_lost_is_forwarded_again_after_a_server_restart() {
    let b = tracked("tracked-stuck", NEVER);
    b.fake.plug(SERIAL, true);
    b.usb.plug(SERIAL, 34);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.until("forwarding", |b| b.manager.forwarding() == [SERIAL])
        .await;
    b.until("the attach work", |b| {
        b.count("echo loader=1") > 0 && b.manager.busy.try_lock().is_ok()
    })
    .await;
    b.idle().await;
    b.fake.lose(SERIAL);
    b.until("adb loses it", |b| b.manager.forwarding().is_empty())
        .await;
    b.until("forwarding again", |b| b.manager.forwarding() == [SERIAL])
        .await;
    let b = b.finish(task).await;
    assert_eq!(kills(&b.fake), 1);
}

#[tokio::test]
async fn an_install_that_dies_on_an_idle_connection_is_recovered() {
    let b = tracked("idle-recover", NEVER);
    b.settings.send_modify(|d| d.auto_repair = false);
    b.fake.plug(SERIAL, true);
    b.store.enroll(SERIAL).unwrap();
    let task = b.start();
    b.until("the attach work", |b| {
        b.count("echo loader=1") == 1 && b.manager.busy.try_lock().is_ok()
    })
    .await;
    b.idle().await;
    let died = Pending {
        transport: Some(1),
        mount: Mount::Ro,
        phase: Phase::Installing,
        slot: None,
    };
    b.store.set_pending(SERIAL, died).unwrap();
    b.until("recovered", |b| b.store.pending(SERIAL).unwrap().is_none())
        .await;
    b.finish(task).await;
}

#[tokio::test]
async fn the_device_list_is_answered_from_a_listing_under_two_seconds_old() {
    let b = bench("recent-list", None, true);
    b.fake.plug(SERIAL, true);
    let first = b.manager.admin("device.list", json!({})).await.unwrap();
    let second = b.manager.admin("device.list", json!({})).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(first["devices"][0]["serial"], SERIAL);
    assert_eq!(b.lists(), 1);
    if let Some((at, _)) = &mut *guard(&b.manager.recent) {
        *at -= RECENT_LIST;
    }
    b.manager.admin("device.list", json!({})).await.unwrap();
    assert_eq!(b.lists(), 2);
}
