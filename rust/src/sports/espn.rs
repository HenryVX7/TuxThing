use super::{
    League,
    colors::{self, TeamColors},
    model::{HomeAway, LineScore, Situation, Totals},
};
use anyhow::{Context, ensure};
use serde_json::Value;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use time::{Date, Month, Time};

const TEXT_MAX: usize = 80;
const COLUMNS_MAX: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Pre,
    Live,
    Post,
    Delayed { may_resume_soon: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Competitor {
    pub team_id: String,
    pub abbr: String,
    pub score: Option<u32>,
    pub record: Option<String>,
    pub colors: TeamColors,
    pub logos: Vec<String>,
    pub winner: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub id: String,
    pub start: u64,
    pub start_known: bool,
    pub phase: Phase,
    pub called_off: bool,
    pub period: Option<String>,
    pub clock: Option<String>,
    pub channel: Option<String>,
    pub away: Competitor,
    pub home: Competitor,
    pub situation: Option<Situation>,
    pub line_score: Option<LineScore>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TeamEntry {
    pub id: String,
    pub abbr: String,
    pub name: String,
    pub colors: TeamColors,
    pub logos: Vec<String>,
}

// ---- replies ----

pub fn scoreboard(league: League, body: &Value) -> anyhow::Result<Vec<Event>> {
    let events = body["events"]
        .as_array()
        .context("ESPN's scoreboard has no list of events")?;
    let parsed: Vec<Event> = events.iter().filter_map(|e| event(league, e)).collect();
    ensure!(
        events.is_empty() || !parsed.is_empty(),
        "none of the games on ESPN's scoreboard could be read"
    );
    Ok(parsed)
}

pub fn teams(body: &Value) -> anyhow::Result<Vec<TeamEntry>> {
    let teams = body["sports"][0]["leagues"][0]["teams"]
        .as_array()
        .context("ESPN's team list has no teams")?;
    let parsed: Vec<TeamEntry> = teams.iter().filter_map(|t| team(&t["team"])).collect();
    ensure!(!parsed.is_empty(), "ESPN's team list could not be read");
    Ok(parsed)
}

fn team(team: &Value) -> Option<TeamEntry> {
    let logos = team["logos"].as_array().map_or(&[][..], Vec::as_slice);
    let logo = |kind: &str| {
        logos.iter().find_map(|logo| {
            let rel = logo["rel"].as_array()?;
            (rel.len() == 2 && rel.iter().any(|r| r == kind)).then(|| logo_url(&logo["href"]))?
        })
    };
    Some(TeamEntry {
        id: text(&team["id"])?,
        abbr: text(&team["abbreviation"])?,
        name: text(&team["displayName"])?,
        colors: team_colors(team),
        logos: logo("dark").into_iter().chain(logo("default")).collect(),
    })
}

fn event(league: League, event: &Value) -> Option<Event> {
    let game = &event["competitions"][0];
    let status = Status::read(game)?;
    let phase = status.phase()?;
    let side = |wanted: &str| {
        let mut found = game["competitors"]
            .as_array()?
            .iter()
            .filter(|c| c["homeAway"] == wanted);
        found.next().filter(|_| found.next().is_none())
    };
    let (away, home) = (side("away")?, side("home")?);
    let scores = (score(&away["score"]), score(&home["score"]));
    let scores = match phase {
        Phase::Pre => (None, None),
        Phase::Live | Phase::Post => (Some(scores.0?), Some(scores.1?)),
        Phase::Delayed { .. } if status.never_began(scores) => (None, None),
        Phase::Delayed { .. } => scores,
    };
    let winners = match phase {
        Phase::Post => winners(away, home, scores),
        _ => (false, false),
    };
    let slug = event["season"]["slug"].as_str().unwrap_or_default();
    let line_score = scores.0.zip(scores.1).and_then(|scores| match league {
        League::Mls => soccer_halves(game, &status, [away, home], scores),
        _ => {
            let postseason = slug == "post-season";
            line_score(league, &status, postseason, [away, home], scores)
        }
    });
    let away = competitor(away, scores.0, winners.0)?;
    let home = competitor(home, scores.1, winners.1)?;
    let playing = phase == Phase::Live && !status.on_break();
    Some(Event {
        id: text(&event["id"])?,
        start: instant(event["date"].as_str()?)?,
        start_known: game["timeValid"].as_bool().unwrap_or(true),
        phase,
        called_off: status.called_off(),
        period: status.period_label(league, phase, slug == "post-season"),
        clock: status
            .clock(league)
            .filter(|_| playing && !status.shootout(league, slug == "post-season")),
        channel: channel(game),
        situation: match (phase, league) {
            (Phase::Live, League::Mls) => soccer_line(game),
            _ if !playing => None,
            (_, League::Nfl) => football_line(game, &away.team_id, &home.team_id),
            (_, League::Mlb) => baseball_line(game),
            (_, League::Nhl) => hockey_line(game),
            _ => plain_line(game),
        },
        line_score,
        away,
        home,
    })
}

fn competitor(side: &Value, score: Option<u32>, winner: bool) -> Option<Competitor> {
    let team = &side["team"];
    Some(Competitor {
        team_id: text(&team["id"])?,
        abbr: text(&team["abbreviation"])?,
        score,
        record: record(&side["records"]),
        colors: team_colors(team),
        logos: logo_url(&team["logoDark"])
            .into_iter()
            .chain(logo_url(&team["logo"]))
            .collect(),
        winner,
    })
}

// ---- fields ----

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn number(value: &Value) -> Option<u32> {
    match value {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (0.0..10_000.0).contains(n))
            .map(|n| n as u32),
        _ => None,
    }
}

fn score(value: &Value) -> Option<u32> {
    number(value).or_else(|| number(&value["displayValue"]))
}

fn winners(away: &Value, home: &Value, scores: (Option<u32>, Option<u32>)) -> (bool, bool) {
    match (away["winner"].as_bool(), home["winner"].as_bool()) {
        (None, None) => (scores.0 > scores.1, scores.1 > scores.0),
        (Some(true), Some(true)) => (false, false),
        (away, home) => (away == Some(true), home == Some(true)),
    }
}

fn record(records: &Value) -> Option<String> {
    let records = records.as_array()?;
    let overall = records
        .iter()
        .find(|r| r["type"] == "total" || r["type"] == "ytd");
    text(&overall.or(records.first())?["summary"])
}

fn team_colors(team: &Value) -> TeamColors {
    let color = |key: &str| team[key].as_str().and_then(colors::parse);
    (color("color"), color("alternateColor"))
}

fn logo_url(value: &Value) -> Option<String> {
    let url = value.as_str()?;
    let path = url.strip_prefix("https://a.espncdn.com/i/teamlogos/")?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/-_.".contains(&b);
    (path.ends_with(".png") && path.bytes().all(plain) && !path.contains(".."))
        .then(|| url.to_owned())
}

fn channel(game: &Value) -> Option<String> {
    let national = game["broadcasts"]
        .as_array()?
        .iter()
        .find(|b| b["market"] == "national")?;
    text(&national["names"][0])
}

pub fn instant(text: &str) -> Option<u64> {
    let (date, clock) = text.strip_suffix('Z')?.split_once('T')?;
    let mut date = date.splitn(3, '-');
    let year = date.next()?.parse().ok()?;
    let month = Month::try_from(date.next()?.parse::<u8>().ok()?).ok()?;
    let day = date.next()?.parse().ok()?;
    let mut clock = clock.split(':');
    let hour = clock.next()?.parse().ok()?;
    let minute = clock.next()?.parse().ok()?;
    let second = match clock.next() {
        Some(seconds) => seconds.split('.').next()?.parse().ok()?,
        None => 0,
    };
    let date = Date::from_calendar_date(year, month, day).ok()?;
    let time = Time::from_hms(hour, minute, second).ok()?;
    let seconds = date.with_time(time).assume_utc().unix_timestamp();
    u64::try_from(seconds).ok().map(|s| s * 1000)
}

fn sentence(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= TEXT_MAX {
        return Some(line);
    }
    let cut: String = line.chars().take(TEXT_MAX - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

fn numbers_up_to(text: &str, max: u32) -> bool {
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|digits| !digits.is_empty())
        .all(|digits| digits.parse::<u32>().is_ok_and(|n| n <= max))
}

fn within(value: &Value, range: RangeInclusive<u32>) -> bool {
    value.is_null() || number(value).is_some_and(|n| range.contains(&n))
}

fn countdown(text: &str) -> Option<&str> {
    let (whole, part, limit) = match text.split_once(':') {
        Some((minutes, seconds)) if seconds.len() == 2 => (minutes, seconds, 20),
        _ => text.split_once('.').map(|(s, tenths)| (s, tenths, 59))?,
    };
    let fits = |text: &str, max: u32| number_in(text).is_some_and(|n| n <= max);
    (fits(whole, limit) && fits(part, 59)).then_some(text)
}

fn match_minute(text: &str) -> Option<String> {
    let mut parts = text.split('+').map(|part| part.strip_suffix('\''));
    let minute = parts.next()?.and_then(number_in)?;
    let added = match parts.next() {
        Some(added) => Some(added.and_then(number_in)?),
        None => None,
    };
    let possible = minute <= 130 && added.is_none_or(|n| n <= 30) && parts.next().is_none();
    possible.then(|| match added {
        Some(added) => format!("{minute}+{added}'"),
        None => format!("{minute}'"),
    })
}

fn number_in(digits: &str) -> Option<u32> {
    let plain = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    plain.then(|| digits.parse().ok())?
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

// ---- status ----

struct Status<'a> {
    state: &'a str,
    name: String,
    detail: &'a str,
    wording: [&'a str; 3],
    completed: Option<bool>,
    period: u32,
    clock: &'a str,
    half: &'a str,
}

impl<'a> Status<'a> {
    fn read(game: &'a Value) -> Option<Self> {
        let status = &game["status"];
        let kind = &status["type"];
        Some(Self {
            state: kind["state"].as_str()?,
            name: kind["name"].as_str().unwrap_or_default().to_uppercase(),
            detail: kind["shortDetail"].as_str().unwrap_or_default().trim(),
            wording: ["description", "detail", "shortDetail"]
                .map(|field| kind[field].as_str().unwrap_or_default()),
            completed: kind["completed"].as_bool(),
            period: number(&status["period"]).unwrap_or(0),
            clock: status["displayClock"].as_str().unwrap_or_default().trim(),
            half: status["periodPrefix"].as_str().unwrap_or_default(),
        })
    }

    fn interruption(&self) -> Option<&'static str> {
        let finished = self.state == "post" && self.completed == Some(true);
        self.named_interruption()
            .or_else(|| self.worded_interruption().filter(|_| !finished))
    }

    fn worded_interruption(&self) -> Option<&'static str> {
        self.wording
            .iter()
            .flat_map(|text| text.split(|c: char| !c.is_ascii_alphabetic()))
            .find_map(|word| match word.to_ascii_lowercase().as_str() {
                "postponed" => Some("Postponed"),
                "suspended" => Some("Suspended"),
                "canceled" | "cancelled" => Some("Canceled"),
                "abandoned" => Some("Abandoned"),
                "delay" | "delayed" => Some("Delayed"),
                _ => None,
            })
    }

    fn named_interruption(&self) -> Option<&'static str> {
        [
            ("POSTPONED", "Postponed"),
            ("SUSPENDED", "Suspended"),
            ("CANCEL", "Canceled"),
            ("ABANDONED", "Abandoned"),
            ("DELAY", "Delayed"),
        ]
        .into_iter()
        .find(|(name, _)| self.name.contains(name))
        .map(|(_, label)| label)
    }

    fn called_off(&self) -> bool {
        matches!(
            self.interruption(),
            Some("Postponed" | "Canceled" | "Abandoned")
        )
    }

    fn phase(&self) -> Option<Phase> {
        if let Some(label) = self.interruption() {
            return Some(Phase::Delayed {
                may_resume_soon: label == "Delayed",
            });
        }
        match self.state {
            "pre" => Some(Phase::Pre),
            "in" => Some(Phase::Live),
            "post" if self.completed != Some(false) => Some(Phase::Post),
            "post" => Some(Phase::Delayed {
                may_resume_soon: false,
            }),
            _ => None,
        }
    }

    fn never_began(&self, scores: (Option<u32>, Option<u32>)) -> bool {
        self.state == "pre"
            || self.period == 0
            || (self.called_off() && scores == (Some(0), Some(0)))
    }

    fn halftime(&self) -> bool {
        self.name.contains("HALFTIME") || matches!(self.detail, "Halftime" | "HT")
    }

    fn period_over(&self) -> bool {
        self.name.contains("END_PERIOD") || self.detail.starts_with("End ")
    }

    fn on_break(&self) -> bool {
        self.halftime() || self.period_over() || matches!(self.inning_half(), Some("Mid" | "End"))
    }

    fn shootout(&self, league: League, postseason: bool) -> bool {
        self.name.contains("SHOOTOUT")
            || (league == League::Nhl && self.period == 5 && !postseason)
            || (league == League::Mls && self.period == 5)
    }

    fn inning_half(&self) -> Option<&'static str> {
        [self.detail.split_whitespace().next(), Some(self.half)]
            .into_iter()
            .flatten()
            .find_map(|word| match word.to_lowercase().as_str() {
                "top" => Some("Top"),
                "mid" | "middle" => Some("Mid"),
                "bot" | "bottom" => Some("Bot"),
                "end" => Some("End"),
                _ => None,
            })
    }

    fn clock(&self, league: League) -> Option<String> {
        match league {
            League::Mlb => None,
            League::Mls => match_minute(self.clock),
            _ => countdown(self.clock).map(str::to_owned),
        }
    }

    fn period_label(&self, league: League, phase: Phase, postseason: bool) -> Option<String> {
        match phase {
            Phase::Pre => None,
            Phase::Delayed { .. } => Some(self.interruption().unwrap_or("Suspended").to_owned()),
            Phase::Post => Some(self.final_label(league, postseason)),
            Phase::Live if self.halftime() => Some("Halftime".to_owned()),
            Phase::Live if league == League::Mlb => {
                let inning = self.possible_period(league).map(ordinal)?;
                Some(match self.inning_half() {
                    Some(half) => format!("{half} {inning}"),
                    None => inning,
                })
            }
            Phase::Live => {
                let period = self.playing_period(league, postseason)?;
                Some(if self.period_over() && league != League::Mls {
                    format!("End {period}")
                } else {
                    period
                })
            }
        }
    }

    fn possible_period(&self, league: League) -> Option<u32> {
        let last = match league {
            League::Mls => 5,
            League::Mlb => 30,
            _ => 15,
        };
        (1..=last).contains(&self.period).then_some(self.period)
    }

    fn playing_period(&self, league: League, postseason: bool) -> Option<String> {
        self.possible_period(league)?;
        if league == League::Mls {
            return Some(
                match self.period {
                    1 => "1st half",
                    2 => "2nd half",
                    _ if self.shootout(league, postseason) => "Penalties",
                    _ => "Extra time",
                }
                .to_owned(),
            );
        }
        Some(match self.period.saturating_sub(regulation(league)) {
            0 => ordinal(self.period),
            _ if self.shootout(league, postseason) => "SO".to_owned(),
            extra => overtime(extra),
        })
    }

    fn final_label(&self, league: League, postseason: bool) -> String {
        let ending = self.detail.strip_prefix("Final").map(|rest| {
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'/';
            rest.len() <= 7 && rest.bytes().all(plain) && numbers_up_to(rest, 30)
        });
        if ending == Some(true) {
            return self.detail.to_owned();
        }
        let detail = self.detail.to_uppercase();
        let extra = match league {
            League::Mls if self.name.contains("PEN") || detail.contains("PEN") => {
                Some("Pens".to_owned())
            }
            League::Mls if self.name.contains("AET") || detail.contains("AET") => {
                Some("ET".to_owned())
            }
            League::Mls => None,
            League::Mlb => self
                .possible_period(league)
                .filter(|inning| *inning > 9)
                .map(|inning| inning.to_string()),
            _ => self
                .playing_period(league, postseason)
                .filter(|p| p.ends_with("OT") || p == "SO"),
        };
        extra.map_or("Final".to_owned(), |extra| format!("Final/{extra}"))
    }
}

