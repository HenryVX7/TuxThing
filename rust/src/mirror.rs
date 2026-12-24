use std::{
    future::Future,
    net::Ipv4Addr,
    pin::Pin,
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    process::Command,
    sync::watch,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

pub const CHUNK: usize = 48 * 1024;
const DEVTOOLS_PORT: &str = "tcp:2222";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SHOT: usize = 8 * 1024 * 1024;
const MAX_FRAME: usize = 1024 * 1024;
const ENVELOPE: usize = 64 * 1024;
const MAX_TARGETS: usize = 256 * 1024;
const PNG: &str = "image/png";
const JPEG: &str = "image/jpeg";

#[derive(Clone, Copy)]
struct Limits {
    capture: Duration,
    idle: Duration,
    frame_wait: Duration,
    frame_interval: Duration,
    shot_cache: Duration,
    shot_keep: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            capture: Duration::from_secs(4),
            idle: Duration::from_secs(5),
            frame_wait: Duration::from_secs(1),
            frame_interval: Duration::from_millis(200),
            shot_cache: Duration::from_secs(1),
            shot_keep: Duration::from_secs(30),
        }
    }
}

type AdbFuture<'a> = Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

trait Adb: Send + Sync {
    fn run<'a>(&'a self, args: &'a [&'a str]) -> AdbFuture<'a>;
}

struct PlatformTools;

impl Adb for PlatformTools {
    fn run<'a>(&'a self, args: &'a [&'a str]) -> AdbFuture<'a> {
        Box::pin(async move {
            let mut command = Command::new(tuxthing::doctor::adb_program());
            command.args(args).stdin(Stdio::null()).kill_on_drop(true);
            #[cfg(windows)]
            command.creation_flags(0x0800_0000);
            let output = timeout(COMMAND_TIMEOUT, command.output())
                .await
                .map_err(|_| anyhow!("adb {} timed out", args.join(" ")))??;
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let message = match stderr.trim() {
                    "" => stdout.trim(),
                    message => message,
                };
                bail!("adb {}: {message}", output.status);
            }
            Ok(stdout)
        })
    }
}

#[derive(Clone)]
struct Image {
    id: u64,
    mime: &'static str,
    data: Arc<str>,
}

impl Image {
    fn new(id: u64, data: String, mime: &'static str, limit: usize) -> Result<Self> {
        ensure!(!data.is_empty(), "The Car Thing sent an empty image.");
        ensure!(
            data.len() <= limit,
            "The Car Thing sent an image larger than {} KiB.",
            limit / 1024 * 3 / 4
        );
        let body = data.trim_end_matches('=');
        let valid = data.len().is_multiple_of(4)
            && data.len() - body.len() <= 2
            && body
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/');
        ensure!(
            valid,
            "The Car Thing sent an image that is not valid base64."
        );
        Ok(Self {
            id,
            mime,
            data: data.into(),
        })
    }

    fn bytes(&self) -> usize {
        let padding = self.data.len() - self.data.trim_end_matches('=').len();
        self.data.len() / 4 * 3 - padding
    }

    fn chunks(&self) -> usize {
        self.data.len().div_ceil(CHUNK)
    }

    fn chunk(&self, index: usize) -> Option<&str> {
        let start = index.checked_mul(CHUNK)?;
        let end = start.saturating_add(CHUNK).min(self.data.len());
        (start < end).then(|| &self.data[start..end])
    }

    fn describe(&self) -> Value {
        json!({
            "image": self.id,
            "mime": self.mime,
            "bytes": self.bytes(),
            "chunks": self.chunks(),
            "index": 0,
            "data": self.chunk(0),
        })
    }
}

struct Stored {
    taken: Instant,
    image: Image,
}

struct Session {
    id: u64,
    polled: Instant,
    live: bool,
    ended: Option<String>,
    latest: Option<Image>,
    served: Option<Image>,
    stop: watch::Sender<bool>,
}

impl Session {
    fn state(&self) -> &'static str {
        match (&self.ended, self.live) {
            (Some(_), _) => "ended",
            (None, true) => "live",
            (None, false) => "starting",
        }
    }

    fn end(&mut self, reason: impl Into<String>) -> bool {
        if self.ended.is_some() {
            return false;
        }
        self.ended = Some(reason.into());
        self.latest = None;
        self.served = None;
        self.stop.send_replace(true);
        true
    }
}

struct Busy(watch::Sender<usize>);

