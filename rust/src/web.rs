use crate::{
    device::{DEVICE_PORT, Gate, Manager, PROBE_PATH},
    runtime::{Ack, Runtime},
    scores::{Choice, Scores},
    selection::Selection,
};
use axum::{
    Json, Router,
    extract::{
        Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};
use tuxthing::{
    art::{Art, Image},
    config::{self, CarThing, Settings, Values},
    discord, doctor,
    icons::Icons,
    lyrics::{self, Coordinator, Lyrics, Track, View},
    macros::{Macros, Reports},
    model::{AudioAction, MediaAction, Mic, Output, now_ms},
};

pub const SETTINGS_POLL: Duration = Duration::from_secs(2);

pub struct Live {
    settings: Mutex<Settings>,
    values: Mutex<Values>,
    config: watch::Sender<Value>,
    device: watch::Sender<CarThing>,
    lyrics: Coordinator,
    subscribers: Mutex<usize>,
    messages: watch::Sender<Option<lyrics::Message>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Live {
    pub fn start(settings: Settings, lyrics: Lyrics, runtime: &Runtime) -> Arc<Self> {
        let (coordinator, mut published) = Coordinator::new(Arc::new(lyrics), lyrics::DEBOUNCE);
        let messages = watch::Sender::new(None);
        let live = Arc::new(Self {
            config: watch::Sender::new(settings.client_config()),
            device: watch::Sender::new(settings.values().car_thing()),
            values: Mutex::new(settings.values().clone()),
            settings: Mutex::new(settings),
            lyrics: coordinator,
            subscribers: Mutex::new(0),
            messages: messages.clone(),
        });
        tokio::spawn(async move {
            while let Some(message) = published.recv().await {
                messages.send_replace(Some(message));
            }
        });
        let watcher = live.clone();
        let mut state = runtime.state.clone();
        let current = runtime.clone();
        tokio::spawn(async move {
            while state.changed().await.is_ok() {
                watcher.check(&current);
            }
        });
        live
    }

    fn view(&self, runtime: &Runtime, subscribed: bool) -> View {
        let track = runtime
            .state
            .borrow()
            .selection
            .current()
            .and_then(Track::from_player);
        View {
            track,
            enabled: self.lyrics_enabled(),
            subscribed,
        }
    }

    fn lyrics_enabled(&self) -> bool {
        lock(&self.values).lyrics_enabled()
    }

    fn check(&self, runtime: &Runtime) {
        let count = lock(&self.subscribers);
        self.lyrics.check(&self.view(runtime, *count > 0));
    }

    fn set_topic(&self, runtime: &Runtime, was: bool, now: bool) -> Option<lyrics::Message> {
        let mut count = lock(&self.subscribers);
        match (was, now) {
            (false, true) => *count += 1,
            (true, false) => *count = count.saturating_sub(1),
            _ => {}
        }
        let reply = self
            .lyrics
            .on_topics(was, now, &self.view(runtime, *count > 0));
        if *count == 0 {
            self.lyrics.set_subscribed(false);
        }
        reply
    }

    fn reload(&self) -> Option<bool> {
        let mut settings = lock(&self.settings);
        let previous = settings.values().lyrics_enabled();
        match settings.reload_if_changed() {
            Ok(true) => {
                for warning in settings.load_warnings() {
                    log::warn!("Settings: {warning}");
                }
                *lock(&self.values) = settings.values().clone();
                Some(previous)
            }
            Ok(false) => None,
            Err(e) => {
                log::warn!("Settings not reloaded, keeping the current values: {e:#}");
                None
            }
        }
    }

    fn patch(&self, patch: Value) -> anyhow::Result<(Value, bool)> {
        let mut settings = lock(&self.settings);
        let previous = settings.values().lyrics_enabled();
        let changed = settings.apply_patch(patch)?;
        *lock(&self.values) = settings.values().clone();
        let result = json!({
            "changed": changed.changed,
            "warnings": changed.warnings,
            "config": settings.to_json(),
        });
        Ok((result, previous))
    }

    fn changed(&self, runtime: &Runtime, previously_enabled: bool) {
        let (config, enabled, prefs, device) = {
            let values = lock(&self.values);
            (
                values.client_config(),
                values.lyrics_enabled(),
                values.audio_prefs(),
                values.car_thing(),
            )
        };
        self.config.send_replace(config);
        runtime.set_prefs(prefs);
        self.device.send_if_modified(|current| {
            let changed = *current != device;
            *current = device;
            changed
        });
        if enabled != previously_enabled {
            let count = lock(&self.subscribers);
            self.lyrics.enabled_changed(&self.view(runtime, *count > 0));
        }
    }

    pub fn device_settings(&self) -> watch::Receiver<CarThing> {
        self.device.subscribe()
    }

    pub fn config_json(&self) -> Value {
        lock(&self.values).to_json()
    }

    pub fn discord_settings(&self) -> config::Discord {
        lock(&self.values).discord.clone()
    }

    fn sports_choice(&self) -> Choice {
        let values = lock(&self.values);
        Choice {
            enabled: values.features.sports,
            teams: values.sports.teams.clone(),
        }
    }

    fn volume_step(&self) -> i32 {
        lock(&self.values).knob.volume_step as i32
    }

    pub fn close(&self) {
        self.lyrics.close();
    }
}

struct Topics {
    live: Arc<Live>,
    runtime: Runtime,
    lyrics: bool,
}

impl Topics {
    fn set(&mut self, lyrics: bool) -> Option<lyrics::Message> {
        let was = std::mem::replace(&mut self.lyrics, lyrics);
        self.live.set_topic(&self.runtime, was, lyrics)
    }
}

impl Drop for Topics {
    fn drop(&mut self) {
        if self.lyrics {
            self.set(false);
        }
    }
}

#[derive(Clone)]
pub struct Service {
    pub runtime: Runtime,
    pub ports: Vec<u16>,
    pub demo: bool,
    pub control: bool,
    pub commands: bool,
    pub macros: Macros,
    pub device: Arc<Manager>,
    pub shutdown: watch::Receiver<bool>,
    pub art: Art,
    pub icons: Icons,
    pub live: Arc<Live>,
    pub discord: discord::Hub,
    pub scores: Arc<Scores>,
}

fn offset() -> i16 {
    time::UtcOffset::current_local_offset().map_or(0, |o| o.whole_minutes())
}

const INDEX: &str = include_str!("../../web/index.html");
const STYLE: &str = include_str!("../../web/style.css");
const CONTROLS: &str = include_str!("../../web/controls.js");
const APP: &str = include_str!("../../web/app.js");

static PAGE_BUILD: LazyLock<String> = LazyLock::new(|| {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    for file in [INDEX, STYLE, CONTROLS, APP] {
        hash.update(file.as_bytes());
    }
    let digest = hash.finish();
    digest.as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
});

fn hello(config: Value) -> Value {
    json!({"type":"hello","build":*PAGE_BUILD,"serverTime":now_ms(),"tzOffsetMinutes":offset(),"config":config})
}

fn alive() -> Value {
    json!({"type":"alive","serverTime":now_ms(),"tzOffsetMinutes":offset()})
}

fn volume(output: Option<&Output>, selection: &Selection, icon: Option<&str>) -> Value {
    let Some(output) = output else {
        return json!({
            "level": null, "muted": false, "target": null,
            "name": null, "playerId": null, "iconUrl": null,
        });
    };
    let owner = output.player_id.as_deref();
    let name = owner.map_or("System", |id| {
        let mut listed = selection.listed();
        listed
            .find(|p| p.id == id)
            .map_or("Player", |p| p.name.as_str())
    });
    let current = selection.current().map(|p| p.id.as_str());
    json!({
        "level": output.level,
        "muted": output.muted,
        "target": if owner.is_some() { "player" } else { "system" },
        "name": name,
        "playerId": owner,
        "iconUrl": icon.filter(|_| owner.is_some() && owner == current),
    })
}

fn microphone(mic: Option<&Mic>) -> Value {
    json!({
        "present": mic.is_some_and(|m| m.present),
        "muted": mic.is_some_and(|m| m.muted),
        "name": mic.map_or("Microphone", |m| m.name.as_str()),
    })
}

impl Service {
    fn snapshot(&self, ack: &Ack) -> Value {
        let s = self.runtime.state.borrow();
        let current = s.selection.current();
        let icon = self
            .icons
            .publish(current, s.selection.listed().map(|p| p.id.as_str()));
        let player = current.map(|p| {
            let mut value = json!(p);
            value["artUrl"] = json!(self.art.publish(p));
            value["iconUrl"] = json!(icon);
            value
        });
        let players: Vec<_> = s
            .selection
            .listed()
            .map(|p| json!({"id":p.id,"name":p.name}))
            .collect();
        json!({
            "type":"state","serverTime":now_ms(),"tzOffsetMinutes":offset(),
            "player":player,"players":players,"pinned":s.selection.pinned,
            "volumeAck":ack.load(Ordering::Relaxed),
            "volume":volume(s.audio.output.as_ref(), &s.selection, icon.as_deref()),
            "mic":microphone(s.audio.mic.as_ref()),
            "audioAvailable":s.audio.known,"mediaAvailable":s.media_ok
        })
    }

    pub fn status(&self) -> Value {
        self.runtime.looked_at();
        let mut status = self.snapshot(&Ack::default());
        status["version"] = json!(env!("CARGO_PKG_VERSION"));
        status["mode"] = json!(if self.demo { "demo" } else { "native" });
        status["control"] = json!(self.control);
        status["macros"] = json!(self.commands);
        status["device"] = json!(self.device.connected());
        status["forwarding"] = json!(self.device.forwarding());
        status["enrolled"] = json!(self.device.enrolled());
        status["named"] = json!(self.device.named());
        status["needsReinstall"] = json!(self.device.needs_reinstall());
        status
    }

    pub async fn reload_settings(&self) {
        let live = self.live.clone();
        if let Ok(Some(previous)) = tokio::task::spawn_blocking(move || live.reload()).await {
            self.apply_discord();
            self.apply_sports();
            self.live.changed(&self.runtime, previous);
        }
    }

    pub async fn set_config(&self, patch: Value) -> anyhow::Result<Value> {
        let live = self.live.clone();
        let (result, previous) = tokio::task::spawn_blocking(move || live.patch(patch)).await??;
        if result["changed"] == json!(true) {
            self.apply_discord();
            self.apply_sports();
            self.live.changed(&self.runtime, previous);
        }
        Ok(result)
    }

    pub fn apply_discord(&self) {
        self.discord.apply(&self.live.discord_settings());
    }

    pub fn apply_sports(&self) {
        self.scores.apply(|| self.live.sports_choice());
    }

    pub fn watch_settings(&self) {
        let service = self.clone();
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(SETTINGS_POLL);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            timer.tick().await;
            loop {
                timer.tick().await;
                service.reload_settings().await;
            }
        });
    }
}