fn regulation(league: League) -> u32 {
    match league {
        League::Mlb => 9,
        League::Nhl => 3,
        League::Mls => 2,
        _ => 4,
    }
}

fn overtime(extra: u32) -> String {
    match extra {
        1 => "OT".to_owned(),
        _ => format!("{extra}OT"),
    }
}

// ---- line scores ----

fn column_label(league: League, part: u32, postseason: bool) -> String {
    match part.saturating_sub(regulation(league)) {
        0 => part.to_string(),
        _ if league == League::Mlb => part.to_string(),
        2 if league == League::Nhl && !postseason => "SO".to_owned(),
        extra => overtime(extra),
    }
}

fn parts(side: &Value) -> Option<HashMap<u32, u32>> {
    let mut parts = HashMap::new();
    for entry in side["linescores"].as_array()? {
        let known = parts.insert(number(&entry["period"])?, score(&entry["value"])?);
        if known.is_some() {
            return None;
        }
    }
    Some(parts)
}

struct Reach {
    begun: u32,
    must_have: u32,
}

fn columns(
    side: &Value,
    points: u32,
    count: u32,
    Reach { begun, must_have }: Reach,
) -> Option<Vec<Option<u32>>> {
    let parts = parts(side)?;
    let beyond = |(part, points): (&u32, &u32)| !(1..=begun).contains(part) && *points > 0;
    if parts.iter().any(beyond) || (1..=must_have).any(|part| !parts.contains_key(&part)) {
        return None;
    }
    let columns: Vec<_> = (1..=count)
        .map(|part| parts.get(&part).copied().filter(|_| part <= begun))
        .collect();
    adds_up(&columns, points).then_some(columns)
}