impl Busy {
    fn new(active: &watch::Sender<usize>) -> Self {
        active.send_modify(|count| *count += 1);
        Self(active.clone())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

#[derive(Deserialize)]
struct ChunkArgs {
    image: u64,
    index: usize,
}

#[derive(Deserialize)]
struct FrameArgs {
    session: u64,
    #[serde(default)]
    after: u64,
}

#[derive(Deserialize, Default)]
struct StopArgs {
    #[serde(default)]
    session: Option<u64>,
}

fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).context("Invalid arguments")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub trait Devices: Send + Sync {
    fn configured(&self) -> bool;
    fn forwarding(&self) -> Vec<String>;
}

impl Devices for crate::device::Manager {
    fn configured(&self) -> bool {
        self.accepts_device_port()
    }

    fn forwarding(&self) -> Vec<String> {
        crate::device::Manager::forwarding(self)
    }
}

pub struct Screen {
    adb: Arc<dyn Adb>,
    devices: Arc<dyn Devices>,
    limits: Limits,
    next: AtomicU64,
    closed: AtomicBool,
    capturing: Arc<tokio::sync::Mutex<()>>,
    shot: Mutex<Option<Stored>>,
    mirror: Mutex<Option<Session>>,
    changed: watch::Sender<u64>,
    active: watch::Sender<usize>,
}

impl Screen {
    pub fn new(devices: Arc<dyn Devices>) -> Arc<Self> {
        crate::device::refuse_in_tests("adb");
        Self::with(Arc::new(PlatformTools), devices, Limits::default())
    }

