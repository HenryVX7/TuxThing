use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, Once, Weak},
    time::Duration,
};

use super::{
    adb::{
        Adb, BoxFuture, Output, Runner, STATUS_MARK, Tracking, take_status, timed_out, with_status,
    },
    store::tests::Scratch,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    Before,
    After,
}

#[derive(Clone, Debug)]
pub enum Step {
    Next(usize),
    Script(String),
}

impl Step {
    fn is(&self, count: usize, args: &[String]) -> bool {
        match self {
            Step::Next(at) => *at == count,
            Step::Script(text) => args[2] == "shell" && args[3].contains(text),
        }
    }
}

pub struct Plugged {
    pub serial: String,
    pub transport: u64,
    pub car_thing: bool,
}

type Hook = Box<dyn FnMut(&str, &str) -> Option<Output> + Send>;
pub type Listener = Arc<dyn Fn(&str) -> bool + Send + Sync>;

const DEVICE_URL: &str = "http://127.0.0.1:8780";
const SUPERVISOR_STATES: &str = "/run/supervisor";
const SLEEPD_STATE: &str = "/run/supervisor/tuxthing-sleepd";
const SLEEPD_HELD: &str = "/run/fake-sleepd.held";
const SLEEPD_CONF: &str = "/etc/supervisor.d/tuxthing-sleepd.conf";

#[derive(Default)]
pub struct State {
    pub devices: Vec<Plugged>,
    pub calls: Vec<Vec<String>>,
    pub fail: Option<(usize, Fail)>,
    pub unplug_on_fail: bool,
    pub hang: Option<(Step, Fail)>,
    pub hung: bool,
    pub list_failures: usize,
    pub count: usize,
    pub restarted: bool,
    pub unlisted: BTreeSet<String>,
    pub restart_helps: bool,
    pub reverse_error: Option<String>,
    pub shell_delay: Duration,
    pub hook: Option<Hook>,
    pub run_shell: bool,
    pub push_delay: Duration,
    pub mappings: BTreeMap<String, (u64, String)>,
    pub listeners: BTreeMap<String, Listener>,
    trackers: Vec<UnixStream>,
    next_transport: u64,
}

impl State {
    fn announce(&mut self) {
        let list = Fake::listing(self);
        let frame = format!("{:04x}{list}", list.len());
        self.trackers
            .retain_mut(|tracker| tracker.write_all(frame.as_bytes()).is_ok());
    }
}

pub struct Fake {
    _scratch: Scratch,
    pub root: PathBuf,
    bin: PathBuf,
    applets: Option<Arc<Scratch>>,
    state: Mutex<State>,
}

