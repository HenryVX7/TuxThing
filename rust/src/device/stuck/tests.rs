use super::*;
use crate::device::{fake::Fake, store::tests::Scratch};

const SERIAL: &str = "SB1";
const WAIT: Duration = Duration::from_secs(20);

impl Usb {
    pub fn under(root: &Path) -> Self {
        Self {
            devices: root.join("sys"),
            nodes: root.join("dev"),
        }
    }

    pub fn plug(&self, serial: &str, devnum: u32) {
        let write = |dir: &str, files: &[(&str, &str)]| {
            let dir = self.devices.join(dir);
            fs::create_dir_all(&dir).unwrap();
            for (name, value) in files {
                fs::write(dir.join(name), format!("{value}\n")).unwrap();
            }
        };
        write(
            "1-6.4",
            &[
                ("idVendor", USB_VENDOR),
                ("idProduct", USB_PRODUCT),
                ("busnum", "1"),
                ("devnum", &devnum.to_string()),
                ("serial", serial),
            ],
        );
        write("1-6.4:1.0", &ADB_INTERFACE);
        write("usb1", &[("idVendor", "1d6b"), ("idProduct", "0002")]);
        fs::create_dir_all(self.nodes.join("001")).unwrap();
        fs::write(self.nodes.join(format!("001/{devnum:03}")), "").unwrap();
    }

    pub fn unplug(&self) {
        let _ = fs::remove_dir_all(&self.devices);
        let _ = fs::remove_dir_all(&self.nodes);
    }
}

pub fn kills(fake: &Fake) -> usize {
    let state = fake.state();
    state.calls.iter().filter(|c| c[0] == "kill-server").count()
}

struct Bench {
    fake: Arc<Fake>,
    usb: Usb,
    watch: Watch,
    start: Instant,
    _state: Scratch,
}

fn bench(name: &str) -> Bench {
    let fake = Fake::new(name);
    let state = Scratch::new(&format!("{name}-state"));
    let usb = Usb::under(&state.0.join("usb"));
    fake.plug(SERIAL, true);
    fake.state().unlisted.insert(SERIAL.into());
    usb.plug(SERIAL, 34);
    Bench {
        watch: Watch::new(
            fake.adb(),
            Store::new(&state.0),
            Some(usb.clone()),
            Arc::default(),
            WAIT,
        ),
        fake,
        usb,
        start: Instant::now(),
        _state: state,
    }
}

impl Bench {
    async fn at(&mut self, second: u64) -> usize {
        let listing = self.fake.adb().devices().await.unwrap();
        let now = self.start + Duration::from_secs(second);
        self.watch
            .check(&listing, [&SERIAL.into()].into_iter(), now)
            .await;
        kills(&self.fake)
    }

    async fn attempts(&mut self, seconds: std::ops::Range<u64>) -> Vec<u64> {
        let mut seen = kills(&self.fake);
        let mut attempts = Vec::new();
        for second in seconds.step_by(2) {
            let now = self.at(second).await;
            if now > seen {
                attempts.push(second);
            }
            seen = now;
        }
        attempts
    }
}

#[tokio::test]
async fn a_stuck_server_is_restarted_once_after_the_delay() {
    let mut b = bench("stuck-once");
    assert_eq!(b.attempts(0..600).await, [20]);
    let state = b.fake.state();
    let killed = state.calls.iter().position(|c| c[0] == "kill-server");
    assert_eq!(state.calls[killed.unwrap() + 1], ["start-server"]);
}

#[tokio::test]
async fn attempts_back_off_while_a_restart_does_not_help() {
    let mut b = bench("stuck-backoff");
    b.fake.state().restart_helps = false;
    assert_eq!(
        b.attempts(0..2800).await,
        [20, 80, 200, 440, 920, 1520, 2120, 2720]
    );
}

