use super::*;
use crate::discord::ipc::{OP_FRAME, OP_PING, OP_PONG, Stream, encode, read_frame};
use futures_util::future::BoxFuture;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncWriteExt, WriteHalf},
    task::JoinHandle,
};

type Writer = Arc<tokio::sync::Mutex<WriteHalf<Box<dyn Stream>>>>;

const CLIENT_ID: &str = "123456789";
const SELF_ID: &str = "1001";
const OTHER_ID: &str = "1002";
const THIRD_ID: &str = "1003";
const CHANNEL_A: &str = "5001";
const CHANNEL_B: &str = "5002";
const EVENTS: usize = 5;

fn vstate(id: &str, name: &str) -> Value {
    json!({
        "nick": null, "mute": false, "volume": 100, "pan": {"left": 1.0, "right": 1.0},
        "voice_state": {"mute": false, "self_mute": false, "deaf": false, "self_deaf": false, "suppress": false},
        "user": {"id": id, "username": name.to_lowercase().replace(' ', ""), "global_name": name, "avatar": null},
    })
}

fn with(mut value: Value, patch: Value) -> Value {
    for (k, v) in patch.as_object().unwrap() {
        match k.as_str() {
            "mute" | "self_mute" | "deaf" | "self_deaf" => value["voice_state"][k] = v.clone(),
            "local_mute" => value["mute"] = v.clone(),
            "avatar" => value["user"]["avatar"] = v.clone(),
            _ => value[k] = v.clone(),
        }
    }
    value
}

fn channel(id: &str, kind: i64, name: &str, states: Value) -> Value {
    json!({"id": id, "name": name, "type": kind, "guild_id": if kind == 2 { json!("9") } else { Value::Null },
        "voice_states": states})
}

fn default_channel() -> Value {
    channel(
        CHANNEL_A,
        2,
        "General Chat",
        json!([
            with(vstate(SELF_ID, "Selfie Name"), json!({"avatar": "avhash"})),
            with(
                vstate(OTHER_ID, "Other Person"),
                json!({"nick": "Nicky", "self_mute": true, "deaf": true})
            ),
        ]),
    )
}

#[derive(Default)]
struct FakeState {
    received: Vec<(String, Option<String>, Value)>,
    channel: Value,
    valid: Vec<String>,
    authorize_error: bool,
    pongs: Vec<Value>,
    handshakes: Vec<Value>,
    set_user_error: Option<i64>,
    set_user_silent: bool,
    action_error: Option<i64>,
    guild_channels: Value,
    deaf_reader: bool,
}

struct Fake {
    dir: PathBuf,
    path: PathBuf,
    state: Arc<Mutex<FakeState>>,
    writers: Arc<Mutex<Vec<Writer>>>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
    listener: Option<JoinHandle<()>>,
}

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap()
}

async fn send(w: &Writer, op: u32, value: &Value) {
    let mut w = w.lock().await;
    let _ = w.write_all(&encode(op, value.to_string().as_bytes())).await;
}

impl Fake {
    async fn new() -> Fake {
        let dir = std::env::temp_dir().join(format!("tt-dc-{}", &ipc::nonce()[..8]));
        std::fs::create_dir_all(&dir).unwrap();
        let state = FakeState {
            valid: vec!["acc-1".into(), "acc-2".into()],
            guild_channels: json!([]),
            ..Default::default()
        };
        let mut fake = Fake {
            path: pipe_path(&dir, "discord-ipc-0"),
            dir,
            state: Arc::new(Mutex::new(state)),
            writers: Arc::default(),
            tasks: Arc::default(),
            listener: None,
        };
        fake.start();
        fake
    }

    fn absent(&self) -> PathBuf {
        pipe_path(&self.dir, "absent")
    }

