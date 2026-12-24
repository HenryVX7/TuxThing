mod colors;
mod espn;
mod http;
mod model;
pub mod replay;
mod timeline;
mod tracker;

pub use model::{Game, Health, HomeAway, LineScore, Side, Situation, Source, State, Totals};
pub use tracker::{Audience, IDLE_POLL, VIEWER_POLL, poll_interval};

pub use crate::lyrics::{Fetch, Params, Reply};
use anyhow::{Context, anyhow, bail, ensure};
use futures_util::future::join_all;
use http::{GzipFetch, Refused};
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use timeline::Uptime;
use tracker::{Failure, Target, Tracker};

pub const API: &str = "https://site.api.espn.com/apis/site/v2/sports";
pub const TIMEOUT: Duration = Duration::from_secs(8);
pub const MAX_TEAMS: usize = 30;
const ABBR_MAX: usize = 6;

// ---- leagues and teams ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum League {
    Nfl,
    Nba,
    Mlb,
    Nhl,
    Mls,
    Wnba,
}

impl League {
    pub const ALL: [League; 6] = [
        League::Nfl,
        League::Nba,
        League::Mlb,
        League::Nhl,
        League::Mls,
        League::Wnba,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Nfl => "nfl",
            Self::Nba => "nba",
            Self::Mlb => "mlb",
            Self::Nhl => "nhl",
            Self::Mls => "mls",
            Self::Wnba => "wnba",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Nfl => "football/nfl",
            Self::Nba => "basketball/nba",
            Self::Mlb => "baseball/mlb",
            Self::Nhl => "hockey/nhl",
            Self::Mls => "soccer/usa.1",
            Self::Wnba => "basketball/wnba",
        }
    }
}

impl FromStr for League {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> anyhow::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|league| league.slug().eq_ignore_ascii_case(text.trim()))
            .context("unknown league")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TeamKey {
    league: League,
    abbr: String,
}

impl TeamKey {
    pub fn new(league: League, abbr: &str) -> Option<Self> {
        let abbr = abbr.trim().to_ascii_lowercase();
        let valid =
            (1..=ABBR_MAX).contains(&abbr.len()) && abbr.bytes().all(|b| b.is_ascii_alphanumeric());
        valid.then_some(Self { league, abbr })
    }

    pub fn league(&self) -> League {
        self.league
    }
}

impl fmt::Display for TeamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.league.slug(), self.abbr)
    }
}

impl FromStr for TeamKey {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> anyhow::Result<Self> {
        let (league, abbr) = text.trim().split_once('/').context("not <league>/<team>")?;
        Self::new(league.parse()?, abbr).context("not a team abbreviation")
    }
}

impl Serialize for TeamKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TeamList {
    pub teams: Vec<TeamKey>,
    pub ignored: Vec<String>,
}

pub fn parse_team_list(text: &str) -> TeamList {
    let mut list = TeamList::default();
    for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        match entry.parse::<TeamKey>() {
            Ok(team) if list.teams.contains(&team) => {}
            Ok(team) if list.teams.len() < MAX_TEAMS => list.teams.push(team),
            _ => list.ignored.push(entry.to_owned()),
        }
    }
    list
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Team {
    pub key: TeamKey,
    pub abbr: String,
    pub name: String,
}

// ---- the source ----

pub struct Sports {
    fetch: Arc<dyn Fetch>,
    api: String,
    timeout: Duration,
    uptime: Uptime,
    tracker: Mutex<Tracker>,
}

