use super::{
    Avatar, Call, Caps, Channel, Error, Kind, Link, MAX_CHANNELS, Me, Message, Person, SCOPES,
    State, Status, Token, TokenEndpoint, channel_name, id_string,
    ipc::{self, Conn, Handler, IpcError, OpenError, Owner},
    keyring_kept_login, log,
    oauth::{Form, now, pkce_pair},
    store::Store,
    volume,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};

pub const READY_TIMEOUT: Duration = Duration::from_secs(25);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const SET_USER_TIMEOUT: Duration = Duration::from_secs(5);
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
pub const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(120);
pub const RECONNECT_GRACE: Duration = Duration::from_secs(10);
pub const BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));
pub const REREAD: Duration = Duration::from_secs(60);
const REFRESH_MARGIN: f64 = 300.0;
const INVALID_TOKEN: i64 = 4009;
const RENEW_AGAIN: Duration = Duration::from_secs(3600);
const REJECTED_GRANT: [&str; 3] = ["invalid_grant", "invalid_client", "unauthorized_client"];
const CHANNEL_EVENTS: [&str; 5] = [
    "VOICE_STATE_CREATE",
    "VOICE_STATE_UPDATE",
    "VOICE_STATE_DELETE",
    "SPEAKING_START",
    "SPEAKING_STOP",
];
const UNSUPPORTED: &str = "Discord is not supported on this system.";
const NOT_IN_CALL: &str = "Not connected to a Discord call.";
const SUPERSEDED: &str = "Disconnected before the login finished.";

#[derive(Clone, Debug)]
pub struct Options {
    pub client_id: String,
    pub caps: Caps,
    pub ipc_paths: Option<Vec<PathBuf>>,
    pub ipc_owner: Owner,
    pub reread: Duration,
    pub grace: Duration,
    pub ready_timeout: Duration,
    pub sync_timeout: Duration,
    pub backoff: (Duration, Duration),
}

impl Options {
    pub fn new(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            caps: Caps::ALL,
            ipc_paths: None,
            ipc_owner: Owner::current(),
            reread: REREAD,
            grace: RECONNECT_GRACE,
            ready_timeout: READY_TIMEOUT,
            sync_timeout: REQUEST_TIMEOUT,
            backoff: BACKOFF,
        }
    }
}

#[derive(Clone)]
struct CallInfo {
    id: String,
    kind: Kind,
    channel: Option<String>,
    guild: Option<String>,
}

