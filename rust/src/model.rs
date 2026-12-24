use anyhow::Result;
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

const POSITION_TOLERANCE_MS: f64 = 100.0;
const TEXT_MAX_CHARS: usize = 300;

fn shorten(text: &mut String) {
    if let Some((end, _)) = text.char_indices().nth(TEXT_MAX_CHARS) {
        text.truncate(end);
        text.push('…');
    }
}

impl Player {
    pub fn shorten_texts(&mut self) {
        for text in [
            &mut self.name,
            &mut self.title,
            &mut self.artist,
            &mut self.album,
        ] {
            shorten(text);
        }
    }

    fn expected_position(&self, at: u64) -> f64 {
        let elapsed = if self.status == "Playing" {
            at.saturating_sub(self.position_at) as f64 * self.rate
        } else {
            0.0
        };
        let position = (self.position_ms as f64 + elapsed).max(0.0);
        self.length_ms
            .map_or(position, |length| position.min(length as f64))
    }

    pub fn keep_position(&mut self, last: &Player) {
        let expected = last.expected_position(self.position_at);
        if self.status == last.status
            && self.rate == last.rate
            && self.length_ms == last.length_ms
            && (expected - self.position_ms as f64).abs() <= POSITION_TOLERANCE_MS
        {
            self.position_ms = last.position_ms;
            self.position_at = last.position_at;
        }
    }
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

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub level: u8,
    pub muted: bool,
    pub player_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mic {
    pub present: bool,
    pub muted: bool,
    pub name: String,
}

impl Mic {
    pub fn found(name: String, muted: bool) -> Self {
        Self {
            present: true,
            muted,
            name,
        }
    }

