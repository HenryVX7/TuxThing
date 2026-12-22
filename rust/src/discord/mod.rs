mod client;
mod hub;
mod ipc;
mod mock;
mod oauth;
#[cfg(all(test, any(unix, windows)))]
mod scenarios;
mod store;

pub use client::{Client, Options};
pub use hub::{Factory, Hub, Reply, Stores, Want, default_factory};
pub use ipc::{Conn, IpcError, Owner, default_paths};
pub use mock::Mock;
pub use oauth::{HttpEndpoint, TOKEN_URL, Token, TokenEndpoint, pkce_pair, user_agent};
pub use store::{Found, Keyring, Store, StoreError};

use serde::Serialize;
use serde_json::{Value, json};
use std::{fmt, sync::Arc, time::Instant};
use tokio::sync::watch;

pub const SCOPES: [&str; 2] = ["rpc", "identify"];
pub const MAX_CHANNELS: usize = 50;
pub const MAX_ID_LEN: usize = 64;
pub const MAX_CHANNEL_NAME: usize = 100;
pub const NOT_CONFIGURED: &str = "Discord is not enabled or has no client id";

pub type Avatar = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    NoClient,
    NeedsAuth,
    Authorizing,
    Connected,
    Reconnecting,
    Error,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoClient => "no_client",
            Self::NeedsAuth => "needs_auth",
            Self::Authorizing => "authorizing",
            Self::Connected => "connected",
            Self::Reconnecting => "reconnecting",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: State,
    pub in_call: bool,
    pub error: Option<String>,
}

