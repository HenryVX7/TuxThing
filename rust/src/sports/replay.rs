use super::{Fetch, League, Params, Reply, TeamKey, espn};
use anyhow::Context;
use futures_util::future::{BoxFuture, FutureExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;

const DEMO_NFL: &str = include_str!("../../tests/fixtures/sports/nfl-game.json");
const DEMO_MLB: &str = include_str!("../../tests/fixtures/sports/mlb-game.json");
const DEMO_MLS: &str = include_str!("../../tests/fixtures/sports/mls-game.json");

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

// ---- recordings ----

#[derive(Clone, Debug, Deserialize)]
struct Frame {
    at: u64,
    away: u32,
    home: u32,
    period: u32,
    clock: Option<String>,
    text: Option<String>,
    #[serde(default, rename = "break")]
    on_break: bool,
    down: Option<String>,
    ball: Option<String>,
    half: Option<String>,
    outs: Option<u8>,
    balls: Option<u8>,
    strikes: Option<u8>,
    on: Option<String>,
    hits: Option<[u32; 2]>,
    errors: Option<[u32; 2]>,
}

#[derive(Clone, Debug, Deserialize)]
struct Detail {
    at: u64,
    #[serde(flatten)]
    fields: Value,
}

#[derive(Clone, Debug, Deserialize)]
struct File {
    league: String,
    event: Value,
    #[serde(default)]
    details: Vec<Detail>,
    frames: Vec<Frame>,
}

#[derive(Clone, Debug)]
pub struct Recording {
    league: League,
    event: Value,
    start: u64,
    details: Vec<Detail>,
    frames: Vec<Frame>,
}

impl Recording {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = serde_json::from_str(text)?;
        let league = file.league.parse()?;
        let date = file.event["date"].as_str().unwrap_or_default();
        let start = espn::instant(date).context("the recording has no start")?;
        let first = file.frames.first().context("the recording has no plays")?;
        Ok(Self {
            league,
            start: start.min(first.at),
            event: file.event,
            details: file.details,
            frames: file.frames,
        })
    }

    pub fn league(&self) -> League {
        self.league
    }

    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn end(&self) -> u64 {
        self.frames.last().map_or(self.start, |frame| frame.at)
    }

    pub fn teams(&self) -> Vec<TeamKey> {
        self.sides()
            .filter_map(|side| TeamKey::new(self.league, side["team"]["abbreviation"].as_str()?))
            .collect()
    }

    fn sides(&self) -> impl Iterator<Item = &Value> {
        self.event["competitions"][0]["competitors"]
            .as_array()
            .into_iter()
            .flatten()
    }

    fn event_at(&self, moment: u64, shown_start: u64) -> Value {
        let mut event = self.event.clone();
        event["date"] = json!(timestamp(shown_start));
        if moment >= self.end() {
            return event;
        }
        let frame = self.frames.iter().take_while(|f| f.at <= moment).last();
        let game = &mut event["competitions"][0];
        for side in game["competitors"].as_array_mut().into_iter().flatten() {
            let score = match (frame, side["homeAway"].as_str()) {
                (Some(frame), Some("away")) => frame.away,
                (Some(frame), _) => frame.home,
                (None, _) => 0,
            };
            side["score"] = json!(score.to_string());
            let away = side["homeAway"] == "away";
            if let Some(side) = side.as_object_mut() {
                for later in ["winner", "linescores", "hits", "errors"] {
                    side.remove(later);
                }
            }
            if let Some(frame) = frame.filter(|_| self.league != League::Mls) {
                side["linescores"] = json!(self.parts(frame, away));
                let of_side = |pair: Option<[u32; 2]>| pair.map(|pair| pair[usize::from(!away)]);
                side["hits"] = json!(of_side(frame.hits));
                side["errors"] = json!(of_side(frame.errors));
            }
        }
        if let Some(game) = game.as_object_mut() {
            game.remove("situation");
            game.remove("details");
        }
        let Some(frame) = frame else {
            game["status"] = json!({
                "period": 0,
                "displayClock": "0:00",
                "type": {"name": "STATUS_SCHEDULED", "state": "pre", "completed": false},
            });
            return event;
        };
        game["status"] = self.status(frame);
        if let Some(situation) = self.situation(frame) {
            game["situation"] = situation;
        }
        if self.league == League::Mls {
            let so_far = self.details.iter().take_while(|d| d.at <= moment);
            game["details"] = so_far.map(|d| d.fields.clone()).collect();
        }
        event
    }

    fn parts(&self, now: &Frame, away: bool) -> Option<Vec<Value>> {
        let not_yet_up = !away && matches!(now.half.as_deref(), Some("Top" | "Mid"));
        let last = now.period - u32::from(not_yet_up);
        let mut before = 0;
        let mut parts = Vec::new();
        for period in 1..=last {
            let so_far = self.frames.iter().take_while(|frame| frame.at <= now.at);
            let frame = so_far.filter(|frame| frame.period == period).last()?;
            let points = if away { frame.away } else { frame.home };
            parts.push(json!({"period": period, "value": points.checked_sub(before)?}));
            before = points;
        }
        Some(parts)
    }

    fn status(&self, frame: &Frame) -> Value {
        let halves = matches!(self.league, League::Mls);
        let halftime_after = if halves { 1 } else { 2 };
        let has_halftime = !matches!(self.league, League::Mlb | League::Nhl);
        let (name, detail) = if frame.on_break && has_halftime && frame.period == halftime_after {
            ("STATUS_HALFTIME", "Halftime".to_owned())
        } else if frame.on_break {
            ("STATUS_END_PERIOD", "End of period".to_owned())
        } else {
            let half = frame.half.as_deref().unwrap_or_default();
            ("STATUS_IN_PROGRESS", half.to_owned())
        };
        json!({
            "period": frame.period,
            "displayClock": frame.clock.as_deref().unwrap_or_default(),
            "type": {"name": name, "state": "in", "completed": false, "shortDetail": detail},
        })
    }

    fn situation(&self, frame: &Frame) -> Option<Value> {
        let last_play = frame.text.as_ref().map(|text| json!({"text": text}));
        match self.league {
            League::Mls => None,
            League::Nfl => {
                let with_ball = self
                    .sides()
                    .find(|side| side["homeAway"].as_str() == frame.ball.as_deref());
                Some(json!({
                    "lastPlay": last_play,
                    "downDistanceText": frame.down,
                    "possession": with_ball.map(|side| &side["team"]["id"]),
                }))
            }
            League::Mlb => {
                let on = |base: usize| {
                    frame
                        .on
                        .as_ref()
                        .map(|on| on.as_bytes().get(base) == Some(&b'1'))
                };
                Some(json!({
                    "lastPlay": last_play,
                    "outs": frame.outs,
                    "balls": frame.balls,
                    "strikes": frame.strikes,
                    "onFirst": on(0),
                    "onSecond": on(1),
                    "onThird": on(2),
                }))
            }
            _ => Some(json!({"lastPlay": last_play})),
        }
    }

    fn team_entries(&self) -> impl Iterator<Item = Value> {
        self.sides().map(|side| {
            let mut team = side["team"].clone();
            let logo = |key: &str, kind: &str| {
                let href = side["team"][key].as_str()?;
                Some(json!({"href": href, "rel": ["full", kind]}))
            };
            let logos: Vec<Value> = [logo("logoDark", "dark"), logo("logo", "default")]
                .into_iter()
                .flatten()
                .collect();
            team["logos"] = json!(logos);
            json!({"team": team})
        })
    }
}