fn busybox_applets() -> Option<Arc<Scratch>> {
    static SHARED: Mutex<Weak<Scratch>> = Mutex::new(Weak::new());
    static SAID: Once = Once::new();
    let mut shared = SHARED.lock().unwrap();
    if let Some(applets) = shared.upgrade() {
        return Some(applets);
    }
    let applets = Scratch::new("applets");
    let installed = std::process::Command::new("busybox")
        .args(["--install", "-s"])
        .arg(&applets.0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
        && applets.0.join("sh").exists();
    SAID.call_once(|| {
        let shell = if installed {
            "busybox sh".into()
        } else {
            format!("{} (busybox is not installed)", posix_shell().display())
        };
        let _ = writeln!(
            io::stderr(),
            "the fake Car Thing runs its scripts in {shell}"
        );
    });
    installed.then(|| {
        let applets = Arc::new(applets);
        *shared = Arc::downgrade(&applets);
        applets
    })
}

const STUBS: [(&str, &str); 6] = [
    (
        "mount",
        "#!/bin/sh\ncase \"$*\" in\n*remount,rw*) mode=rw ;;\n*remount,ro*) mode=ro ;;\n*) exit 1 ;;\nesac\n\
         held=\"$ROOT/run/fake-sleepd.held\"\n\
         if [ \"$mode\" = ro ] && [ -f \"$held\" ] && \
         [ \"$(cat \"$held\")\" != \"$(ls -i \"$ROOT/etc/tuxthing-sleepd.sh\" 2>/dev/null | awk '{print $1}')\" ]; then\n\
         echo 'mount: mounting /dev/root on / failed: Device or resource busy' >&2; exit 255\nfi\n\
         busy=$(cat \"$ROOT/mount-busy\" 2>/dev/null || echo 0)\n\
         if [ \"$mode\" = ro ] && [ \"$busy\" -gt 0 ]; then\n\
         echo $((busy - 1)) > \"$ROOT/mount-busy\"\n\
         echo 'mount: mounting /dev/root on / failed: Device or resource busy' >&2; exit 255\nfi\n\
         echo \"/dev/root / ext4 $mode,relatime 0 0\" > \"$ROOT/proc/mounts\"\n",
    ),
    ("supervisorctl", SUPERVISORCTL),
    ("grep", OLD_GREP),
    ("sync", "#!/bin/sh\nexit 0\n"),
    ("reboot", "#!/bin/sh\necho reboot >> \"$ROOT/power.log\"\n"),
    (
        "poweroff",
        "#!/bin/sh\necho poweroff >> \"$ROOT/power.log\"\n",
    ),
];

const OLD_GREP: &str = r#"#!/bin/sh
case "$1" in
  -*x*) echo "grep: invalid option -- 'x'" >&2; exit 2 ;;
esac
if [ -f "$ROOT/grep-blind" ]; then
  case "$*" in *SLEEPD_BUILD*) exit 1 ;; esac
fi
exec "${APPLETS:-/bin}/grep" "$@"
"#;

const SUPERVISORCTL: &str = r#"#!/bin/sh
echo "$*" >> "$ROOT/supervisorctl.log"
states="$ROOT/run/supervisor"
held="$ROOT/run/fake-sleepd.held"
script="$ROOT/etc/tuxthing-sleepd.sh"
conf="$ROOT/etc/supervisor.d/tuxthing-sleepd.conf"
mkdir -p "$states"
sleepd="$states/tuxthing-sleepd"
sleepd_start() {
  [ -f "$sleepd" ] || { echo "tuxthing-sleepd: ERROR (no such process)"; return 1; }
  [ "$(cat "$sleepd")" = RUNNING ] && { echo "tuxthing-sleepd: ERROR (already started)"; return 1; }
  [ -f "$script" ] || { echo "tuxthing-sleepd: ERROR (spawn error)"; return 1; }
  ls -i "$script" | awk '{print $1}' > "$held"
  echo RUNNING > "$sleepd"
  echo "tuxthing-sleepd: started"
}
sleepd_stop() {
  [ -f "$sleepd" ] || { echo "tuxthing-sleepd: ERROR (no such process)"; return 1; }
  [ "$(cat "$sleepd")" = RUNNING ] || { echo "tuxthing-sleepd: ERROR (not running)"; return 1; }
  rm -f "$held"
  echo STOPPED > "$sleepd"
  echo "start backlight" >> "$ROOT/supervisorctl.log"
  echo RUNNING > "$states/backlight"
  echo "tuxthing-sleepd: stopped"
}
line() {
  printf '%-32s %s\n' "$1" "$(cat "$states/$1")"
}
case "$1 $2" in
  "stop tuxthing-sleepd") sleepd_stop; exit ;;
  "start tuxthing-sleepd") sleepd_start; exit ;;
  "restart tuxthing-sleepd") sleepd_stop >/dev/null; sleepd_start; exit ;;