async fn status(State(service): State<Service>) -> Json<Value> {
    let mut status = service.status();
    for list in ["forwarding", "enrolled", "named", "needsReinstall"] {
        for serial in status[list].as_array_mut().into_iter().flatten() {
            *serial = json!(serial.as_str().map(doctor::masked));
        }
    }
    Json(status)
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Input {
    Hello {
        #[serde(default)]
        device: bool,
        #[serde(default)]
        key: Option<String>,
    },
    Subscribe {
        #[serde(default)]
        topics: Value,
    },
    Backlight {
        on: bool,
    },
    PlayPause,
    Next,
    Previous,
    SeekTo {
        position_ms: u64,
    },
    CyclePlayer,
    VolumeStep {
        id: u64,
        steps: i32,
    },
    MuteToggle,
    MicToggle,
    Macro {
        #[serde(default)]
        slot: Value,
    },
    DiscordUser,
    DiscordSelf,
    DiscordLeave,
    DiscordChannels,
    DiscordMove,
}

fn dispatch(service: &Service, input: Input, ack: &Ack) -> bool {
    let runtime = &service.runtime;
    match input {
        Input::VolumeStep { id, steps } => runtime.adjust(
            AudioAction::Step(steps.clamp(-50, 50) * service.live.volume_step()),
            Some((ack.clone(), id)),
        ),
        Input::MicToggle => runtime.adjust(AudioAction::ToggleMic, None),
        Input::MuteToggle => runtime.adjust(AudioAction::ToggleMute, None),
        Input::CyclePlayer => runtime.cycle(),
        Input::PlayPause => runtime.playback(MediaAction::PlayPause),
        Input::Next => runtime.playback(MediaAction::Next),
        Input::Previous => runtime.playback(MediaAction::Previous),
        Input::SeekTo { position_ms } => runtime.playback(MediaAction::Seek(position_ms)),
        _ => true,
    }
}

fn macro_slot(slot: &Value) -> Option<u32> {
    let slot = match slot {
        Value::Number(n) => n.as_i64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    u32::try_from(slot)
        .ok()
        .filter(|slot| (1..=9).contains(slot))
}

fn run_macro(service: &Service, slot: &Value, reports: &Reports) -> Option<Value> {
    let slot = macro_slot(slot)?;
    if !service.control {
        return Some(json!({"type":"toast","text":"Controls are read-only"}));
    }
    if !service.commands {
        return Some(json!({"type":"toast","text":"Macros are off in demo mode"}));
    }
    if let Err(e) = service.macros.run(slot, None, reports) {
        eprintln!("Macro {slot} not run: {e:#}");
    }
    None
}

async fn send(socket: &mut WebSocket, value: Value) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(3),
            socket.send(Message::Text(value.to_string().into()))
        )
        .await,
        Ok(Ok(()))
    )
}

