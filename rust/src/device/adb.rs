use std::{
    any::Any,
    future::Future,
    io,
    path::Path,
    pin::Pin,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{Mutex, watch},
    time::timeout,
};

use super::DEVICE_PORT;

pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub const LIST_TIMEOUT: Duration = Duration::from_secs(5);
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(60);
pub const START_TIMEOUT: Duration = Duration::from_secs(15);
pub const NO_PERMISSIONS: &str = "no permissions";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    fn message(&self) -> &str {
        let stderr = self.stderr.trim();
        if stderr.is_empty() {
            self.stdout.trim()
        } else {
            stderr
        }
    }

    fn server_started(&self) -> bool {
        [&self.stdout, &self.stderr].iter().any(|text| {
            text.contains("daemon not running") || text.contains("daemon started successfully")
        })
    }
}

pub struct Tracking {
    pub output: Box<dyn AsyncRead + Send + Unpin>,
    pub running: Box<dyn Any + Send>,
}

pub trait Runner: Send + Sync {
    fn run<'a>(&'a self, args: Vec<String>, limit: Duration) -> BoxFuture<'a, io::Result<Output>>;
    fn track(&self) -> Result<Tracking>;
}

pub struct PlatformTools;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub fn command(args: &[&str]) -> Command {
    let mut command = Command::new(tuxthing::doctor::adb_program());
    command.args(args).stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(target_os = "linux")]
    end_with_parent(&mut command);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    command
}

#[cfg(target_os = "linux")]
fn end_with_parent(command: &mut Command) {
    let parent = std::process::id();
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() as u32 != parent {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
    }
}

pub(super) const STATUS_MARK: &str = "__tuxthing_status=";

pub(super) fn with_status(script: &str) -> String {
    format!("({script}\n); printf '\\n{STATUS_MARK}%s\\n' $?")
}

pub(super) fn take_status(output: Output) -> Output {
    let Some(at) = output.stdout.rfind(STATUS_MARK) else {
        return Output {
            success: false,
            stderr: format!(
                "the Car Thing did not report how the command ended{}{}",
                if output.message().is_empty() {
                    ""
                } else {
                    ": "
                },
                output.message()
            ),
            ..output
        };
    };
    let code = output.stdout[at + STATUS_MARK.len()..].trim();
    let before = &output.stdout[..at];
    let before = before
        .strip_suffix("\r\n")
        .or_else(|| before.strip_suffix('\n'))
        .unwrap_or(before);
    Output {
        success: output.success && code == "0",
        stdout: before.to_owned(),
        stderr: if code == "0" {
            output.stderr
        } else {
            format!(
                "exit status {code}: {}",
                [before.trim(), output.stderr.trim()].join(" ").trim()
            )
        },
    }
}

pub(super) fn timed_out(limit: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("timed out after {} s", limit.as_secs()),
    )
}