    #[cfg(unix)]
    fn start(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let listener = tokio::net::UnixListener::bind(&self.path).unwrap();
        let state = self.state.clone();
        let writers = self.writers.clone();
        let tasks = self.tasks.clone();
        self.listener = Some(tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let stream: Box<dyn Stream> = Box::new(stream);
                let task = tokio::spawn(handle(stream, state.clone(), writers.clone()));
                lk(&tasks).push(task);
            }
        }));
    }

    #[cfg(windows)]
    fn start(&mut self) {
        use tokio::net::windows::named_pipe::ServerOptions;
        let name = self.path.clone();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut server = loop {
            match ServerOptions::new().first_pipe_instance(true).create(&name) {
                Ok(server) => break server,
                Err(e) if Instant::now() > deadline => panic!("pipe busy: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let state = self.state.clone();
        let writers = self.writers.clone();
        let tasks = self.tasks.clone();
        self.listener = Some(tokio::spawn(async move {
            while server.connect().await.is_ok() {
                let Ok(next) = ServerOptions::new().create(&name) else {
                    return;
                };
                let stream: Box<dyn Stream> = Box::new(std::mem::replace(&mut server, next));
                let task = tokio::spawn(handle(stream, state.clone(), writers.clone()));
                lk(&tasks).push(task);
            }
        }));
    }

    fn stop(&mut self) {
        if let Some(l) = self.listener.take() {
            l.abort();
        }
        for t in lk(&self.tasks).drain(..) {
            t.abort();
        }
        lk(&self.writers).clear();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
    }

    fn set(&self, f: impl FnOnce(&mut FakeState)) {
        f(&mut lk(&self.state));
    }

    fn cmds(&self, cmd: &str) -> Vec<(Option<String>, Value)> {
        lk(&self.state)
            .received
            .iter()
            .filter(|r| r.0 == cmd)
            .map(|r| (r.1.clone(), r.2.clone()))
            .collect()
    }

    async fn push(&self, evt: &str, data: Value) {
        let writers: Vec<_> = lk(&self.writers).clone();
        for w in writers {
            send(
                &w,
                OP_FRAME,
                &json!({"cmd": "DISPATCH", "evt": evt, "data": data}),
            )
            .await;
        }
    }

    async fn ping(&self, payload: Value) {
        let writers: Vec<_> = lk(&self.writers).clone();
        for w in writers {
            send(&w, OP_PING, &payload).await;
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn pipe_path(dir: &std::path::Path, name: &str) -> PathBuf {
    dir.join(name)
}

#[cfg(windows)]
fn pipe_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let unique = dir.file_name().unwrap().to_string_lossy();
    PathBuf::from(format!(r"\\.\pipe\{unique}-{name}"))
}

async fn handle(
    stream: Box<dyn Stream>,
    state: Arc<Mutex<FakeState>>,
    writers: Arc<Mutex<Vec<Writer>>>,
) {
    let (mut reader, writer) = tokio::io::split(stream);
    let writer = Arc::new(tokio::sync::Mutex::new(writer));
    let Ok((0, raw)) = read_frame(&mut reader).await else {
        return;
    };
    lk(&state)
        .handshakes
        .push(serde_json::from_slice(&raw).unwrap());
    lk(&writers).push(writer.clone());
    send(
        &writer,
        OP_FRAME,
        &json!({"cmd": "DISPATCH", "evt": "READY", "data": {"v": 1}}),
    )
    .await;
    loop {
        if lk(&state).deaf_reader {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        let Ok((op, raw)) = read_frame(&mut reader).await else {
            return;
        };
        let msg: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        if op == OP_PONG {
            lk(&state).pongs.push(msg);
            continue;
        }
        let cmd = msg["cmd"].as_str().unwrap_or_default().to_owned();
        let evt = msg["evt"].as_str().map(str::to_owned);
        let args = msg["args"].clone();
        let mut reply = json!({"cmd": cmd, "nonce": msg["nonce"], "evt": null, "data": null});
        let mut after = None;
        {
            let mut s = lk(&state);
            s.received.push((cmd.clone(), evt.clone(), args.clone()));
            let error = |code: i64| json!({"code": code, "message": "nope"});
            match cmd.as_str() {
                "AUTHORIZE" if s.authorize_error => {
                    reply["evt"] = json!("ERROR");
                    reply["data"] = error(5000);
                }
                "AUTHORIZE" => reply["data"] = json!({"code": "code-xyz"}),
                "AUTHENTICATE" => {
                    let token = args["access_token"].as_str().unwrap_or_default();
                    if s.valid.iter().any(|v| v == token) {
                        reply["data"] = json!({"user": {"id": SELF_ID, "username": "selfiename"}});
                    } else {
                        reply["evt"] = json!("ERROR");
                        reply["data"] = error(4009);
                    }
                }
                "GET_SELECTED_VOICE_CHANNEL" => reply["data"] = s.channel.clone(),
                "SUBSCRIBE" | "UNSUBSCRIBE" => {
                    reply["evt"] = json!(evt);
                    reply["data"] = json!({"evt": evt});
                }
                "SET_USER_VOICE_SETTINGS" => {
                    if s.set_user_silent {
                        continue;
                    }
                    if let Some(code) = s.set_user_error {
                        reply["evt"] = json!("ERROR");
                        reply["data"] = error(code);
                    } else {
                        reply["data"] = json!({"user_id": args["user_id"], "volume": args.get("volume").cloned().unwrap_or(json!(100)),
                            "mute": args.get("mute").cloned().unwrap_or(json!(false))});
                    }
                }
                "SET_VOICE_SETTINGS" | "SELECT_VOICE_CHANNEL" | "GET_CHANNELS"
                    if s.action_error.is_some() =>
                {
                    reply["evt"] = json!("ERROR");
                    reply["data"] = error(s.action_error.unwrap());
                }
                "SET_VOICE_SETTINGS" => {
                    reply["data"] = json!({"mute": args.get("mute").cloned().unwrap_or(json!(false)),
                        "deaf": args.get("deaf").cloned().unwrap_or(json!(false))});
                }
                "GET_CHANNELS" => reply["data"] = json!({"channels": s.guild_channels}),
                "SELECT_VOICE_CHANNEL" => {
                    let id = args["channel_id"].clone();
                    if id.is_null() {
                        s.channel = Value::Null;
                    } else {
                        let name = s
                            .guild_channels
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|c| c["id"] == id)
                            .map(|c| c["name"].clone())
                            .unwrap();
                        let mut next = default_channel();
                        next["id"] = id.clone();
                        next["name"] = name;
                        s.channel = next;
                    }
                    reply["data"] = s.channel.clone();
                    after = Some(
                        json!({"cmd": "DISPATCH", "evt": "VOICE_CHANNEL_SELECT", "data": {"channel_id": id}}),
                    );
                }
                _ => {}
            }
        }
        send(&writer, OP_FRAME, &reply).await;
        if let Some(after) = after {
            send(&writer, OP_FRAME, &after).await;
        }
    }
}

type Responses = HashMap<String, (u16, Value)>;

#[derive(Default)]
struct FakeHttp {
    calls: Mutex<Vec<HashMap<String, String>>>,
    responses: Mutex<Responses>,
}

impl FakeHttp {
    fn new() -> Arc<Self> {
        let http = Self::default();
        lk(&http.responses).insert(
            "authorization_code".into(),
            (
                200,
                json!({"access_token": "acc-1", "refresh_token": "ref-1", "expires_in": 604800}),
            ),
        );
        lk(&http.responses).insert(
            "refresh_token".into(),
            (
                200,
                json!({"access_token": "acc-2", "refresh_token": "ref-2", "expires_in": 604800}),
            ),
        );
        Arc::new(http)
    }
}

impl TokenEndpoint for FakeHttp {
    fn post(&self, form: oauth::Form) -> BoxFuture<'_, Result<(u16, Value), &'static str>> {
        let form: HashMap<String, String> = form.into_iter().map(|(k, v)| (k.into(), v)).collect();
        let answer = lk(&self.responses)[&form["grant_type"]].clone();
        lk(&self.calls).push(form);
        Box::pin(async move { Ok(answer) })
    }
}

fn good_token(expires_in: f64) -> Token {
    Token {
        access_token: "acc-1".into(),
        refresh_token: Some("ref-1".into()),
        expires_at: oauth::now() + expires_in,
    }
}

struct Harness {
    client: Client,
    store: Store,
    http: Arc<FakeHttp>,
}

impl Harness {
    async fn new(fake: &Fake, token: Option<Token>, grace: Duration) -> Harness {
        Self::with_store(fake.path.clone(), token, grace, Store::memory()).await
    }

    async fn with_store(
        path: PathBuf,
        token: Option<Token>,
        grace: Duration,
        store: Store,
    ) -> Harness {
        if let Some(token) = &token {
            store.set(token).await;
        }
        let http = FakeHttp::new();
        let options = Options {
            ipc_paths: Some(vec![path]),
            grace,
            backoff: (Duration::from_millis(50), Duration::from_millis(200)),
            ..Options::new(CLIENT_ID)
        };
        let client = Client::new(
            options,
            store.clone(),
            http.clone(),
            Arc::new(|u: &str| Some(format!("/art?u={u}"))),
        );
        Harness {
            client,
            store,
            http,
        }
    }

    fn started(self) -> Self {
        self.client.start();
        self
    }

    fn state(&self) -> State {
        self.client.status().state
    }

    fn call(&self) -> Option<Call> {
        self.client.subscribe().borrow().call.clone()
    }

    fn people(&self) -> Vec<Person> {
        self.call().map(|c| c.participants).unwrap_or_default()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.client.stop();
    }
}

async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

const GRACE: Duration = Duration::from_millis(300);

#[tokio::test]
async fn authorize_uses_pkce_without_redirect_and_reuses_the_connection() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, None, GRACE).await.started();
    until("needs_auth", || h.state() == State::NeedsAuth).await;
    assert!(fake.cmds("AUTHORIZE").is_empty());
    h.client.authorize(Duration::from_secs(5)).await.unwrap();
    until("connected", || h.state() == State::Connected).await;
    let authorize = fake.cmds("AUTHORIZE");
    assert_eq!(authorize.len(), 1);
    let args = &authorize[0].1;
    assert_eq!(args["client_id"], CLIENT_ID);
    assert_eq!(args["scopes"], json!(["rpc", "identify"]));
    assert_eq!(args["code_challenge_method"], "S256");
    assert!(args.get("redirect_uri").is_none());
    let calls = lk(&h.http.calls).clone();
    assert_eq!(calls.len(), 1);
    let form = &calls[0];
    assert!(!form.contains_key("redirect_uri"));
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(
        (form["client_id"].as_str(), form["code"].as_str()),
        (CLIENT_ID, "code-xyz")
    );
    let digest = ring::digest::digest(&ring::digest::SHA256, form["code_verifier"].as_bytes());
    use base64::Engine;
    assert_eq!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest.as_ref()),
        args["code_challenge"].as_str().unwrap()
    );
    let stored = h.store.get().await.unwrap();
    assert_eq!(stored.access_token, "acc-1");
    assert_eq!(stored.refresh_token.as_deref(), Some("ref-1"));
    assert!(stored.expires_at > oauth::now() + 600_000.0);
    let auths: Vec<_> = fake.cmds("AUTHENTICATE").into_iter().map(|c| c.1).collect();
    assert_eq!(auths, vec![json!({"access_token": "acc-1"})]);
    until("call", || h.call().is_some()).await;
    assert_eq!(
        lk(&fake.state).handshakes,
        vec![json!({"v": 1, "client_id": CLIENT_ID})]
    );
}