    fn with(adb: Arc<dyn Adb>, devices: Arc<dyn Devices>, limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            adb,
            devices,
            limits,
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            capturing: Arc::default(),
            shot: Mutex::default(),
            mirror: Mutex::default(),
            changed: watch::Sender::new(0),
            active: watch::Sender::new(0),
        })
    }

    pub async fn call(self: &Arc<Self>, op: &str, args: Value) -> Result<Value> {
        match op {
            "device.screenshot" => self.screenshot().await,
            "device.image.chunk" => self.chunk(parse(args)?),
            "device.mirror.start" => self.start(),
            "device.mirror.frame" => self.frame(parse(args)?).await,
            "device.mirror.stop" => Ok(self.stop(parse(args)?)),
            _ => bail!("Unknown operation {op:?}"),
        }
    }

    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(session) = lock(&self.mirror).as_mut() {
            session.end("The service is shutting down.");
        }
        self.notify();
        let mut active = self.active.subscribe();
        let _ = timeout(CLOSE_TIMEOUT, active.wait_for(|count| *count == 0)).await;
    }

    fn ready(&self) -> Result<String> {
        ensure!(
            !self.closed.load(Ordering::SeqCst),
            "The service is shutting down."
        );
        let serial = self.devices.forwarding().into_iter().find(|serial| {
            !serial.is_empty()
                && !serial.starts_with('-')
                && !serial.contains(|c: char| c.is_whitespace() || c.is_control())
        });
        match serial {
            Some(serial) => Ok(serial),
            None if self.devices.configured() => bail!("The Car Thing is not connected."),
            None => bail!(
                "No Car Thing is set up. Enroll one with tuxthing setup (or start the \
                 service with --device SERIAL) to use the screen."
            ),
        }
    }

    fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn notify(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    async fn open_forward(&self, serial: &str) -> Result<u16> {
        let output = self
            .adb
            .run(&["-s", serial, "forward", "tcp:0", DEVTOOLS_PORT])
            .await
            .context("Could not reach DevTools on the Car Thing")?;
        output
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .and_then(|line| line.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .with_context(|| format!("Unexpected adb forward output {:?}", output.trim()))
    }

    async fn close_forward(&self, serial: &str, port: u16) {
        let local = format!("tcp:{port}");
        if let Err(error) = self
            .adb
            .run(&["-s", serial, "forward", "--remove", &local])
            .await
        {
            eprintln!("Screen mirror: could not remove the DevTools forward {local}: {error:#}");
        }
    }

    async fn forwarded<T, F, Fut>(&self, serial: &str, work: F) -> Result<T>
    where
        F: FnOnce(u16) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let port = self.open_forward(serial).await?;
        let result = work(port).await;
        self.close_forward(serial, port).await;
        result
    }

    async fn screenshot(self: &Arc<Self>) -> Result<Value> {
        let serial = self.ready()?;
        let busy = Busy::new(&self.active);
        let screen = self.clone();
        tokio::spawn(async move {
            let _busy = busy;
            let _turn = screen.capturing.clone().lock_owned().await;
            if let Some(stored) = lock(&screen.shot).as_ref()
                && stored.taken.elapsed() < screen.limits.shot_cache
            {
                return Ok(stored.image.describe());
            }
            let data = screen
                .forwarded(&serial, |port| screen.capture(port))
                .await?;
            let image = Image::new(screen.next_id(), data, PNG, MAX_SHOT)?;
            let reply = image.describe();
            *lock(&screen.shot) = Some(Stored {
                taken: Instant::now(),
                image,
            });
            Ok(reply)
        })
        .await?
    }

    async fn capture(&self, port: u16) -> Result<String> {
        let limit = self.limits.capture;
        timeout(limit, async {
            let mut page = Page::open(port, MAX_SHOT).await?;
            let mut result = page
                .call("Page.captureScreenshot", json!({"format": "png"}))
                .await?;
            match result.get_mut("data").map(Value::take) {
                Some(Value::String(data)) => Ok(data),
                _ => bail!("DevTools sent a screenshot without data."),
            }
        })
        .await
        .map_err(|_| {
            anyhow!(
                "The Car Thing screen did not answer within {} s.",
                limit.as_secs()
            )
        })?
    }

    fn chunk(&self, args: ChunkArgs) -> Result<Value> {
        let image = self
            .find(args.image)
            .context("That image is no longer available.")?;
        let data = image
            .chunk(args.index)
            .with_context(|| format!("Image {} has no chunk {}.", image.id, args.index))?;
        Ok(json!({"image": image.id, "index": args.index, "data": data}))
    }

    fn find(&self, id: u64) -> Option<Image> {
        let mut shot = lock(&self.shot);
        if shot
            .as_ref()
            .is_some_and(|stored| stored.taken.elapsed() >= self.limits.shot_keep)
        {
            *shot = None;
        }
        if let Some(stored) = shot.as_ref().filter(|stored| stored.image.id == id) {
            return Some(stored.image.clone());
        }
        drop(shot);
        let mirror = lock(&self.mirror);
        let session = mirror.as_ref()?;
        [&session.served, &session.latest]
            .into_iter()
            .flatten()
            .find(|image| image.id == id)
            .cloned()
    }

    fn start(self: &Arc<Self>) -> Result<Value> {
        let serial = self.ready()?;
        let mut mirror = lock(&self.mirror);
        if let Some(session) = mirror.as_mut().filter(|session| session.ended.is_none()) {
            session.polled = Instant::now();
            return Ok(json!({"session": session.id, "state": session.state()}));
        }
        let (stop, stopped) = watch::channel(false);
        let session = Session {
            id: self.next_id(),
            polled: Instant::now(),
            live: false,
            ended: None,
            latest: None,
            served: None,
            stop,
        };
        let reply = json!({"session": session.id, "state": session.state()});
        let id = session.id;
        *mirror = Some(session);
        drop(mirror);
        let busy = Busy::new(&self.active);
        tokio::spawn(self.clone().stream(serial, id, stopped, busy));
        self.notify();
        Ok(reply)
    }

    async fn stream(
        self: Arc<Self>,
        serial: String,
        session: u64,
        mut stopped: watch::Receiver<bool>,
        _busy: Busy,
    ) {
        let screen = &self;
        let stopped = &mut stopped;
        let outcome = self
            .forwarded(&serial, |port| async move {
                tokio::select! {
                    result = screen.cast(port, session) => {
                        result.map(|()| "The Car Thing closed DevTools.".to_owned())
                    }
                    _ = stopped.wait_for(|stop| *stop) => Ok("Stopped.".to_owned()),
                    reason = screen.idle(session) => Ok(reason),
                }
            })
            .await;
        let reason = outcome.unwrap_or_else(|error| format!("{error:#}"));
        if let Some(current) = lock(&self.mirror)
            .as_mut()
            .filter(|current| current.id == session)
        {
            current.end(reason);
        }
        self.notify();
    }

    async fn idle(&self, session: u64) -> String {
        let idle = self.limits.idle;
        loop {
            sleep(idle / 5).await;
            let quiet = lock(&self.mirror)
                .as_ref()
                .filter(|current| current.id == session)
                .is_none_or(|current| current.polled.elapsed() >= idle);
            if quiet {
                return format!("Nobody watched for {} s.", idle.as_secs_f32());
            }
        }
    }

    async fn cast(&self, port: u16, session: u64) -> Result<()> {
        let limit = self.limits.capture;
        let deadline = Instant::now() + limit;
        let late = || {
            anyhow!(
                "The Car Thing screen did not answer within {} s.",
                limit.as_secs()
            )
        };
        let mut page = timeout_at(deadline, Page::open(port, MAX_FRAME))
            .await
            .map_err(|_| late())??;
        page.send(
            "Page.startScreencast",
            json!({"format": "jpeg", "quality": 60}),
        )
        .await?;
        let mut first = true;
        let mut acked = Instant::now();
        loop {
            let message = if first {
                timeout_at(deadline, page.receive())
                    .await
                    .map_err(|_| late())??
            } else {
                page.receive().await?
            };
            let Some(mut message) = message else {
                return Ok(());
            };
            if let Some(error) = message.get("error") {
                bail!("Screencast failed: {error}");
            }
            if message.get("method").and_then(Value::as_str) != Some("Page.screencastFrame") {
                continue;
            }
            let mut params = message.get_mut("params").map(Value::take);
            let frame = params.as_mut().and_then(|params| params.get_mut("data"));
            let Some(Value::String(data)) = frame.map(Value::take) else {
                bail!("DevTools sent a frame without data.");
            };
            let frame_session = params
                .as_ref()
                .and_then(|params| params.get("sessionId"))
                .cloned()
                .unwrap_or(Value::Null);
            self.publish(session, Image::new(self.next_id(), data, JPEG, MAX_FRAME)?);
            first = false;
            sleep_until(acked + self.limits.frame_interval).await;
            acked = Instant::now();
            page.send(
                "Page.screencastFrameAck",
                json!({"sessionId": frame_session}),
            )
            .await?;
        }
    }

    fn publish(&self, session: u64, image: Image) {
        if let Some(current) = lock(&self.mirror)
            .as_mut()
            .filter(|current| current.id == session && current.ended.is_none())
        {
            current.live = true;
            current.latest = Some(image);
        }
        self.notify();
    }

    async fn frame(&self, args: FrameArgs) -> Result<Value> {
        let mut changes = self.changed.subscribe();
        let deadline = Instant::now() + self.limits.frame_wait;
        loop {
            changes.borrow_and_update();
            {
                let mut mirror = lock(&self.mirror);
                let Some(session) = mirror.as_mut().filter(|current| current.id == args.session)
                else {
                    return Ok(json!({
                        "session": args.session,
                        "state": "ended",
                        "frame": null,
                        "reason": "This mirror session has ended.",
                    }));
                };
                session.polled = Instant::now();
                if let Some(reason) = &session.ended {
                    return Ok(json!({
                        "session": session.id,
                        "state": "ended",
                        "frame": null,
                        "reason": reason,
                    }));
                }
                if let Some(latest) = session
                    .latest
                    .as_ref()
                    .filter(|image| image.id > args.after)
                {
                    let frame = latest.describe();
                    session.served = Some(latest.clone());
                    return Ok(json!({
                        "session": session.id,
                        "state": session.state(),
                        "frame": frame,
                    }));
                }
                if Instant::now() >= deadline {
                    return Ok(json!({
                        "session": session.id,
                        "state": session.state(),
                        "frame": null,
                    }));
                }
            }
            let _ = timeout_at(deadline, changes.changed()).await;
        }
    }

    fn stop(&self, args: StopArgs) -> Value {
        let stopped = lock(&self.mirror)
            .as_mut()
            .filter(|session| args.session.is_none_or(|id| id == session.id))
            .is_some_and(|session| session.end("Stopped."));
        self.notify();
        json!({"stopped": stopped})
    }
}

