use super::{
    League, TeamKey,
    colors::{self, TeamColors},
    espn::{Competitor, Event, Phase, TeamEntry},
    model::{Game, Health, Side, Source, State},
    timeline::Timeline,
};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;
use time::{Date, OffsetDateTime};

pub const BEFORE_START: u64 = 30 * MINUTE;
pub const AFTER_FINAL: u64 = 15 * MINUTE;
pub const DELAY_SHOWN: u64 = HOUR;
pub const STALE_SHOWN: u64 = 5 * MINUTE;
pub const VIEWER_POLL: Duration = Duration::from_secs(10);
pub const IDLE_POLL: Duration = Duration::from_secs(60);

const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const LEAGUE_SPACING: u64 = 10 * SECOND;
const SCHEDULE_REFRESH: u64 = 6 * HOUR;
const TEAMS_REFRESH: u64 = 24 * HOUR;
const WATCH_REFRESH: u64 = 10 * MINUTE;
const TEAMS_PAUSE: u64 = 5 * SECOND;
const RETRY_FIRST: u64 = MINUTE;
const RETRY_MAX: u64 = 10 * MINUTE;
const OUTAGE_PAUSE_MAX: u64 = MINUTE;
const REFUSAL_PAUSE_MAX: u64 = 5 * MINUTE;
const FAILURES_FORGOTTEN: u64 = 5 * MINUTE;
const LATE_START_SHOWN: u64 = 3 * HOUR;
const START_WATCHED: u64 = 24 * HOUR;
const PLAY_WATCHED: u64 = 36 * HOUR;
const STALE_WHEN_FAILING: u64 = 30 * SECOND;
const STALE_WHEN_SILENT: u64 = 90 * SECOND;
const DAY_OFFSET: u64 = 5 * HOUR;
const LOOK_BACK: u64 = 12 * HOUR;
const LOOK_AHEAD: u64 = 7 * HOUR;

const _: () = assert!(super::TIMEOUT.as_secs() + 1 < LEAGUE_SPACING / SECOND);

// ---- polling policy ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Audience {
    #[default]
    Nobody,
    Connected,
    Viewing,
}

pub fn poll_interval(window_open: bool, audience: Audience) -> Option<Duration> {
    match (window_open, audience) {
        (false, _) | (_, Audience::Nobody) => None,
        (true, Audience::Connected) => Some(IDLE_POLL),
        (true, Audience::Viewing) => Some(VIEWER_POLL),
    }
}

// ---- days ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Day(Date);

impl Day {
    pub fn at(ms: u64) -> Self {
        let seconds = ms.saturating_sub(DAY_OFFSET) / 1000;
        let moment = OffsetDateTime::from_unix_timestamp(seconds as i64);
        Self(moment.unwrap_or(OffsetDateTime::UNIX_EPOCH).date())
    }

    pub fn param(self) -> String {
        let (year, month, day) = self.0.to_calendar_date();
        format!("{year:04}{:02}{day:02}", u8::from(month))
    }
}

fn days_around(now: u64) -> BTreeSet<Day> {
    BTreeSet::from([
        Day::at(now.saturating_sub(LOOK_BACK)),
        Day::at(now),
        Day::at(now + LOOK_AHEAD),
    ])
}

// ---- tracked games ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Scoreboard(League, Day),
    Teams(League),
}

impl Target {
    pub fn league(self) -> League {
        match self {
            Self::Scoreboard(league, _) | Self::Teams(league) => league,
        }
    }
}

struct Listing {
    teams: Vec<TeamEntry>,
    loaded_at: u64,
}

struct Need {
    at: u64,
    target: Target,
    window_open: bool,
}

struct Tracked {
    event: Event,
    day: Day,
    seen_at: u64,
    unfinished_at: Option<u64>,
    final_since: Option<u64>,
    delayed_since: Option<u64>,
}