    pub fn missing(prefs: &AudioPrefs) -> Self {
        Self {
            name: prefs.mic_match.trim().to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audio {
    pub output: Option<Output>,
    pub mic: Option<Mic>,
    pub known: bool,
}

pub struct Reading {
    pub output: Result<Output>,
    pub mic: Option<Result<Mic>>,
}

#[derive(Debug, Default)]
pub struct AudioMisses {
    output: Misses,
    mic: Misses,
}

impl Reading {
    pub fn combine(self, last: &Audio, refresh: bool, misses: &mut AudioMisses) -> Audio {
        let (output, known) = match self.output {
            Ok(output) => {
                misses.output.clear();
                (Some(output), true)
            }
            Err(_) => (
                last.output.clone(),
                last.known && (!refresh || misses.output.tolerate()),
            ),
        };
        let mic = match self.mic {
            Some(Ok(mic)) => {
                misses.mic.clear();
                Some(mic)
            }
            Some(Err(_)) if known && refresh && !misses.mic.tolerate() => {
                last.mic.clone().map(|mic| Mic {
                    present: false,
                    muted: false,
                    ..mic
                })
            }
            _ => last.mic.clone(),
        };
        Audio { output, mic, known }
    }
}

pub fn reads_mic(action: Option<AudioAction>) -> bool {
    !matches!(action, Some(AudioAction::Step(_) | AudioAction::ToggleMute))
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

    pub fn exhausted(&self) -> bool {
        self.0 > TOLERATED_MISSES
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_player_texts_are_cut_between_characters() {
        let mut player = Player {
            name: "é".repeat(TEXT_MAX_CHARS),
            title: "é".repeat(100_000),
            ..Player::default()
        };
        player.shorten_texts();
        assert_eq!(player.name, "é".repeat(TEXT_MAX_CHARS));
        assert_eq!(player.title, "é".repeat(TEXT_MAX_CHARS) + "…");
    }

    #[test]
    fn a_failed_read_never_invents_a_level_or_drops_the_microphone() {
        let output = |level| Output {
            level,
            muted: false,
            player_id: Some("a".into()),
        };
        let mic = |muted| Mic::found("Desk".into(), muted);
        let gone = Mic::missing(&AudioPrefs::default());
        let silent = Mic {
            present: false,
            ..mic(false)
        };
        let last = |known| Audio {
            output: Some(output(40)),
            mic: Some(mic(false)),
            known,
        };
        let ok = |known, level, mic: &Mic| Audio {
            output: Some(output(level)),
            mic: Some(mic.clone()),
            known,
        };
        let failed = || anyhow::anyhow!("no answer");
        type Row<'a> = (
            &'a str,
            Audio,
            Option<u8>,
            Option<Option<Mic>>,
            bool,
            u8,
            Audio,
        );
        let rows: Vec<Row> = vec![
            (
                "both read",
                last(true),
                Some(50),
                Some(Some(mic(true))),
                true,
                0,
                ok(true, 50, &mic(true)),
            ),
            (
                "microphone unplugged",
                last(true),
                Some(50),
                Some(Some(gone.clone())),
                true,
                0,
                ok(true, 50, &gone),
            ),
            (
                "microphone not read",
                last(true),
                Some(50),
                None,
                false,
                0,
                ok(true, 50, &mic(false)),
            ),
            (
                "one failed microphone read",
                last(true),
                Some(50),
                Some(None),
                true,
                0,
                ok(true, 50, &mic(false)),
            ),
            (
                "microphone fails for good",
                last(true),
                Some(50),
                Some(None),
                true,
                3,
                ok(true, 50, &silent),
            ),
            (
                "one failed output read",
                last(true),
                None,
                Some(Some(mic(true))),
                true,
                0,
                ok(true, 40, &mic(true)),
            ),
            (
                "output fails for good",
                last(true),
                None,
                Some(Some(mic(true))),
                true,
                3,
                ok(false, 40, &mic(true)),
            ),
            (
                "both fail for good",
                last(true),
                None,
                Some(None),
                true,
                3,
                ok(false, 40, &mic(false)),
            ),
            (
                "a failed step counts for nothing",
                last(true),
                None,
                None,
                false,
                3,
                ok(true, 40, &mic(false)),
            ),
            (
                "unknown stays unknown",
                last(false),
                None,
                Some(None),
                true,
                0,
                ok(false, 40, &mic(false)),
            ),
            (
                "known again",
                last(false),
                Some(50),
                Some(Some(mic(false))),
                true,
                3,
                ok(true, 50, &mic(false)),
            ),
            (
                "never read",
                Audio::default(),
                None,
                Some(None),
                true,
                0,
                Audio::default(),
            ),
            (
                "only the microphone ever read",
                Audio::default(),
                None,
                Some(Some(mic(true))),
                true,
                0,
                Audio {
                    mic: Some(mic(true)),
                    ..Audio::default()
                },
            ),
        ];
        for (name, last, level, mic, refresh, earlier, expected) in rows {
            let mut misses = AudioMisses {
                output: Misses(earlier),
                mic: Misses(earlier),
            };
            let reading = Reading {
                output: level.map(output).ok_or_else(failed),
                mic: mic.map(|mic| mic.ok_or_else(failed)),
            };
            assert_eq!(
                reading.combine(&last, refresh, &mut misses),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn a_position_is_stamped_again_only_when_it_is_not_the_expected_one() {
        let last = Player {
            status: "Playing".into(),
            position_ms: 10_000,
            position_at: 1_000,
            length_ms: Some(60_000),
            rate: 1.0,
            ..Player::default()
        };
        let read = |status: &str, rate: f64, position_ms: u64, position_at: u64| {
            let mut next = Player {
                status: status.into(),
                position_ms,
                position_at,
                rate,
                ..last.clone()
            };
            next.keep_position(&last);
            (next.position_ms, next.position_at)
        };
        let kept = (10_000, 1_000);
        assert_eq!(read("Playing", 1.0, 15_040, 6_000), kept);
        assert_eq!(read("Playing", 1.0, 60_000, 90_000), kept);
        assert_eq!(read("Playing", 1.0, 15_200, 6_000), (15_200, 6_000));
        assert_eq!(read("Playing", 1.0, 10_000, 6_000), (10_000, 6_000));
        assert_eq!(read("Playing", 2.0, 15_000, 6_000), (15_000, 6_000));
        assert_eq!(read("Paused", 1.0, 15_000, 6_000), (15_000, 6_000));
        let paused = Player {
            status: "Paused".into(),
            ..last
        };
        let mut still = Player {
            position_at: 9_000,
            ..paused.clone()
        };
        still.keep_position(&paused);
        assert_eq!(still, paused);
    }
}
