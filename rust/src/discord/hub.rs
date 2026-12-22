use super::{
    Avatar, Client, Error, HttpEndpoint, Kind, Link, MAX_CHANNEL_NAME, MAX_CHANNELS, MAX_ID_LEN,
    Message, Mock, NOT_CONFIGURED, Options, Status, Store, StoreError, TOKEN_URL, Voice,
    keyring_kept_login, log, user_agent,
};
use crate::config;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout_at,
};

pub const BATCH: Duration = Duration::from_millis(50);
pub const FORGET_LIMIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    Off,
    Demo,
    Client(String),
}

impl Want {
    pub fn from_settings(discord: &config::Discord) -> Self {
        if discord.demo {
            Self::Demo
        } else if discord.enabled && !discord.client_id.is_empty() {
            Self::Client(discord.client_id.clone())
        } else {
            Self::Off
        }
    }
}

pub type Factory = Arc<dyn Fn(&Want, &Stores, Avatar) -> Option<Voice> + Send + Sync>;

pub struct Stores {
    make: Box<dyn Fn(&str) -> Store + Send + Sync>,
    open: Mutex<HashMap<String, Store>>,
}

impl Stores {
    pub fn new(make: impl Fn(&str) -> Store + Send + Sync + 'static) -> Self {
        Self {
            make: Box::new(make),
            open: Mutex::default(),
        }
    }

    pub fn open(&self, client_id: &str) -> Store {
        lock(&self.open)
            .entry(client_id.to_owned())
            .or_insert_with(|| (self.make)(client_id))
            .clone()
    }
}

#[derive(Clone)]
pub struct Reply {
    pub id: u64,
    pub tx: mpsc::Sender<Value>,
}

impl Reply {
    fn send(&self, value: Value) {
        let _ = self.tx.try_send(value);
    }

    fn toast(&self, text: &str) {
        self.send(json!({"type": "toast", "text": text}));
    }
}

struct Running {
    want: Want,
    voice: Arc<Voice>,
    generation: u64,
    forward: JoinHandle<()>,
}

#[derive(Default)]
struct Current {
    running: Option<Running>,
    generation: u64,
    client_id: Option<String>,
    abandoned: BTreeSet<String>,
}

impl Current {
    fn use_client_id(&mut self, id: &str) -> bool {
        if id.is_empty() || self.client_id.as_deref() == Some(id) {
            return false;
        }
        self.abandoned.remove(id);
        let previous = self.client_id.replace(id.to_owned());
        previous.is_some_and(|old| self.abandoned.insert(old))
    }
}

type Change = (Option<u8>, Option<bool>, Vec<Reply>);

#[derive(Default)]
struct Users {
    pending: HashMap<String, Change>,
    busy: HashSet<String>,
}

struct Inner {
    factory: Factory,
    stores: Stores,
    avatar: Avatar,
    forced_demo: bool,
    current: Mutex<Current>,
    published: watch::Sender<Value>,
    auth: tokio::sync::Mutex<()>,
    forgets: watch::Sender<u64>,
    actions: tokio::sync::Mutex<()>,
    users: Mutex<Users>,
}