esac
case "$1" in
  status)
    if [ -n "$2" ]; then
      if [ -f "$states/$2" ]; then line "$2"; else echo "$2: ERROR (no such process)"; fi
    else
      for f in "$states"/*; do [ -f "$f" ] && line "${f##*/}"; done
    fi
    exit 3 ;;
  start|restart) [ -n "$2" ] && echo RUNNING > "$states/$2" ;;
  stop) [ -f "$states/$2" ] && echo STOPPED > "$states/$2" ;;
  update)
    if [ -f "$conf" ] && [ ! -f "$sleepd" ]; then echo STOPPED > "$sleepd"; sleepd_start >/dev/null
    elif [ ! -f "$conf" ] && [ -f "$sleepd" ]; then sleepd_stop >/dev/null; rm -f "$sleepd"; fi ;;
esac
exit 0
"#;

pub const SUPERVISORD: &str = "[supervisord]\nlogfile=/var/log/supervisord.log\n\n\
[program:superbird]\ncommand=/usr/bin/superbird\nautostart=true\n\n\
[program:swupdate]\ncommand=/usr/bin/swupdate\nautostart=true\n\n\
[program:bluetoothd]\ncommand=/usr/libexec/bluetooth/bluetoothd\nautostart=true\n\n\
[program:backlight]\ncommand=/usr/bin/backlight\nautostart=true\n\n\
[program:chromium]\ncommand=/usr/bin/chromium\nautostart=true\n";