fn pick_target(targets: &Value) -> Option<&Value> {
    let pages: Vec<&Value> = targets
        .as_array()?
        .iter()
        .filter(|target| {
            target.get("type").and_then(Value::as_str) == Some("page")
                && target
                    .get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|url| !url.is_empty())
        })
        .collect();
    let url = |target: &Value| {
        target
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    pages
        .iter()
        .find(|target| url(target).contains("?device=1"))
        .or_else(|| {
            pages.iter().find(|target| {
                let url = url(target);
                url.starts_with("http://127.0.0.1") || url.starts_with("file://")
            })
        })
        .or_else(|| pages.first())
        .copied()
}

fn socket_path(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("ws://")?;
    let path = &rest[rest.find('/')?..];
    (!path.contains(char::is_whitespace)).then_some(path)
}

struct Page {
    socket: WebSocketStream<TcpStream>,
    next: u64,
}

impl Page {
    async fn open(port: u16, image_limit: usize) -> Result<Self> {
        let client = reqwest::Client::builder().no_proxy().build()?;
        let response = client
            .get(format!("http://127.0.0.1:{port}/json/list"))
            .send()
            .await
            .context("DevTools did not answer")?
            .error_for_status()?;
        ensure!(
            response
                .content_length()
                .is_none_or(|length| length as usize <= MAX_TARGETS),
            "DevTools sent an oversized target list."
        );
        let body = response.bytes().await?;
        ensure!(
            body.len() <= MAX_TARGETS,
            "DevTools sent an oversized target list."
        );
        let targets: Value = serde_json::from_slice(&body).context("DevTools target list")?;
        let target = pick_target(&targets).context("No page target in DevTools.")?;
        let path = target
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .and_then(socket_path)
            .context("DevTools sent an unusable page address.")?;
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(image_limit + ENVELOPE))
            .max_frame_size(Some(image_limit + ENVELOPE));
        let (socket, _) =
            client_async_with_config(format!("ws://127.0.0.1:{port}{path}"), stream, Some(config))
                .await
                .context("Could not open the DevTools page")?;
        Ok(Self { socket, next: 1 })
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        let id = self.next;
        self.next += 1;
        let request = json!({"id": id, "method": method, "params": params});
        self.socket.send(Message::text(request.to_string())).await?;
        Ok(id)
    }

    async fn receive(&mut self) -> Result<Option<Value>> {
        while let Some(message) = self.socket.next().await {
            match message? {
                Message::Text(text) => return Ok(Some(serde_json::from_str(text.as_str())?)),
                Message::Binary(bytes) => return Ok(Some(serde_json::from_slice(&bytes)?)),
                Message::Close(_) => return Ok(None),
                _ => {}
            }
        }
        Ok(None)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params).await?;
        loop {
            let Some(mut message) = self.receive().await? else {
                bail!("DevTools closed the connection.");
            };
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                bail!("{method} failed: {error}");
            }
            return Ok(message
                .get_mut("result")
                .map(Value::take)
                .unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{State, WebSocketUpgrade, ws},
        routing::get,
    };
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone, Default)]
    struct Devtools {
        png: String,
        frames: Vec<String>,
        failure: Option<Value>,
        acks: Arc<AtomicUsize>,
        sockets: Arc<AtomicUsize>,
    }

    struct Open(Arc<AtomicUsize>);

    impl Drop for Open {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    async fn reply(socket: &mut ws::WebSocket, value: Value) -> bool {
        socket
            .send(ws::Message::Text(value.to_string().into()))
            .await
            .is_ok()
    }

    async fn page(mut socket: ws::WebSocket, devtools: Devtools) {
        devtools.sockets.fetch_add(1, Ordering::SeqCst);
        let _open = Open(devtools.sockets.clone());
        let mut sent = 0;
        while let Some(Ok(ws::Message::Text(text))) = socket.recv().await {
            let request: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = request["id"].clone();
            let mut answers = vec![match &devtools.failure {
                Some(error) => json!({"id": id, "error": error}),
                None => json!({"id": id, "result": {}}),
            }];
            match request["method"].as_str().unwrap() {
                "Page.captureScreenshot" if devtools.failure.is_none() => {
                    assert_eq!(request["params"]["format"], "png");
                    answers = vec![json!({"id": id, "result": {"data": devtools.png}})];
                }
                "Page.startScreencast" | "Page.screencastFrameAck" => {
                    if request["method"] == "Page.screencastFrameAck" {
                        assert_eq!(request["params"]["sessionId"], sent);
                        devtools.acks.fetch_add(1, Ordering::SeqCst);
                    }
                    if let Some(frame) = devtools.frames.get(sent) {
                        sent += 1;
                        answers.push(json!({
                            "method": "Page.screencastFrame",
                            "params": {"data": frame, "sessionId": sent, "metadata": {}},
                        }));
                    }
                }
                _ => {}
            }
            for answer in answers {
                if !reply(&mut socket, answer).await {
                    return;
                }
            }
        }
    }

    async fn serve_devtools(devtools: Devtools) -> u16 {
        let router = Router::new()
            .route(
                "/json/list",
                get(|| async {
                    Json(json!([
                        {"type": "service_worker", "url": "http://127.0.0.1:8780/?device=1",
                         "webSocketDebuggerUrl": "ws://localhost:2222/devtools/page/worker"},
                        {"type": "page", "url": "http://127.0.0.1:8780/?device=1",
                         "webSocketDebuggerUrl": "ws://localhost:2222/devtools/page/main"},
                    ]))
                }),
            )
            .route(
                "/devtools/page/main",
                get(
                    |upgrade: WebSocketUpgrade, State(devtools): State<Devtools>| async move {
                        upgrade.on_upgrade(move |socket| page(socket, devtools))
                    },
                ),
            )
            .with_state(devtools);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await });
        port
    }

    struct Fixed {
        configured: bool,
        forwarding: Vec<String>,
    }

    impl Fixed {
        fn forwarding(serials: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                configured: true,
                forwarding: serials.iter().map(|s| (*s).to_owned()).collect(),
            })
        }
    }

    impl Devices for Fixed {
        fn configured(&self) -> bool {
            self.configured
        }

        fn forwarding(&self) -> Vec<String> {
            self.forwarding.clone()
        }
    }

    #[derive(Default)]
    struct FakeAdb {
        port: u16,
        output: Option<String>,
        calls: Mutex<Vec<String>>,
        forwards: AtomicUsize,
    }

    impl Adb for FakeAdb {
        fn run<'a>(&'a self, args: &'a [&'a str]) -> AdbFuture<'a> {
            Box::pin(async move {
                let line = args.join(" ");
                lock(&self.calls).push(line.clone());
                let removal = format!("-s SB1 forward --remove tcp:{}", self.port);
                if line == "-s SB1 forward tcp:0 tcp:2222" {
                    self.forwards.fetch_add(1, Ordering::SeqCst);
                    return Ok(self
                        .output
                        .clone()
                        .unwrap_or_else(|| format!("{}\n", self.port)));
                }
                if line == removal {
                    self.forwards.fetch_sub(1, Ordering::SeqCst);
                    return Ok(String::new());
                }
                panic!("unexpected adb arguments: {line}");
            })
        }
    }

    impl FakeAdb {
        fn calls(&self) -> Vec<String> {
            lock(&self.calls).clone()
        }
    }

    fn limits() -> Limits {
        Limits {
            capture: Duration::from_secs(2),
            idle: Duration::from_millis(300),
            frame_wait: Duration::from_millis(100),
            frame_interval: Duration::from_millis(5),
            shot_cache: Duration::from_millis(500),
            shot_keep: Duration::from_secs(30),
        }
    }

    async fn screen(devtools: Devtools) -> (Arc<Screen>, Arc<FakeAdb>) {
        let adb = Arc::new(FakeAdb {
            port: serve_devtools(devtools).await,
            ..FakeAdb::default()
        });
        let screen = Screen::with(adb.clone(), Fixed::forwarding(&["SB1"]), limits());
        (screen, adb)
    }

    async fn settled(adb: &FakeAdb, devtools: &Devtools) {
        for _ in 0..200 {
            if adb.forwards.load(Ordering::SeqCst) == 0
                && devtools.sockets.load(Ordering::SeqCst) == 0
            {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("the forward or the DevTools socket was left open");
    }

    fn base64(length: usize, fill: char) -> String {
        std::iter::repeat_n(fill, length).collect()
    }

    #[tokio::test]
    async fn screenshot_arrives_in_chunks_and_removes_its_forward() {
        let png = format!("{}{}AA==", base64(CHUNK, 'A'), base64(CHUNK + 96, 'B'));
        let devtools = Devtools {
            png: png.clone(),
            ..Devtools::default()
        };
        let (screen, adb) = screen(devtools.clone()).await;
        let shot = screen.call("device.screenshot", Value::Null).await.unwrap();
        assert_eq!(shot["mime"], "image/png");
        assert_eq!(shot["chunks"], 3);
        assert_eq!(shot["index"], 0);
        assert_eq!(shot["bytes"], png.len() / 4 * 3 - 2);
        let mut joined = shot["data"].as_str().unwrap().to_owned();
        for index in 1..3 {
            let chunk = screen
                .call(
                    "device.image.chunk",
                    json!({"image": shot["image"], "index": index}),
                )
                .await
                .unwrap();
            assert_eq!(chunk["index"], index);
            joined.push_str(chunk["data"].as_str().unwrap());
        }
        assert_eq!(joined, png);
        let line = serde_json::to_vec(&json!({"id": 1, "ok": true, "result": shot})).unwrap();
        assert!(line.len() < tuxthing::admin::MAX_LINE);
        assert!(
            screen
                .call(
                    "device.image.chunk",
                    json!({"image": shot["image"], "index": 3})
                )
                .await
                .is_err()
        );
        settled(&adb, &devtools).await;
        assert_eq!(
            adb.calls(),
            [
                "-s SB1 forward tcp:0 tcp:2222".to_owned(),
                format!("-s SB1 forward --remove tcp:{}", adb.port),
            ]
        );

        let again = screen.call("device.screenshot", Value::Null).await.unwrap();
        assert_eq!(again["image"], shot["image"]);
        assert_eq!(adb.calls().len(), 2);
        sleep(limits().shot_cache).await;
        let fresh = screen.call("device.screenshot", Value::Null).await.unwrap();
        assert_ne!(fresh["image"], shot["image"]);
        assert_eq!(adb.calls().len(), 4);
    }

    #[tokio::test]
    async fn needs_a_configured_and_connected_device() {
        let adb = Arc::new(FakeAdb::default());
        for serials in [&[][..], &[""], &["SB 1"], &["-a"]] {
            let screen = Screen::with(
                adb.clone(),
                Arc::new(Fixed {
                    configured: false,
                    forwarding: serials.iter().map(|s| (*s).to_owned()).collect(),
                }),
                limits(),
            );
            let error = screen.call("device.screenshot", Value::Null).await;
            assert!(format!("{:#}", error.unwrap_err()).contains("setup"));
        }
        let offline = Arc::new(Fixed {
            configured: true,
            forwarding: Vec::new(),
        });
        let screen = Screen::with(adb.clone(), offline, limits());
        for op in ["device.screenshot", "device.mirror.start"] {
            let error = screen.call(op, Value::Null).await.unwrap_err();
            assert_eq!(error.to_string(), "The Car Thing is not connected.");
        }
        assert!(adb.calls().is_empty());
    }

    #[tokio::test]
    async fn failures_still_remove_the_forward() {
        let devtools = Devtools {
            failure: Some(json!({"code": -32000, "message": "nope"})),
            ..Devtools::default()
        };
        let (screen, adb) = screen(devtools.clone()).await;
        let error = screen.call("device.screenshot", Value::Null).await;
        assert!(format!("{:#}", error.unwrap_err()).contains("nope"));
        settled(&adb, &devtools).await;
        assert_eq!(adb.calls().len(), 2);

        let adb = Arc::new(FakeAdb {
            output: Some("* daemon started successfully\nnot a port\n".into()),
            ..FakeAdb::default()
        });
        let screen = Screen::with(adb.clone(), Fixed::forwarding(&["SB1"]), limits());
        let error = screen.call("device.screenshot", Value::Null).await;
        assert!(format!("{:#}", error.unwrap_err()).contains("Unexpected adb forward output"));
        assert_eq!(adb.calls().len(), 1);
    }

    #[tokio::test]
    async fn invalid_images_are_refused() {
        for (data, message) in [
            ("", "empty"),
            ("AAA", "base64"),
            ("A=AA", "base64"),
            ("A===", "base64"),
            ("AA AA", "base64"),
        ] {
            let error = Image::new(1, data.into(), PNG, 64).err().unwrap();
            assert!(error.to_string().contains(message), "{data:?}: {error}");
        }
        assert!(Image::new(1, base64(68, 'A'), PNG, 64).is_err());
        assert_eq!(Image::new(1, "AAAA".into(), PNG, 64).unwrap().bytes(), 3);
        assert_eq!(Image::new(1, "AAA=".into(), PNG, 64).unwrap().bytes(), 2);
        let one = Image::new(1, "AA==".into(), PNG, 64).unwrap();
        assert_eq!((one.bytes(), one.chunks()), (1, 1));
        assert!(one.chunk(1).is_none() && one.chunk(usize::MAX).is_none());
    }

    #[tokio::test]
    async fn mirror_hands_out_the_latest_frame_and_drops_the_rest() {
        let frames: Vec<String> = ["AAAA", "BBBB", "CCCC", "DDDD"].map(str::to_owned).into();
        let devtools = Devtools {
            frames: frames.clone(),
            ..Devtools::default()
        };
        let (screen, adb) = screen(devtools.clone()).await;
        let started = screen
            .call("device.mirror.start", Value::Null)
            .await
            .unwrap();
        let session = started["session"].clone();
        assert_eq!(started["state"], "starting");
        let mut first = Value::Null;
        for _ in 0..50 {
            first = screen
                .call("device.mirror.frame", json!({"session": session}))
                .await
                .unwrap();
            if !first["frame"].is_null() {
                break;
            }
        }
        assert_eq!(first["state"], "live");
        assert_eq!(first["frame"]["mime"], "image/jpeg");
        assert_eq!(first["frame"]["bytes"], 3);
        for _ in 0..200 {
            if devtools.acks.load(Ordering::SeqCst) == frames.len() {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(devtools.acks.load(Ordering::SeqCst), frames.len());
        let again = screen
            .call("device.mirror.start", Value::Null)
            .await
            .unwrap();
        assert_eq!(again, json!({"session": session, "state": "live"}));
        let latest = screen
            .call(
                "device.mirror.frame",
                json!({"session": session, "after": first["frame"]["image"]}),
            )
            .await
            .unwrap();
        assert_eq!(latest["frame"]["data"], "DDDD");
        let image = latest["frame"]["image"].clone();
        let chunk = screen
            .call("device.image.chunk", json!({"image": image, "index": 0}))
            .await
            .unwrap();
        assert_eq!(chunk["data"], "DDDD");
        let waited = Instant::now();
        let none = screen
            .call(
                "device.mirror.frame",
                json!({"session": session, "after": image}),
            )
            .await
            .unwrap();
        assert!(waited.elapsed() >= limits().frame_wait);
        assert_eq!(none["frame"], Value::Null);
        assert_eq!(none["state"], "live");

        let stopped = screen
            .call("device.mirror.stop", json!({"session": session}))
            .await
            .unwrap();
        assert_eq!(stopped, json!({"stopped": true}));
        let ended = screen
            .call("device.mirror.frame", json!({"session": session}))
            .await
            .unwrap();
        assert_eq!(ended["state"], "ended");
        assert_eq!(ended["reason"], "Stopped.");
        assert!(
            screen
                .call("device.image.chunk", json!({"image": image, "index": 0}))
                .await
                .is_err()
        );
        settled(&adb, &devtools).await;
        let stopped = screen
            .call("device.mirror.stop", Value::Null)
            .await
            .unwrap();
        assert_eq!(stopped, json!({"stopped": false}));

        let next = screen
            .call("device.mirror.start", Value::Null)
            .await
            .unwrap();
        assert_ne!(next["session"], session);
        let stale = screen
            .call("device.mirror.frame", json!({"session": session}))
            .await
            .unwrap();
        assert_eq!(stale["state"], "ended");
        screen.close().await;
        settled(&adb, &devtools).await;
    }

    #[tokio::test]
    async fn mirror_stops_when_nobody_polls() {
        let devtools = Devtools {
            frames: vec!["AAAA".into()],
            ..Devtools::default()
        };
        let (screen, adb) = screen(devtools.clone()).await;
        let session = screen
            .call("device.mirror.start", Value::Null)
            .await
            .unwrap()["session"]
            .clone();
        for _ in 0..3 {
            sleep(limits().idle / 2).await;
            let polled = screen
                .call(
                    "device.mirror.frame",
                    json!({"session": session, "after": u64::MAX}),
                )
                .await
                .unwrap();
            assert_ne!(polled["state"], "ended");
        }
        settled_until_ended(&screen, &session).await;
        settled(&adb, &devtools).await;
        let ended = screen
            .call("device.mirror.frame", json!({"session": session}))
            .await
            .unwrap();
        assert!(
            ended["reason"]
                .as_str()
                .unwrap()
                .starts_with("Nobody watched")
        );
    }

    async fn settled_until_ended(screen: &Arc<Screen>, session: &Value) {
        for _ in 0..200 {
            let ended = lock(&screen.mirror).as_ref().is_some_and(|current| {
                session.as_u64() == Some(current.id) && current.ended.is_some()
            });
            if ended {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("the mirror kept running without a viewer");
    }

    #[tokio::test]
    async fn mirror_ends_on_bad_frames_and_on_close() {
        let devtools = Devtools {
            frames: vec!["not base64!".into()],
            ..Devtools::default()
        };
        let (screen, adb) = screen(devtools.clone()).await;
        let session = screen
            .call("device.mirror.start", Value::Null)
            .await
            .unwrap()["session"]
            .clone();
        settled_until_ended(&screen, &session).await;
        let ended = screen
            .call("device.mirror.frame", json!({"session": session}))
            .await
            .unwrap();
        assert!(ended["reason"].as_str().unwrap().contains("base64"));
        settled(&adb, &devtools).await;

        let devtools = Devtools::default();
        let (screen, adb) = screen_with_silence(devtools.clone()).await;
        let session = screen
            .call("device.mirror.start", Value::Null)
            .await
            .unwrap()["session"]
            .clone();
        sleep(Duration::from_millis(50)).await;
        screen.close().await;
        assert_eq!(adb.forwards.load(Ordering::SeqCst), 0);
        settled(&adb, &devtools).await;
        let ended = screen
            .call("device.mirror.frame", json!({"session": session}))
            .await
            .unwrap();
        assert_eq!(ended["reason"], "The service is shutting down.");
        let error = screen.call("device.mirror.start", Value::Null).await;
        assert!(error.unwrap_err().to_string().contains("shutting down"));
    }

    async fn screen_with_silence(devtools: Devtools) -> (Arc<Screen>, Arc<FakeAdb>) {
        let adb = Arc::new(FakeAdb {
            port: serve_devtools(devtools).await,
            ..FakeAdb::default()
        });
        let screen = Screen::with(
            adb.clone(),
            Fixed::forwarding(&["SB1"]),
            Limits {
                capture: Duration::from_secs(10),
                idle: Duration::from_secs(10),
                ..limits()
            },
        );
        (screen, adb)
    }

    #[test]
    fn picks_the_device_page() {
        let target = |kind: &str, url: &str, socket: &str| json!({"type": kind, "url": url, "webSocketDebuggerUrl": socket});
        let targets = json!([
            target("page", "https://example.com", "ws://h/a"),
            target("page", "file:///index.html", "ws://h/b"),
            target("page", "http://127.0.0.1:8780/?device=1", ""),
            target("other", "http://127.0.0.1:8780/?device=1", "ws://h/c"),
            target("page", "http://127.0.0.1:8780/?device=1", "ws://h/d"),
        ]);
        let pick =
            |targets: &Value| pick_target(targets).map(|t| t["webSocketDebuggerUrl"].clone());
        assert_eq!(pick(&targets), Some(json!("ws://h/d")));
        let targets = json!(targets.as_array().unwrap()[..4]);
        assert_eq!(pick(&targets), Some(json!("ws://h/b")));
        let targets = json!(targets.as_array().unwrap()[..1]);
        assert_eq!(pick(&targets), Some(json!("ws://h/a")));
        assert_eq!(pick(&json!({})), None);
        assert_eq!(
            socket_path("ws://localhost:2222/devtools/page/X"),
            Some("/devtools/page/X")
        );
        assert_eq!(socket_path("wss://h/x"), None);
        assert_eq!(socket_path("ws://host-only"), None);
    }
}