impl Tracked {
    fn update(previous: Option<&Tracked>, event: Event, day: Day, asked_at: u64, now: u64) -> Self {
        let recent = previous
            .and_then(|p| p.unfinished_at)
            .filter(|at| asked_at.saturating_sub(*at) <= AFTER_FINAL)
            .map(|_| now);
        let opens = event.start.saturating_sub(BEFORE_START);
        let finished = event.phase == Phase::Post;
        Self {
            final_since: if finished {
                previous.and_then(|p| p.final_since).or(recent)
            } else {
                None
            },
            delayed_since: match event.phase {
                Phase::Delayed { may_resume_soon } => previous
                    .and_then(|p| p.delayed_since)
                    .or(recent)
                    .or(Some(if may_resume_soon { now } else { opens })),
                _ => None,
            },
            unfinished_at: if finished {
                previous.and_then(|p| p.unfinished_at)
            } else {
                Some(asked_at)
            },
            event,
            day,
            seen_at: asked_at,
        }
    }

    fn window(&self) -> Option<(u64, u64)> {
        let start = self.event.start;
        let opens = start.saturating_sub(BEFORE_START);
        match self.event.phase {
            Phase::Pre if !self.event.start_known => None,
            Phase::Pre => Some((opens, start + LATE_START_SHOWN)),
            Phase::Live => Some((0, start + PLAY_WATCHED)),
            Phase::Post => self.final_since.map(|at| (at, at + AFTER_FINAL)),
            Phase::Delayed { .. } => {
                let since = self.delayed_since?.max(opens);
                Some((opens, since + DELAY_SHOWN))
            }
        }
    }

    fn in_window(&self, now: u64) -> bool {
        self.window()
            .is_some_and(|(opens, closes)| (opens..closes).contains(&now))
    }

    fn watched(&self, now: u64) -> bool {
        let limit = match self.event.phase {
            Phase::Pre => START_WATCHED,
            Phase::Delayed { .. } if !self.event.called_off => PLAY_WATCHED,
            _ => return false,
        };
        (self.event.start..self.event.start + limit).contains(&now)
    }

    fn stale_after(failing: bool) -> u64 {
        if failing {
            STALE_WHEN_FAILING
        } else {
            STALE_WHEN_SILENT
        }
    }

    fn staleness(&self, failing: bool, elapsed: u64) -> Staleness {
        if self.event.phase == Phase::Post {
            return Staleness::Fresh;
        }
        match elapsed.saturating_sub(self.seen_at) {
            age if age >= STALE_SHOWN => Staleness::Gone,
            age if age >= Self::stale_after(failing) => Staleness::Stale(age),
            _ => Staleness::Fresh,
        }
    }
}

enum Staleness {
    Fresh,
    Stale(u64),
    Gone,
}

#[derive(Default)]
struct Attempts {
    tried_at: Option<u64>,
    unanswered: bool,
    failures: u32,
    changed_at: Option<u64>,
    error: Option<String>,
}

impl Attempts {
    fn forget_failure(&mut self) {
        if self.failures > 0 {
            *self = Self {
                tried_at: self.tried_at,
                unanswered: true,
                ..Self::default()
            };
        }
    }

    fn retry_after(&self) -> u64 {
        if self.unanswered {
            return LEAGUE_SPACING;
        }
        let doublings = self.failures.saturating_sub(1).min(8);
        (RETRY_FIRST << doublings).min(RETRY_MAX)
    }
}

#[derive(Default)]
pub struct Failure {
    pub error: String,
    pub refused: bool,
    pub told_to_wait: Option<u64>,
}

fn doubled(times: u32, longest: u64) -> u64 {
    (LEAGUE_SPACING << times.min(8)).min(longest)
}

#[derive(Default)]
struct Pause {
    failures: u32,
    refusals: u32,
    scoreboards_until: u64,
    everything_until: u64,
}

impl Pause {
    fn grow(&mut self, asked_at: u64, refused: bool) {
        let ended = self.scoreboards_until.max(self.everything_until);
        if asked_at > ended + FAILURES_FORGOTTEN {
            self.forget_failures();
        }
        let mut wait = doubled(self.failures, OUTAGE_PAUSE_MAX);
        self.failures = self.failures.saturating_add(1);
        if refused {
            wait = wait.max(doubled(self.refusals, REFUSAL_PAUSE_MAX));
            self.refusals = self.refusals.saturating_add(1);
        }
        self.scoreboards_until = asked_at + wait;
    }