#[tokio::test]
async fn backoff_starts_over_once_the_device_is_listed_or_off_usb() {
    let mut b = bench("stuck-reset");
    b.fake.state().restart_helps = false;
    assert_eq!(b.attempts(0..100).await, [20, 80]);
    b.fake.state().unlisted.clear();
    b.at(100).await;
    b.fake.state().unlisted.insert(SERIAL.into());
    assert_eq!(b.attempts(102..200).await, [122, 182]);
    b.usb.unplug();
    b.at(200).await;
    b.usb.plug(SERIAL, 35);
    assert_eq!(b.attempts(202..300).await, [222, 282]);
}

#[tokio::test]
async fn only_an_unbroken_absence_counts() {
    let mut b = bench("stuck-unbroken");
    assert!(b.attempts(0..20).await.is_empty());
    b.usb.plug(SERIAL, 35);
    assert!(b.attempts(20..40).await.is_empty(), "enumerated again");
    b.watch.interrupted();
    assert!(b.attempts(40..60).await.is_empty(), "a failed list");
    b.fake.state().restarted = true;
    b.at(60).await;
    b.fake.state().restarted = false;
    assert_eq!(b.attempts(62..100).await, [80], "a new adb server");
}

#[tokio::test]
async fn other_devices_keep_the_server_running() {
    let mut b = bench("stuck-phone");
    b.fake.plug("PHONE", false);
    assert!(b.attempts(0..600).await.is_empty());
    assert!(b.watch.blocked);
    b.fake.unplug("PHONE");
    assert_eq!(b.at(600).await, 1);
}

#[tokio::test]
async fn a_device_that_shows_up_at_the_last_moment_keeps_the_server_running() {
    let mut b = bench("stuck-late-phone");
    b.at(0).await;
    b.fake.plug("PHONE", false);
    let empty = Listing::default();
    let now = b.start + WAIT;
    b.watch
        .check(&empty, [&SERIAL.into()].into_iter(), now)
        .await;
    assert_eq!(kills(&b.fake), 0);
}

#[tokio::test]
async fn devices_adb_cannot_open_do_not_count() {
    let mut b = bench("stuck-node");
    let node = b.usb.nodes.join("001/034");
    fs::remove_file(&node).unwrap();
    assert!(b.attempts(0..100).await.is_empty(), "no node");
    if unsafe { libc::geteuid() } != 0 {
        use std::os::unix::fs::PermissionsExt;
        fs::write(&node, "").unwrap();
        fs::set_permissions(&node, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(b.attempts(100..200).await.is_empty(), "read-only node");
    }
}

#[tokio::test]
async fn only_a_wanted_car_thing_with_an_adb_interface_counts() {
    let mut b = bench("stuck-other-usb");
    b.usb.unplug();
    assert!(b.attempts(0..100).await.is_empty(), "nothing on USB");
    b.usb.plug("OTHER", 34);
    assert!(b.attempts(100..200).await.is_empty(), "another serial");
    b.usb.plug(SERIAL, 34);
    let protocol = b.usb.devices.join("1-6.4:1.0/bInterfaceProtocol");
    fs::write(&protocol, "03\n").unwrap();
    assert!(b.attempts(200..300).await.is_empty(), "fastboot");
    fs::write(&protocol, "01\n").unwrap();
    let product = b.usb.devices.join("1-6.4/idProduct");
    fs::write(&product, "0104\n").unwrap();
    assert!(b.attempts(300..400).await.is_empty(), "another gadget");
    fs::write(&product, "1014\n").unwrap();
    assert_eq!(b.attempts(400..500).await, [420]);
}

#[tokio::test]
async fn device_operations_postpone_the_restart() {
    let mut b = bench("stuck-busy");
    let busy = b.watch.busy.clone().lock_owned().await;
    assert!(b.attempts(0..100).await.is_empty());
    drop(busy);
    let install = b.watch.store.try_lock_install(SERIAL).unwrap().unwrap();
    assert!(b.attempts(100..200).await.is_empty(), "another process");
    drop(install);
    assert_eq!(b.at(200).await, 1);
}