const WRITE_PROGRAMS: &str = r#"
while [ $# -gt 0 ]; do
  printf '%s' "$2" > "$1" && chmod 755 "$1" || exit 1
  shift 2
done
"#;

pub fn write_programs<'a>(dir: &Path, programs: impl IntoIterator<Item = (&'a str, &'a str)>) {
    let mut writer = std::process::Command::new("/bin/sh");
    writer.args(["-c", WRITE_PROGRAMS, "write"]);
    for (name, text) in programs {
        writer.arg(dir.join(name)).arg(text);
    }
    assert!(writer.status().unwrap().success());
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

impl Fake {
    pub fn new(name: &str) -> Arc<Self> {
        let scratch = Scratch::new(name);
        let root = scratch.0.join("root");
        let bin = scratch.0.join("bin");
        fs::create_dir_all(&bin).unwrap();
        write_programs(&bin, STUBS);
        let fake = Arc::new(Self {
            root,
            bin,
            _scratch: scratch,
            applets: busybox_applets(),
            state: Mutex::new(State {
                run_shell: true,
                restart_helps: true,
                next_transport: 1,
                ..State::default()
            }),
        });
        fake.stock();
        fake
    }

    pub fn stock(&self) {
        let _ = fs::remove_dir_all(&self.root);
        write(
            &self.path("/usr/share/qt-superbird-app/webapp/index.html"),
            "<html>stock app</html>\n",
        );
        write(
            &self.path("/usr/share/qt-superbird-app/webapp/img/a.png"),
            "png",
        );
        write(&self.path("/etc/supervisord.conf"), SUPERVISORD);
        write(
            &self.path("/etc/supervisor.d/other.conf"),
            "[program:other]\n",
        );
        write(&self.path("/tmp/.keep"), "");
        write(
            &self.path("/etc/superbird/version"),
            "VERSION v8.9.2-release-406d0eb SHORT_VERSION v8.9.2-release GIT_HASH 406d0eb\n",
        );
        write(&self.path("/sys/class/efuse/usid"), "ABCD1234EF\n");
        write(
            &self.path("/sys/class/efuse/mac_bt"),
            "\n0x00: aa bb cc dd ee ff \n",
        );
        write(
            &self.path("/sys/class/backlight/aml-bl/brightness"),
            "108\n",
        );
        write(
            &self.path("/sys/class/backlight/aml-bl/max_brightness"),
            "255\n",
        );
        write(&self.path("/sys/class/backlight/aml-bl/bl_power"), "0\n");
        for program in [
            "superbird",
            "swupdate",
            "bluetoothd",
            "backlight",
            "chromium",
        ] {
            write(
                &self.path(&format!("{SUPERVISOR_STATES}/{program}")),
                "RUNNING\n",
            );
        }
        self.boot_slot("_a");
        self.reboot();
    }

    pub fn other_firmware(&self) {
        for removed in ["/usr/share/qt-superbird-app", "/etc/supervisor.d"] {
            fs::remove_dir_all(self.path(removed)).unwrap();
        }
        fs::remove_file(self.path("/etc/supervisord.conf")).unwrap();
        self.state().hook = Some(Box::new(|_, script| {
            script
                .contains("supervisorctl")
                .then(|| failed("sh: supervisorctl: not found"))
        }));
    }

    pub fn reboot(&self) {
        write(
            &self.path("/proc/mounts"),
            "rootfs / rootfs rw 0 0\n/dev/root / ext4 ro,relatime 0 0\n",
        );
        let _ = fs::remove_file(self.path(SLEEPD_HELD));
        let _ = fs::remove_file(self.path(SLEEPD_STATE));
        let script = fs::metadata(self.path("/etc/tuxthing-sleepd.sh"));
        if let (true, Ok(script)) = (self.path(SLEEPD_CONF).exists(), script) {
            write(&self.path(SLEEPD_STATE), "RUNNING\n");
            write(&self.path(SLEEPD_HELD), &format!("{}\n", script.ino()));
        }
    }

    pub fn become_copy_of(&self, other: &Fake) {
        fs::remove_dir_all(&self.root).unwrap();
        let copied = std::process::Command::new("cp")
            .arg("-a")
            .args([&other.root, &self.root])
            .status()
            .unwrap();
        assert!(copied.success());
        self.reboot();
    }

    pub fn boot_slot(&self, suffix: &str) {
        write(
            &self.path("/proc/cmdline"),
            &format!(
                "root=/dev/mmcblk0p{} rootfstype=ext4 androidboot.slot_suffix={suffix} quiet\n",
                if suffix == "_b" { 15 } else { 14 }
            ),
        );
    }

    pub fn sleepd_running(&self) -> bool {
        self.read(SLEEPD_STATE)
            .is_some_and(|state| state.trim() == "RUNNING")
    }

    pub fn sleepd_installed(&self) -> bool {
        self.path(SLEEPD_CONF).exists()
    }

    pub fn path(&self, device: &str) -> PathBuf {
        self.root.join(device.trim_start_matches('/'))
    }

    pub fn read(&self, device: &str) -> Option<String> {
        fs::read_to_string(self.path(device)).ok()
    }

    pub fn adb(self: &Arc<Self>) -> Adb {
        Adb::new(self.clone())
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn plug(&self, serial: &str, car_thing: bool) {
        let mut state = self.state();
        let transport = state.next_transport;
        state.next_transport += 1;
        state.devices.retain(|d| d.serial != serial);
        state.mappings.remove(serial);
        state.devices.push(Plugged {
            serial: serial.into(),
            transport,
            car_thing,
        });
        state.announce();
    }

    pub fn unplug(&self, serial: &str) {
        let mut state = self.state();
        state.devices.retain(|d| d.serial != serial);
        state.mappings.remove(serial);
        state.announce();
    }

    pub fn lose(&self, serial: &str) {
        let mut state = self.state();
        state.unlisted.insert(serial.into());
        state.announce();
    }

    pub fn map(&self, serial: &str, local: &str) {
        let mut state = self.state();
        let transport = state
            .devices
            .iter()
            .find(|d| d.serial == serial)
            .expect("plugged")
            .transport;
        state
            .mappings
            .insert(serial.into(), (transport, local.into()));
    }

    pub fn listen(&self, local: &str, listener: impl Fn(&str) -> bool + Send + Sync + 'static) {
        self.state()
            .listeners
            .insert(local.into(), Arc::new(listener));
    }

    fn reverse(state: &mut State, args: &[String]) -> Output {
        if let Some(error) = &state.reverse_error {
            return failed(error);
        }
        let ["-s", serial, "reverse", "--no-rebind", "tcp:8780", local] =
            args.iter().map(String::as_str).collect::<Vec<_>>()[..]
        else {
            return failed("unexpected reverse arguments");
        };
        if state.mappings.contains_key(serial) {
            return failed("adb: error: cannot rebind existing socket");
        }
        let transport = state
            .devices
            .iter()
            .find(|d| d.serial == serial)
            .map_or(0, |d| d.transport);
        state
            .mappings
            .insert(serial.into(), (transport, local.into()));
        Output {
            success: true,
            ..Output::default()
        }
    }

    fn wget(&self, serial: &str, script: &str) -> Option<Output> {
        let rest = script.strip_prefix("wget ")?;
        let at = rest.find(DEVICE_URL)?;
        let path = rest[at + DEVICE_URL.len()..]
            .split_whitespace()
            .next()
            .unwrap_or("/");
        let listener = {
            let state = self.state();
            state
                .mappings
                .get(serial)
                .and_then(|(_, local)| state.listeners.get(local).cloned())
        };
        Some(match listener {
            None => failed("wget: can't connect to remote host (127.0.0.1): Connection refused"),
            Some(listener) if listener(path) => done(""),
            Some(_) => failed("wget: server returned error: HTTP/1.1 404 Not Found"),
        })
    }

    pub fn snapshot(&self) -> Vec<(String, Vec<u8>)> {
        let mut files = Vec::new();
        walk(&self.root, &self.root, &mut files);
        files.retain(|(path, _)| {
            !["proc/", "run/", "tmp/", "var/", "supervisorctl.log"]
                .iter()
                .any(|skip| path.starts_with(skip))
        });
        files.sort();
        files
    }

    pub fn mounted_ro(&self) -> bool {
        self.read("/proc/mounts")
            .is_some_and(|text| text.lines().last().unwrap_or("").contains(" ro,"))
    }

    pub fn shells(&self) -> Vec<String> {
        self.state()
            .calls
            .iter()
            .filter(|call| call.get(2).map(String::as_str) == Some("shell"))
            .map(|call| call[3].clone())
            .collect()
    }

    fn listing(state: &State) -> String {
        let mut text = String::from("List of devices attached\n");
        for device in &state.devices {
            if state.unlisted.contains(&device.serial) {
                continue;
            }
            let hint = if device.car_thing {
                "product:spotify-car-thing model:Car_Thing"
            } else {
                "product:foo model:Bar"
            };
            text.push_str(&format!(
                "{}\tdevice usb:1-6 {hint} transport_id:{}\n",
                device.serial, device.transport
            ));
        }
        text
    }

    async fn device_call(&self, args: &[String], limit: Duration) -> io::Result<Output> {
        let fail = failed;
        let serial = &args[1];
        let (injected, hang, delay, hooked, run_shell) = {
            let mut state = self.state();
            if !state.devices.iter().any(|d| &d.serial == serial) {
                return Ok(fail(&format!("error: device '{serial}' not found")));
            }
            let mut injected = None;
            let mut hang = None;
            if matches!(args[2].as_str(), "shell" | "push") {
                if state.fail.is_some_and(|(at, _)| at == state.count) {
                    injected = state.fail.map(|(_, mode)| mode);
                    if state.unplug_on_fail {
                        state.devices.retain(|d| &d.serial != serial);
                    }
                }
                if let Some((step, mode)) = &state.hang
                    && step.is(state.count, args)
                {
                    hang = Some(*mode);
                }
                state.count += 1;
            }
            if args[2] == "reverse" {
                return Ok(Self::reverse(&mut state, args));
            }
            let hooked = match (args[2].as_str(), state.hook.as_mut()) {
                ("shell", Some(hook)) if injected != Some(Fail::Before) => hook(serial, &args[3]),
                _ => None,
            };
            let delay = match args[2].as_str() {
                "push" => state.push_delay,
                _ => state.shell_delay,
            };
            (injected, hang, delay, hooked, state.run_shell)
        };
        if hang == Some(Fail::Before) {
            return self.never(limit).await;
        }
        if injected == Some(Fail::Before) {
            return Ok(fail("error: injected failure"));
        }
        let output = match args[2].as_str() {
            "shell" => {
                pause(delay, limit).await?;
                match hooked.or_else(|| self.wget(serial, &args[3])) {
                    Some(output) => reported(&output),
                    None if run_shell => self.sh(&args[3]).await?,
                    None => reported(&done("")),
                }
            }
            "push" => {
                pause(delay, limit).await?;
                let target = PathBuf::from(&args[4]);
                fs::create_dir_all(target.parent().unwrap())?;
                fs::copy(&args[3], &target)?;
                Output {
                    success: true,
                    stdout: "1 file pushed\n".into(),
                    ..Output::default()
                }
            }
            other => fail(&format!("unexpected adb command {other}")),
        };
        if hang.is_some() {
            return self.never(limit).await;
        }
        Ok(match injected {
            Some(_) => fail("error: injected failure"),
            None => output,
        })
    }

    async fn never(&self, limit: Duration) -> io::Result<Output> {
        self.state().hung = true;
        tokio::time::sleep(limit).await;
        Err(timed_out(limit))
    }

    async fn sh(&self, script: &str) -> io::Result<Output> {
        let mut shell = match &self.applets {
            Some(applets) => {
                let mut shell = tokio::process::Command::new("busybox");
                shell.arg("sh").env("APPLETS", &applets.0);
                shell
            }
            None => tokio::process::Command::new(posix_shell()),
        };
        let mut path: Vec<PathBuf> = vec![self.bin.clone()];
        path.extend(self.applets.iter().map(|applets| applets.0.clone()));
        path.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let stubs: String = STUBS
            .iter()
            .map(|(name, _)| format!("{name}() {{ \"$STUBS/{name}\" \"$@\"; }}\n"))
            .collect();
        let output = shell
            .arg("-c")
            .arg(format!("exec 2>&1\n{stubs}{}", with_status(script)))
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("STUBS", &self.bin)
            .env("ROOT", &self.root)
            .current_dir(&self.root)
            .output()
            .await?;
        Ok(received(&String::from_utf8_lossy(&output.stdout)))
    }
}

fn received(text: &str) -> Output {
    take_status(done(&text.replace('\n', "\r\n")))
}

fn reported(output: &Output) -> Output {
    received(&format!(
        "{}{}\n{STATUS_MARK}{}\n",
        output.stdout,
        output.stderr,
        i32::from(!output.success)
    ))
}

async fn pause(delay: Duration, limit: Duration) -> io::Result<()> {
    if delay.is_zero() {
        return Ok(());
    }
    tokio::time::sleep(delay.min(limit)).await;
    if delay < limit {
        Ok(())
    } else {
        Err(timed_out(limit))
    }
}

fn done(stdout: &str) -> Output {
    Output {
        success: true,
        stdout: stdout.into(),
        stderr: String::new(),
    }
}

fn failed(message: &str) -> Output {
    Output {
        success: false,
        stdout: String::new(),
        stderr: message.into(),
    }
}

fn posix_shell() -> &'static Path {
    ["/usr/bin/dash", "/bin/dash", "/bin/sh"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.exists())
        .unwrap_or(Path::new("/bin/sh"))
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            files.push((format!("{name}/"), Vec::new()));
            walk(root, &path, files);
        } else {
            files.push((name, fs::read(&path).unwrap_or_default()));
        }
    }
}