struct Sync {
    conn: u64,
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

struct Subscription {
    channel: String,
    evt: &'static str,
    confirmed: bool,
}

struct Shared {
    state: State,
    error: Option<String>,
    authorizing: bool,
    background: (State, Option<String>),
    refused: Option<(String, Instant)>,
    user_id: Option<String>,
    conn: Option<Conn>,
    awaiting: Option<(u64, Arc<Notify>)>,
    grace: Option<JoinHandle<()>>,
    sync: Option<Sync>,
    call: Option<CallInfo>,
    people: Vec<Person>,
    cdn: HashMap<String, Option<String>>,
    me: Me,
    me_server: (bool, bool),
    roster_changes: u64,
    channels: Option<(String, HashSet<String>)>,
}

struct Inner {
    options: Options,
    store: Store,
    endpoint: Arc<dyn TokenEndpoint>,
    avatar: Avatar,
    shared: Mutex<Shared>,
    wake: Notify,
    published: watch::Sender<Message>,
    run: Mutex<Option<JoinHandle<()>>>,
    warned_untrusted: AtomicBool,
}

#[derive(Clone)]
pub struct Client(Arc<Inner>);

enum OpenFailure {
    NoClient,
    Refused(String),
}

struct Transient;

enum NoLogin {
    Unreachable,
    Refused(Option<i64>),
}

impl NoLogin {
    fn message(&self) -> String {
        match self {
            Self::Unreachable => "Could not reach discord.com to renew the login.".into(),
            Self::Refused(code) => {
                let code = code.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
                format!(
                    "Discord refused the login (code {code}). If this stays, restart Discord, or \
                     disconnect and connect again."
                )
            }
        }
    }
}

enum Waited {
    Closed,
    Approved,
    StoredLogin,
}

fn grant_rejected(status: u16, body: &Value) -> bool {
    matches!(status, 400 | 401)
        && body
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| REJECTED_GRANT.contains(&error))
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn text(value: Option<&Value>) -> Option<String> {
    if !truthy(value) {
        return None;
    }
    match value? {
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn action_error(error: IpcError, what: &str) -> Error {
    match error {
        IpcError::Rpc(_) => {
            log(format_args!("{what} refused (rpc error)"));
            Error::new("Discord refused the change.")
        }
        IpcError::Timeout => {
            log(format_args!("{what} timed out"));
            Error::new("Discord did not answer.")
        }
        IpcError::Closed => {
            log(format_args!("{what} failed (connection closed)"));
            Error::new("Lost the connection to Discord.")
        }
    }
}

impl Client {
    pub fn new(
        options: Options,
        store: Store,
        endpoint: Arc<dyn TokenEndpoint>,
        avatar: Avatar,
    ) -> Self {
        Self(Arc::new(Inner {
            options,
            store,
            endpoint,
            avatar,
            shared: Mutex::new(Shared {
                state: State::NoClient,
                error: None,
                authorizing: false,
                background: (State::NoClient, None),
                refused: None,
                user_id: None,
                conn: None,
                awaiting: None,
                grace: None,
                sync: None,
                call: None,
                people: Vec::new(),
                cdn: HashMap::new(),
                me: Me::default(),
                me_server: (false, false),
                roster_changes: 0,
                channels: None,
            }),
            wake: Notify::new(),
            published: watch::Sender::new(Message::OFF),
            run: Mutex::new(None),
            warned_untrusted: AtomicBool::new(false),
        }))
    }

    pub fn start(&self) {
        let task = tokio::spawn(self.clone().run());
        if let Some(old) = self.lock_run().replace(task) {
            old.abort();
        }
    }

    pub fn stop(&self) {
        if let Some(task) = self.lock_run().take() {
            task.abort();
        }
        let conn = {
            let mut s = self.lock();
            if let Some(grace) = s.grace.take() {
                grace.abort();
            }
            if let Some(sync) = s.sync.take() {
                sync.task.abort();
            }
            s.awaiting = None;
            s.conn.take()
        };
        if let Some(conn) = conn
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { conn.close().await });
        }
    }

    fn lock_run(&self) -> MutexGuard<'_, Option<JoinHandle<()>>> {
        self.0.run.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.0.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(super) fn connection(&self) -> Option<Conn> {
        self.lock().conn.clone()
    }

    pub fn caps(&self) -> Caps {
        self.0.options.caps
    }

    pub fn keyring(&self) -> bool {
        self.0.store.keyring()
    }

    pub fn subscribe(&self) -> watch::Receiver<Message> {
        self.0.published.subscribe()
    }

    pub fn status(&self) -> Status {
        let s = self.lock();
        Status {
            state: s.state,
            in_call: s.call.is_some() && s.state == State::Connected,
            error: s.error.clone(),
        }
    }

    fn message(s: &Shared) -> Message {
        let status = match s.state {
            State::Connected => Link::Connected,
            State::Reconnecting => Link::Reconnecting,
            _ => Link::Off,
        };
        let call = match (&s.call, status) {
            (Some(call), Link::Connected) => Some(Call {
                kind: call.kind,
                channel: if call.kind == Kind::Server {
                    call.channel.clone()
                } else {
                    None
                },
                participants: s.people.clone(),
                me: s.me,
            }),
            _ => None,
        };
        Message { status, call }
    }

    fn emit(&self, s: &Shared) {
        let message = Self::message(s);
        self.0.published.send_if_modified(|current| {
            if *current == message {
                return false;
            }
            *current = message;
            true
        });
    }

    fn set_state(&self, s: &mut Shared, state: State, error: Option<String>, force: bool) {
        if s.authorizing && !force {
            s.background = (state, error);
            return;
        }
        let old = s.state;
        s.state = state;
        s.error = if state == State::Error { error } else { None };
        if old != state {
            log(format_args!("state {} -> {}", old.as_str(), state.as_str()));
        }
        self.emit(s);
    }

    fn current_state(s: &Shared) -> State {
        if s.authorizing {
            s.background.0
        } else {
            s.state
        }
    }

    fn idle_state(&self) -> State {
        if self.0.store.logged_in() {
            State::NoClient
        } else {
            State::NeedsAuth
        }
    }

    fn on_unreachable(&self) {
        let mut s = self.lock();
        if Self::current_state(&s) == State::Reconnecting && s.grace.is_some() {
            return;
        }
        let state = self.idle_state();
        self.set_state(&mut s, state, None, false);
    }

    fn on_lost(&self, s: &mut Shared) {
        let current = Self::current_state(s);
        let had_call = s.call.is_some();
        self.clear_call(s);
        if current == State::Connected && had_call && !self.0.options.grace.is_zero() {
            self.set_state(s, State::Reconnecting, None, false);
            Self::cancel_grace(s);
            let client = self.clone();
            s.grace = Some(tokio::spawn(async move {
                tokio::time::sleep(client.0.options.grace).await;
                let mut s = client.lock();
                s.grace = None;
                if Self::current_state(&s) == State::Reconnecting {
                    let state = client.idle_state();
                    client.set_state(&mut s, state, None, false);
                }
            }));
        } else if matches!(
            current,
            State::Connected | State::NeedsAuth | State::Authorizing
        ) {
            let state = self.idle_state();
            self.set_state(s, state, None, false);
        }
    }

    fn cancel_grace(s: &mut Shared) {
        if let Some(grace) = s.grace.take() {
            grace.abort();
        }
    }

    fn clear_call(&self, s: &mut Shared) {
        if s.call.is_none() && s.people.is_empty() {
            return;
        }
        s.call = None;
        s.people.clear();
        s.cdn.clear();
        s.channels = None;
        s.me = Me::default();
        self.emit(s);
    }

    async fn sleep_or_wake(&self, delay: Duration) {
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = self.0.wake.notified() => {}
        }
    }