impl Runner for PlatformTools {
    fn run<'a>(&'a self, args: Vec<String>, limit: Duration) -> BoxFuture<'a, io::Result<Output>> {
        Box::pin(async move {
            let shell = args.len() == 4 && args[0] == "-s" && args[2] == "shell";
            let mut args = args;
            if shell {
                args[3] = with_status(&args[3]);
            }
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let child = command(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            #[cfg(windows)]
            let _job = child
                .raw_handle()
                .and_then(|process| end_with_service(process).ok());
            let output = timeout(limit, child.wait_with_output())
                .await
                .map_err(|_| timed_out(limit))??;
            let output = Output {
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            };
            Ok(if shell && output.success {
                take_status(output)
            } else {
                output
            })
        })
    }

    fn track(&self) -> Result<Tracking> {
        let mut child = command(&["track-devices", "-l"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = child.stdout.take().context("no track-devices output")?;
        #[cfg(windows)]
        let job = child.raw_handle().and_then(|process| {
            end_with_service(process)
                .inspect_err(|error| {
                    log::warn!("Car Thing: adb track-devices may outlive the service: {error}")
                })
                .ok()
        });
        #[cfg(not(windows))]
        let job = ();
        Ok(Tracking {
            output: Box::new(output),
            running: Box::new((child, job)),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub serial: String,
    pub state: String,
    pub car_thing: bool,
    pub transport: Option<u64>,
    valid: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    pub restarted: bool,
}

fn parse_entry(line: &str) -> Option<Entry> {
    let line = line.trim();
    if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
        return None;
    }
    let mut fields = line.split_whitespace();
    let serial = fields.next()?.to_owned();
    let rest = line[serial.len()..].trim_start();
    let state = if rest.starts_with(NO_PERMISSIONS) {
        NO_PERMISSIONS.to_owned()
    } else {
        fields.next()?.to_owned()
    };
    let mut car_thing = false;
    let mut transport = None;
    let mut valid = true;
    for field in line.split_whitespace().skip(2) {
        car_thing |= field.eq_ignore_ascii_case("product:spotify-car-thing")
            || field.eq_ignore_ascii_case("model:Car_Thing");
        if let Some(value) = field.strip_prefix("transport_id:") {
            match value.parse() {
                Ok(id) if transport.is_none() => transport = Some(id),
                _ => valid = false,
            }
        }
    }
    Some(Entry {
        serial,
        state,
        car_thing,
        transport,
        valid,
    })
}

impl Listing {
    pub fn parse(text: &str) -> Self {
        Self {
            entries: text.lines().filter_map(parse_entry).collect(),
            restarted: false,
        }
    }

    pub fn find(&self, serial: &str) -> Option<&Entry> {
        let mut matches = self.entries.iter().filter(|entry| entry.serial == serial);
        let entry = matches.next()?;
        (matches.next().is_none() && entry.valid && entry.car_thing && entry.state == "device")
            .then_some(entry)
    }

    pub fn car_things(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|entry| self.find(&entry.serial) == Some(*entry))
    }
}

pub fn valid_serial(serial: &str) -> bool {
    !serial.is_empty()
        && serial.len() <= 128
        && !serial.starts_with('-')
        && !serial.contains(|c: char| c.is_whitespace() || c.is_control())
}

#[derive(Default)]
struct Server {
    started: AtomicBool,
    starting: Mutex<()>,
}

#[derive(Clone)]
pub struct Adb {
    runner: Arc<dyn Runner>,
    server: Arc<Server>,
}

impl Adb {
    pub fn platform() -> Self {
        super::refuse_in_tests("adb");
        Self::with_runner(Arc::new(PlatformTools))
    }

    fn with_runner(runner: Arc<dyn Runner>) -> Self {
        Self {
            runner,
            server: Arc::default(),
        }
    }

    #[cfg(test)]
    pub fn new(runner: Arc<dyn Runner>) -> Self {
        Self::with_runner(runner)
    }

    pub async fn start_server(&self) {
        if self.server.started.load(Ordering::Acquire) {
            return;
        }
        let _starting = self.server.starting.lock().await;
        if self.server.started.load(Ordering::Acquire) {
            return;
        }
        self.launch().await;
    }

    async fn launch(&self) {
        match self
            .runner
            .run(vec!["start-server".into()], START_TIMEOUT)
            .await
        {
            Ok(output) if !output.success => {
                log::warn!("Car Thing: adb start-server: {}", output.message())
            }
            Ok(_) => {}
            Err(error) => log::warn!("Car Thing: adb start-server: {error}"),
        }
        self.server.started.store(true, Ordering::Release);
    }

    pub async fn restart_server(&self) -> Result<()> {
        let _starting = self.server.starting.lock().await;
        self.server_lost();
        let killed = self
            .runner
            .run(vec!["kill-server".into()], COMMAND_TIMEOUT)
            .await;
        self.launch().await;
        let output = killed.context("adb kill-server")?;
        if !output.success {
            return Err(anyhow!("adb kill-server: {}", output.message()));
        }
        Ok(())
    }

    pub fn server_lost(&self) {
        self.server.started.store(false, Ordering::Release);
    }

    async fn run(&self, args: Vec<String>, limit: Duration) -> io::Result<Output> {
        self.start_server().await;
        self.runner.run(args, limit).await
    }

    async fn call(&self, args: Vec<String>, limit: Duration) -> Result<Output> {
        let shown = args.join(" ");
        let output = self
            .run(args, limit)
            .await
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => anyhow!(tuxthing::doctor::missing_adb()),
                _ => anyhow!(error).context(format!("adb {shown}")),
            })?;
        if !output.success {
            return Err(anyhow!("adb {shown}: {}", output.message()));
        }
        Ok(output)
    }

    pub async fn devices(&self) -> Result<Listing> {
        let output = self
            .call(vec!["devices".into(), "-l".into()], LIST_TIMEOUT)
            .await?;
        let mut listing = Listing::parse(&output.stdout);
        listing.restarted = output.server_started();
        for entry in &listing.entries {
            tuxthing::logs::hide_serial(&entry.serial);
        }
        Ok(listing)
    }

    pub async fn shell(&self, serial: &str, script: &str, limit: Duration) -> Result<String> {
        let args = vec!["-s".into(), serial.into(), "shell".into(), script.into()];
        let shown = format!("adb -s {serial} shell");
        let output = self.run(args, limit).await.with_context(|| shown.clone())?;
        if !output.success {
            return Err(anyhow!("{shown}: {}", output.message()));
        }
        Ok(output.stdout)
    }

    pub async fn push(&self, serial: &str, local: &Path, remote: &str) -> Result<()> {
        let args = vec![
            "-s".into(),
            serial.into(),
            "push".into(),
            local.to_string_lossy().into_owned(),
            remote.into(),
        ];
        self.call(args, PUSH_TIMEOUT).await.map(drop)
    }

    pub async fn reverse(&self, serial: &str, local: &str) -> Result<Reverse> {
        let args = vec![
            "-s".into(),
            serial.into(),
            "reverse".into(),
            "--no-rebind".into(),
            format!("tcp:{DEVICE_PORT}"),
            local.into(),
        ];
        match self.call(args, COMMAND_TIMEOUT).await {
            Ok(_) => Ok(Reverse::Made),
            Err(error) if format!("{error:#}").contains("cannot rebind") => Ok(Reverse::Taken),
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reverse {
    Made,
    Taken,
}

struct Tracker {
    _running: Box<dyn Any + Send>,
    lists: watch::Receiver<u64>,
}

impl Tracker {
    fn follow(mut tracking: Tracking) -> Self {
        let (sender, lists) = watch::channel(0);
        tokio::spawn(async move {
            let mut buffer = [0; 1024];
            while let Ok(1..) = tracking.output.read(&mut buffer).await {
                sender.send_modify(|seen| *seen += 1);
            }
        });
        Self {
            _running: tracking.running,
            lists,
        }
    }

    fn live(&self) -> bool {
        *self.lists.borrow() > 0
    }

    fn ended(&self) -> bool {
        self.lists.has_changed().is_err()
    }
}

#[cfg(windows)]
fn end_with_service(
    process: std::os::windows::io::RawHandle,
) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    };
    if set == 0 || unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

#[derive(Default)]
pub struct ServerWatch {
    tracker: Option<Tracker>,
}

impl ServerWatch {
    pub async fn lost(&mut self, adb: &Adb) -> bool {
        let lost = match &self.tracker {
            Some(tracker) if !tracker.ended() => return false,
            Some(tracker) => tracker.live(),
            None => false,
        };
        if lost {
            adb.server_lost();
        }
        adb.start_server().await;
        self.tracker = adb
            .runner
            .track()
            .map(Tracker::follow)
            .inspect_err(|error| log::warn!("Car Thing: adb track-devices: {error}"))
            .ok();
        lost
    }

    pub fn live(&self) -> bool {
        self.tracker
            .as_ref()
            .is_some_and(|tracker| tracker.live() && !tracker.ended())
    }

    pub async fn list_changed(&mut self) {
        if let Some(tracker) = &mut self.tracker
            && tracker.lists.changed().await.is_ok()
        {
            return;
        }
        std::future::pending().await
    }

    pub fn stop(&mut self) {
        self.tracker = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoAdb;

    impl Runner for NoAdb {
        fn run<'a>(&'a self, _: Vec<String>, _: Duration) -> BoxFuture<'a, io::Result<Output>> {
            Box::pin(async { Err(io::ErrorKind::NotFound.into()) })
        }

        fn track(&self) -> Result<Tracking> {
            Err(anyhow!("no adb"))
        }
    }

    #[tokio::test]
    async fn a_missing_adb_is_named_with_how_to_install_it() {
        let error = Adb::new(Arc::new(NoAdb)).devices().await.unwrap_err();
        let text = format!("{error:#}");
        assert!(text.starts_with("adb not found. Install"), "{text}");
    }

    #[test]
    fn parses_device_lists() {
        let listing = Listing::parse(
            "List of devices attached\n\
             * daemon started successfully\n\
             SB1\tdevice usb:1-6 product:spotify-car-thing model:Car_Thing transport_id:7\n\
             PHONE\tdevice usb:1-7 product:foo model:Bar transport_id:8\n\
             SB2\tno permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html] usb:1-6 transport_id:9\n\
             SB3\tunauthorized usb:1-5 transport_id:10\n\n",
        );
        let states: Vec<_> = listing
            .entries
            .iter()
            .map(|e| {
                (
                    e.serial.as_str(),
                    e.state.as_str(),
                    e.car_thing,
                    e.transport,
                )
            })
            .collect();
        assert_eq!(
            states,
            [
                ("SB1", "device", true, Some(7)),
                ("PHONE", "device", false, Some(8)),
                ("SB2", NO_PERMISSIONS, false, Some(9)),
                ("SB3", "unauthorized", false, Some(10)),
            ]
        );
        let found: Vec<_> = listing.car_things().map(|e| e.serial.as_str()).collect();
        assert_eq!(found, ["SB1"]);
    }

    #[test]
    fn rejects_unconfirmed_or_ambiguous_serials() {
        for list in [
            "SB10 device model:Car_Thing",
            "SB1 offline model:Car_Thing",
            "SB1 unauthorized product:spotify-car-thing",
            "SB1 no permissions (user in plugdev group); see [http://developer.android.com/tools/device.html] model:Car_Thing",
            "SB1 device model:Phone product:not-car-thing",
            "SB1 device model:Car_Thing\nSB1 device model:Phone",
            "SB1 device model:Car_Thing\nSB1 offline",
            "SB1 device model:Car_Thing transport_id:1 transport_id:2",
            "SB1 device model:Car_Thing transport_id:x",
        ] {
            assert_eq!(Listing::parse(list).find("SB1"), None, "{list}");
        }
        let listing = Listing::parse("SB1 device model:Car_Thing");
        assert_eq!(listing.find("SB1").unwrap().transport, None);
    }

    fn ok(stdout: &str) -> Output {
        Output {
            success: true,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    #[test]
    fn shell_status_comes_from_the_marker_not_adb() {
        let done = take_status(ok("hi\r\n\r\n__tuxthing_status=0\r\n"));
        assert!(done.success);
        assert_eq!(done.stdout, "hi\r\n");
        let done = take_status(ok("partial\n__tuxthing_status=0\n"));
        assert!(done.success);
        assert_eq!(done.stdout, "partial");
        let failed = take_status(ok(
            "mount: mounting /dev/root on / failed: Device or resource busy\r\n\r\n__tuxthing_status=255\r\n",
        ));
        assert!(!failed.success);
        assert!(
            failed.message().contains("exit status 255"),
            "{}",
            failed.message()
        );
        assert!(
            failed.message().contains("Device or resource busy"),
            "{}",
            failed.message()
        );
        let cut = take_status(ok("half an answer"));
        assert!(!cut.success);
        assert!(
            cut.message().contains("did not report"),
            "{}",
            cut.message()
        );
    }

    #[cfg(unix)]
    #[test]
    fn shell_status_survives_exit_and_unfinished_lines() {
        for (script, code, out) in [
            ("echo hi", "0", "hi\n"),
            ("false", "1", ""),
            ("echo -n partial; exit 3", "3", "partial"),
            ("echo a\n# trailing comment", "0", "a\n"),
        ] {
            let ran = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(with_status(script))
                .output()
                .unwrap();
            let done = take_status(ok(&String::from_utf8_lossy(&ran.stdout)));
            assert_eq!(done.success, code == "0", "{script:?}");
            if code == "0" {
                assert_eq!(done.stdout, out, "{script:?}");
            } else {
                assert!(
                    done.message().contains(&format!("exit status {code}")),
                    "{script:?}: {}",
                    done.message()
                );
            }
        }
    }

    struct Recorder(std::sync::Mutex<Vec<String>>);

    impl Runner for Recorder {
        fn run<'a>(
            &'a self,
            args: Vec<String>,
            _limit: Duration,
        ) -> BoxFuture<'a, io::Result<Output>> {
            Box::pin(async move {
                let first = args[0].clone();
                self.0.lock().unwrap().push(format!("{first} begin"));
                tokio::time::sleep(Duration::from_millis(if first == "start-server" {
                    50
                } else {
                    1
                }))
                .await;
                self.0.lock().unwrap().push(format!("{first} end"));
                Ok(ok("List of devices attached\n"))
            })
        }

        fn track(&self) -> Result<Tracking> {
            Err(anyhow!("not tracked"))
        }
    }

    #[tokio::test]
    async fn the_server_is_started_once_before_concurrent_calls() {
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let adb = Adb::new(recorder.clone());
        let (a, b) = tokio::join!(adb.devices(), adb.devices());
        a.unwrap();
        b.unwrap();
        let log = |r: &Recorder| r.0.lock().unwrap().clone();
        assert_eq!(
            log(&recorder),
            [
                "start-server begin",
                "start-server end",
                "devices begin",
                "devices begin",
                "devices end",
                "devices end"
            ]
        );
        adb.devices().await.unwrap();
        assert_eq!(
            log(&recorder)
                .iter()
                .filter(|l| l.starts_with("start-server"))
                .count(),
            2
        );
        adb.server_lost();
        adb.devices().await.unwrap();
        assert_eq!(
            log(&recorder)
                .iter()
                .filter(|l| l.starts_with("start-server"))
                .count(),
            4,
            "started again after a loss"
        );
    }

    #[test]
    fn serials_cannot_inject_arguments() {
        assert!(valid_serial("8551X0A1"));
        for serial in ["", "-s", "a b", "a\nb", &"x".repeat(129)] {
            assert!(!valid_serial(serial), "{serial:?}");
        }
    }
}