#[tokio::test]
async fn rejected_authorization_stays_needs_auth() {
    let fake = Fake::new().await;
    fake.set(|s| s.authorize_error = true);
    let h = Harness::new(&fake, None, GRACE).await.started();
    until("needs_auth", || h.state() == State::NeedsAuth).await;
    let error = h
        .client
        .authorize(Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(error.0.contains("cancelled or rejected"));
    assert_eq!(h.state(), State::NeedsAuth);
    assert!(h.store.get().await.is_none() && lk(&h.http.calls).is_empty());
}

#[tokio::test]
async fn authorize_without_discord_running() {
    let fake = Fake::new().await;
    let path = fake.absent();
    let h = Harness::with_store(path, None, GRACE, Store::memory()).await;
    let error = h
        .client
        .authorize(Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(error.0.contains("not running"), "{error}");
}

#[tokio::test]
async fn authorize_opens_and_validates_its_own_connection() {
    let fake = Fake::new().await;
    let h = Harness::new(&fake, None, GRACE).await;
    h.client.authorize(Duration::from_secs(5)).await.unwrap();
    assert_eq!(h.store.get().await.unwrap().access_token, "acc-1");
    assert!(!fake.cmds("AUTHENTICATE").is_empty());
    assert_ne!(h.state(), State::Authorizing);
}

#[tokio::test]
async fn stored_login_starts_without_prompting() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    assert_eq!(h.state(), State::Connected);
    assert!(fake.cmds("AUTHORIZE").is_empty() && lk(&h.http.calls).is_empty());
}

#[tokio::test]
async fn refresh_near_expiry() {
    let fake = Fake::new().await;
    let h = Harness::new(&fake, Some(good_token(10.0)), GRACE)
        .await
        .started();
    until("connected", || h.state() == State::Connected).await;
    let calls = lk(&h.http.calls).clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0],
        HashMap::from([
            ("grant_type".into(), "refresh_token".into()),
            ("client_id".into(), CLIENT_ID.into()),
            ("refresh_token".into(), "ref-1".into()),
        ])
    );
    assert_eq!(h.store.get().await.unwrap().access_token, "acc-2");
    assert_eq!(
        fake.cmds("AUTHENTICATE").last().unwrap().1,
        json!({"access_token": "acc-2"})
    );
}

#[tokio::test]
async fn failed_refresh_needs_auth() {
    let fake = Fake::new().await;
    let h = Harness::new(&fake, Some(good_token(-5.0)), GRACE).await;
    lk(&h.http.responses).insert(
        "refresh_token".into(),
        (401, json!({"error": "invalid_client"})),
    );
    let h = h.started();
    until("needs_auth", || h.state() == State::NeedsAuth).await;
    assert!(fake.cmds("AUTHORIZE").is_empty() && fake.cmds("AUTHENTICATE").is_empty());
    assert!(h.store.get().await.is_none());
}