    async fn run(self) {
        if !ipc::supported() {
            {
                let mut s = self.lock();
                self.set_state(&mut s, State::Error, Some(UNSUPPORTED.into()), false);
            }
            std::future::pending::<()>().await;
        }
        self.0.store.get().await;
        let (low, high) = self.0.options.backoff;
        let mut delay = low;
        loop {
            match self.open().await {
                Err(OpenFailure::NoClient) => self.on_unreachable(),
                Err(OpenFailure::Refused(message)) => {
                    let mut s = self.lock();
                    self.set_state(&mut s, State::Error, Some(message), false);
                }
                Ok(conn) => {
                    self.lock().conn = Some(conn.clone());
                    self.start_sync(&conn);
                    let authed = match self.session(&conn).await {
                        Ok(authed) => authed,
                        Err(e) => {
                            log(format_args!("connection lost ({})", e.kind()));
                            false
                        }
                    };
                    self.drop_conn(&conn).await;
                    if authed {
                        delay = low;
                    }
                }
            }
            self.sleep_or_wake(delay).await;
            delay = (delay * 2).min(high);
        }
    }

    fn handler(&self) -> Handler {
        let weak = Arc::downgrade(&self.0);
        Arc::new(move |conn, evt, data| {
            if let Some(inner) = weak.upgrade() {
                Client(inner).on_event(conn, evt, data);
            }
        })
    }

    async fn open(&self) -> Result<Conn, OpenFailure> {
        if !ipc::supported() {
            return Err(OpenFailure::NoClient);
        }
        let paths = self
            .0
            .options
            .ipc_paths
            .clone()
            .unwrap_or_else(ipc::default_paths);
        for path in paths {
            match Conn::open(
                &path,
                self.0.options.ipc_owner,
                &self.0.options.client_id,
                self.0.options.ready_timeout,
                self.handler(),
            )
            .await
            {
                Ok(conn) => return Ok(conn),
                Err(OpenError::Unavailable) => continue,
                Err(OpenError::Untrusted) => {
                    if !self.0.warned_untrusted.swap(true, Ordering::Relaxed) {
                        log("ignoring a Discord socket owned by another account");
                    }
                    continue;
                }
                Err(OpenError::Handshake(kind)) => {
                    log(format_args!("handshake failed ({kind})"));
                    continue;
                }
                Err(OpenError::Refused(code)) => {
                    let code = code.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
                    return Err(OpenFailure::Refused(format!(
                        "Discord refused the connection (code {code}); check the client ID."
                    )));
                }
            }
        }
        Err(OpenFailure::NoClient)
    }

    fn start_sync(&self, conn: &Conn) {
        let wake = Arc::new(Notify::new());
        let client = self.clone();
        let target = conn.clone();
        let signal = wake.clone();
        let (low, high) = self.0.options.backoff;
        let task = tokio::spawn(async move {
            let mut subscriptions = Vec::new();
            loop {
                signal.notified().await;
                let mut delay = low;
                while let Err(e) = client.sync_channel(&target, &mut subscriptions).await {
                    if delay == low {
                        log(format_args!("channel sync failed ({}); retrying", e.kind()));
                    }
                    if e == IpcError::Closed {
                        return;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = signal.notified() => {}
                    }
                    delay = (delay * 2).min(high);
                }
            }
        });
        let old = self.lock().sync.replace(Sync {
            conn: conn.id(),
            wake,
            task,
        });
        if let Some(old) = old {
            old.task.abort();
        }
    }

    fn request_sync(&self, conn: u64) {
        if let Some(sync) = self.lock().sync.as_ref()
            && sync.conn == conn
        {
            sync.wake.notify_one();
        }
    }

    async fn drop_conn(&self, conn: &Conn) {
        {
            let mut s = self.lock();
            if s.sync.as_ref().is_some_and(|sync| sync.conn == conn.id())
                && let Some(sync) = s.sync.take()
            {
                sync.task.abort();
            }
        }
        conn.close().await;
        let mut s = self.lock();
        if s.conn.as_ref().is_some_and(|c| c.id() == conn.id()) {
            s.conn = None;
            s.awaiting = None;
            self.on_lost(&mut s);
        }
    }

    async fn authenticate(&self, conn: &Conn, access: &str) -> Result<Option<String>, IpcError> {
        let data = conn
            .request(
                "AUTHENTICATE",
                json!({"access_token": access}),
                None,
                REQUEST_TIMEOUT,
            )
            .await?;
        Ok(id_string(data.pointer("/user/id")))
    }

    fn just_renewed(&self, access: &str) -> bool {
        self.lock()
            .refused
            .as_ref()
            .is_some_and(|(refused, at)| refused == access && at.elapsed() < RENEW_AGAIN)
    }