#[derive(Clone)]
pub struct Hub(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn off() -> Value {
    Message::OFF.to_value(super::Caps::NONE)
}

pub fn default_factory() -> Factory {
    Arc::new(|want, stores, avatar| match want {
        Want::Off => None,
        Want::Demo => Some(Voice::Mock(Mock::default())),
        Want::Client(id) => {
            let endpoint = HttpEndpoint::new(TOKEN_URL, user_agent(env!("CARGO_PKG_VERSION")));
            Some(Voice::Real(Client::new(
                Options::new(id.clone()),
                stores.open(id),
                Arc::new(endpoint),
                avatar,
            )))
        }
    })
}

impl Hub {
    pub fn new(factory: Factory, stores: Stores, avatar: Avatar, forced_demo: bool) -> Self {
        Self(Arc::new(Inner {
            factory,
            stores,
            avatar,
            forced_demo,
            current: Mutex::default(),
            published: watch::Sender::new(off()),
            auth: tokio::sync::Mutex::new(()),
            forgets: watch::Sender::new(0),
            actions: tokio::sync::Mutex::new(()),
            users: Mutex::default(),
        }))
    }

    pub fn with_default_factory(avatar: Avatar, forced_demo: bool) -> Self {
        Self::new(
            default_factory(),
            Stores::new(Store::platform),
            avatar,
            forced_demo,
        )
    }

    pub fn subscribe(&self) -> watch::Receiver<Value> {
        self.0.published.subscribe()
    }

    pub fn message(&self) -> Value {
        self.0.published.borrow().clone()
    }

    fn voice(&self) -> Option<Arc<Voice>> {
        lock(&self.0.current)
            .running
            .as_ref()
            .map(|r| r.voice.clone())
    }

    fn publish(&self, value: Value) {
        self.0.published.send_if_modified(|current| {
            if *current == value {
                return false;
            }
            *current = value;
            true
        });
    }

    pub fn apply(&self, settings: &config::Discord) {
        let want = if self.0.forced_demo {
            Want::Demo
        } else {
            Want::from_settings(settings)
        };
        let mut current = lock(&self.0.current);
        if !self.0.forced_demo && current.use_client_id(&settings.client_id) {
            let hub = self.clone();
            tokio::spawn(async move {
                let disconnected = hub.disconnected();
                let _serial = hub.0.auth.lock().await;
                tokio::select! {
                    biased;
                    () = disconnected => {}
                    result = hub.forget_abandoned(Instant::now() + FORGET_LIMIT) => {
                        if let Err(e) = result {
                            log(format_args!("removing the previous login failed ({e})"));
                        }
                    }
                }
            });
        }
        let running = current.running.as_ref().map(|r| &r.want);
        if running == Some(&want) || (running.is_none() && want == Want::Off) {
            return;
        }
        if let Some(old) = current.running.take() {
            old.forward.abort();
            old.voice.stop();
            log("stopped");
        }
        lock(&self.0.users).pending.clear();
        current.generation += 1;
        if want != Want::Off {
            match (self.0.factory)(&want, &self.0.stores, self.0.avatar.clone()) {
                Some(voice) => {
                    let voice = Arc::new(voice);
                    voice.start();
                    self.publish(voice.message().to_value(voice.caps()));
                    let generation = current.generation;
                    let forward = tokio::spawn(self.clone().forward(voice.clone(), generation));
                    current.running = Some(Running {
                        want: want.clone(),
                        voice,
                        generation,
                        forward,
                    });
                    log(if want == Want::Demo {
                        "started (demo call)"
                    } else {
                        "started"
                    });
                }
                None => log("cannot start"),
            }
        }
        if current.running.is_none() {
            self.publish(off());
        }
    }

    async fn forward(self, voice: Arc<Voice>, generation: u64) {
        let caps = voice.caps();
        let mut changes = voice.subscribe();
        loop {
            let message = changes.borrow_and_update().to_value(caps);
            {
                let current = lock(&self.0.current);
                if current.running.as_ref().map(|r| r.generation) != Some(generation) {
                    return;
                }
                self.publish(message);
            }
            tokio::time::sleep(BATCH).await;
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn stop(&self) {
        let mut current = lock(&self.0.current);
        current.generation += 1;
        if let Some(old) = current.running.take() {
            old.forward.abort();
            old.voice.stop();
        }
        self.publish(off());
    }

    pub fn status(&self) -> Value {
        match self.voice() {
            Some(voice) => serde_json::to_value(voice.status()).unwrap_or_else(|_| Status::off()),
            None => Status::off(),
        }
    }

    fn disconnected(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut forgets = self.0.forgets.subscribe();
        async move {
            let _ = forgets.changed().await;
        }
    }

    pub async fn authorize(&self) -> Result<Value, Error> {
        let disconnected = self.disconnected();
        let _serial = self.0.auth.lock().await;
        let voice = self.voice().ok_or_else(|| Error::new(NOT_CONFIGURED))?;
        log("connect requested");
        voice.authorize_unless(disconnected).await?;
        Ok(self.status())
    }

    pub async fn forget(&self) -> Result<Value, Error> {
        self.forget_within(FORGET_LIMIT).await
    }

    pub async fn forget_within(&self, limit: Duration) -> Result<Value, Error> {
        let deadline = Instant::now() + limit;
        self.0.forgets.send_modify(|count| *count += 1);
        let _serial = timeout_at(deadline.into(), self.0.auth.lock()).await;
        let voice = self.voice();
        let client_id = lock(&self.0.current).client_id.clone();
        let current = match (voice, client_id) {
            (Some(voice), _) => {
                log("disconnect requested");
                voice.forget(deadline).await
            }
            (None, Some(id)) => {
                log("disconnect requested while off");
                let store = self.0.stores.open(&id);
                store.delete_by(deadline).await.map_err(keyring_kept_login)
            }
            (None, None) => return Err(Error::new(NOT_CONFIGURED)),
        };
        let abandoned = self.forget_abandoned(deadline).await;
        current?;
        abandoned.map_err(keyring_kept_login)?;
        Ok(self.status())
    }

    async fn forget_abandoned(&self, deadline: Instant) -> Result<(), StoreError> {
        let ids = lock(&self.0.current).abandoned.clone();
        let mut result = Ok(());
        for id in ids {
            match self.0.stores.open(&id).delete_by(deadline).await {
                Ok(()) => {
                    lock(&self.0.current).abandoned.remove(&id);
                }
                Err(e) => result = Err(e),
            }
        }
        result
    }

    fn call_for(&self, cap: fn(&super::Caps) -> bool) -> Option<(Arc<Voice>, Kind)> {
        let voice = self.voice()?;
        if !cap(&voice.caps()) {
            return None;
        }
        let message = voice.message();
        match (message.status, message.call) {
            (Link::Connected, Some(call)) => Some((voice, call.kind)),
            _ => None,
        }
    }

    pub fn user(&self, data: &Value, reply: Reply) {
        let Some(voice) = self.voice() else {
            return;
        };
        let Some(id) = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= MAX_ID_LEN)
        else {
            return;
        };
        let volume = match data.get("volume") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => match n.as_f64() {
                Some(v) if v.is_finite() => Some(v.round_ties_even().clamp(0.0, 200.0) as u8),
                _ => return,
            },
            Some(_) => return,
        };
        let mute = match data.get("mute") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return,
        };
        if volume.is_none() && mute.is_none() {
            return;
        }
        let message = voice.message();
        let known = message
            .call
            .as_ref()
            .and_then(|call| call.participants.iter().find(|p| p.id == id))
            .is_some_and(|p| !p.is_self);
        if !known {
            return;
        }
        let spawn = {
            let mut users = lock(&self.0.users);
            let entry = users
                .pending
                .entry(id.to_owned())
                .or_insert((None, None, Vec::new()));
            if volume.is_some() {
                entry.0 = volume;
            }
            if mute.is_some() {
                entry.1 = mute;
            }
            if !entry.2.iter().any(|r| r.id == reply.id) {
                entry.2.push(reply);
            }
            users.busy.insert(id.to_owned())
        };
        if spawn {
            tokio::spawn(self.clone().user_worker(id.to_owned()));
        }
    }

    async fn user_worker(self, id: String) {
        loop {
            let (volume, mute, askers) = {
                let mut users = lock(&self.0.users);
                match users.pending.remove(&id) {
                    Some(change) => change,
                    None => {
                        users.busy.remove(&id);
                        return;
                    }
                }
            };
            let Some(voice) = self.voice() else {
                continue;
            };
            if voice.set_user(&id, volume, mute).await.is_err() {
                log("volume change failed");
                for asker in askers {
                    asker.toast("Couldn't change their volume");
                }
            }
        }
    }

    pub fn control(&self, data: &Value, reply: Reply) {
        match data.get("type").and_then(Value::as_str) {
            Some("discord_self") => {
                let mut mute = None;
                let mut deaf = None;
                for (key, cap, slot) in [
                    (
                        "mute",
                        (|c: &super::Caps| c.self_mute) as fn(&_) -> bool,
                        &mut mute,
                    ),
                    ("deaf", |c: &super::Caps| c.deafen, &mut deaf),
                ] {
                    match data.get(key) {
                        None | Some(Value::Null) => {}
                        Some(Value::Bool(b)) if self.call_for(cap).is_some() => *slot = Some(*b),
                        Some(_) => return,
                    }
                }
                if mute.is_none() && deaf.is_none() {
                    return;
                }
                let text = if deaf.is_some() {
                    "Couldn't change Discord deafen"
                } else {
                    "Couldn't change Discord mute"
                };
                self.action(reply, text, Action::SelfVoice(mute, deaf));
            }
            Some("discord_leave") => {
                if self.call_for(|c| c.leave).is_some() {
                    self.action(reply, "Couldn't leave the call", Action::Leave);
                }
            }
            Some("discord_channels") => {
                if let Some((_, Kind::Server)) = self.call_for(|c| c.r#move) {
                    self.action(reply, "Couldn't load channels", Action::Channels);
                }
            }
            Some("discord_move") => {
                let Some(id) = data
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty() && id.len() <= MAX_ID_LEN)
                else {
                    return;
                };
                if let Some((_, Kind::Server)) = self.call_for(|c| c.r#move) {
                    self.action(reply, "Couldn't move", Action::Move(id.to_owned()));
                }
            }
            _ => {}
        }
    }

    fn action(&self, reply: Reply, failure: &'static str, action: Action) {
        let hub = self.clone();
        tokio::spawn(async move {
            let channels = {
                let _serial = hub.0.actions.lock().await;
                let Some(voice) = hub.voice() else {
                    return;
                };
                let (name, result) = match action {
                    Action::SelfVoice(mute, deaf) => (
                        "voice settings",
                        voice.self_voice(mute, deaf).await.map(|_| None),
                    ),
                    Action::Leave => ("leave", voice.leave().await.map(|_| None)),
                    Action::Channels => ("channel list", voice.voice_channels().await.map(Some)),
                    Action::Move(id) => ("move", voice.move_to(&id).await.map(|_| None)),
                };
                match result {
                    Ok(channels) => channels,
                    Err(_) => {
                        log(format_args!("{name} failed"));
                        reply.toast(failure);
                        return;
                    }
                }
            };
            if let Some(channels) = channels {
                let list: Vec<Value> = channels
                    .into_iter()
                    .filter(|c| !c.id.is_empty() && c.id.len() <= MAX_ID_LEN)
                    .take(MAX_CHANNELS)
                    .map(|c| {
                        let name: String = c.name.chars().take(MAX_CHANNEL_NAME).collect();
                        json!({"id": c.id, "name": if name.is_empty() { "Voice channel".into() } else { name }})
                    })
                    .collect();
                reply.send(json!({"type": "discord_channels", "channels": list}));
            }
        });
    }
}

enum Action {
    SelfVoice(Option<bool>, Option<bool>),
    Leave,
    Channels,
    Move(String),
}