#[tokio::test]
async fn rejected_login_refreshes_once() {
    let fake = Fake::new().await;
    fake.set(|s| s.valid = vec!["acc-2".into()]);
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("connected", || h.state() == State::Connected).await;
    let tokens: Vec<_> = fake
        .cmds("AUTHENTICATE")
        .into_iter()
        .map(|c| c.1["access_token"].clone())
        .collect();
    assert_eq!(tokens, vec![json!("acc-1"), json!("acc-2")]);
}

#[tokio::test]
async fn roster_speaking_and_mute() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("subscriptions", || {
        fake.cmds("SUBSCRIBE").len() == 1 + EVENTS
    })
    .await;
    let subs = fake.cmds("SUBSCRIBE");
    assert!(subs.contains(&(Some("VOICE_CHANNEL_SELECT".into()), json!({}))));
    for evt in ["VOICE_STATE_CREATE", "SPEAKING_START", "SPEAKING_STOP"] {
        assert!(subs.contains(&(Some(evt.into()), json!({"channel_id": CHANNEL_A}))));
    }
    let message = h.client.subscribe().borrow().clone();
    assert_eq!(message.status, Link::Connected);
    let call = message.call.unwrap();
    assert_eq!(call.kind, Kind::Server);
    assert_eq!(call.channel.as_deref(), Some("General Chat"));
    let me = &call.participants[0];
    assert_eq!(
        serde_json::to_value(me).unwrap(),
        json!({"id": SELF_ID, "name": "Selfie Name", "self": true, "muted": false, "deafened": false,
            "speaking": false, "volume": 100, "localMute": false,
            "avatarUrl": format!("/art?u=https://cdn.discordapp.com/avatars/{SELF_ID}/avhash.png?size=128")})
    );
    let other = &call.participants[1];
    assert_eq!(other.name, "Nicky");
    assert!(!other.is_self && other.muted && other.deafened && other.avatar_url.is_none());
    assert_eq!(
        h.client.status(),
        Status {
            state: State::Connected,
            in_call: true,
            error: None
        }
    );

    fake.push(
        "SPEAKING_START",
        json!({"user_id": OTHER_ID, "channel_id": CHANNEL_A}),
    )
    .await;
    until("speaking", || h.people()[1].speaking).await;
    fake.push("VOICE_STATE_CREATE", vstate(THIRD_ID, "Third Wheel"))
        .await;
    until("third", || h.people().len() == 3).await;
    let ids: Vec<_> = h.people().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, [SELF_ID, OTHER_ID, THIRD_ID]);

    fake.push(
        "VOICE_STATE_UPDATE",
        with(vstate(OTHER_ID, "Other Person"), json!({"nick": "Nicky"})),
    )
    .await;
    until("unmuted", || !h.people()[1].muted).await;
    assert!(h.people()[1].speaking && !h.people()[1].deafened);
    fake.push(
        "VOICE_STATE_UPDATE",
        with(
            vstate(SELF_ID, "Selfie Name"),
            json!({"avatar": "avhash", "mute": true, "self_deaf": true}),
        ),
    )
    .await;
    until("self muted", || h.people()[0].muted).await;
    assert!(h.people()[0].deafened);

    fake.push(
        "SPEAKING_STOP",
        json!({"user_id": OTHER_ID, "channel_id": CHANNEL_A}),
    )
    .await;
    until("stopped", || !h.people()[1].speaking).await;
    fake.push(
        "SPEAKING_START",
        json!({"user_id": OTHER_ID, "channel_id": CHANNEL_B}),
    )
    .await;
    fake.push("VOICE_STATE_DELETE", vstate(OTHER_ID, "Other Person"))
        .await;
    until("deleted", || h.people().len() == 2).await;
    let ids: Vec<_> = h.people().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, [SELF_ID, THIRD_ID]);
    assert!(h.people().iter().all(|p| !p.speaking));

    fake.ping(json!({"hello": 7})).await;
    until("pong", || {
        lk(&fake.state).pongs == vec![json!({"hello": 7})]
    })
    .await;

    fake.set(|s| s.channel = Value::Null);
    fake.push("VOICE_CHANNEL_SELECT", json!({"channel_id": null}))
        .await;
    until("left", || h.call().is_none()).await;
    assert_eq!(h.client.subscribe().borrow().status, Link::Connected);
    assert!(!h.client.status().in_call);
    let unsubs = fake.cmds("UNSUBSCRIBE");
    assert_eq!(unsubs.len(), EVENTS);
    assert!(
        unsubs
            .iter()
            .all(|u| u.1 == json!({"channel_id": CHANNEL_A}))
    );
}

#[tokio::test]
async fn channel_switch_unsubscribes_the_old_channel_first() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("subscribed", || {
        h.call().is_some() && fake.cmds("SUBSCRIBE").len() == 6
    })
    .await;
    fake.set(|s| {
        s.channel = channel(
            CHANNEL_B,
            2,
            "Backroom",
            json!([
                vstate(THIRD_ID, "Third Wheel"),
                vstate(SELF_ID, "Selfie Name")
            ]),
        )
    });
    for _ in 0..3 {
        fake.push(
            "VOICE_CHANNEL_SELECT",
            json!({"channel_id": CHANNEL_B, "guild_id": "9"}),
        )
        .await;
    }
    until("switched", || {
        h.call().and_then(|c| c.channel).as_deref() == Some("Backroom")
            && fake.cmds("SUBSCRIBE").len() == 11
    })
    .await;
    let ids: Vec<_> = h.people().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, [THIRD_ID, SELF_ID]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let kinds: Vec<String> = lk(&fake.state)
        .received
        .iter()
        .filter(|r| r.0 == "SUBSCRIBE" || r.0 == "UNSUBSCRIBE")
        .map(|r| r.0.clone())
        .skip(6)
        .collect();
    let mut expected = vec!["UNSUBSCRIBE".to_owned(); 5];
    expected.extend(vec!["SUBSCRIBE".to_owned(); 5]);
    assert_eq!(kinds, expected);
    assert!(fake.cmds("GET_SELECTED_VOICE_CHANNEL").len() <= 3);
}