    async fn stored_login(&self, conn: &Conn) -> Result<Result<bool, NoLogin>, IpcError> {
        let (mut epoch, before) = self.0.store.login();
        let Ok(token) = self.usable_token(false).await else {
            return Ok(Err(NoLogin::Unreachable));
        };
        let Some(token) = token else {
            return Ok(Ok(false));
        };
        let renewed = before.is_some_and(|before| before.access_token != token.access_token)
            || self.just_renewed(&token.access_token);
        let token = if renewed {
            Some(token)
        } else {
            match self.authenticate(conn, &token.access_token).await {
                Ok(user) => {
                    self.lock().user_id = user;
                    return Ok(Ok(true));
                }
                Err(IpcError::Rpc(_)) => log("stored login rejected"),
                Err(e) => return Err(e),
            }
            epoch = self.0.store.login().0;
            let Ok(token) = self.usable_token(true).await else {
                return Ok(Err(NoLogin::Unreachable));
            };
            token
        };
        let Some(token) = token else {
            return Ok(Ok(false));
        };
        match self.authenticate(conn, &token.access_token).await {
            Ok(user) => {
                let mut s = self.lock();
                s.user_id = user;
                s.refused = None;
                Ok(Ok(true))
            }
            Err(IpcError::Rpc(Some(INVALID_TOKEN))) => {
                self.reject_login(epoch).await;
                Ok(Ok(false))
            }
            Err(IpcError::Rpc(code)) => {
                let mut s = self.lock();
                if s.refused
                    .as_ref()
                    .is_none_or(|(refused, _)| *refused != token.access_token)
                {
                    log("Discord refused a login that was just renewed");
                    s.refused = Some((token.access_token, Instant::now()));
                }
                Ok(Err(NoLogin::Refused(code)))
            }
            Err(e) => Err(e),
        }
    }

    async fn wait_for_login(&self, conn: &Conn) -> Waited {
        let approved = Arc::new(Notify::new());
        {
            let mut s = self.lock();
            Self::cancel_grace(&mut s);
            self.clear_call(&mut s);
            self.set_state(&mut s, State::NeedsAuth, None, false);
            s.awaiting = Some((conn.id(), approved.clone()));
        }
        let waited = loop {
            tokio::select! {
                _ = conn.closed() => break Waited::Closed,
                _ = approved.notified() => break Waited::Approved,
                _ = tokio::time::sleep(self.0.options.reread) => {}
            }
            let authorizing = self.lock().authorizing;
            if authorizing || self.0.store.get().await.is_none() {
                continue;
            }
            let mut s = self.lock();
            if !s.authorizing {
                s.awaiting = None;
                return Waited::StoredLogin;
            }
        };
        let mut s = self.lock();
        if s.awaiting.as_ref().is_some_and(|(id, _)| *id == conn.id()) {
            s.awaiting = None;
        }
        waited
    }

    async fn session(&self, conn: &Conn) -> Result<bool, IpcError> {
        self.0.store.get().await;
        loop {
            match self.stored_login(conn).await? {
                Ok(true) => break,
                Ok(false) => {}
                Err(reason) => {
                    let mut s = self.lock();
                    self.set_state(&mut s, State::Error, Some(reason.message()), false);
                    return Ok(false);
                }
            }
            match self.wait_for_login(conn).await {
                Waited::Closed => return Ok(false),
                Waited::Approved => break,
                Waited::StoredLogin => {}
            }
        }
        {
            let mut s = self.lock();
            if conn.is_closed() || !self.0.store.logged_in() {
                return Ok(false);
            }
            Self::cancel_grace(&mut s);
            self.set_state(&mut s, State::Connected, None, false);
        }
        conn.request(
            "SUBSCRIBE",
            json!({}),
            Some("VOICE_CHANNEL_SELECT"),
            REQUEST_TIMEOUT,
        )
        .await?;
        self.request_sync(conn.id());
        conn.closed().await;
        Ok(true)
    }

    async fn reject_login(&self, epoch: u64) {
        if let Err(e) = self.0.store.reject(epoch).await {
            log(format_args!("deleting the login failed ({e})"));
        }
    }

    async fn usable_token(&self, force: bool) -> Result<Option<Token>, Transient> {
        let (epoch, Some(token)) = self.0.store.login() else {
            return Ok(None);
        };
        if !force && token.expires_at - now() > REFRESH_MARGIN {
            return Ok(Some(token));
        }
        let Some(refresh) = token.refresh_token.clone().filter(|r| !r.is_empty()) else {
            self.reject_login(epoch).await;
            return Ok(None);
        };
        let form: Form = vec![
            ("grant_type", "refresh_token".into()),
            ("client_id", self.0.options.client_id.clone()),
            ("refresh_token", refresh.clone()),
        ];
        let (status, body) = match self.0.endpoint.post(form).await {
            Ok(answer) => answer,
            Err(kind) => {
                log(format_args!("token refresh failed ({kind})"));
                return Err(Transient);
            }
        };
        let fresh = (status == 200)
            .then(|| Token::from_response(&body, Some(&refresh)))
            .flatten();
        let Some(fresh) = fresh else {
            log(format_args!("token refresh failed (HTTP {status})"));
            if !grant_rejected(status, &body) {
                return Err(Transient);
            }
            self.reject_login(epoch).await;
            return Ok(self.0.store.login().1);
        };
        if self.0.store.renew(epoch, &fresh).await {
            log("token refreshed");
        } else {
            log("token refresh discarded; the login changed meanwhile");
        }
        Ok(self.0.store.login().1)
    }