fn adds_up(columns: &[Option<u32>], points: u32) -> bool {
    columns.iter().flatten().sum::<u32>() == points
}

fn line_score(
    league: League,
    status: &Status,
    postseason: bool,
    [away, home]: [&Value; 2],
    scores: (u32, u32),
) -> Option<LineScore> {
    let current = status.possible_period(league)?;
    let count = current.max(regulation(league));
    if count > COLUMNS_MAX {
        return None;
    }
    let half = status.inning_half().filter(|_| league == League::Mlb);
    let home_begun = match half {
        Some("Top" | "Mid") if status.state == "in" => current - 1,
        _ => current,
    };
    let playing = status.state == "in" && status.interruption().is_none();
    let fill = |mut columns: Vec<Option<u32>>, begun: u32| {
        let half_unknown = league == League::Mlb && half.is_none();
        if playing && !half_unknown && begun == current {
            columns[current as usize - 1].get_or_insert(0);
        }
        columns
    };
    let over = status.state == "post";
    let reach = |begun, last_may_be_missing: bool| Reach {
        begun,
        must_have: current - u32::from(last_may_be_missing),
    };
    let away_columns = fill(
        columns(away, scores.0, count, reach(current, !over))?,
        current,
    );
    let home_columns = columns(
        home,
        scores.1,
        count,
        reach(home_begun, !over || league == League::Mlb),
    )?;
    Some(LineScore {
        labels: (1..=count)
            .map(|part| column_label(league, part, postseason))
            .collect(),
        away: away_columns,
        home: fill(home_columns, home_begun),
        totals: (league == League::Mlb)
            .then(|| baseball_totals(away, home, scores))
            .flatten(),
    })
}