    fn forget_failures(&mut self) {
        *self = Self {
            everything_until: self.everything_until,
            ..Self::default()
        };
    }

    fn obey(&mut self, asked_at: u64, told_to_wait: u64) {
        let until = asked_at + told_to_wait.min(REFUSAL_PAUSE_MAX);
        self.everything_until = self.everything_until.max(until);
    }
}

#[derive(Default)]
pub struct Tracker {
    followed: Vec<TeamKey>,
    teams: HashMap<League, Listing>,
    games: HashMap<(League, String), Tracked>,
    attempts: HashMap<Target, Attempts>,
    asked_at: HashMap<League, u64>,
    pauses: HashMap<League, Pause>,
    refused: HashMap<League, (u64, String)>,
    time: Timeline,
}

impl Tracker {
    pub fn follow(&mut self, teams: Vec<TeamKey>) {
        self.followed.clear();
        for team in teams {
            if !self.followed.contains(&team) {
                self.followed.push(team);
            }
        }
        let leagues = self.leagues();
        for (target, attempts) in &mut self.attempts {
            if !leagues.contains(&target.league()) {
                attempts.forget_failure();
            }
        }
        for (league, pause) in &mut self.pauses {
            if !leagues.contains(league) {
                pause.forget_failures();
            }
        }
    }

    pub fn followed(&self) -> &[TeamKey] {
        &self.followed
    }

    fn leagues(&self) -> BTreeSet<League> {
        self.followed.iter().map(|team| team.league).collect()
    }

    fn entry(&self, league: League, team_id: &str) -> Option<&TeamEntry> {
        self.teams(league)?.iter().find(|t| t.id == team_id)
    }

    fn key(&self, league: League, side: &Competitor) -> Option<TeamKey> {
        if let Some(listed) = self.entry(league, &side.team_id) {
            return TeamKey::new(league, &listed.abbr);
        }
        let key = TeamKey::new(league, &side.abbr);
        let listed = self.teams(league).unwrap_or_default();
        let taken = listed
            .iter()
            .any(|team| TeamKey::new(league, &team.abbr) == key);
        key.filter(|_| !taken)
    }

    fn rank(&self, league: League, event: &Event) -> Option<usize> {
        [&event.away, &event.home]
            .into_iter()
            .filter_map(|side| {
                let key = self.key(league, side)?;
                self.followed.iter().position(|team| *team == key)
            })
            .min()
    }

    fn followed_games(&self) -> impl Iterator<Item = (usize, League, &Tracked)> {
        self.games.iter().filter_map(|((league, _), tracked)| {
            Some((self.rank(*league, &tracked.event)?, *league, tracked))
        })
    }

    // ---- the time ----

    pub fn observe(&mut self, now: u64, uptime: u64) {
        let set_back = self.time.advance(now, uptime);
        if set_back == 0 {
            return;
        }
        let moments = self
            .games
            .values_mut()
            .flat_map(|game| [&mut game.final_since, &mut game.delayed_since])
            .chain(self.attempts.values_mut().map(|a| &mut a.changed_at));
        for at in moments.flatten().filter(|at| **at > now) {
            *at = at.saturating_sub(set_back).min(now);
        }
    }

    pub fn elapsed(&self) -> u64 {
        self.time.elapsed()
    }

    // ---- what to fetch, and when ----

    fn needs(&self, audience: Audience) -> Vec<Need> {
        let now = self.time.wall();
        if audience == Audience::Nobody {
            return Vec::new();
        }
        let mut needs = Vec::new();
        let games: Vec<_> = self.followed_games().collect();
        let polled = self.polled_days(now);
        for league in self.leagues() {
            let pause = self.pauses.get(&league);
            let (paused_until, held_until) =
                pause.map_or((0, 0), |p| (p.scoreboards_until, p.everything_until));
            needs.push(Need {
                at: self.teams_due(league).max(held_until),
                target: Target::Teams(league),
                window_open: false,
            });
            let mut days = days_around(now);
            days.extend(polled.iter().filter_map(|target| match target {
                Target::Scoreboard(l, day) if *l == league => Some(*day),
                _ => None,
            }));
            let asked_at = self.asked_at.get(&league);
            let league_free_at = asked_at
                .map_or(0, |at| at + LEAGUE_SPACING)
                .max(paused_until)
                .max(held_until);
            for day in days {
                let on_day: Vec<&Tracked> = games
                    .iter()
                    .filter(|(_, l, game)| *l == league && game.day == day)
                    .map(|(.., game)| *game)
                    .collect();
                let target = Target::Scoreboard(league, day);
                let due = self.scoreboard_due(target, &on_day, audience);
                needs.push(Need {
                    at: due.max(league_free_at),
                    target,
                    window_open: on_day.iter().any(|game| game.in_window(now)),
                });
            }
        }
        needs
    }