    async fn exchange(&self, form: Form) -> Result<Token, Error> {
        let (status, body) = self.0.endpoint.post(form).await.map_err(|kind| {
            log(format_args!("token exchange failed ({kind})"));
            Error::new("Could not reach discord.com.")
        })?;
        (status == 200)
            .then(|| Token::from_response(&body, None))
            .flatten()
            .ok_or_else(|| {
                log(format_args!("token exchange failed (HTTP {status})"));
                Error(format!("Discord refused the login (HTTP {status})."))
            })
    }

    pub async fn authorize(&self, limit: Duration) -> Result<(), Error> {
        self.authorize_unless(limit, std::future::pending()).await
    }

    pub async fn authorize_unless(
        &self,
        limit: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> Result<(), Error> {
        if !ipc::supported() {
            return Err(Error::new(UNSUPPORTED));
        }
        let (epoch, _) = self.0.store.login();
        let existing = {
            let mut s = self.lock();
            if s.authorizing {
                return Err(Error::new("Authorization is already in progress."));
            }
            s.background = (s.state, s.error.clone());
            s.authorizing = true;
            self.set_state(&mut s, State::Authorizing, None, true);
            s.conn.clone().filter(|c| !c.is_closed())
        };
        let mut own = None;
        let result = tokio::select! {
            biased;
            () = cancelled => Err(Error::new(SUPERSEDED)),
            result = self.authorize_on(existing, &mut own, epoch, limit) => result,
        };
        if let Some(own) = own {
            own.close().await;
        }
        let mut s = self.lock();
        s.authorizing = false;
        let result = result.and_then(|authorized| {
            if self.0.store.logged_in() {
                Ok(authorized)
            } else {
                Err(Error::new(SUPERSEDED))
            }
        });
        match result {
            Ok(Some((awaiting, user))) => {
                log("authorized");
                s.user_id = user;
                awaiting.notify_one();
                self.set_state(&mut s, State::Connected, None, true);
                Ok(())
            }
            Ok(None) => {
                log("authorized");
                let (mut state, mut error) = s.background.clone();
                if matches!(state, State::NeedsAuth | State::Authorizing | State::Error) {
                    (state, error) = (State::NoClient, None);
                }
                self.set_state(&mut s, state, error, true);
                drop(s);
                self.0.wake.notify_one();
                Ok(())
            }
            Err(e) => {
                log("authorize failed");
                let (mut state, error) = s.background.clone();
                if state == State::Authorizing {
                    state = State::NeedsAuth;
                }
                self.set_state(&mut s, state, error, true);
                Err(e)
            }
        }
    }

    async fn authorize_on(
        &self,
        existing: Option<Conn>,
        own: &mut Option<Conn>,
        epoch: u64,
        limit: Duration,
    ) -> Result<Option<(Arc<Notify>, Option<String>)>, Error> {
        let conn = match existing {
            Some(conn) => conn,
            None => {
                let conn = match self.open().await {
                    Ok(conn) => conn,
                    Err(OpenFailure::NoClient) => {
                        return Err(Error::new("Discord is not running."));
                    }
                    Err(OpenFailure::Refused(message)) => return Err(Error(message)),
                };
                *own = Some(conn.clone());
                conn
            }
        };
        let (verifier, challenge) = pkce_pair();
        let args = json!({
            "client_id": self.0.options.client_id,
            "scopes": SCOPES,
            "code_challenge": challenge,
            "code_challenge_method": "S256",
        });
        let data = conn
            .request("AUTHORIZE", args, None, limit)
            .await
            .map_err(|e| match e {
                IpcError::Timeout => Error::new("Timed out waiting for approval in Discord."),
                IpcError::Rpc(_) => {
                    Error::new("Authorization was cancelled or rejected in Discord.")
                }
                IpcError::Closed => Error::new("Lost the connection to Discord."),
            })?;
        let code = data
            .get("code")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .ok_or_else(|| Error::new("Discord did not return an authorization code."))?;
        let token = self
            .exchange(vec![
                ("grant_type", "authorization_code".into()),
                ("client_id", self.0.options.client_id.clone()),
                ("code", code.to_owned()),
                ("code_verifier", verifier),
            ])
            .await?;
        let awaiting = {
            let s = self.lock();
            s.awaiting
                .as_ref()
                .filter(|(id, _)| *id == conn.id())
                .map(|(_, notify)| notify.clone())
        };
        let mut user = None;
        if own.is_some() || awaiting.is_some() {
            user = self
                .authenticate(&conn, &token.access_token)
                .await
                .map_err(|e| match e {
                    IpcError::Rpc(_) => Error::new("Discord rejected the new login."),
                    _ => Error::new("Lost the connection to Discord."),
                })?;
        }
        if !self.0.store.log_in(epoch, &token).await {
            return Err(Error::new(SUPERSEDED));
        }
        Ok(awaiting.map(|notify| (notify, user)))
    }

    pub async fn forget(&self, deadline: Instant) -> Result<(), Error> {
        let stored = self.0.store.delete_by(deadline).await;
        let conn = {
            let mut s = self.lock();
            s.user_id = None;
            Self::cancel_grace(&mut s);
            self.clear_call(&mut s);
            self.set_state(&mut s, State::NeedsAuth, None, true);
            s.conn.clone()
        };
        if let Some(conn) = conn {
            conn.close().await;
        }
        self.0.wake.notify_one();
        log("login forgotten");
        stored.map_err(keyring_kept_login)
    }

    fn call_conn(s: &Shared) -> Result<Conn, Error> {
        match &s.conn {
            Some(conn) if !conn.is_closed() && s.state == State::Connected && s.call.is_some() => {
                Ok(conn.clone())
            }
            _ => Err(Error::new(NOT_IN_CALL)),
        }
    }

    pub async fn set_user(
        &self,
        id: &str,
        new_volume: Option<u8>,
        mute: Option<bool>,
        limit: Duration,
    ) -> Result<(), Error> {
        let (conn, args, before, applied) = {
            let mut s = self.lock();
            let conn = Self::call_conn(&s)?;
            let user_id = s.user_id.clone();
            let Some(person) = s.people.iter_mut().find(|p| p.id == id) else {
                return Err(Error::new("That person is not in the call."));
            };
            if person.is_self || user_id.as_deref() == Some(id) {
                return Err(Error::new("You can't change your own volume."));
            }
            let mut args = Map::new();
            args.insert("user_id".into(), json!(id));
            let before = (person.volume, person.local_mute);
            if let Some(v) = new_volume {
                let v = v.min(200);
                args.insert("volume".into(), json!(v));
                person.volume = v;
            }
            if let Some(m) = mute {
                args.insert("mute".into(), json!(m));
                person.local_mute = m;
            }
            if args.len() == 1 {
                return Ok(());
            }
            let applied = (person.volume, person.local_mute);
            self.emit(&s);
            (conn, Value::Object(args), before, applied)
        };
        let answer = conn
            .request("SET_USER_VOICE_SETTINGS", args, None, limit)
            .await;
        let mut s = self.lock();
        match answer {
            Err(e) => {
                if let Some(p) = s.people.iter_mut().find(|p| p.id == id)
                    && (p.volume, p.local_mute) == applied
                {
                    (p.volume, p.local_mute) = before;
                    self.emit(&s);
                }
                drop(s);
                Err(action_error(e, "volume change"))
            }
            Ok(data) => {
                if let Some(p) = s.people.iter_mut().find(|p| p.id == id && !p.is_self) {
                    if data.get("volume").is_some() {
                        p.volume = volume(data.get("volume"), p.volume);
                    }
                    if let Some(m) = data.get("mute").and_then(Value::as_bool) {
                        p.local_mute = m;
                    }
                    self.emit(&s);
                }
                Ok(())
            }
        }
    }

    fn apply_me(s: &mut Shared, mute: Option<bool>, deaf: Option<bool>) {
        if let Some(m) = mute {
            s.me.mute = m;
        }
        if let Some(d) = deaf {
            s.me.deaf = d;
        }
        let (server_mute, server_deaf) = s.me_server;
        let me = s.me;
        for p in s.people.iter_mut().filter(|p| p.is_self) {
            p.muted = server_mute || me.mute;
            p.deafened = server_deaf || me.deaf;
        }
    }

    pub async fn self_voice(
        &self,
        mute: Option<bool>,
        deaf: Option<bool>,
        limit: Duration,
    ) -> Result<(), Error> {
        let (conn, before) = {
            let mut s = self.lock();
            let conn = Self::call_conn(&s)?;
            if mute.is_none() && deaf.is_none() {
                return Ok(());
            }
            let before = s.me;
            Self::apply_me(&mut s, mute, deaf);
            self.emit(&s);
            (conn, before)
        };
        let mut args = Map::new();
        if let Some(m) = mute {
            args.insert("mute".into(), json!(m));
        }
        if let Some(d) = deaf {
            args.insert("deaf".into(), json!(d));
        }
        let answer = conn
            .request("SET_VOICE_SETTINGS", Value::Object(args), None, limit)
            .await;
        let mut s = self.lock();
        match answer {
            Err(e) => {
                if mute.is_none_or(|m| s.me.mute == m) && deaf.is_none_or(|d| s.me.deaf == d) {
                    Self::apply_me(&mut s, Some(before.mute), Some(before.deaf));
                    self.emit(&s);
                }
                drop(s);
                Err(action_error(e, "voice settings change"))
            }
            Ok(data) => {
                let mute = data.get("mute").and_then(Value::as_bool);
                let deaf = data.get("deaf").and_then(Value::as_bool);
                Self::apply_me(&mut s, mute, deaf);
                self.emit(&s);
                Ok(())
            }
        }
    }

    pub async fn leave(&self, limit: Duration) -> Result<(), Error> {
        let conn = Self::call_conn(&self.lock())?;
        conn.request(
            "SELECT_VOICE_CHANNEL",
            json!({"channel_id": null}),
            None,
            limit,
        )
        .await
        .map_err(|e| action_error(e, "leave"))?;
        log("left the call");
        self.request_sync(conn.id());
        Ok(())
    }

    pub async fn voice_channels(&self, limit: Duration) -> Result<Vec<Channel>, Error> {
        let (conn, call) = {
            let s = self.lock();
            let conn = Self::call_conn(&s)?;
            (conn, s.call.clone())
        };
        let Some(call) = call else {
            return Err(Error::new(NOT_IN_CALL));
        };
        let guild = match (&call.kind, &call.guild) {
            (Kind::Server, Some(guild)) => guild.clone(),
            _ => return Err(Error::new("Only server voice calls can move.")),
        };
        let data = conn
            .request("GET_CHANNELS", json!({"guild_id": guild}), None, limit)
            .await
            .map_err(|e| action_error(e, "channel list"))?;
        let mut out: Vec<Channel> = Vec::new();
        for channel in data
            .get("channels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if channel.get("type").and_then(Value::as_i64) != Some(2) {
                continue;
            }
            let Some(id) = id_string(channel.get("id")) else {
                continue;
            };
            if id == call.id || out.iter().any(|c| c.id == id) {
                continue;
            }
            out.push(Channel {
                id,
                name: channel_name(channel.get("name")),
            });
            if out.len() >= MAX_CHANNELS {
                break;
            }
        }
        let mut s = self.lock();
        if s.call.as_ref().is_some_and(|c| c.id == call.id) {
            s.channels = Some((call.id, out.iter().map(|c| c.id.clone()).collect()));
        }
        Ok(out)
    }