static CONNECTIONS: AtomicU64 = AtomicU64::new(1);

const ALIVE_AFTER: Duration = Duration::from_secs(10);
const STATE_AGAIN_AFTER: Duration = Duration::from_secs(60);
const DEVICE_HELLO: Duration = Duration::from_secs(5);

async fn admitted(socket: &mut WebSocket, gate: &mut Gate) -> bool {
    let greeting = async {
        while !gate.admitted() && !gate.greeted() {
            let text = match socket.recv().await {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Binary(_))) => continue,
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
            };
            if let Ok(Input::Hello { device: true, key }) = serde_json::from_str(&text) {
                gate.hello(key);
            }
        }
    };
    let _ = tokio::time::timeout(DEVICE_HELLO, greeting).await;
    gate.admitted()
}

async fn access_changed(gate: &mut Option<Gate>) {
    match gate {
        Some(gate) => gate.changed().await,
        None => std::future::pending().await,
    }
}

async fn session(mut socket: WebSocket, mut service: Service, device_host: bool) {
    let shared_port = service.ports.contains(&DEVICE_PORT);
    let mut gate = (device_host && !shared_port).then(|| service.device.gate());
    if let Some(gate) = &mut gate {
        let admitted = tokio::select! {
            _ = service.shutdown.changed() => return,
            admitted = admitted(&mut socket, gate) => admitted,
        };
        if !admitted {
            return;
        }
    }
    let ack = Ack::default();
    let mut discord = service.discord.subscribe();
    let (outbox, mut replies) = mpsc::channel(16);
    let reply = discord::Reply {
        id: CONNECTIONS.fetch_add(1, Ordering::Relaxed),
        tx: outbox,
    };
    let mut updates = service.runtime.state.clone();
    let mut hellos = service.live.config.subscribe();
    let mut published = service.live.messages.subscribe();
    let (reports, mut results) = mpsc::unbounded_channel();
    let mut icons = service.icons.subscribe();
    let mut topics = Topics {
        live: service.live.clone(),
        runtime: service.runtime.clone(),
        lyrics: false,
    };
    let mut scores = service.scores.seat();
    let greeting = hello(hellos.borrow_and_update().clone());
    let call = discord.borrow_and_update().clone();
    if !send(&mut socket, greeting).await || !send(&mut socket, call).await {
        return;
    }
    let _listener = service.runtime.listen().await;
    updates.mark_unchanged();
    if !send(&mut socket, service.snapshot(&ack)).await
        || !send(&mut socket, scores.message()).await
    {
        return;
    }
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;
    let mut awaiting_pong = false;
    let quiet = tokio::time::sleep(ALIVE_AFTER);
    tokio::pin!(quiet);
    let mut told = Instant::now();
    loop {
        let mut follow = Vec::new();
        let value = tokio::select! {
            biased;
            _ = service.shutdown.changed() => break,
            () = access_changed(&mut gate) => {
                if gate.as_ref().is_some_and(|gate| !gate.admitted()) {break;}
                continue;
            }
            _ = ping.tick() => {
                if awaiting_pong || !matches!(tokio::time::timeout(Duration::from_secs(3),socket.send(Message::Ping(Default::default()))).await,Ok(Ok(()))) {break;}
                awaiting_pong=true;
                continue;
            }
            () = &mut quiet => {
                if told.elapsed() < STATE_AGAIN_AFTER {
                    alive()
                } else {
                    service.snapshot(&ack)
                }
            }
            update = updates.changed() => {
                if update.is_err() {break;}
                service.snapshot(&ack)
            }
            icon = icons.changed() => {
                if icon.is_err() {break;}
                service.snapshot(&ack)
            }
            config = hellos.changed() => {
                if config.is_err() {break;}
                follow = vec![discord.borrow_and_update().clone(), scores.message()];
                hello(hellos.borrow_and_update().clone())
            }
            call = discord.changed() => {
                if call.is_err() {break;}
                discord.borrow_and_update().clone()
            }
            games = scores.changed() => {
                if games.is_err() {break;}
                scores.message()
            }
            Some(answer) = replies.recv() => answer,
            message = published.changed(), if topics.lyrics => {
                if message.is_err() {break;}
                match published.borrow_and_update().as_ref() {
                    Some(message) => message.to_value(),
                    None => continue,
                }
            }
            Some(result) = results.recv() => result,
            frame = socket.recv() => {
                let text = match frame {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Pong(_))) => { awaiting_pong=false; continue; }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    _ => continue,
                };
                if gate.as_ref().is_some_and(|gate| !gate.admitted()) {break;}
                let Ok(raw) = serde_json::from_str::<Value>(&text) else {continue};
                let Ok(input) = Input::deserialize(&raw) else {continue};
                match input {
                    Input::Hello { device, key } => {
                        if device && device_host {
                            let gate = gate.get_or_insert_with(|| service.device.gate());
                            gate.hello(key);
                            if !gate.admitted() {break;}
                        }
                        service.snapshot(&ack)
                    }
                    Input::Backlight { on } => {
                        if gate.as_ref().is_some_and(Gate::authorized) {
                            service.device.set_backlight(on);
                            scores.dim(!on);
                        }
                        continue;
                    }
                    Input::Subscribe { topics: Value::Array(list) } => {
                        let wants = |name: &str| list.iter().any(|topic| topic == name);
                        scores.subscribe(wants("sports"));
                        let lyrics = wants("lyrics");
                        if lyrics {
                            published.mark_unchanged();
                        }
                        match topics.set(lyrics) {
                            Some(message) => message.to_value(),
                            None => continue,
                        }
                    }
                    Input::Subscribe { .. } => continue,
                    Input::Macro { slot } => match run_macro(&service, &slot, &reports) {
                        Some(refusal) => refusal,
                        None => continue,
                    },
                    _ if !service.control => json!({"type":"toast","text":"Controls are read-only"}),
                    Input::DiscordUser => {
                        service.discord.user(&raw, reply.clone());
                        continue;
                    }
                    Input::DiscordSelf | Input::DiscordLeave | Input::DiscordChannels | Input::DiscordMove => {
                        service.discord.control(&raw, reply.clone());
                        continue;
                    }
                    command => {
                        if dispatch(&service,command,&ack) {continue;}
                        json!({"type":"toast","text":"Control unavailable"})
                    }
                }
            }
        };
        let state = value["type"] == "state";
        let alive = state || value["type"] == "alive";
        if !send(&mut socket, value).await {
            break;
        }
        for message in follow {
            if !send(&mut socket, message).await {
                return;
            }
        }
        if state {
            told = Instant::now();
        }
        if alive {
            quiet
                .as_mut()
                .reset(tokio::time::Instant::now() + ALIVE_AFTER);
        }
    }
}