    fn polled_days(&self, now: u64) -> BTreeSet<Target> {
        self.followed_games()
            .filter(|(.., game)| game.in_window(now) || game.watched(now))
            .map(|(_, league, game)| Target::Scoreboard(league, game.day))
            .collect()
    }

    fn teams_due(&self, league: League) -> u64 {
        let expires = self
            .teams
            .get(&league)
            .map_or(0, |listing| listing.loaded_at + TEAMS_REFRESH);
        let retry = self
            .attempts
            .get(&Target::Teams(league))
            .and_then(|attempts| Some(attempts.tried_at? + attempts.retry_after()));
        expires.max(retry.unwrap_or(0))
    }

    fn scoreboard_due(&self, target: Target, games: &[&Tracked], audience: Audience) -> u64 {
        let now = self.time.wall();
        let Some(attempts) = self.attempts.get(&target) else {
            return 0;
        };
        let Some(tried_at) = attempts.tried_at else {
            return 0;
        };
        let (mut open, mut watched, mut next_opening) = (false, false, None);
        for game in games {
            open |= game.in_window(now);
            watched |= game.watched(now);
            let opens = game.window().map(|(opens, _)| opens);
            let ahead = opens
                .and_then(|at| at.checked_sub(now))
                .filter(|wait| *wait > 0);
            next_opening = ahead.into_iter().chain(next_opening).min();
        }
        let wait = match poll_interval(open, audience) {
            Some(interval) => interval.as_millis() as u64,
            None if attempts.unanswered || attempts.failures > 0 => attempts.retry_after(),
            None if watched => WATCH_REFRESH,
            None => SCHEDULE_REFRESH,
        };
        let due = tried_at + wait;
        next_opening.map_or(due, |wait| due.min(self.elapsed() + wait))
    }

    pub fn begin(&mut self, audience: Audience) -> Vec<Target> {
        let now = self.time.wall();
        let elapsed = self.elapsed();
        let mut due = self.needs(audience);
        due.retain(|need| need.at <= elapsed);
        due.sort_by_key(|need| self.turn(need));
        let mut asked = BTreeSet::new();
        due.retain(|need| match need.target {
            Target::Scoreboard(league, _) => asked.insert(league),
            Target::Teams(_) => true,
        });
        let mut asked_again = self.polled_days(now);
        asked_again.extend(self.attempts.keys().filter(|target| match target {
            Target::Scoreboard(_, day) => days_around(now).contains(day),
            Target::Teams(_) => true,
        }));
        self.attempts
            .retain(|target, _| asked_again.contains(target));
        for need in &due {
            let attempts = self.attempts.entry(need.target).or_default();
            attempts.tried_at = Some(elapsed);
            attempts.unanswered = true;
            if let Target::Scoreboard(league, _) = need.target {
                self.asked_at.insert(league, elapsed);
            }
        }
        due.into_iter().map(|need| need.target).collect()
    }

    fn turn(&self, need: &Need) -> (u64, bool, bool) {
        let tried_at = self.attempts.get(&need.target).and_then(|a| a.tried_at);
        let long_ago = self.elapsed().saturating_sub(IDLE_POLL.as_millis() as u64);
        let today =
            matches!(need.target, Target::Scoreboard(_, day) if day == Day::at(self.time.wall()));
        (
            tried_at.unwrap_or(0).max(long_ago),
            !need.window_open,
            !today,
        )
    }

