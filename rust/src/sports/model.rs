use super::League;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Pre,
    In,
    Post,
    Delayed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HomeAway {
    Away,
    Home,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Side {
    pub abbr: String,
    pub score: Option<u32>,
    pub color: String,
    pub logo_url: Option<String>,
    pub record: Option<String>,
    pub winner: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Situation {
    pub text: String,
    pub possession: Option<HomeAway>,
    pub bases: Option<[bool; 3]>,
    pub outs: Option<u8>,
    pub balls: Option<u8>,
    pub strikes: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LineScore {
    pub labels: Vec<String>,
    pub away: Vec<Option<u32>>,
    pub home: Vec<Option<u32>>,
    pub totals: Option<Totals>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Totals {
    pub labels: [&'static str; 3],
    pub away: [u32; 3],
    pub home: [u32; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Game {
    pub id: String,
    pub league: League,
    pub state: State,
    pub start: u64,
    pub period: Option<String>,
    pub clock: Option<String>,
    pub channel: Option<String>,
    pub away: Side,
    pub home: Side,
    pub situation: Option<Situation>,
    pub line_score: Option<LineScore>,
    pub stale_since: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Ok,
    Failing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Health {
    pub source: Source,
    pub since: Option<u64>,
    pub error: Option<String>,
}