fn device_host(headers: &HeaderMap) -> bool {
    headers.get(header::HOST).is_some_and(|host| {
        host == format!("127.0.0.1:{DEVICE_PORT}").as_str()
            || host == format!("localhost:{DEVICE_PORT}").as_str()
    })
}

async fn ws(
    upgrade: WebSocketUpgrade,
    headers: HeaderMap,
    State(service): State<Service>,
) -> Response {
    let device = device_host(&headers);
    upgrade
        .max_message_size(4096)
        .max_frame_size(4096)
        .on_upgrade(move |socket| session(socket, service, device))
}

async fn ownership_probe(
    headers: HeaderMap,
    State(service): State<Service>,
    Path(nonce): Path<String>,
) -> StatusCode {
    if device_host(&headers)
        && headers.get(header::ORIGIN).is_none()
        && service.device.answer_ownership_probe(&nonce)
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

#[derive(Deserialize)]
struct ArtQuery {
    u: Option<String>,
}

async fn art(State(service): State<Service>, Query(query): Query<ArtQuery>) -> Response {
    let Some(key) = query.u.filter(|u| !u.is_empty()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    image(service.art.get(&key).await)
}

async fn logo(
    State(service): State<Service>,
    Path((league, abbr)): Path<(String, String)>,
) -> Response {
    image(service.scores.logo(&league, &abbr).await)
}

fn image(found: Option<Image>) -> Response {
    let Some((body, content_type)) = found else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = HeaderValue::from_str(&content_type)
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    (
        [
            (header::CONTENT_TYPE, content_type),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("max-age=86400"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("sandbox"),
            ),
        ],
        body,
    )
        .into_response()
}

async fn icon(State(service): State<Service>, Path(id): Path<String>) -> Response {
    let Some((body, content_type)) = service.icons.get(&id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("max-age=3600"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("sandbox"),
            ),
        ],
        body,
    )
        .into_response()
}

fn allowed(headers: &HeaderMap, ports: &[u16]) -> bool {
    let hosts: Vec<_> = ports
        .iter()
        .flat_map(|port| [format!("127.0.0.1:{port}"), format!("localhost:{port}")])
        .collect();
    hosts
        .iter()
        .any(|host| headers.get(header::HOST).is_some_and(|h| h == host))
        && headers
            .get(header::ORIGIN)
            .is_none_or(|o| hosts.iter().any(|h| o == &format!("http://{h}")))
}

async fn index(State(service): State<Service>) -> axum::response::Html<String> {
    let label = match (service.demo, service.control) {
        (true, _) => "Demo",
        (_, true) => "Controls enabled",
        _ => "Read-only",
    };
    let html = INDEX;
    let preview = html
        .split_once("<a href=\"/settings\">")
        .and_then(|(before, rest)| {
            let (_, after) = rest.split_once("</a>")?;
            Some(format!("{before}<span>{label}</span>{after}"))
        });
    axum::response::Html(preview.unwrap_or_else(|| html.to_owned()))
}

async fn unframeable(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.append(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    response
}

pub fn router(service: Service) -> Router {
    let ports: Arc<[u16]> = service.ports.clone().into();
    let device = service.device.clone();
    let js = [("content-type", "text/javascript; charset=utf-8")];
    Router::new()
        .route("/", get(index))
        .route(
            "/static/style.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], STYLE) }),
        )
        .route(
            "/static/controls.js",
            get(move || async move { (js, CONTROLS) }),
        )
        .route("/static/app.js", get(move || async move { (js, APP) }))
        .route("/ws", get(ws))
        .route("/status", get(status))
        .route("/art", get(art))
        .route("/icon/{id}", get(icon))
        .route("/sports/logo/{league}/{abbr}", get(logo))
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let mut ports = ports.to_vec();
                if device.accepts_device_port() && !ports.contains(&DEVICE_PORT) {
                    ports.push(DEVICE_PORT);
                }
                async move {
                    if !allowed(req.headers(), &ports) {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                    let mut response = next.run(req).await;
                    response
                        .headers_mut()
                        .entry(header::CACHE_CONTROL)
                        .or_insert(HeaderValue::from_static("no-store"));
                    response
                }
            },
        ))
        .route(
            "/health",
            get(|| async { ([(header::CACHE_CONTROL, "no-store")], "ok") }),
        )
        .route(&format!("{PROBE_PATH}{{nonce}}"), get(ownership_probe))
        .layer(axum::middleware::from_fn(unframeable))
        .with_state(service)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tuxthing::model::Player;

    fn headers(host: &str, origin: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host.parse().unwrap());
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        headers
    }

    #[test]
    fn the_car_thing_address_is_only_allowed_while_forwarding() {
        let device = headers("127.0.0.1:8780", "http://127.0.0.1:8780");
        assert!(allowed(&device, &[8781, 8780]));
        assert!(!allowed(&device, &[8781]));
        let local = headers("localhost:8781", "http://localhost:8781");
        assert!(allowed(&local, &[8781]) && allowed(&local, &[8781, 8780]));
        let foreign = headers("127.0.0.1:8780", "http://evil.example");
        assert!(!allowed(&foreign, &[8781, 8780]));
        let rebound = headers("evil.example:8780", "http://evil.example:8780");
        assert!(!allowed(&rebound, &[8781, 8780]));
    }

    #[test]
    fn macro_slots_follow_the_python_rules() {
        for (slot, expected) in [
            (json!(1), Some(1)),
            (json!("4"), Some(4)),
            (json!(" 9 "), Some(9)),
            (json!(0), None),
            (json!(10), None),
            (json!(-1), None),
            (json!(1.5), None),
            (json!(true), None),
            (json!("x"), None),
            (Value::Null, None),
        ] {
            assert_eq!(macro_slot(&slot), expected, "{slot}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_save_waiting_for_the_disk_does_not_hold_up_the_service() {
        use std::{
            fs::{self, File},
            io::Write,
            os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
            sync::mpsc,
        };
        let dir = std::env::temp_dir().join(format!("tuxthing-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let workers = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let _guard = workers.enter();
        let settings = Settings::new(&path);
        let runtime = Runtime::start(true, settings.values().audio_prefs()).unwrap();
        let live = Live::start(settings, Lyrics::new().unwrap(), &runtime);
        let saver = live.clone();
        let patch = json!({"knob": {"volume_step": 7}});
        let saving = std::thread::spawn(move || saver.patch(patch).unwrap());
        let mut slow_disk = loop {
            let mut options = File::options();
            options.write(true).custom_flags(libc::O_NONBLOCK);
            match options.open(&path) {
                Ok(file) => break file,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => std::thread::yield_now(),
                Err(e) => panic!("{e}"),
            }
        };
        let (answers, answered) = mpsc::channel();
        let (answer, knob) = (answers.clone(), live.clone());
        workers.spawn(async move { answer.send(json!(knob.volume_step())) });
        let (answer, watcher) = (answers.clone(), live.clone());
        workers.spawn(async move {
            watcher.check(&runtime);
            answer.send(watcher.config_json()["knob"]["volume_step"].clone())
        });
        workers.spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            answers.send(json!("timer"))
        });
        let limit = Duration::from_secs(60);
        let mut seen: Vec<_> = (0..3)
            .map_while(|_| answered.recv_timeout(limit).ok())
            .collect();
        slow_disk.write_all(b"[seek]\nstep_s = 7\n").unwrap();
        drop(slow_disk);
        let (saved, _) = saving.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
        seen.sort_by_key(Value::to_string);
        assert_eq!(seen, [json!("timer"), json!(2), json!(2)]);
        assert_eq!(saved["config"]["seek"]["step_s"], 7);
        assert_eq!(live.volume_step(), 7);
    }

    #[test]
    fn a_closed_players_level_is_not_reported_as_the_systems() {
        let player = |id: &str| Player {
            id: id.into(),
            name: "Spotify".into(),
            title: "Song".into(),
            ..Player::default()
        };
        let mut selection = Selection::default();
        selection.update(vec![player("a")]);
        let mut audio = Output {
            level: 40,
            muted: false,
            player_id: Some("a".into()),
        };
        let open = volume(Some(&audio), &selection, Some("/icon/a"));
        assert_eq!(open["name"], "Spotify");
        assert_eq!(open["iconUrl"], "/icon/a");
        selection.update(vec![]);
        let closed = volume(Some(&audio), &selection, None);
        assert_eq!(
            closed,
            json!({"level":40,"muted":false,"target":"player","name":"Player","playerId":"a","iconUrl":null})
        );
        audio.level = 100;
        audio.player_id = None;
        let system = volume(Some(&audio), &selection, None);
        assert_eq!(
            (&system["target"], &system["level"]),
            (&json!("system"), &json!(100))
        );
        let unread = volume(None, &selection, None);
        assert_eq!(
            (&unread["target"], &unread["level"]),
            (&Value::Null, &Value::Null)
        );
    }
}
