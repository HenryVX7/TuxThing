use bytes::Bytes;
use futures_util::future::{BoxFuture, FutureExt};
use serde_json::json;
use tuxthing::lyrics::{Fetch, Params, Reply};
use tuxthing::model::{
    Artwork, Audio, AudioAction, AudioPrefs, Input, MediaAction, Player, now_ms,
};

const TITLES: [&str; 3] = ["First Light", "Side Street", "After Hours"];
const COLORS: [&str; 3] = ["#e8a33d", "#3d8be8", "#8f3de8"];

pub struct Demo {
    track: usize,
    player: Player,
    covers: Vec<Artwork>,
}

fn cover(color: &str) -> Artwork {
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"300\" height=\"300\"><rect width=\"300\" height=\"300\" fill=\"{color}\"/></svg>"
    );
    Artwork::inline(Bytes::from(svg))
}

impl Default for Demo {
    fn default() -> Self {
        Self {
            track: 0,
            player: Player {
                id: "demo".into(),
                name: "TuxThing Demo".into(),
                identity: "TuxThing Demo".into(),
                status: "Playing".into(),
                artist: "TuxThing".into(),
                album: "Demo".into(),
                length_ms: Some(180_000),
                position_at: now_ms(),
                rate: 1.0,
                can_seek: true,
                can_go_next: true,
                can_go_previous: true,
                can_play_pause: true,
                ..Default::default()
            },
            covers: COLORS.iter().map(|c| cover(c)).collect(),
        }
    }
}

impl Demo {
    pub fn refresh(&mut self, action: Option<MediaAction>) -> Vec<Player> {
        let now = now_ms();
        let p = &mut self.player;
        if p.status == "Playing" {
            p.position_ms += now.saturating_sub(p.position_at);
        }
        p.position_at = now;
        if p.position_ms >= 180_000 {
            p.position_ms %= 180_000;
            self.track += 1;
        }
        match action {
            Some(MediaAction::PlayPause) => {
                p.status = if p.status == "Playing" {
                    "Paused"
                } else {
                    "Playing"
                }
                .into()
            }
            Some(MediaAction::Next | MediaAction::Previous) => {
                self.track += if action == Some(MediaAction::Next) {
                    1
                } else {
                    2
                };
                p.position_ms = 0;
            }
            Some(MediaAction::Seek(position)) => p.position_ms = position.min(180_000),
            None => {}
        }
        p.title = TITLES[self.track % 3].into();
        p.art = Some(self.covers[self.track % 3].clone());
        vec![p.clone()]
    }
}

struct Level {
    level: u8,
    muted: bool,
}

impl Level {
    fn apply(&mut self, action: Option<AudioAction>) {
        match action {
            Some(AudioAction::Step(delta)) => {
                self.level = (i32::from(self.level) + delta).clamp(0, 100) as u8;
                if delta > 0 {
                    self.muted = false;
                }
            }
            Some(AudioAction::ToggleMute) => self.muted = !self.muted,
            _ => {}
        }
    }
}

pub struct Sound {
    player: Level,
    system: Level,
    inputs: Vec<Input>,
}

impl Default for Sound {
    fn default() -> Self {
        let input = |name: &str, description: &str, is_default| Input {
            name: name.into(),
            description: description.into(),
            is_default,
            muted: false,
        };
        Self {
            player: Level {
                level: 40,
                muted: false,
            },
            system: Level {
                level: 60,
                muted: false,
            },
            inputs: vec![
                input("demo.default", "Demo microphone", true),
                input("demo.headset", "Demo headset", false),
            ],
        }
    }
}

impl Sound {
    pub fn audio(
        &mut self,
        player: Option<&Player>,
        action: Option<AudioAction>,
        prefs: &AudioPrefs,
    ) -> Audio {
        let player = prefs.knob_player(player);
        let output = if player.is_some() {
            &mut self.player
        } else {
            &mut self.system
        };
        output.apply(action);
        let mut audio = Audio {
            level: output.level,
            muted: output.muted,
            player_id: player.map(|p| p.id.clone()),
            mic_name: prefs.mic_match.trim().to_owned(),
            ..Default::default()
        };
        let mic = if prefs.mic_match.trim().is_empty() {
            self.inputs.iter_mut().find(|i| i.is_default)
        } else {
            self.inputs
                .iter_mut()
                .find(|i| prefs.mic_matches([i.description.as_str()]))
        };
        if let Some(mic) = mic {
            if action == Some(AudioAction::ToggleMic) {
                mic.muted = !mic.muted;
            }
            audio.mic_present = true;
            audio.mic_muted = mic.muted;
            audio.mic_name = mic.description.clone();
        }
        audio
    }

    pub fn inputs(&self) -> Vec<Input> {
        self.inputs.clone()
    }
}

pub struct Lyrics;

impl Fetch for Lyrics {
    fn fetch(&self, _url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        let title = params
            .iter()
            .find(|(name, _)| *name == "track_name")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        log::info!("Demo lyrics lookup: {title}");
        let synced =
            format!("[00:00.00]{title}\n[00:05.00]Demo line two\n[00:10.00]Demo line three");
        let reply = if TITLES.contains(&title.as_str()) {
            (200, json!({"syncedLyrics": synced}))
        } else {
            (404, serde_json::Value::Null)
        };
        async move { Ok(reply) }.boxed()
    }
}