#[tokio::test]
async fn private_calls_have_no_channel_name_and_stages_are_ignored() {
    for (kind, expected) in [(1, Some(Kind::Dm)), (3, Some(Kind::Group)), (13, None)] {
        let fake = Fake::new().await;
        fake.set(|s| {
            s.channel = channel(
                CHANNEL_A,
                kind,
                "Secret DM Title",
                json!([vstate(SELF_ID, "Me")]),
            )
        });
        let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
            .await
            .started();
        until("synced", || {
            !fake.cmds("GET_SELECTED_VOICE_CHANNEL").is_empty()
        })
        .await;
        match expected {
            Some(kind) => {
                until("call", || h.call().is_some()).await;
                let call = h.call().unwrap();
                assert_eq!((call.kind, call.channel), (kind, None));
                let text = h
                    .client
                    .subscribe()
                    .borrow()
                    .to_value(Caps::ALL)
                    .to_string();
                assert!(!text.contains("Secret DM Title"));
            }
            None => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(h.call().is_none());
                assert_eq!(fake.cmds("SUBSCRIBE").len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn losing_discord_mid_call_reconnects_within_the_grace() {
    let mut fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), Duration::from_millis(400))
        .await
        .started();
    until("call", || h.call().is_some()).await;
    fake.stop();
    until("reconnecting", || h.state() == State::Reconnecting).await;
    assert_eq!(
        *h.client.subscribe().borrow(),
        Message {
            status: Link::Reconnecting,
            call: None
        }
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.state(), State::Reconnecting);
    until("no_client", || h.state() == State::NoClient).await;
    assert_eq!(*h.client.subscribe().borrow(), Message::OFF);

    fake.start();
    until("back", || {
        h.state() == State::Connected && h.call().is_some()
    })
    .await;
    fake.stop();
    until("reconnecting again", || h.state() == State::Reconnecting).await;
    fake.start();
    until("back again", || {
        h.state() == State::Connected && h.call().is_some()
    })
    .await;
}

#[tokio::test]
async fn losing_discord_without_a_call_is_no_client() {
    let mut fake = Fake::new().await;
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("connected", || h.state() == State::Connected).await;
    fake.stop();
    until("no_client", || h.state() == State::NoClient).await;
}

#[tokio::test]
async fn forget_drops_the_login_and_never_prompts() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    h.client.forget().await.unwrap();
    assert_eq!(h.state(), State::NeedsAuth);
    assert!(h.call().is_none() && h.store.get().await.is_none());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(h.state(), State::NeedsAuth);
    assert!(fake.cmds("AUTHORIZE").is_empty());
}

struct Broken;

impl Keyring for Broken {
    fn available(&self) -> bool {
        true
    }
    fn read(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(Some(good_token(86400.0).to_json()))
    }
    fn write(&self, _: &[u8]) -> Result<(), StoreError> {
        Ok(())
    }
    fn delete(&self) -> Result<(), StoreError> {
        Err(StoreError("error 5".into()))
    }
}

#[tokio::test]
async fn forget_reports_a_keyring_that_kept_the_login() {
    let fake = Fake::new().await;
    let store = Store::with_keyring(Some(Box::new(Broken)));
    let h = Harness::with_store(fake.path.clone(), None, GRACE, store)
        .await
        .started();
    until("connected", || h.state() == State::Connected).await;
    let error = h.client.forget().await.unwrap_err();
    assert!(error.0.contains("could not be removed"), "{error}");
    assert_eq!(h.state(), State::NeedsAuth);
}

#[tokio::test]
async fn no_socket_is_no_client() {
    let fake = Fake::new().await;
    let h = Harness::with_store(
        fake.absent(),
        Some(good_token(86400.0)),
        GRACE,
        Store::memory(),
    )
    .await
    .started();
    tokio::time::sleep(Duration::from_millis(100)).await;
    until("no_client", || h.state() == State::NoClient).await;
    assert_eq!(h.client.subscribe().borrow().status, Link::Off);
}

fn volume_channel() -> Value {
    channel(
        CHANNEL_A,
        2,
        "General Chat",
        json!([
            with(
                vstate(SELF_ID, "Selfie Name"),
                json!({"local_mute": true, "volume": 40})
            ),
            with(
                vstate(OTHER_ID, "Other Person"),
                json!({"mute": true, "volume": 70.4})
            ),
            with(
                vstate(THIRD_ID, "Third Wheel"),
                json!({"local_mute": true, "volume": 150})
            ),
        ]),
    )
}

#[tokio::test]
async fn volume_and_local_mute_follow_discord() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = volume_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    let p = h.people();
    assert_eq!(
        (p[0].volume, p[0].local_mute, p[0].muted),
        (100, false, false)
    );
    assert_eq!(
        (p[1].volume, p[1].local_mute, p[1].muted),
        (70, false, true)
    );
    assert_eq!(
        (p[2].volume, p[2].local_mute, p[2].muted),
        (150, true, false)
    );
    until("subscribed", || fake.cmds("SUBSCRIBE").len() == 1 + EVENTS).await;
    fake.push(
        "VOICE_STATE_UPDATE",
        with(
            vstate(OTHER_ID, "Other Person"),
            json!({"mute": true, "volume": 185, "local_mute": true}),
        ),
    )
    .await;
    until("185", || h.people()[1].volume == 185).await;
    assert!(h.people()[1].local_mute && h.people()[1].muted);
    let mut update = with(vstate(THIRD_ID, "Third Wheel"), json!({"volume": 250}));
    update.as_object_mut().unwrap().remove("mute");
    fake.push("VOICE_STATE_UPDATE", update).await;
    until("clamped", || h.people()[2].volume == 200).await;
    assert!(h.people()[2].local_mute);
    let mut update = with(
        vstate(THIRD_ID, "Third Wheel"),
        json!({"local_mute": false}),
    );
    update.as_object_mut().unwrap().remove("volume");
    fake.push("VOICE_STATE_UPDATE", update).await;
    until("unmuted", || !h.people()[2].local_mute).await;
    assert_eq!(h.people()[2].volume, 200);
}