impl Runner for Fake {
    fn run<'a>(&'a self, args: Vec<String>, limit: Duration) -> BoxFuture<'a, io::Result<Output>> {
        Box::pin(async move {
            let shown = args.clone();
            self.state().calls.push(shown);
            match args
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["start-server"] => Ok(Output {
                    success: true,
                    ..Output::default()
                }),
                ["kill-server"] => {
                    let mut state = self.state();
                    state.mappings.clear();
                    state.trackers.clear();
                    if state.restart_helps {
                        state.unlisted.clear();
                    }
                    Ok(Output {
                        success: true,
                        ..Output::default()
                    })
                }
                ["devices", "-l"] => {
                    let mut state = self.state();
                    if state.list_failures > 0 {
                        state.list_failures -= 1;
                        return Ok(failed("timed out after 5 s"));
                    }
                    if state.restarted {
                        state.mappings.clear();
                    }
                    Ok(Output {
                        success: true,
                        stdout: Self::listing(&state),
                        stderr: if state.restarted {
                            "* daemon started successfully\n".into()
                        } else {
                            String::new()
                        },
                    })
                }
                ["-s", _, "reverse", rest @ ..] => {
                    assert!(
                        !rest
                            .first()
                            .is_some_and(|a| *a == "--list" || a.starts_with("--remove")),
                        "adb reverse {rest:?} crashes adbd on the Car Thing"
                    );
                    self.device_call(&args, limit).await
                }
                ["-s", _, "shell" | "push", ..] => self.device_call(&args, limit).await,
                other => panic!("unexpected adb arguments: {other:?}"),
            }
        })
    }

    fn track(&self) -> anyhow::Result<Tracking> {
        let (writer, output) = UnixStream::pair()?;
        output.set_nonblocking(true)?;
        let mut state = self.state();
        state.trackers.push(writer);
        state.announce();
        Ok(Tracking {
            output: Box::new(tokio::net::UnixStream::from_std(output)?),
            running: Box::new(()),
        })
    }
}