    pub fn next_wake(&self, audience: Audience) -> Option<u64> {
        if audience == Audience::Nobody || self.followed.is_empty() {
            return None;
        }
        let (now, elapsed) = (self.time.wall(), self.elapsed());
        let needs = self.needs(audience);
        let fetches = needs.iter().map(|need| need.at.saturating_sub(elapsed));
        let mut waits = Vec::new();
        for (_, league, game) in self.followed_games() {
            let (opens, closes) = game.window().unwrap_or((0, 0));
            waits.extend([opens, closes].map(|at| at.saturating_sub(now)));
            if game.in_window(now) && game.event.phase != Phase::Post {
                let stale_after = Tracked::stale_after(self.failing(league, game.day));
                let ages = [stale_after, STALE_SHOWN];
                waits.extend(ages.map(|age| (game.seen_at + age).saturating_sub(elapsed)));
            }
        }
        let changes = waits.into_iter().filter(|wait| *wait > 0);
        fetches.chain(changes).min().map(|wait| now + wait)
    }

    // ---- replies ----

    fn wanted(&self, target: Target) -> bool {
        self.followed.iter().any(|t| t.league == target.league())
    }

    fn settle(&mut self, target: Target, error: Option<String>, asked_at: u64) {
        if !self.wanted(target) {
            return;
        }
        let now = self.time.wall();
        let attempts = self.attempts.entry(target).or_default();
        let was_failing = attempts.failures > 0;
        if attempts.changed_at.is_none() || was_failing != error.is_some() {
            attempts.changed_at = Some(now);
        }
        attempts.tried_at = attempts.tried_at.max(Some(asked_at));
        attempts.unanswered = false;
        attempts.failures = match error {
            Some(_) => attempts.failures.saturating_add(1),
            None => 0,
        };
        attempts.error = error;
    }

    pub fn failed(&mut self, target: Target, failure: Failure, asked_at: u64) {
        if self.wanted(target) {
            let pause = self.pauses.entry(target.league()).or_default();
            if matches!(target, Target::Scoreboard(..)) {
                pause.grow(asked_at, failure.refused);
            }
            if let Some(wait) = failure.told_to_wait {
                pause.obey(asked_at, wait);
            }
        }
        if let Target::Teams(league) = target {
            let refused_at = self.elapsed();
            self.refused
                .insert(league, (refused_at, failure.error.clone()));
        }
        self.settle(target, Some(failure.error), asked_at);
    }

    pub fn teams_loaded(&mut self, league: League, teams: Vec<TeamEntry>, asked_at: u64) {
        self.refused.remove(&league);
        let loaded_at = asked_at;
        self.teams.insert(league, Listing { teams, loaded_at });
        self.settle(Target::Teams(league), None, asked_at);
    }

    pub fn scoreboard_loaded(
        &mut self,
        league: League,
        day: Day,
        events: Vec<Event>,
        asked_at: u64,
    ) {
        let target = Target::Scoreboard(league, day);
        if !self.wanted(target) {
            return;
        }
        self.settle(target, None, asked_at);
        self.pauses.remove(&league);
        let now = self.time.wall();
        let listed: BTreeSet<String> = events.iter().map(|e| e.id.clone()).collect();
        self.games.retain(|(l, id), game| {
            let vanished = *l == league && game.day == day && !listed.contains(id);
            !vanished || (game.event.phase != Phase::Pre && game.in_window(now))
        });
        for event in events {
            let key = (league, event.id.clone());
            let tracked = Tracked::update(self.games.get(&key), event, day, asked_at, now);
            self.games.insert(key, tracked);
        }
        let oldest = Day::at(now.saturating_sub(PLAY_WATCHED + LOOK_BACK));
        self.games.retain(|_, game| game.day >= oldest);
    }

    // ---- answers ----

    fn failing(&self, league: League, day: Day) -> bool {
        self.attempts
            .get(&Target::Scoreboard(league, day))
            .is_some_and(|attempts| attempts.failures > 0)
    }

    pub fn games(&self) -> Vec<Game> {
        let (now, elapsed) = (self.time.wall(), self.elapsed());
        let mut shown: Vec<_> = self
            .followed_games()
            .filter(|(_, _, game)| game.in_window(now))
            .filter_map(|(rank, league, game)| {
                let stale_since = match game.staleness(self.failing(league, game.day), elapsed) {
                    Staleness::Fresh => None,
                    Staleness::Stale(age) => Some(now.saturating_sub(age)),
                    Staleness::Gone => return None,
                };
                Some((rank, self.view(league, &game.event, stale_since)))
            })
            .collect();
        shown.sort_by(|(a, x), (b, y)| (a, x.start, &x.id).cmp(&(b, y.start, &y.id)));
        shown.into_iter().map(|(_, game)| game).collect()
    }