#[tokio::test]
async fn set_user_is_optimistic_and_rolls_back() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = volume_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    let t = Duration::from_secs(2);
    h.client
        .set_user(OTHER_ID, Some(95), None, t)
        .await
        .unwrap();
    assert_eq!(
        fake.cmds("SET_USER_VOICE_SETTINGS")[0].1,
        json!({"user_id": OTHER_ID, "volume": 95})
    );
    assert_eq!(h.people()[1].volume, 95);
    h.client
        .set_user(OTHER_ID, None, Some(true), t)
        .await
        .unwrap();
    assert!(h.people()[1].local_mute && h.people()[1].muted);
    h.client
        .set_user(THIRD_ID, Some(250), Some(false), t)
        .await
        .unwrap();
    assert_eq!(
        fake.cmds("SET_USER_VOICE_SETTINGS").last().unwrap().1,
        json!({"user_id": THIRD_ID, "volume": 200, "mute": false})
    );

    let sent = fake.cmds("SET_USER_VOICE_SETTINGS").len();
    assert!(
        h.client
            .set_user(SELF_ID, Some(50), None, t)
            .await
            .unwrap_err()
            .0
            .contains("own")
    );
    assert!(
        h.client
            .set_user("424242", Some(50), None, t)
            .await
            .unwrap_err()
            .0
            .contains("not in the call")
    );
    assert_eq!(fake.cmds("SET_USER_VOICE_SETTINGS").len(), sent);

    let before = h.people()[1].volume;
    fake.set(|s| s.set_user_error = Some(4000));
    let error = h
        .client
        .set_user(OTHER_ID, Some(120), None, t)
        .await
        .unwrap_err();
    assert!(error.0.contains("refused"));
    assert_eq!(h.people()[1].volume, before);

    fake.set(|s| {
        s.set_user_error = None;
        s.set_user_silent = true;
    });
    let started = Instant::now();
    let error = h
        .client
        .set_user(OTHER_ID, None, Some(false), Duration::from_millis(200))
        .await
        .unwrap_err();
    assert!(error.0.contains("answer") && started.elapsed() < Duration::from_secs(1));
    assert!(h.people()[1].local_mute);

    fake.set(|s| {
        s.set_user_silent = false;
        s.channel = Value::Null;
    });
    fake.push("VOICE_CHANNEL_SELECT", json!({"channel_id": null}))
        .await;
    until("left", || h.call().is_none()).await;
    let error = h
        .client
        .set_user(OTHER_ID, Some(50), None, t)
        .await
        .unwrap_err();
    assert!(error.0.contains("Not connected"));
}

#[tokio::test]
async fn self_voice_leave_channels_and_move() {
    let fake = Fake::new().await;
    fake.set(|s| {
        s.channel = channel(
            CHANNEL_A,
            2,
            "General Chat",
            json!([
                with(vstate(SELF_ID, "Selfie Name"), json!({"self_mute": true})),
                vstate(OTHER_ID, "Other")
            ]),
        );
        s.guild_channels = json!([
            {"id": CHANNEL_A, "name": "General Chat", "type": 2},
            {"id": "5003", "name": "Backroom Two", "type": 2},
            {"id": "5004", "name": "Text Lobby", "type": 0},
            {"id": "5005", "name": "Stage", "type": 13},
            {"id": "5006", "name": null, "type": 2},
            "junk",
        ]);
    });
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    let t = Duration::from_secs(2);
    assert_eq!(
        h.call().unwrap().me,
        Me {
            mute: true,
            deaf: false
        }
    );
    assert!(h.people()[0].muted);
    h.client.self_voice(Some(false), None, t).await.unwrap();
    assert_eq!(fake.cmds("SET_VOICE_SETTINGS")[0].1, json!({"mute": false}));
    assert!(!h.people()[0].muted);
    h.client.self_voice(None, Some(true), t).await.unwrap();
    assert!(h.call().unwrap().me.deaf && h.people()[0].deafened);
    h.client.self_voice(None, None, t).await.unwrap();
    assert_eq!(fake.cmds("SET_VOICE_SETTINGS").len(), 2);
    fake.set(|s| s.action_error = Some(4006));
    assert!(
        h.client
            .self_voice(Some(true), None, t)
            .await
            .unwrap_err()
            .0
            .contains("refused")
    );
    assert!(!h.call().unwrap().me.mute);
    fake.set(|s| s.action_error = None);

    assert!(
        h.client
            .move_to("5003", t)
            .await
            .unwrap_err()
            .0
            .contains("not available")
    );
    let channels = h.client.voice_channels(t).await.unwrap();
    assert_eq!(fake.cmds("GET_CHANNELS")[0].1, json!({"guild_id": "9"}));
    assert_eq!(
        channels,
        vec![
            Channel {
                id: "5003".into(),
                name: "Backroom Two".into()
            },
            Channel {
                id: "5006".into(),
                name: "Voice channel".into()
            },
        ]
    );
    assert!(h.client.move_to("5004", t).await.is_err());
    h.client.move_to("5003", t).await.unwrap();
    assert_eq!(
        fake.cmds("SELECT_VOICE_CHANNEL").last().unwrap().1,
        json!({"channel_id": "5003", "force": true})
    );
    until("moved", || {
        h.call().and_then(|c| c.channel).as_deref() == Some("Backroom Two")
    })
    .await;
    assert!(h.client.move_to("5006", t).await.is_err());

    h.client.leave(t).await.unwrap();
    assert_eq!(
        fake.cmds("SELECT_VOICE_CHANNEL").last().unwrap().1,
        json!({"channel_id": null})
    );
    until("left", || h.call().is_none()).await;
    assert!(
        h.client
            .leave(t)
            .await
            .unwrap_err()
            .0
            .contains("Not connected")
    );
}