fn timestamp(ms: u64) -> String {
    let moment = OffsetDateTime::from_unix_timestamp((ms / 1000) as i64)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        moment.year(),
        u8::from(moment.month()),
        moment.day(),
        moment.hour(),
        moment.minute(),
        moment.second()
    )
}

// ---- playback ----

#[derive(Clone, Debug)]
pub struct Scene {
    pub recording: Recording,
    pub speed: f64,
    pub before: Duration,
    pub after: Duration,
    pub skip: Duration,
}

impl Scene {
    fn game_ms(&self) -> u64 {
        let recorded = self.recording.end() - self.recording.start;
        (recorded as f64 / self.speed.max(0.001)) as u64
    }

    fn event(&self, origin: u64, looping: bool, now: u64) -> Value {
        let before = self.before.as_millis() as u64;
        let cycle = (before + self.game_ms() + self.after.as_millis() as u64).max(1);
        let elapsed = now.saturating_sub(origin) + self.skip.as_millis() as u64;
        let elapsed = if looping { elapsed % cycle } else { elapsed };
        let shown_start = (now + before).saturating_sub(elapsed);
        let moment = match elapsed.checked_sub(before) {
            Some(played) => self.recording.start + (played as f64 * self.speed) as u64,
            None => 0,
        };
        self.recording.event_at(moment, shown_start)
    }
}

pub struct Replay {
    scenes: Arc<Vec<Scene>>,
    clock: Clock,
    origin: u64,
    looping: bool,
}

impl Replay {
    pub fn once(scenes: Vec<Scene>, clock: Clock) -> Self {
        Self::build(scenes, clock, false)
    }

    pub fn looping(scenes: Vec<Scene>, clock: Clock) -> Self {
        Self::build(scenes, clock, true)
    }

    fn build(scenes: Vec<Scene>, clock: Clock, looping: bool) -> Self {
        Self {
            scenes: Arc::new(scenes),
            origin: clock(),
            clock,
            looping,
        }
    }

    pub fn demo(clock: Clock) -> anyhow::Result<(Self, Vec<TeamKey>)> {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        let scene = |text: &str, speed: f64, skip: u64| {
            anyhow::Ok(Scene {
                recording: Recording::parse(text)?,
                speed,
                before: minutes(2),
                after: minutes(2),
                skip: minutes(skip),
            })
        };
        let scenes = vec![
            scene(DEMO_NFL, 6.0, 12)?,
            scene(DEMO_MLB, 4.0, 10)?,
            scene(DEMO_MLS, 6.0, 0)?,
        ];
        let teams = scenes
            .iter()
            .filter_map(|scene| scene.recording.teams().into_iter().next())
            .collect();
        Ok((Self::looping(scenes, clock), teams))
    }

    fn reply(&self, url: &str) -> Reply {
        let asked = League::ALL.into_iter().find_map(|league| {
            let (_, what) = url.split_once(&format!("/{}/", league.path()))?;
            Some((league, what))
        });
        let scenes = |league| {
            self.scenes
                .iter()
                .filter(move |scene| scene.recording.league == league)
        };
        match asked {
            Some((league, "scoreboard")) => {
                let now = (self.clock)();
                let events: Vec<Value> = scenes(league)
                    .map(|scene| scene.event(self.origin, self.looping, now))
                    .collect();
                (200, json!({"events": events}))
            }
            Some((league, "teams")) => {
                let teams: Vec<Value> = scenes(league)
                    .flat_map(|scene| scene.recording.team_entries())
                    .collect();
                (200, json!({"sports": [{"leagues": [{"teams": teams}]}]}))
            }
            _ => (404, Value::Null),
        }
    }
}

impl Fetch for Replay {
    fn fetch(&self, url: String, _params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        let reply = self.reply(&url);
        async move { Ok(reply) }.boxed()
    }
}