fn baseball_totals(away: &Value, home: &Value, scores: (u32, u32)) -> Option<Totals> {
    let row = |side: &Value, runs: u32| {
        let count = |key: &str| number(&side[key]).filter(|n| *n < 100);
        Some([runs, count("hits")?, count("errors")?])
    };
    Some(Totals {
        labels: ["R", "H", "E"],
        away: row(away, scores.0)?,
        home: row(home, scores.1)?,
    })
}

fn soccer_halves(
    game: &Value,
    status: &Status,
    sides: [&Value; 2],
    scores: (u32, u32),
) -> Option<LineScore> {
    let period = status.possible_period(League::Mls)?;
    let mut goals = [[0; 3]; 2];
    for event in game["details"].as_array().into_iter().flatten() {
        if event["scoringPlay"] != true || event["shootout"] == true {
            continue;
        }
        let team = text(&event["team"]["id"])?;
        let side = sides
            .iter()
            .position(|side| text(&side["team"]["id"]).as_ref() == Some(&team))?;
        let minute = match_minute(event["clock"]["displayValue"].as_str()?)?;
        let minute = number_in(minute.split(['+', '\'']).next()?)?;
        let part = match minute {
            ..=45 => 0,
            46..=90 => 1,
            _ => 2,
        };
        goals[side][part] += 1;
    }
    let extra_time = matches!(period, 3 | 4) || goals.iter().any(|goals| goals[2] > 0);
    let labels = ["1", "2", "ET"];
    let count = if extra_time { 3 } else { 2 };
    let row = |goals: [u32; 3], points: u32| {
        let begun = |part: usize| part < period as usize;
        let ahead = (0..3).any(|part| !begun(part) && goals[part] > 0);
        let columns: Vec<_> = (0..count)
            .map(|part| begun(part).then_some(goals[part]))
            .collect();
        (!ahead && adds_up(&columns, points)).then_some(columns)
    };
    Some(LineScore {
        labels: labels[..count].iter().map(|l| (*l).to_owned()).collect(),
        away: row(goals[0], scores.0)?,
        home: row(goals[1], scores.1)?,
        totals: None,
    })
}