    pub async fn move_to(&self, channel_id: &str, limit: Duration) -> Result<(), Error> {
        let conn = {
            let s = self.lock();
            let conn = Self::call_conn(&s)?;
            let allowed = match (&s.call, &s.channels) {
                (Some(call), Some((known_call, ids))) => {
                    call.kind == Kind::Server && *known_call == call.id && ids.contains(channel_id)
                }
                _ => false,
            };
            if !allowed {
                return Err(Error::new("That channel is not available."));
            }
            conn
        };
        conn.request(
            "SELECT_VOICE_CHANNEL",
            json!({"channel_id": channel_id, "force": true}),
            None,
            limit,
        )
        .await
        .map_err(|e| action_error(e, "move"))?;
        log("moved to another channel");
        self.request_sync(conn.id());
        Ok(())
    }

    fn on_event(&self, conn: u64, evt: &str, data: Value) {
        if evt == "VOICE_CHANNEL_SELECT" {
            self.request_sync(conn);
            return;
        }
        let mut s = self.lock();
        if s.conn.as_ref().map(Conn::id) != Some(conn) {
            return;
        }
        let Some(call_id) = s.call.as_ref().map(|c| c.id.clone()) else {
            return;
        };
        if !data.is_object() {
            return;
        }
        if let Some(channel) = data.get("channel_id").filter(|v| !v.is_null())
            && id_string(Some(channel)).as_deref() != Some(&call_id)
        {
            return;
        }
        if evt.starts_with("VOICE_STATE_") {
            s.roster_changes += 1;
        }
        let changed = match evt {
            "VOICE_STATE_CREATE" | "VOICE_STATE_UPDATE" => self.upsert(&mut s, &data).is_some(),
            "VOICE_STATE_DELETE" => {
                let id = id_string(data.pointer("/user/id"));
                let before = s.people.len();
                s.people.retain(|p| Some(&p.id) != id.as_ref());
                s.people.len() != before
            }
            "SPEAKING_START" | "SPEAKING_STOP" => {
                let id = id_string(data.get("user_id"));
                match s.people.iter_mut().find(|p| Some(&p.id) == id.as_ref()) {
                    Some(p) => {
                        p.speaking = evt == "SPEAKING_START";
                        true
                    }
                    None => false,
                }
            }
            _ => false,
        };
        if changed {
            self.emit(&s);
        }
    }