impl Sports {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self::with_fetch(
            Arc::new(GzipFetch::new(TIMEOUT)?),
            API,
            TIMEOUT,
        ))
    }

    pub fn with_fetch(fetch: Arc<dyn Fetch>, api: &str, timeout: Duration) -> Self {
        Self {
            fetch,
            api: api.trim_end_matches('/').to_owned(),
            timeout,
            uptime: timeline::uptime(),
            tracker: Mutex::default(),
        }
    }

    fn tracker(&self) -> MutexGuard<'_, Tracker> {
        self.tracker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tracker_at(&self, now: u64) -> MutexGuard<'_, Tracker> {
        let mut tracker = self.tracker();
        tracker.observe(now, (self.uptime)());
        tracker
    }

    pub fn follow(&self, teams: Vec<TeamKey>) {
        self.tracker().follow(teams);
    }

    pub fn followed(&self) -> Vec<TeamKey> {
        self.tracker().followed().to_vec()
    }

    pub async fn poll(&self, audience: Audience, now: u64) {
        let (due, asked_at) = {
            let mut tracker = self.tracker_at(now);
            (tracker.begin(audience), tracker.elapsed())
        };
        join_all(due.into_iter().map(|target| self.refresh(target, asked_at))).await;
    }

    pub fn next_wake(&self, audience: Audience, now: u64) -> Option<u64> {
        self.tracker_at(now).next_wake(audience)
    }

    pub fn games(&self, now: u64) -> Vec<Game> {
        self.tracker_at(now).games()
    }

    pub fn health(&self) -> Health {
        self.tracker().health()
    }

    pub async fn teams(&self, league: League, now: u64) -> anyhow::Result<Vec<Team>> {
        let (current, refused, asked_at) = {
            let tracker = self.tracker_at(now);
            let refused = tracker.teams_refused(league).map(str::to_owned);
            let current = tracker.teams_are_current(league);
            (current, refused, tracker.elapsed())
        };
        let loaded = match refused {
            _ if current => Ok(()),
            Some(error) => Err(anyhow!(error)),
            None => self.refresh(Target::Teams(league), asked_at).await,
        };
        match self.listed(league) {
            Some(teams) => Ok(teams),
            None => loaded.map(|()| Vec::new()),
        }
    }

    pub fn listed(&self, league: League) -> Option<Vec<Team>> {
        let tracker = self.tracker();
        let mut teams: Vec<Team> = tracker
            .teams(league)?
            .iter()
            .filter_map(|team| {
                Some(Team {
                    key: TeamKey::new(league, &team.abbr)?,
                    abbr: team.abbr.clone(),
                    name: team.name.clone(),
                })
            })
            .collect();
        teams.sort_by(|a, b| a.name.cmp(&b.name));
        Some(teams)
    }

    pub fn logo_urls(&self, team: &TeamKey) -> Vec<String> {
        self.tracker().logo_urls(team)
    }

    async fn refresh(&self, target: Target, asked_at: u64) -> anyhow::Result<()> {
        let began = (self.uptime)();
        let loaded = self.load(target, asked_at).await;
        if let Err(error) = &loaded {
            log::warn!(
                "Sports: {} not refreshed: {error:#}",
                target.league().slug()
            );
            let refused = error.downcast_ref::<Refused>();
            let told_to_wait = refused.and_then(|refused| refused.retry_after).map(|wait| {
                let answered = (self.uptime)().saturating_sub(began);
                (wait.as_millis() as u64).saturating_add(answered)
            });
            let failure = Failure {
                error: format!("{error:#}"),
                refused: refused.is_some_and(|refused| matches!(refused.status, 403 | 429)),
                told_to_wait,
            };
            self.tracker().failed(target, failure, asked_at);
        }
        loaded
    }

    async fn load(&self, target: Target, asked_at: u64) -> anyhow::Result<()> {
        match target {
            Target::Teams(league) => {
                let teams = espn::teams(&self.get(league, "teams", Vec::new()).await?)?;
                self.tracker().teams_loaded(league, teams, asked_at);
            }
            Target::Scoreboard(league, day) => {
                let params = vec![("dates", day.param())];
                let reply = self.get(league, "scoreboard", params).await?;
                let events = espn::scoreboard(league, &reply)?;
                self.tracker()
                    .scoreboard_loaded(league, day, events, asked_at);
            }
        }
        Ok(())
    }

    async fn get(&self, league: League, what: &str, params: Params) -> anyhow::Result<Value> {
        let url = format!("{}/{}/{what}", self.api, league.path());
        let limit = self.timeout + Duration::from_secs(1);
        let Ok(reply) = tokio::time::timeout(limit, self.fetch.fetch(url, params)).await else {
            bail!("ESPN did not answer in time");
        };
        let (status, body) = reply?;
        ensure!(
            status == 200,
            Refused {
                status,
                retry_after: None
            }
        );
        Ok(body)
    }
}

#[cfg(test)]
fn fixture_text(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/sports/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[cfg(test)]
fn fixture(name: &str) -> Value {
    serde_json::from_str(&fixture_text(name)).unwrap()
}

#[cfg(test)]
mod tests;