#[tokio::test]
async fn direct_calls_cannot_move_and_nothing_works_without_a_call() {
    let fake = Fake::new().await;
    fake.set(|s| {
        s.channel = channel(
            CHANNEL_A,
            1,
            "Secret DM Title",
            json!([vstate(SELF_ID, "Me")]),
        )
    });
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    let t = Duration::from_secs(1);
    assert!(
        h.client
            .voice_channels(t)
            .await
            .unwrap_err()
            .0
            .contains("server")
    );
    assert!(h.client.move_to(CHANNEL_B, t).await.is_err());
    assert!(fake.cmds("GET_CHANNELS").is_empty() && fake.cmds("SELECT_VOICE_CHANNEL").is_empty());

    let idle = Harness::with_store(fake.absent(), None, GRACE, Store::memory()).await;
    for error in [
        idle.client
            .self_voice(Some(true), None, t)
            .await
            .unwrap_err(),
        idle.client.leave(t).await.unwrap_err(),
        idle.client.voice_channels(t).await.unwrap_err(),
        idle.client.move_to(CHANNEL_B, t).await.unwrap_err(),
    ] {
        assert!(error.0.contains("Not connected"));
    }
}

#[tokio::test]
async fn request_deadline_covers_a_peer_that_stops_reading() {
    let fake = Fake::new().await;
    fake.set(|s| s.channel = default_channel());
    let h = Harness::new(&fake, Some(good_token(86400.0)), GRACE)
        .await
        .started();
    until("call", || h.call().is_some()).await;
    until("subscribed", || fake.cmds("SUBSCRIBE").len() == 1 + EVENTS).await;
    fake.set(|s| s.deaf_reader = true);
    let conn = h.client.connection().unwrap();
    conn.request(
        "GET_SELECTED_VOICE_CHANNEL",
        json!({}),
        None,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let big = "x".repeat(3 * 1024 * 1024);
    let started = Instant::now();
    let result = conn
        .request(
            "SET_ACTIVITY",
            json!({"pad": big}),
            None,
            Duration::from_millis(300),
        )
        .await;
    assert_eq!(result, Err(IpcError::Timeout));
    assert!(started.elapsed() < Duration::from_secs(2));
    let write_blocks_on_a_full_buffer = cfg!(unix);
    assert_eq!(conn.is_closed(), write_blocks_on_a_full_buffer);
}

#[tokio::test]
async fn token_endpoint_posts_the_form_with_the_discord_user_agent() {
    use axum::{Router, extract::State as Extract, http::HeaderMap, routing::post};
    type Seen = Arc<Mutex<Option<(String, String)>>>;
    let seen: Seen = Arc::default();
    async fn token(
        Extract(seen): Extract<Seen>,
        headers: HeaderMap,
        body: String,
    ) -> axum::Json<Value> {
        let agent = headers["user-agent"].to_str().unwrap().to_owned();
        *lk(&seen) = Some((agent, body));
        axum::Json(json!({"access_token": "acc-9", "expires_in": 60}))
    }
    let app = Router::new()
        .route("/api/v10/oauth2/token", post(token))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let endpoint = HttpEndpoint::new(
        format!("http://127.0.0.1:{port}/api/v10/oauth2/token"),
        user_agent("9.9"),
    );
    let (status, body) = endpoint
        .post(vec![
            ("grant_type", "refresh_token".into()),
            ("client_id", CLIENT_ID.into()),
            ("refresh_token", "r e+f".into()),
        ])
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body["access_token"], "acc-9");
    let (agent, form) = lk(&seen).clone().unwrap();
    assert_eq!(
        agent,
        "DiscordBot (https://github.com/HenryVX7/TuxThing, 9.9)"
    );
    assert_eq!(
        form,
        "grant_type=refresh_token&client_id=123456789&refresh_token=r+e%2Bf"
    );
    server.abort();
}

mod hub {
    use super::*;
    use crate::{art::Art, config};
    use tokio::sync::mpsc;

    fn settings(enabled: bool, id: &str, demo: bool) -> config::Discord {
        config::Discord {
            enabled,
            client_id: id.into(),
            demo,
        }
    }

    fn reply(id: u64) -> (Reply, mpsc::Receiver<Value>) {
        let (tx, rx) = mpsc::channel(16);
        (Reply { id, tx }, rx)
    }

    async fn next(rx: &mut mpsc::Receiver<Value>) -> Option<Value> {
        tokio::time::timeout(Duration::from_millis(500), rx.recv())
            .await
            .ok()
            .flatten()
    }

    fn mock_hub() -> (Hub, Arc<Mutex<Vec<Want>>>) {
        let made: Arc<Mutex<Vec<Want>>> = Arc::default();
        let log = made.clone();
        let factory: Factory = Arc::new(move |want, _| {
            lk(&log).push(want.clone());
            Some(Voice::Mock(Mock::new(
                7,
                Duration::from_secs(3600),
                mock::REJOIN,
                Kind::Server,
            )))
        });
        (Hub::new(factory, Arc::new(|_| None), false), made)
    }

    #[tokio::test]
    async fn settings_start_switch_and_stop_backends() {
        let (hub, made) = mock_hub();
        assert_eq!(hub.message(), Message::OFF.to_value(Caps::NONE));
        assert_eq!(
            hub.status(),
            json!({"state": "off", "inCall": false, "error": null})
        );
        hub.apply(&settings(true, "", false));
        assert!(lk(&made).is_empty());
        hub.apply(&settings(true, "111", false));
        hub.apply(&settings(true, "111", false));
        assert_eq!(*lk(&made), [Want::Client("111".into())]);
        let mut rx = hub.subscribe();
        rx.wait_for(|m| m["call"].is_object()).await.unwrap();
        assert_eq!(
            hub.message()["caps"],
            json!({"selfMute": true, "deafen": true, "leave": true, "move": true})
        );
        assert_eq!(
            hub.status(),
            json!({"state": "connected", "inCall": true, "error": null})
        );
        hub.apply(&settings(false, "111", true));
        hub.apply(&settings(true, "222", true));
        assert_eq!(*lk(&made), [Want::Client("111".into()), Want::Demo]);
        hub.apply(&settings(false, "", false));
        assert_eq!(hub.message(), Message::OFF.to_value(Caps::NONE));
        let forced = Hub::new(
            Arc::new(|_, _| Some(Voice::Mock(Mock::default()))),
            Arc::new(|_| None),
            true,
        );
        forced.apply(&settings(false, "", false));
        assert!(forced.message()["call"].is_object());
        forced.stop();
        assert_eq!(forced.message()["status"], "off");
    }