    fn upsert(&self, s: &mut Shared, vs: &Value) -> Option<String> {
        let user = vs.get("user").filter(|u| u.is_object())?;
        let id = id_string(user.get("id"))?;
        let empty = Value::Object(Map::new());
        let state = vs
            .get("voice_state")
            .filter(|v| v.is_object())
            .unwrap_or(&empty);
        let name = text(vs.get("nick"))
            .or_else(|| text(user.get("global_name")))
            .or_else(|| text(user.get("username")))
            .unwrap_or_else(|| "?".into());
        let old = s.people.iter().position(|p| p.id == id);
        let cdn = text(user.get("avatar"))
            .map(|hash| format!("https://cdn.discordapp.com/avatars/{id}/{hash}.png?size=128"));
        let avatar_url = match &cdn {
            None => None,
            Some(url) => match old {
                Some(i) if s.cdn.get(&id) == Some(&cdn) => s.people[i].avatar_url.clone(),
                _ => (self.0.avatar)(url),
            },
        };
        let is_self = s.user_id.as_deref() == Some(id.as_str());
        let (person_volume, local_mute) = if is_self {
            s.me = Me {
                mute: truthy(state.get("self_mute")),
                deaf: truthy(state.get("self_deaf")),
            };
            s.me_server = (truthy(state.get("mute")), truthy(state.get("deaf")));
            (100, false)
        } else {
            let previous = old.map(|i| (s.people[i].volume, s.people[i].local_mute));
            let v = volume(vs.get("volume"), previous.map_or(100, |p| p.0));
            let local = match vs.get("mute") {
                None | Some(Value::Null) => previous.is_some_and(|p| p.1),
                other => truthy(other),
            };
            (v, local)
        };
        let person = Person {
            id: id.clone(),
            name,
            avatar_url,
            is_self,
            muted: truthy(state.get("mute")) || truthy(state.get("self_mute")),
            deafened: truthy(state.get("deaf")) || truthy(state.get("self_deaf")),
            speaking: old.is_some_and(|i| s.people[i].speaking),
            volume: person_volume,
            local_mute,
        };
        match old {
            Some(i) => s.people[i] = person,
            None => s.people.push(person),
        }
        s.cdn.insert(id.clone(), cdn);
        Some(id)
    }

