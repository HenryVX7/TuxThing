use bytes::Bytes;
use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    pub id: String,
    pub name: String,
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub length_ms: Option<u64>,
    pub position_ms: u64,
    pub position_at: u64,
    pub rate: f64,
    pub can_seek: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_play_pause: bool,
    #[serde(skip)]
    pub art: Option<Artwork>,
    #[serde(skip)]
    pub app_id: String,
    #[serde(skip)]
    pub identity: String,
}

#[derive(Clone)]
pub enum Artwork {
    Url(String),
    Inline { key: String, data: Bytes },
}

impl Artwork {
    pub fn inline(data: Bytes) -> Self {
        Self::Inline {
            key: crate::art::content_key(&data),
            data,
        }
    }

    pub fn key(&self) -> String {
        match self {
            Self::Url(url) => url.clone(),
            Self::Inline { key, .. } => format!("{}{key}", crate::art::INLINE_SCHEME),
        }
    }
}

impl PartialEq for Artwork {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Url(a), Self::Url(b)) => a == b,
            (Self::Inline { key: a, .. }, Self::Inline { key: b, .. }) => a == b,
            _ => false,
        }
    }
}

impl std::fmt::Debug for Artwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Url(url) => f.debug_tuple("Url").field(url).finish(),
            Self::Inline { key, data } => f
                .debug_struct("Inline")
                .field("key", key)
                .field("len", &data.len())
                .finish(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Audio {
    pub level: u8,
    pub muted: bool,
    pub player_id: Option<String>,
    pub mic_present: bool,
    pub mic_muted: bool,
    pub mic_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioPrefs {
    pub system_only: bool,
    pub mic_match: String,
}

impl AudioPrefs {
    pub fn knob_player<'a>(&self, player: Option<&'a Player>) -> Option<&'a Player> {
        player.filter(|_| !self.system_only)
    }

    pub fn mic_matches<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> bool {
        let needle = self.mic_match.trim().to_lowercase();
        names
            .into_iter()
            .any(|name| name.to_lowercase().contains(&needle))
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub name: String,
    pub description: String,
    pub is_default: bool,
    pub muted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaAction {
    PlayPause,
    Next,
    Previous,
    Seek(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AudioAction {
    Step(i32),
    ToggleMute,
    ToggleMic,
}

const TOLERATED_MISSES: u8 = 3;

#[derive(Debug, Default)]
pub struct Misses(u8);

impl Misses {
    pub fn tolerate(&mut self) -> bool {
        self.0 = self.0.saturating_add(1);
        self.0 <= TOLERATED_MISSES
    }

    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