    #[tokio::test]
    async fn connect_and_disconnect_need_a_backend() {
        let (hub, _) = mock_hub();
        assert_eq!(hub.authorize().await.unwrap_err().0, NOT_CONFIGURED);
        assert_eq!(hub.forget().await.unwrap_err().0, NOT_CONFIGURED);
        hub.apply(&settings(false, "", true));
        let status = hub.forget().await.unwrap();
        assert_eq!(
            status,
            json!({"state": "needs_auth", "inCall": false, "error": null})
        );
        let mut rx = hub.subscribe();
        rx.wait_for(|m| m["status"] == "off").await.unwrap();
        assert_eq!(hub.authorize().await.unwrap()["state"], "connected");
        rx.wait_for(|m| m["call"].is_object()).await.unwrap();
    }

    #[tokio::test]
    async fn avatars_go_through_the_art_allow_list() {
        let fake = Fake::new().await;
        fake.set(|s| s.channel = default_channel());
        let art = Art::new();
        let allowed = art.clone();
        let path = fake.path.clone();
        let factory: Factory = Arc::new(move |want, avatar| {
            let Want::Client(id) = want else { return None };
            let store = Store::memory();
            let token = good_token(86400.0);
            let preload = store.clone();
            tokio::spawn(async move { preload.set(&token).await });
            Some(Voice::Real(Client::new(
                Options {
                    ipc_paths: Some(vec![path.clone()]),
                    ..Options::new(id.clone())
                },
                store,
                FakeHttp::new(),
                avatar,
            )))
        });
        let hub = Hub::new(factory, Arc::new(move |url| allowed.allow(url)), false);
        tokio::task::yield_now().await;
        hub.apply(&settings(true, CLIENT_ID, false));
        let mut rx = hub.subscribe();
        rx.wait_for(|m| m["call"].is_object()).await.unwrap();
        let url = format!("https://cdn.discordapp.com/avatars/{SELF_ID}/avhash.png?size=128");
        assert!(art.is_allowed(&url));
        assert_eq!(
            hub.message()["call"]["participants"][0]["avatarUrl"],
            json!(crate::art::art_path(&url))
        );
        hub.stop();
    }

    #[tokio::test]
    async fn user_changes_are_validated() {
        let (hub, _) = mock_hub();
        let (r, mut rx) = reply(1);
        hub.user(&json!({"id": "mock-2", "volume": 50}), r.clone());
        hub.apply(&settings(false, "", true));
        for bad in [
            json!({"id": "mock-2"}),
            json!({"id": "mock-2", "volume": "50"}),
            json!({"id": "mock-2", "volume": true}),
            json!({"id": "mock-2", "volume": null, "mute": 1}),
            json!({"id": "mock-2", "mute": "yes"}),
            json!({"id": 2, "volume": 50}),
            json!({"id": "", "volume": 50}),
            json!({"id": "mock-1", "volume": 50}),
            json!({"id": "nobody", "volume": 50}),
        ] {
            hub.user(&bad, r.clone());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let people = hub.message()["call"]["participants"].clone();
        assert_eq!(people[1]["volume"], 100);
        hub.user(&json!({"id": "mock-2", "volume": 250}), r.clone());
        hub.user(
            &json!({"id": "mock-3", "volume": 72.6, "mute": true}),
            r.clone(),
        );
        let mut changes = hub.subscribe();
        changes
            .wait_for(|m| {
                m["call"]["participants"][1]["volume"] == 200
                    && m["call"]["participants"][2]["localMute"] == true
            })
            .await
            .unwrap();
        assert_eq!(hub.message()["call"]["participants"][2]["volume"], 73);
        assert!(next(&mut rx).await.is_none());
    }

    #[tokio::test]
    async fn controls_run_validate_and_answer_the_sender() {
        let (hub, _) = mock_hub();
        hub.apply(&settings(false, "", true));
        let (a, mut ra) = reply(1);
        let (b, mut rb) = reply(2);
        for bad in [
            json!({"type": "discord_self"}),
            json!({"type": "discord_self", "mute": 1}),
            json!({"type": "discord_self", "deaf": "yes"}),
            json!({"type": "discord_move"}),
            json!({"type": "discord_move", "id": 5}),
            json!({"type": "discord_move", "id": ""}),
            json!({"type": "discord_move", "id": "x".repeat(65)}),
        ] {
            hub.control(&bad, a.clone());
        }
        hub.control(
            &json!({"type": "discord_self", "mute": true, "deaf": null, "x": 1}),
            a.clone(),
        );
        let mut changes = hub.subscribe();
        changes
            .wait_for(|m| m["call"]["me"]["mute"] == true)
            .await
            .unwrap();
        hub.control(&json!({"type": "discord_channels"}), a.clone());
        let channels = next(&mut ra).await.unwrap();
        assert_eq!(channels["type"], "discord_channels");
        assert_eq!(channels["channels"].as_array().unwrap().len(), 3);
        let target = channels["channels"][0].clone();
        hub.control(
            &json!({"type": "discord_move", "id": target["id"]}),
            a.clone(),
        );
        changes
            .wait_for(|m| m["call"]["channel"] == target["name"])
            .await
            .unwrap();
        hub.control(
            &json!({"type": "discord_move", "id": target["id"]}),
            a.clone(),
        );
        assert_eq!(
            next(&mut ra).await.unwrap(),
            json!({"type": "toast", "text": "Couldn't move"})
        );
        hub.control(&json!({"type": "discord_leave"}), a.clone());
        changes.wait_for(|m| m["call"].is_null()).await.unwrap();
        hub.control(&json!({"type": "discord_leave"}), a.clone());
        hub.control(&json!({"type": "discord_self", "mute": false}), a.clone());
        hub.user(&json!({"id": "mock-2", "volume": 5}), a.clone());
        assert!(next(&mut ra).await.is_none());
        assert!(next(&mut rb).await.is_none());
        drop(b);
    }
}