    async fn unsubscribe(&self, conn: &Conn, channel: &str, evt: &str) -> Result<(), IpcError> {
        match conn
            .request(
                "UNSUBSCRIBE",
                json!({"channel_id": channel}),
                Some(evt),
                self.0.options.sync_timeout,
            )
            .await
        {
            Ok(_) | Err(IpcError::Rpc(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn unsubscribe_others(
        &self,
        conn: &Conn,
        subscriptions: &mut Vec<Subscription>,
        channel: Option<&str>,
    ) -> Result<(), IpcError> {
        let mut index = 0;
        while let Some(old) = subscriptions.get_mut(index) {
            if Some(old.channel.as_str()) == channel {
                index += 1;
                continue;
            }
            old.confirmed = false;
            match self.unsubscribe(conn, &old.channel, old.evt).await {
                Ok(()) => {
                    subscriptions.remove(index);
                }
                Err(IpcError::Closed) => return Err(IpcError::Closed),
                Err(_) => index += 1,
            }
        }
        Ok(())
    }

    async fn subscribe_missing(
        &self,
        conn: &Conn,
        subscriptions: &mut Vec<Subscription>,
        channel: &str,
    ) -> Result<bool, IpcError> {
        let mut added = false;
        for evt in CHANNEL_EVENTS {
            let known = subscriptions
                .iter()
                .position(|s| s.channel == channel && s.evt == evt);
            if let Some(index) = known {
                if subscriptions[index].confirmed {
                    continue;
                }
                self.unsubscribe(conn, channel, evt).await?;
                subscriptions.remove(index);
            }
            let answer = conn
                .request(
                    "SUBSCRIBE",
                    json!({"channel_id": channel}),
                    Some(evt),
                    self.0.options.sync_timeout,
                )
                .await;
            if !matches!(answer, Err(IpcError::Rpc(_))) {
                subscriptions.push(Subscription {
                    channel: channel.to_owned(),
                    evt,
                    confirmed: answer.is_ok(),
                });
            }
            answer?;
            added = true;
        }
        Ok(added)
    }

    async fn sync_channel(
        &self,
        conn: &Conn,
        subscriptions: &mut Vec<Subscription>,
    ) -> Result<(), IpcError> {
        loop {
            let roster_changes = self.lock().roster_changes;
            let data = conn
                .request(
                    "GET_SELECTED_VOICE_CHANNEL",
                    json!({}),
                    None,
                    self.0.options.sync_timeout,
                )
                .await?;
            let kind = data
                .get("id")
                .filter(|v| !v.is_null())
                .and_then(|_| Kind::from_channel_type(data.get("type").unwrap_or(&Value::Null)));
            let channel_id = kind.and(id_string(data.get("id")));
            self.unsubscribe_others(conn, subscriptions, channel_id.as_deref())
                .await?;
            let (Some(kind), Some(channel_id)) = (kind, channel_id) else {
                let mut s = self.lock();
                if s.conn.as_ref().map(Conn::id) == Some(conn.id()) {
                    self.clear_call(&mut s);
                }
                return Ok(());
            };
            let overtaken = {
                let mut s = self.lock();
                if s.conn.as_ref().map(Conn::id) != Some(conn.id()) {
                    return Ok(());
                }
                self.show_call(&mut s, kind, &channel_id, &data);
                s.roster_changes != roster_changes
            };
            let subscribed = self
                .subscribe_missing(conn, subscriptions, &channel_id)
                .await?;
            if !subscribed && !overtaken {
                return Ok(());
            }
        }
    }

    fn show_call(&self, s: &mut Shared, kind: Kind, channel_id: &str, data: &Value) {
        if s.call.as_ref().is_none_or(|c| c.id != channel_id) {
            s.call = None;
            s.people.clear();
            s.cdn.clear();
            s.channels = None;
        }
        let mut seen = HashSet::new();
        for vs in data
            .get("voice_states")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = self.upsert(s, vs) {
                seen.insert(id);
            }
        }
        s.people.retain(|p| seen.contains(&p.id));
        let server = kind == Kind::Server;
        s.call = Some(CallInfo {
            id: channel_id.to_owned(),
            kind,
            channel: if server { text(data.get("name")) } else { None },
            guild: if server {
                id_string(data.get("guild_id"))
            } else {
                None
            },
        });
        self.emit(s);
    }
}