impl Status {
    pub fn off() -> Value {
        json!({"state": "off", "inCall": false, "error": null})
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Caps {
    pub self_mute: bool,
    pub deafen: bool,
    pub leave: bool,
    pub r#move: bool,
}

impl Caps {
    pub const ALL: Caps = Caps {
        self_mute: true,
        deafen: true,
        leave: true,
        r#move: true,
    };
    pub const NONE: Caps = Caps {
        self_mute: false,
        deafen: false,
        leave: false,
        r#move: false,
    };
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    #[serde(rename = "self")]
    pub is_self: bool,
    pub muted: bool,
    pub deafened: bool,
    pub speaking: bool,
    pub volume: u8,
    pub local_mute: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Me {
    pub mute: bool,
    pub deaf: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Server,
    Dm,
    Group,
}

impl Kind {
    fn from_channel_type(value: &Value) -> Option<Self> {
        match value.as_i64()? {
            2 => Some(Self::Server),
            1 => Some(Self::Dm),
            3 => Some(Self::Group),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Call {
    pub kind: Kind,
    pub channel: Option<String>,
    pub participants: Vec<Person>,
    pub me: Me,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    Connected,
    Reconnecting,
    Off,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Message {
    pub status: Link,
    pub call: Option<Call>,
}

impl Message {
    pub const OFF: Message = Message {
        status: Link::Off,
        call: None,
    };

    pub fn to_value(&self, caps: Caps) -> Value {
        json!({"type": "discord", "status": self.status, "call": self.call, "caps": caps})
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Channel {
    pub id: String,
    pub name: String,
}

pub fn volume(value: Option<&Value>, default: u8) -> u8 {
    match value.and_then(Value::as_f64) {
        Some(v) if v.is_finite() => v.round_ties_even().clamp(0.0, 200.0) as u8,
        _ => default,
    }
}

pub fn channel_name(name: Option<&Value>) -> String {
    let text = match name {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(Value::String(_)) => String::new(),
        Some(other) => other.to_string(),
    };
    if text.is_empty() {
        return "Voice channel".into();
    }
    text.chars().take(MAX_CHANNEL_NAME).collect()
}

fn id_string(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn log(message: impl fmt::Display) {
    eprintln!("Discord: {message}");
}

fn keyring_kept_login(error: StoreError) -> Error {
    log(format_args!("removing the stored login failed ({error})"));
    Error::new(
        "Disconnected, but the saved Discord login could not be removed from the keyring. Unlock the keyring and disconnect again.",
    )
}

pub enum Voice {
    Real(Client),
    Mock(Mock),
}

impl Voice {
    pub fn caps(&self) -> Caps {
        match self {
            Self::Real(c) => c.caps(),
            Self::Mock(m) => m.caps(),
        }
    }

    pub fn status(&self) -> Status {
        match self {
            Self::Real(c) => c.status(),
            Self::Mock(m) => m.status(),
        }
    }

    pub fn message(&self) -> Message {
        self.subscribe().borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Message> {
        match self {
            Self::Real(c) => c.subscribe(),
            Self::Mock(m) => m.subscribe(),
        }
    }

    pub fn start(&self) {
        match self {
            Self::Real(c) => c.start(),
            Self::Mock(m) => m.start(),
        }
    }

    pub fn keyring(&self) -> bool {
        match self {
            Self::Real(c) => c.keyring(),
            Self::Mock(_) => false,
        }
    }

    pub fn stop(&self) {
        match self {
            Self::Real(c) => c.stop(),
            Self::Mock(m) => m.stop(),
        }
    }

    pub async fn authorize_unless(&self, cancelled: impl Future<Output = ()>) -> Result<(), Error> {
        match self {
            Self::Real(c) => {
                c.authorize_unless(client::AUTHORIZE_TIMEOUT, cancelled)
                    .await
            }
            Self::Mock(m) => {
                m.authorize();
                Ok(())
            }
        }
    }

    pub async fn forget(&self, deadline: Instant) -> Result<(), Error> {
        match self {
            Self::Real(c) => c.forget(deadline).await,
            Self::Mock(m) => {
                m.forget();
                Ok(())
            }
        }
    }

    pub async fn set_user(
        &self,
        id: &str,
        volume: Option<u8>,
        mute: Option<bool>,
    ) -> Result<(), Error> {
        match self {
            Self::Real(c) => c.set_user(id, volume, mute, client::SET_USER_TIMEOUT).await,
            Self::Mock(m) => m.set_user(id, volume, mute),
        }
    }

    pub async fn self_voice(&self, mute: Option<bool>, deaf: Option<bool>) -> Result<(), Error> {
        match self {
            Self::Real(c) => c.self_voice(mute, deaf, client::ACTION_TIMEOUT).await,
            Self::Mock(m) => m.self_voice(mute, deaf),
        }
    }

    pub async fn leave(&self) -> Result<(), Error> {
        match self {
            Self::Real(c) => c.leave(client::ACTION_TIMEOUT).await,
            Self::Mock(m) => m.leave(),
        }
    }

    pub async fn voice_channels(&self) -> Result<Vec<Channel>, Error> {
        match self {
            Self::Real(c) => c.voice_channels(client::ACTION_TIMEOUT).await,
            Self::Mock(m) => m.voice_channels(),
        }
    }

    pub async fn move_to(&self, channel_id: &str) -> Result<(), Error> {
        match self {
            Self::Real(c) => c.move_to(channel_id, client::ACTION_TIMEOUT).await,
            Self::Mock(m) => m.move_to(channel_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_rounds_half_to_even_and_clamps() {
        assert_eq!(volume(Some(&json!(72.6)), 100), 73);
        assert_eq!(volume(Some(&json!(72.5)), 100), 72);
        assert_eq!(volume(Some(&json!(70.4)), 100), 70);
        assert_eq!(volume(Some(&json!(250)), 100), 200);
        assert_eq!(volume(Some(&json!(-20)), 100), 0);
        assert_eq!(volume(Some(&json!(true)), 55), 55);
        assert_eq!(volume(Some(&json!("50")), 55), 55);
        assert_eq!(volume(None, 55), 55);
    }

    #[test]
    fn channel_names_are_capped_and_defaulted() {
        assert_eq!(channel_name(None), "Voice channel");
        assert_eq!(channel_name(Some(&Value::Null)), "Voice channel");
        assert_eq!(channel_name(Some(&json!(""))), "Voice channel");
        assert_eq!(
            channel_name(Some(&json!("é".repeat(150)))).chars().count(),
            100
        );
    }

    #[test]
    fn message_json_matches_the_python_service() {
        let off = Message::OFF.to_value(Caps::NONE);
        assert_eq!(
            off,
            json!({"type":"discord","status":"off","call":null,
                "caps":{"selfMute":false,"deafen":false,"leave":false,"move":false}})
        );
        let message = Message {
            status: Link::Connected,
            call: Some(Call {
                kind: Kind::Server,
                channel: Some("General".into()),
                participants: vec![Person {
                    id: "1".into(),
                    name: "Alex".into(),
                    avatar_url: None,
                    is_self: true,
                    muted: false,
                    deafened: false,
                    speaking: true,
                    volume: 100,
                    local_mute: false,
                }],
                me: Me::default(),
            }),
        };
        assert_eq!(
            message.to_value(Caps::ALL)["call"],
            json!({"kind":"server","channel":"General","me":{"mute":false,"deaf":false},
                "participants":[{"id":"1","name":"Alex","avatarUrl":null,"self":true,"muted":false,
                    "deafened":false,"speaking":true,"volume":100,"localMute":false}]})
        );
    }
}