// ---- situation lines ----

fn line(text: &str) -> Option<Situation> {
    Some(Situation {
        text: sentence(text)?,
        ..Situation::default()
    })
}

fn last_play(game: &Value) -> Option<&str> {
    game["situation"]["lastPlay"]["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
}

fn plain_line(game: &Value) -> Option<Situation> {
    line(last_play(game)?)
}

fn is_down_text(text: &str) -> bool {
    let text = text.trim();
    let down = ["1st &", "2nd &", "3rd &", "4th &"];
    down.iter().any(|down| text.starts_with(down)) && !text.contains('-') && numbers_up_to(text, 99)
}

fn football_line(game: &Value, away: &str, home: &str) -> Option<Situation> {
    let situation = &game["situation"];
    let down = situation["downDistanceText"]
        .as_str()
        .filter(|text| is_down_text(text))
        .filter(|_| within(&situation["down"], 1..=4) && within(&situation["distance"], 0..=99));
    let with_ball = text(&situation["possession"]);
    Some(Situation {
        possession: match with_ball {
            Some(id) if id == away => Some(HomeAway::Away),
            Some(id) if id == home => Some(HomeAway::Home),
            _ => None,
        },
        ..line(down.or(last_play(game))?)?
    })
}

fn hockey_line(game: &Value) -> Option<Situation> {
    let situation = &game["situation"];
    let power_play = situation["powerPlay"] == true
        || situation["lastPlay"]["strength"]["abbreviation"] == "power-play";
    match last_play(game) {
        Some(play) if power_play => line(&format!("Power play · {play}")),
        Some(play) => line(play),
        None if power_play => line("Power play"),
        None => None,
    }
}

fn without_pitch_number(play: &str) -> &str {
    play.trim()
        .strip_prefix("Pitch ")
        .and_then(|rest| rest.split_once(':'))
        .filter(|(number, _)| number.trim().bytes().all(|b| b.is_ascii_digit()))
        .map_or(play, |(_, result)| result)
}

fn runner(value: &Value) -> Option<bool> {
    match value {
        Value::Null => Some(false),
        Value::Bool(on) => Some(*on),
        Value::Object(runner) => Some(!runner.is_empty()),
        _ => None,
    }
}

fn baseball_line(game: &Value) -> Option<Situation> {
    let situation = game["situation"].as_object()?;
    let field = |key: &str| situation.get(key).unwrap_or(&Value::Null);
    let count = |key: &str, max: u32| number(field(key)).filter(|n| *n <= max).map(|n| n as u8);
    let outs = count("outs", 3);
    let (balls, strikes) = count("balls", 3).zip(count("strikes", 2)).unzip();
    let on = ["onFirst", "onSecond", "onThird"];
    let known = outs.is_some() || on.iter().any(|base| situation.contains_key(*base));
    let bases = match on.map(|base| runner(field(base))) {
        [Some(first), Some(second), Some(third)] if known => Some([first, second, third]),
        _ => None,
    };
    let tally = balls.zip(strikes).map(|(b, s)| format!("{b}-{s}"));
    let play = last_play(game).map(without_pitch_number);
    let text = match (tally, play) {
        (Some(tally), Some(play)) => format!("{tally} · {}", play.trim()),
        (Some(tally), None) => tally,
        (None, play) => play?.to_owned(),
    };
    Some(Situation {
        bases,
        outs,
        balls,
        strikes,
        ..line(&text)?
    })
}

fn soccer_line(game: &Value) -> Option<Situation> {
    let events = game["details"].as_array().map_or(&[][..], Vec::as_slice);
    let latest = events.iter().rev().find_map(|event| {
        if event["shootout"] == true {
            return None;
        }
        let kind = event["type"]["text"].as_str()?;
        let kind = match (event["ownGoal"] == true, event["scoringPlay"] == true) {
            (true, _) => "Own goal".to_owned(),
            (_, true) => "Goal".to_owned(),
            _ => {
                let mut kind = kind.to_lowercase();
                kind.get_mut(..1)?.make_ascii_uppercase();
                kind
            }
        };
        let minute = event["clock"]["displayValue"]
            .as_str()
            .and_then(match_minute)
            .map(|minute| format!(", {minute}"))
            .unwrap_or_default();
        let player = text(&event["athletesInvolved"][0]["displayName"])
            .map(|player| format!(" · {player}"))
            .unwrap_or_default();
        line(&format!("{kind}{minute}{player}"))
    });
    latest.or_else(|| plain_line(game))
}