mod tests {
    use super::*;

    const SERIAL: &str = "SB1";
    const LIMIT: Duration = Duration::from_secs(10);

    fn plugged(name: &str) -> Arc<Fake> {
        let fake = Fake::new(name);
        fake.plug(SERIAL, true);
        fake
    }

    #[tokio::test]
    async fn scripts_answer_the_way_adb_shell_does() {
        let fake = plugged("fake-shell");
        let adb = fake.adb();
        let text = adb
            .shell(SERIAL, "echo out; echo problem >&2; echo end", LIMIT)
            .await
            .unwrap();
        assert_eq!(text, "out\r\nproblem\r\nend\r\n");
        let error = adb
            .shell(SERIAL, "echo no space >&2; exit 7", LIMIT)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("exit status 7: no space"),
            "{error:#}"
        );
        fake.state().hook = Some(Box::new(|_, _| Some(done("from a hook\n"))));
        let text = adb.shell(SERIAL, "true", LIMIT).await.unwrap();
        assert_eq!(text, "from a hook\r\n");
    }

    #[tokio::test]
    async fn dangerous_commands_reach_the_stand_ins() {
        let fake = plugged("fake-stubs");
        let script = "mount -o remount,rw / && sync && (reboot) && echo | poweroff";
        fake.adb().shell(SERIAL, script, LIMIT).await.unwrap();
        assert!(!fake.mounted_ro());
        assert_eq!(
            fake.read("/power.log").as_deref(),
            Some("reboot\npoweroff\n")
        );
    }

    #[tokio::test]
    async fn slow_and_hanging_commands_time_out() {
        let fake = plugged("fake-timeout");
        let limit = Duration::from_millis(20);
        fake.state().shell_delay = Duration::from_secs(60);
        let slow = fake.adb().shell(SERIAL, "true", limit).await.unwrap_err();
        fake.state().shell_delay = Duration::ZERO;
        fake.state().hang = Some((Step::Script("true".into()), Fail::After));
        let hung = fake.adb().shell(SERIAL, "true", limit).await.unwrap_err();
        for error in [slow, hung] {
            assert!(format!("{error:#}").contains("timed out"), "{error:#}");
        }
    }
}