    fn view(&self, league: League, event: &Event, stale_since: Option<u64>) -> Game {
        let (away, home) = colors::pair(
            self.side_colors(league, &event.away),
            self.side_colors(league, &event.home),
        );
        Game {
            id: format!("{}:{}", league.slug(), event.id),
            league,
            state: match event.phase {
                Phase::Pre => State::Pre,
                Phase::Live => State::In,
                Phase::Post => State::Post,
                Phase::Delayed { .. } => State::Delayed,
            },
            start: event.start,
            period: event.period.clone(),
            clock: event.clock.clone(),
            channel: event.channel.clone(),
            away: self.side(league, &event.away, away),
            home: self.side(league, &event.home, home),
            situation: event.situation.clone(),
            line_score: event.line_score.clone(),
            stale_since,
        }
    }

    fn side_colors(&self, league: League, side: &Competitor) -> TeamColors {
        if side.colors.0.is_some() {
            return side.colors;
        }
        self.entry(league, &side.team_id)
            .map_or(side.colors, |team| team.colors)
    }

    fn side(&self, league: League, side: &Competitor, color: colors::Rgb) -> Side {
        let key = self.key(league, side);
        Side {
            abbr: side.abbr.clone(),
            score: side.score,
            color: colors::hex(color),
            logo_url: key
                .filter(|_| !self.side_logos(league, side).is_empty())
                .map(|key| format!("/sports/logo/{key}")),
            record: side.record.clone(),
            winner: side.winner,
        }
    }

    fn side_logos(&self, league: League, side: &Competitor) -> Vec<String> {
        let listed = self.entry(league, &side.team_id);
        let mut logos = listed.map_or_else(Vec::new, |team| team.logos.clone());
        for logo in &side.logos {
            if !logos.contains(logo) {
                logos.push(logo.clone());
            }
        }
        logos
    }

    pub fn logo_urls(&self, team: &TeamKey) -> Vec<String> {
        let league = team.league;
        let playing = self
            .followed_games()
            .filter(|(_, l, _)| *l == league)
            .flat_map(|(.., game)| [&game.event.away, &game.event.home])
            .find(|side| self.key(league, side).as_ref() == Some(team));
        if let Some(side) = playing {
            return self.side_logos(league, side);
        }
        self.teams(league)
            .into_iter()
            .flatten()
            .find(|entry| TeamKey::new(league, &entry.abbr).as_ref() == Some(team))
            .map_or_else(Vec::new, |entry| entry.logos.clone())
    }

    pub fn teams(&self, league: League) -> Option<&[TeamEntry]> {
        self.teams
            .get(&league)
            .map(|listing| listing.teams.as_slice())
    }

    pub fn teams_are_current(&self, league: League) -> bool {
        self.teams
            .get(&league)
            .is_some_and(|listing| self.elapsed() < listing.loaded_at + TEAMS_REFRESH)
    }

    pub fn teams_refused(&self, league: League) -> Option<&str> {
        let (at, error) = self.refused.get(&league)?;
        (self.elapsed() < at + TEAMS_PAUSE).then_some(error)
    }

    pub fn health(&self) -> Health {
        let scoreboards = || {
            let targets = self.attempts.iter();
            targets.filter_map(|(target, attempts)| {
                matches!(target, Target::Scoreboard(..)).then_some(attempts)
            })
        };
        let failing = scoreboards()
            .filter(|attempts| attempts.failures > 0)
            .min_by_key(|attempts| attempts.changed_at);
        if let Some(attempts) = failing {
            return Health {
                source: Source::Failing,
                since: attempts.changed_at,
                error: attempts.error.clone(),
            };
        }
        Health {
            source: Source::Ok,
            since: scoreboards().filter_map(|a| a.changed_at).max(),
            error: None,
        }
    }
}
