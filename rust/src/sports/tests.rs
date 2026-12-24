use super::espn::{Event, Phase};
use super::replay::{Clock, Recording, Replay, Scene};
use super::tracker::{BEFORE_START, Day, Target};
use super::*;
use futures_util::future::{BoxFuture, FutureExt};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const START: u64 = 1_797_962_400_000;

fn events(league: League, name: &str) -> Vec<Event> {
    espn::scoreboard(league, &fixture(name)).unwrap()
}

fn found(league: League, name: &str, id: &str) -> Event {
    let mut all = events(league, name).into_iter();
    all.find(|e| e.id == id).unwrap()
}

fn key(text: &str) -> TeamKey {
    text.parse().unwrap()
}

fn status(league: League, status: Value) -> Event {
    let mut body = fixture("nfl-live");
    body["events"][0]["competitions"][0]["status"] = status;
    let mut events = espn::scoreboard(league, &body).unwrap();
    events.remove(0)
}

fn playing(period: u32, name: &str, detail: &str, clock: &str) -> Value {
    json!({"period": period, "displayClock": clock,
        "type": {"name": name, "state": "in", "completed": false, "shortDetail": detail}})
}

fn labels(league: League, value: Value) -> (Option<String>, Option<String>) {
    let event = status(league, value);
    (event.period, event.clock)
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

// ---- keys ----

#[test]
fn team_keys_round_trip_and_reject_junk() {
    assert_eq!(key(" NFL/KC ").to_string(), "nfl/kc");
    assert_eq!(key("mls/lafc").league(), League::Mls);
    for bad in [
        "",
        "nfl",
        "nfl/",
        "nfl/k c",
        "nfl/../x",
        "epl/ars",
        "nfl/toolong",
        "nfl/é",
    ] {
        assert!(bad.parse::<TeamKey>().is_err(), "{bad}");
    }
}

#[test]
fn team_lists_keep_order_drop_duplicates_and_stop_at_the_limit() {
    let list = parse_team_list("nfl/kc, nba/lal,,NFL/KC, junk, epl/ars");
    assert_eq!(list.teams, [key("nfl/kc"), key("nba/lal")]);
    assert_eq!(list.ignored, ["junk", "epl/ars"]);
    let many: Vec<String> = (0..32).map(|n| format!("nfl/t{n}")).collect();
    let list = parse_team_list(&many.join(","));
    assert_eq!((list.teams.len(), list.ignored.len()), (MAX_TEAMS, 2));
}

#[test]
fn every_league_lists_unique_teams_with_dark_logos_first() {
    for (league, count) in League::ALL.into_iter().zip([8, 6, 6, 6, 6, 5]) {
        let teams = espn::teams(&fixture(&format!("{}-teams", league.slug()))).unwrap();
        let mut keys: Vec<String> = teams
            .iter()
            .map(|t| TeamKey::new(league, &t.abbr).unwrap().to_string())
            .collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), count, "{league:?}");
        for team in &teams {
            assert_eq!(team.logos.len(), 2);
            assert!(team.logos[0].contains("/500-dark/"), "{}", team.logos[0]);
        }
    }
}

// ---- reading scoreboards ----

#[test]
fn reads_a_live_nfl_game() {
    let game = found(League::Nfl, "nfl-live", "1001");
    assert_eq!(game.phase, Phase::Live);
    assert_eq!((game.away.score, game.home.score), (Some(10), Some(17)));
    assert_eq!((game.period, game.clock), (some("3rd"), some("8:41")));
    assert_eq!(game.channel, some("Demo Sports"));
    assert_eq!(game.away.record, some("5-8"));
    let situation = game.situation.unwrap();
    assert_eq!(situation.text, "2nd & 6 at PIN 41");
    assert_eq!(situation.possession, Some(HomeAway::Away));
    assert_eq!((situation.bases, situation.outs), (None, None));
}

#[test]
fn reads_live_nhl_games_between_periods() {
    let game = found(League::Nhl, "nhl-live", "1301");
    assert_eq!((game.away.score, game.home.score), (Some(1), Some(2)));
    assert_eq!((game.period, game.clock), (some("End 2nd"), None));
    assert_eq!(game.situation, None);
    let game = found(League::Nhl, "nhl-live", "1302");
    assert_eq!(game.period, some("End 1st"));
}

#[test]
fn reads_games_before_the_start() {
    for (league, name) in [
        (League::Nfl, "nfl-pre"),
        (League::Nba, "nba-pre"),
        (League::Nhl, "nhl-pre"),
    ] {
        for game in events(league, name) {
            assert_eq!(game.phase, Phase::Pre);
            assert_eq!((game.away.score, game.home.score), (None, None));
            assert_eq!((&game.period, &game.clock), (&None, &None));
            assert!(game.start_known && game.home.record.is_some());
        }
    }
    let game = found(League::Nba, "nba-pre", "1101");
    assert_eq!(game.channel, some("Demo Three"));
    assert_eq!(game.start, espn::instant("2030-01-07T01:00Z").unwrap());
}

#[test]
fn reads_finals_with_winners_ties_and_extra_time() {
    let ends = |league, name: &str, id: &str| {
        let game = found(league, name, id);
        assert_eq!(game.phase, Phase::Post);
        assert_eq!((&game.clock, &game.situation), (&None, &None));
        (game.period.unwrap(), game.away.winner, game.home.winner)
    };
    let label = |text: &str, away, home| (text.to_owned(), away, home);
    assert_eq!(
        ends(League::Nfl, "nfl-post", "1002"),
        label("Final/OT", false, false)
    );
    assert_eq!(
        ends(League::Nfl, "nfl-post", "1003"),
        label("Final", true, false)
    );
    assert_eq!(
        ends(League::Nba, "nba-post", "1103"),
        label("Final", false, true)
    );
    assert_eq!(
        ends(League::Nhl, "nhl-live", "1303"),
        label("Final/OT", true, false)
    );
    assert_eq!(
        ends(League::Mlb, "mlb-postponed", "1202"),
        label("Final/10", false, true)
    );
    assert_eq!(
        ends(League::Wnba, "wnba-post", "1502"),
        label("Final/OT", true, false)
    );
    assert_eq!(
        ends(League::Mls, "mls-post", "1401"),
        label("Final", false, false)
    );
    assert_eq!(
        ends(League::Mls, "mls-post", "1402"),
        label("Final", false, true)
    );
}

#[test]
fn a_postponed_game_is_delayed_without_a_score() {
    let game = found(League::Mlb, "mlb-postponed", "1201");
    assert!(matches!(game.phase, Phase::Delayed { .. }) && game.called_off);
    assert_eq!(game.period, some("Postponed"));
    assert_eq!((game.away.score, game.home.score), (None, None));
}

#[test]
fn interruptions_keep_the_score_of_a_game_that_began() {
    for (name, label) in [
        ("STATUS_RAIN_DELAY", "Delayed"),
        ("STATUS_DELAYED", "Delayed"),
        ("STATUS_SUSPENDED", "Suspended"),
        ("STATUS_ABANDONED", "Abandoned"),
        ("STATUS_CANCELED", "Canceled"),
    ] {
        let game = status(League::Mlb, playing(5, name, "Delayed, Top 5th", ""));
        assert!(matches!(game.phase, Phase::Delayed { .. }));
        assert_eq!((game.period, game.clock), (some(label), None));
        assert_eq!(game.away.score, Some(10));
    }
}

#[test]
fn preseason_games_and_doubleheaders_are_read() {
    let spring = events(League::Mlb, "mlb-preseason");
    assert_eq!(spring.len(), 2);
    let in_both = |abbr: &str| {
        spring
            .iter()
            .all(|e| e.away.abbr == abbr || e.home.abbr == abbr)
    };
    assert!(in_both("LIN"));
    let twice = events(League::Mlb, "mlb-doubleheader");
    assert_eq!(twice.len(), 2);
    assert!(twice.iter().all(|e| e.home.abbr == "CED"));
}

#[test]
fn names_periods_per_league() {
    let live = "STATUS_IN_PROGRESS";
    let cases = [
        (
            League::Nfl,
            playing(5, live, "10:00 - OT", "10:00"),
            "OT",
            some("10:00"),
        ),
        (
            League::Nba,
            playing(6, live, "", "4:10"),
            "2OT",
            some("4:10"),
        ),
        (
            League::Nba,
            playing(4, live, "", "45.3"),
            "4th",
            some("45.3"),
        ),
        (
            League::Nba,
            playing(2, "STATUS_HALFTIME", "Halftime", "0.0"),
            "Halftime",
            None,
        ),
        (
            League::Nhl,
            playing(4, live, "", "3:00"),
            "OT",
            some("3:00"),
        ),
        (League::Nhl, playing(5, live, "", "0:00"), "SO", None),
        (
            League::Mlb,
            playing(5, live, "Top 5th", "0:00"),
            "Top 5th",
            None,
        ),
        (
            League::Mlb,
            playing(12, live, "Bottom 12th", "0:00"),
            "Bot 12th",
            None,
        ),
        (
            League::Mlb,
            playing(3, live, "Middle 3rd", "0:00"),
            "Mid 3rd",
            None,
        ),
        (League::Mlb, playing(3, live, "", "0:00"), "3rd", None),
        (
            League::Mls,
            playing(1, live, "45'+2'", "45'+2'"),
            "1st half",
            some("45+2'"),
        ),
        (
            League::Mls,
            playing(2, live, "59'", "59'"),
            "2nd half",
            some("59'"),
        ),
        (
            League::Mls,
            playing(1, "STATUS_HALFTIME", "HT", "45'"),
            "Halftime",
            None,
        ),
        (
            League::Mls,
            playing(3, live, "95'", "95'"),
            "Extra time",
            some("95'"),
        ),
        (
            League::Mls,
            playing(5, "STATUS_SHOOTOUT", "Pens", "120'"),
            "Penalties",
            None,
        ),
    ];
    for (league, value, period, clock) in cases {
        assert_eq!(
            labels(league, value.clone()),
            (some(period), clock),
            "{value}"
        );
    }
}

#[test]
fn soccer_finals_after_extra_time_are_labelled() {
    let done = |name: &str, detail: &str| {
        let value = json!({"period": 5, "type":
            {"name": name, "state": "post", "completed": true, "shortDetail": detail}});
        labels(League::Mls, value).0
    };
    assert_eq!(done("STATUS_FINAL_PEN", "FT-Pens"), some("Final/Pens"));
    assert_eq!(done("STATUS_FINAL_AET", "AET"), some("Final/ET"));
    assert_eq!(done("STATUS_FULL_TIME", "FT"), some("Final"));
}

fn situation(league: League, value: Value) -> Option<Situation> {
    let mut body = fixture("nfl-live");
    let game = &mut body["events"][0]["competitions"][0];
    game["status"] = playing(2, "STATUS_IN_PROGRESS", "", "5:00");
    for (name, field) in value.as_object().unwrap() {
        game[name] = field.clone();
    }
    espn::scoreboard(league, &body).unwrap().remove(0).situation
}

#[test]
fn composes_baseball_lines_from_either_runner_shape() {
    let flags = json!({"situation": {"balls": 2, "strikes": 1, "outs": 1, "onFirst": true,
        "onSecond": false, "onThird": true, "lastPlay": {"text": "Walk"}}});
    let line = situation(League::Mlb, flags).unwrap();
    assert_eq!(line.text, "2-1 · Walk");
    assert_eq!(line.bases, Some([true, false, true]));
    assert_eq!(
        (line.outs, line.balls, line.strikes),
        (Some(1), Some(2), Some(1))
    );
    let runners = json!({"situation": {"outs": 2, "onSecond": {"athlete": {"id": "1"}}}});
    assert_eq!(situation(League::Mlb, runners), None);
    let runners = json!({"situation": {"balls": 0, "strikes": 0, "outs": 2,
        "onSecond": {"athlete": {"id": "1"}}, "lastPlay": {"text": "Pitch 3 : Strike 2 Foul"}}});
    let line = situation(League::Mlb, runners).unwrap();
    assert_eq!(line.text, "0-0 · Strike 2 Foul");
    assert_eq!(line.bases, Some([false, true, false]));
}

#[test]
fn odd_situations_degrade_to_no_line() {
    for league in League::ALL {
        for odd in [
            json!(null),
            json!([]),
            json!("x"),
            json!({"lastPlay": 5, "outs": "many", "onFirst": 3, "balls": -1}),
            json!({"lastPlay": {"text": "  "}, "downDistanceText": 7, "possession": {}}),
        ] {
            let line = situation(league, json!({"situation": odd, "details": odd}));
            assert_eq!(line, None, "{league:?} {odd}");
        }
    }
}

#[test]
fn composes_football_hockey_and_soccer_lines() {
    let kickoff = json!({"situation": {"down": 0, "downDistanceText": "0 & 0",
        "possession": "9101", "lastPlay": {"text": " Kickoff,  touchback "}}});
    let line = situation(League::Nfl, kickoff).unwrap();
    assert_eq!(line.text, "Kickoff, touchback");
    assert_eq!(line.possession, Some(HomeAway::Home));
    let power = json!({"situation": {"powerPlay": true, "lastPlay": {"text": "Shot"}}});
    let line = situation(League::Nhl, power).unwrap();
    assert_eq!(line.text, "Power play · Shot");
    let detail = |kind: &str, goal: bool, own: bool| {
        json!({"details": [{"type": {"text": kind}, "clock": {"displayValue": "90'+3'"},
            "scoringPlay": goal, "ownGoal": own, "athletesInvolved": [{"displayName": "A B"}]}]})
    };
    let text = |value| situation(League::Mls, value).unwrap().text;
    assert_eq!(
        text(detail("Goal - Header", true, false)),
        "Goal, 90+3' · A B"
    );
    assert_eq!(
        text(detail("Own Goal", true, true)),
        "Own goal, 90+3' · A B"
    );
    assert_eq!(
        text(detail("Red Card", false, false)),
        "Red card, 90+3' · A B"
    );
}

#[test]
fn long_lines_are_cut_at_eighty_characters() {
    let play = "é".repeat(200);
    let line = situation(
        League::Nba,
        json!({"situation": {"lastPlay": {"text": play}}}),
    );
    let text = line.unwrap().text;
    assert_eq!(text.chars().count(), 80);
    assert!(text.ends_with('…'));
}

#[test]
fn unreadable_games_are_skipped_never_shown_wrong() {
    let mut body = fixture("nfl-post");
    let game = &mut body["events"][0]["competitions"][0];
    game["status"] = playing(2, "STATUS_IN_PROGRESS", "", "5:00");
    game["competitors"][0]["score"] = json!("n/a");
    let read = espn::scoreboard(League::Nfl, &body).unwrap();
    assert_eq!(read.len(), 1);
    body["events"][1]["competitions"][0]["competitors"][0]["homeAway"] = json!("away");
    assert!(espn::scoreboard(League::Nfl, &body).is_err());
    assert!(
        espn::scoreboard(League::Nfl, &json!({"events": []}))
            .unwrap()
            .is_empty()
    );
    for bad in [json!(null), json!({}), json!({"events": {}})] {
        assert!(espn::scoreboard(League::Nfl, &bad).is_err());
        assert!(espn::teams(&bad).is_err());
    }
}

#[test]
fn only_espn_team_logos_are_accepted() {
    let mut body = fixture("nfl-live");
    let teams = &mut body["events"][0]["competitions"][0]["competitors"];
    teams[0]["team"]["logo"] = json!("https://evil.test/i/teamlogos/nfl/500/har.png");
    teams[0]["team"]["logoDark"] = json!("https://a.espncdn.com/i/teamlogos/../x.png");
    teams[1]["team"]["logoDark"] = json!("https://a.espncdn.com/i/teamlogos/nfl/500/pin.png?x=1");
    let game = espn::scoreboard(League::Nfl, &body).unwrap().remove(0);
    let sides = [game.away, game.home];
    let logos: Vec<_> = sides.iter().map(|side| side.logos.len()).collect();
    assert_eq!(logos.iter().sum::<usize>(), 1);
}

#[test]
fn days_follow_espns_calendar() {
    let day = |text: &str| Day::at(espn::instant(text).unwrap()).param();
    assert_eq!(day("2026-12-22T03:30Z"), "20261221");
    assert_eq!(day("2026-12-22T05:00Z"), "20261222");
    assert_eq!(day("2026-07-01T16:35Z"), "20260701");
    assert_eq!(
        espn::instant("2026-12-22T03:30:05Z"),
        Some(1_797_910_205_000)
    );
    for bad in ["", "2026-12-22", "2026-13-01T00:00Z", "2026-12-22T25:00Z"] {
        assert_eq!(espn::instant(bad), None, "{bad}");
    }
}

// ---- line scores ----

type Table = (Vec<String>, Vec<Option<u32>>, Vec<Option<u32>>);

fn table(league: League, name: &str, id: &str) -> Table {
    let line = found(league, name, id).line_score.unwrap();
    assert_eq!(line.totals.is_some(), league == League::Mlb);
    (line.labels, line.away, line.home)
}

fn columns(labels: &str, away: &str, home: &str) -> Table {
    let points = |row: &str| row.split(' ').map(|part| part.parse().ok()).collect();
    let labels = labels.split(' ').map(str::to_owned).collect();
    (labels, points(away), points(home))
}

#[test]
fn finished_games_have_a_line_score() {
    for (league, name, id, expected) in [
        (
            League::Nfl,
            "nfl-post",
            "1003",
            columns("1 2 3 4", "7 6 0 14", "0 14 7 3"),
        ),
        (
            League::Nfl,
            "nfl-post",
            "1002",
            columns("1 2 3 4 OT", "3 7 0 6 0", "0 10 3 3 0"),
        ),
        (
            League::Nba,
            "nba-post",
            "1103",
            columns("1 2 3 4", "22 27 30 22", "31 25 26 30"),
        ),
        (
            League::Wnba,
            "wnba-post",
            "1502",
            columns("1 2 3 4 OT", "21 20 24 20 12", "25 18 17 25 7"),
        ),
        (
            League::Nhl,
            "nhl-live",
            "1303",
            columns("1 2 3 OT", "1 2 1 1", "0 1 3 0"),
        ),
        (
            League::Nhl,
            "nhl-live",
            "1306",
            columns("1 2 3 OT SO", "1 0 1 0 0", "0 2 0 0 1"),
        ),
        (
            League::Mls,
            "mls-post",
            "1401",
            columns("1 2", "1 0", "0 1"),
        ),
        (
            League::Mls,
            "mls-post",
            "1402",
            columns("1 2", "0 0", "1 1"),
        ),
    ] {
        assert_eq!(table(league, name, id), expected, "{id}");
    }
}

#[test]
fn baseball_has_nine_innings_extra_ones_and_totals() {
    let extra = columns(
        "1 2 3 4 5 6 7 8 9 10",
        "0 1 0 0 2 0 0 0 1 0",
        "2 0 0 0 0 1 0 1 0 1",
    );
    assert_eq!(table(League::Mlb, "mlb-postponed", "1202"), extra);
    let unplayed = columns(
        "1 2 3 4 5 6 7 8 9",
        "1 0 0 2 0 0 0 0 0",
        "0 3 0 0 4 0 0 0 x",
    );
    assert_eq!(table(League::Mlb, "mlb-doubleheader", "1204"), unplayed);
    let game = found(League::Mlb, "mlb-doubleheader", "1204");
    let totals = game.line_score.unwrap().totals.unwrap();
    assert_eq!(
        serde_json::to_value(totals).unwrap(),
        json!({"labels": ["R", "H", "E"], "away": [3, 7, 1], "home": [7, 11, 0]})
    );
}

#[test]
fn games_in_progress_leave_later_columns_empty() {
    assert_eq!(
        table(League::Nfl, "nfl-live", "1001"),
        columns("1 2 3 4", "3 7 0 x", "7 3 7 x")
    );
    assert_eq!(
        table(League::Nhl, "nhl-live", "1302"),
        columns("1 2 3", "0 x x", "1 x x")
    );
    for (league, name) in [(League::Nfl, "nfl-pre"), (League::Mlb, "mlb-postponed")] {
        assert_eq!(events(league, name)[0].line_score, None);
    }
}

fn scored(league: League, value: Value, away: &[i32], home: &[i32]) -> Option<LineScore> {
    let mut body = fixture("nfl-live");
    let game = &mut body["events"][0]["competitions"][0];
    game["status"] = value;
    for side in game["competitors"].as_array_mut().unwrap() {
        let parts = if side["homeAway"] == "home" {
            home
        } else {
            away
        };
        side["score"] = json!(parts.iter().sum::<i32>().to_string());
        let entry = |(i, value): (usize, &i32)| json!({"period": i + 1, "value": value});
        side["linescores"] = parts.iter().enumerate().map(entry).collect();
    }
    espn::scoreboard(league, &body)
        .unwrap()
        .remove(0)
        .line_score
}

#[test]
fn the_part_in_progress_counts_from_zero() {
    let live = "STATUS_IN_PROGRESS";
    let row = |line: Option<LineScore>| {
        let line = line.unwrap();
        (line.labels, line.away, line.home)
    };
    let line = scored(League::Nba, playing(2, live, "", "12:00"), &[20], &[31]);
    assert_eq!(row(line), columns("1 2 3 4", "20 0 x x", "31 0 x x"));
    let line = scored(League::Nba, playing(6, live, "", "4:00"), &[9; 6], &[9; 6]);
    let double = columns("1 2 3 4 OT 2OT", "9 9 9 9 9 9", "9 9 9 9 9 9");
    assert_eq!(row(line), double);
    for (half, home) in [
        ("Top", "2 x"),
        ("Mid", "2 x"),
        ("Bot", "2 0"),
        ("End", "2 0"),
    ] {
        let value = playing(2, live, &format!("{half} 2nd"), "0:00");
        for sent in [&[2][..], &[2, 0]] {
            let (_, away, shown) = row(scored(League::Mlb, value.clone(), &[1, 3], sent));
            assert_eq!(away[..3], [Some(1), Some(3), None]);
            assert_eq!(shown[..2], columns("", "", home).2, "{half}");
        }
    }
}

#[test]
fn a_doubtful_line_score_is_left_out() {
    assert_eq!(found(League::Nba, "nba-post", "1104").line_score, None);
    let live = |period| playing(period, "STATUS_IN_PROGRESS", "Top 2nd", "5:00");
    assert!(scored(League::Nfl, live(2), &[7, 0], &[3, 3]).is_some());
    for (league, value, away, home) in [
        (League::Nfl, live(3), &[7][..], &[3, 3, 0][..]),
        (League::Nfl, live(1), &[7, 3], &[3]),
        (League::Nfl, live(2), &[7, -1], &[3, 3]),
        (League::Mlb, live(2), &[0, 0], &[1, 1]),
        (League::Mlb, live(21), &[0; 21], &[0; 20]),
    ] {
        assert_eq!(scored(league, value, away, home), None, "{away:?} {home:?}");
    }
    let mut final_status = playing(4, "STATUS_FINAL", "Final", "0:00");
    final_status["type"]["state"] = json!("post");
    final_status["type"]["completed"] = json!(true);
    let short = scored(League::Nba, final_status.clone(), &[9, 9, 9], &[9; 4]);
    assert_eq!(short, None);

    let odd = |change: fn(&mut Value)| {
        let mut body = fixture("mlb-doubleheader");
        change(&mut body["events"][1]["competitions"][0]["competitors"][0]);
        espn::scoreboard(League::Mlb, &body)
            .unwrap()
            .remove(1)
            .line_score
    };
    assert_eq!(odd(|side| side["score"] = json!("8")), None);
    assert_eq!(odd(|side| side["linescores"][1]["period"] = json!(1)), None);
    assert_eq!(odd(|side| side["linescores"] = json!("x")), None);
    assert_eq!(
        odd(|side| side["linescores"][2]["value"] = json!(0.5)),
        None
    );
    let without_hits = odd(|side| side["hits"] = json!(null)).unwrap();
    assert_eq!(without_hits.totals, None);
}

#[test]
fn soccer_halves_come_from_the_goals() {
    let halves = |period: u32, score: [u32; 2], goals: &[(&str, &str)]| {
        let mut body = fixture("mls-post");
        let game = &mut body["events"][0]["competitions"][0];
        game["status"] = playing(period, "STATUS_IN_PROGRESS", "", "50'");
        game["competitors"][1]["score"] = json!(score[0].to_string());
        game["competitors"][0]["score"] = json!(score[1].to_string());
        let detail = |(team, minute): &(&str, &str)| {
            json!({"type": {"text": "Goal"}, "clock": {"displayValue": minute},
                "team": {"id": team}, "scoringPlay": true})
        };
        game["details"] = goals.iter().map(detail).collect();
        let line = espn::scoreboard(League::Mls, &body)
            .unwrap()
            .remove(0)
            .line_score;
        line.map(|line| (line.labels, line.away, line.home))
    };
    let (away, home) = ("9503", "9504");
    let line = halves(1, [0, 1], &[(home, "45'+3'")]);
    assert_eq!(line, Some(columns("1 2", "0 x", "1 x")));
    let line = halves(2, [1, 1], &[(home, "45'"), (away, "46'")]);
    assert_eq!(line, Some(columns("1 2", "0 1", "1 0")));
    let line = halves(4, [1, 1], &[(home, "90'+2'"), (away, "105'+1'")]);
    assert_eq!(line, Some(columns("1 2 ET", "0 0 1", "0 1 0")));
    assert_eq!(halves(5, [0, 0], &[]), Some(columns("1 2", "0 0", "0 0")));
    assert_eq!(halves(2, [1, 0], &[]), None);
    assert_eq!(halves(1, [1, 0], &[(away, "60'")]), None);
    assert_eq!(halves(2, [1, 0], &[("1", "60'")]), None);
    assert_eq!(halves(2, [1, 0], &[(away, "")]), None);
}

// ---- a scripted source ----

#[derive(Default)]
struct Script {
    calls: Mutex<Vec<String>>,
    boards: Mutex<HashMap<String, Value>>,
    down: Mutex<Option<u16>>,
    retry_after: Mutex<Option<Duration>>,
}

struct Handle(Arc<Script>);

impl Fetch for Handle {
    fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        let day = params.first().map(|(_, day)| format!("?{day}"));
        let call = format!("{}{}", url, day.clone().unwrap_or_default());
        let call = call.replace("https://x.test/", "");
        self.0.calls.lock().unwrap().push(call.clone());
        let down = *self.0.down.lock().unwrap();
        let retry_after = *self.0.retry_after.lock().unwrap();
        let reply = match (down, day) {
            (Some(status), _) if retry_after.is_some() => Err(anyhow!(Refused {
                status,
                retry_after
            })),
            (Some(0), _) => Err(anyhow::anyhow!("connection refused")),
            (Some(status), _) => Ok((status, Value::Null)),
            (None, None) => Ok((200, fixture("nfl-teams"))),
            (None, Some(_)) => {
                let boards = self.0.boards.lock().unwrap();
                let board = boards.get(&call).cloned();
                Ok((200, board.unwrap_or_else(|| json!({"events": []}))))
            }
        };
        async move { reply }.boxed()
    }
}

struct Bench {
    script: Arc<Script>,
    sports: Sports,
    day: String,
    uptime: Arc<AtomicU64>,
}

impl Bench {
    fn new() -> Self {
        let script = Arc::new(Script::default());
        let handle = Arc::new(Handle(script.clone()));
        let mut sports = Sports::with_fetch(handle, "https://x.test/", TIMEOUT);
        let uptime = Arc::new(AtomicU64::new(0));
        let running = uptime.clone();
        sports.uptime = Box::new(move || running.load(Ordering::SeqCst));
        sports.follow(vec![key("nfl/har")]);
        let day = format!("football/nfl/scoreboard?{}", Day::at(START).param());
        Self {
            script,
            sports,
            day,
            uptime,
        }
    }

    fn time_passes(&self, ms: u64) {
        self.uptime.fetch_add(ms, Ordering::SeqCst);
    }

    fn board(&self, games: &[Value]) {
        let mut boards = self.script.boards.lock().unwrap();
        boards.insert(self.day.clone(), json!({"events": games}));
    }

    fn down(&self, status: Option<u16>) {
        *self.script.down.lock().unwrap() = status;
    }

    async fn poll(&self, audience: Audience, now: u64) -> Vec<String> {
        self.script.calls.lock().unwrap().clear();
        self.sports.poll(audience, now).await;
        self.script.calls.lock().unwrap().clone()
    }

    async fn run(&self, audience: Audience, from: u64, to: u64) -> Vec<(u64, String)> {
        let mut now = from;
        let mut calls = Vec::new();
        for _ in 0..5000 {
            let asked = self.poll(audience, now).await;
            calls.extend(asked.into_iter().map(|call| (now, call)));
            match self.sports.next_wake(audience, now) {
                Some(next) if next < to => {
                    assert!(next > now, "a wake that does not move the clock");
                    now = next;
                }
                _ => return calls,
            }
        }
        panic!("the clock never reached the end");
    }

    fn states(&self, now: u64) -> Vec<(String, State)> {
        let games = self.sports.games(now).into_iter();
        games.map(|g| (g.id, g.state)).collect()
    }
}

fn game(id: &str, start: u64, state: &str, name: &str) -> Value {
    let seconds = i64::try_from(start / 1000).unwrap();
    let at = time::OffsetDateTime::from_unix_timestamp(seconds).unwrap();
    let mut game = fixture("nfl-live")["events"][0].clone();
    game["id"] = json!(id);
    let (date, clock) = (at.date(), at.time());
    let (hour, minute, second) = clock.as_hms();
    game["date"] = json!(format!("{date}T{hour:02}:{minute:02}:{second:02}Z"));
    let status = &mut game["competitions"][0]["status"]["type"];
    status["state"] = json!(state);
    status["name"] = json!(name);
    status["completed"] = json!(state == "post" && name == "STATUS_FINAL");
    status["shortDetail"] = json!("");
    game
}

fn scheduled(id: &str, start: u64) -> Value {
    game(id, start, "pre", "STATUS_SCHEDULED")
}

fn live(id: &str, start: u64) -> Value {
    game(id, start, "in", "STATUS_IN_PROGRESS")
}

fn finished(id: &str, start: u64) -> Value {
    game(id, start, "post", "STATUS_FINAL")
}

// ---- polling ----

#[test]
fn the_policy_is_three_rates() {
    for audience in [Audience::Nobody, Audience::Connected, Audience::Viewing] {
        assert_eq!(poll_interval(false, audience), None);
    }
    assert_eq!(poll_interval(true, Audience::Nobody), None);
    assert_eq!(poll_interval(true, Audience::Connected), Some(IDLE_POLL));
    assert_eq!(poll_interval(true, Audience::Viewing), Some(VIEWER_POLL));
}

#[tokio::test]
async fn nothing_is_fetched_without_teams_or_clients() {
    let bench = Bench::new();
    assert!(bench.poll(Audience::Nobody, START).await.is_empty());
    assert_eq!(bench.sports.next_wake(Audience::Nobody, START), None);
    bench.sports.follow(Vec::new());
    assert!(bench.poll(Audience::Viewing, START).await.is_empty());
    assert_eq!(bench.sports.next_wake(Audience::Viewing, START), None);
    let health = bench.sports.health();
    assert_eq!((health.source, health.since), (Source::Ok, None));
}

#[tokio::test]
async fn a_quiet_day_costs_a_handful_of_requests() {
    let bench = Bench::new();
    let calls = bench.run(Audience::Viewing, START, START + 24 * HOUR).await;
    assert!((6..=14).contains(&calls.len()), "{} calls", calls.len());
    assert!(calls[0].1.ends_with("football/nfl/teams") || calls[1].1.ends_with("teams"));
}

#[tokio::test]
async fn polls_by_audience_once_a_window_opens() {
    for (audience, step) in [
        (Audience::Connected, MINUTE),
        (Audience::Viewing, 10 * SECOND),
    ] {
        let bench = Bench::new();
        bench.board(&[scheduled("1", START)]);
        let opens = START - BEFORE_START;
        let calls = bench.run(audience, START - 4 * HOUR, START).await;
        let on_day: Vec<u64> = calls
            .iter()
            .filter(|(_, call)| *call == bench.day)
            .map(|(at, _)| *at)
            .collect();
        let polled: Vec<u64> = on_day.iter().copied().filter(|at| *at >= opens).collect();
        assert_eq!(polled[0], opens);
        assert!(polled.windows(2).all(|pair| pair[1] - pair[0] == step));
        assert_eq!(on_day.len() - polled.len(), 1);
    }
}

#[tokio::test]
async fn one_league_is_never_asked_twice_within_ten_seconds() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    let mut asked = Vec::new();
    for tick in 0..120 {
        let now = START + tick * SECOND;
        let audience = if tick % 3 == 0 {
            Audience::Connected
        } else {
            Audience::Viewing
        };
        let calls = bench.poll(audience, now).await;
        asked.extend(
            calls
                .iter()
                .filter(|c| c.contains("scoreboard"))
                .map(|_| now),
        );
    }
    assert!(asked.len() >= 10);
    assert!(
        asked
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= 10 * SECOND)
    );
}

// ---- windows ----

#[tokio::test]
async fn a_game_is_shown_from_thirty_minutes_before_to_fifteen_after() {
    let bench = Bench::new();
    let opens = START - 30 * MINUTE;
    bench.board(&[scheduled("1", START)]);
    bench.poll(Audience::Connected, opens - MINUTE).await;
    assert!(bench.states(opens - MINUTE).is_empty());
    bench.poll(Audience::Connected, opens).await;
    assert_eq!(bench.states(opens), [("nfl:1".to_owned(), State::Pre)]);
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Connected, START + MINUTE).await;
    assert_eq!(bench.states(START + MINUTE)[0].1, State::In);
    let ended = START + 3 * HOUR;
    bench.poll(Audience::Connected, ended - MINUTE).await;
    bench.board(&[finished("1", START)]);
    bench.poll(Audience::Connected, ended).await;
    assert_eq!(bench.states(ended)[0].1, State::Post);
    bench.poll(Audience::Connected, ended + 14 * MINUTE).await;
    let next = bench
        .sports
        .next_wake(Audience::Connected, ended + 14 * MINUTE);
    assert_eq!(next, Some(ended + 15 * MINUTE));
    assert_eq!(bench.states(ended + 15 * MINUTE - 1).len(), 1);
    assert!(bench.states(ended + 15 * MINUTE).is_empty());
}

#[tokio::test]
async fn a_game_first_seen_final_is_shown_only_after_a_recent_sighting() {
    let bench = Bench::new();
    bench.board(&[finished("1", START)]);
    let now = START + 3 * HOUR;
    bench.poll(Audience::Viewing, now).await;
    assert!(bench.states(now).is_empty());
    for (gap, shown) in [(14 * MINUTE, 1), (16 * MINUTE, 0)] {
        let bench = Bench::new();
        bench.board(&[live("1", START)]);
        bench.poll(Audience::Viewing, now).await;
        bench.board(&[finished("1", START)]);
        bench.poll(Audience::Viewing, now + gap).await;
        assert_eq!(bench.states(now + gap).len(), shown, "{gap}");
    }
}

#[tokio::test]
async fn delays_show_for_an_hour_and_come_back_with_play() {
    let bench = Bench::new();
    let mut now = START + 30 * MINUTE;
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Connected, now).await;
    now += MINUTE;
    bench.board(&[game("1", START, "in", "STATUS_DELAYED")]);
    let calls = bench.run(Audience::Connected, now, now + 3 * HOUR).await;
    let shown = now + HOUR;
    let polls = |from, to| {
        calls
            .iter()
            .filter(|(at, call)| (from..to).contains(at) && *call == bench.day)
            .count()
    };
    assert_eq!(polls(now, shown), 60);
    assert!((5..=7).contains(&polls(shown, shown + HOUR)));
    let resumed = bench.sports.next_wake(Audience::Connected, now + 3 * HOUR);
    let resumed = resumed.unwrap();
    assert!(resumed <= now + 3 * HOUR + 10 * MINUTE);
    assert!(bench.states(resumed).is_empty());
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Connected, resumed).await;
    assert_eq!(bench.states(resumed)[0].1, State::In);
}

#[tokio::test]
async fn a_delay_is_visible_until_its_hour_is_over() {
    let bench = Bench::new();
    let began = START + HOUR;
    bench.board(&[game("1", START, "in", "STATUS_DELAYED")]);
    bench.poll(Audience::Connected, began).await;
    bench.poll(Audience::Connected, began + 59 * MINUTE).await;
    assert_eq!(bench.states(began + 59 * MINUTE)[0].1, State::Delayed);
    assert!(bench.states(began + 60 * MINUTE).is_empty());
}

#[tokio::test]
async fn a_game_called_off_early_shows_around_its_planned_start() {
    let bench = Bench::new();
    bench.board(&[game("1", START, "post", "STATUS_POSTPONED")]);
    bench.poll(Audience::Connected, START - 5 * HOUR).await;
    assert!(bench.states(START - 5 * HOUR).is_empty());
    for (now, shown) in [
        (START - 30 * MINUTE, 1),
        (START + 29 * MINUTE, 1),
        (START + 30 * MINUTE, 0),
    ] {
        bench.poll(Audience::Connected, now).await;
        assert_eq!(bench.states(now).len(), shown);
    }
    let late = Bench::new();
    late.board(&[game("1", START, "post", "STATUS_POSTPONED")]);
    late.poll(Audience::Connected, START + 3 * HOUR).await;
    assert!(late.states(START + 3 * HOUR).is_empty());
}

#[tokio::test]
async fn placeholder_start_times_open_no_window() {
    let bench = Bench::new();
    let mut unknown = scheduled("1", START);
    unknown["competitions"][0]["timeValid"] = json!(false);
    bench.board(&[unknown]);
    bench.poll(Audience::Viewing, START).await;
    assert!(bench.states(START).is_empty());
    let calls = bench
        .run(Audience::Viewing, START + SECOND, START + 2 * HOUR)
        .await;
    let looked = calls.iter().filter(|(_, call)| *call == bench.day).count();
    assert!((10..=13).contains(&looked), "{looked}");
}

#[tokio::test]
async fn two_games_in_a_day_and_two_followed_teams() {
    let bench = Bench::new();
    bench.sports.follow(vec![key("nfl/pin"), key("nfl/har")]);
    bench.board(&[live("2", START + 10 * MINUTE), live("1", START)]);
    let now = START + 20 * MINUTE;
    bench.poll(Audience::Viewing, now).await;
    let ids: Vec<String> = bench.states(now).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["nfl:1", "nfl:2"]);
    bench.sports.follow(vec![key("nfl/tid")]);
    assert!(bench.states(now).is_empty());
}

#[tokio::test]
async fn games_follow_the_order_of_the_team_list() {
    let bench = Bench::new();
    let mut other = live("9", START - HOUR);
    for side in 0..2 {
        let team = &mut other["competitions"][0]["competitors"][side]["team"];
        team["id"] = json!(["9103", "9104"][side]);
        team["abbreviation"] = json!(["GRA", "TID"][side]);
    }
    bench.board(&[other, live("1", START)]);
    bench.sports.follow(vec![key("nfl/har"), key("nfl/tid")]);
    bench.poll(Audience::Viewing, START).await;
    let order = |bench: &Bench| -> Vec<String> {
        bench.states(START).into_iter().map(|(id, _)| id).collect()
    };
    assert_eq!(order(&bench), ["nfl:1", "nfl:9"]);
    bench.sports.follow(vec![key("nfl/tid"), key("nfl/har")]);
    assert_eq!(order(&bench), ["nfl:9", "nfl:1"]);
}

// ---- outages ----

#[tokio::test]
async fn an_outage_greys_the_score_then_hides_it_then_recovers() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    let good = START + HOUR;
    bench.poll(Audience::Viewing, good).await;
    bench.poll(Audience::Viewing, good + 10 * SECOND).await;
    let good = good + 20 * SECOND;
    bench.poll(Audience::Viewing, good).await;
    assert_eq!(bench.sports.health().source, Source::Ok);
    bench.down(Some(503));
    let first = good + 10 * SECOND;
    bench.poll(Audience::Viewing, first).await;
    assert_eq!(bench.sports.games(first)[0].stale_since, None);
    let health = bench.sports.health();
    assert_eq!(
        (health.source, health.since),
        (Source::Failing, Some(first))
    );
    assert_eq!(health.error, some("ESPN answered 503"));
    bench.down(Some(0));
    bench
        .run(Audience::Viewing, first + 10 * SECOND, good + 4 * MINUTE)
        .await;
    let games = bench.sports.games(good + 4 * MINUTE);
    assert_eq!(games[0].stale_since, Some(good));
    assert_eq!(games[0].home.score, Some(17));
    assert!(bench.sports.games(good + 5 * MINUTE).is_empty());
    assert_eq!(bench.sports.health().since, Some(first));
    let calls = bench
        .run(Audience::Viewing, good + 5 * MINUTE, good + 6 * MINUTE)
        .await;
    assert!(calls.len() <= 1);
    bench.down(None);
    let back = good + 11 * MINUTE;
    bench.poll(Audience::Viewing, back).await;
    assert_eq!(bench.sports.games(back)[0].stale_since, None);
    let health = bench.sports.health();
    assert_eq!((health.source, health.since), (Source::Ok, Some(back)));
}

#[tokio::test]
async fn a_final_score_does_not_go_stale() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Viewing, START).await;
    bench.board(&[finished("1", START)]);
    let ended = START + 10 * SECOND;
    bench.poll(Audience::Viewing, ended).await;
    bench.down(Some(0));
    bench.poll(Audience::Viewing, ended + 10 * SECOND).await;
    assert_eq!(bench.sports.games(ended + 10 * MINUTE)[0].stale_since, None);
}

#[tokio::test]
async fn a_schedule_failure_is_retried_with_growing_pauses() {
    let bench = Bench::new();
    bench.down(Some(500));
    let calls = bench.run(Audience::Connected, START, START + HOUR).await;
    let teams: Vec<u64> = calls
        .iter()
        .filter(|(_, call)| call.ends_with("teams"))
        .map(|(at, _)| (at - START) / MINUTE)
        .collect();
    assert_eq!(teams[..5], [0, 1, 3, 7, 15]);
    assert!(teams.windows(2).all(|pair| pair[1] - pair[0] <= 10));
}

fn board_seconds(calls: &[(u64, String)], from: u64) -> Vec<u64> {
    let boards = calls.iter().filter(|(_, call)| call.contains("scoreboard"));
    boards.map(|(at, _)| (at - from) / SECOND).collect()
}

#[tokio::test]
async fn failures_during_a_game_are_retried_with_growing_pauses() {
    let refused = ([0, 10, 30, 70, 150, 310, 610, 910], 16);
    let unanswered = ([0, 10, 30, 70, 130, 190, 250, 310], 62);
    for (status, (first, count)) in [
        (403, refused),
        (429, refused),
        (500, unanswered),
        (503, unanswered),
        (0, unanswered),
    ] {
        let bench = Bench::new();
        bench.board(&[live("1", START)]);
        bench.run(Audience::Viewing, START, START + MINUTE).await;
        bench.down(Some(status));
        let from = START + MINUTE;
        let calls = bench.run(Audience::Viewing, from, from + HOUR).await;
        let asked = board_seconds(&calls, from);
        assert_eq!(asked[..8], first, "{status}");
        assert_eq!(asked.len(), count, "{status}");
        bench.down(None);
        let back = from + HOUR + 5 * MINUTE;
        let calls = bench.run(Audience::Viewing, back, back + MINUTE).await;
        assert_eq!(board_seconds(&calls, back), [0, 10, 20, 30, 40, 50]);
        bench.down(Some(status));
        let again = back + MINUTE;
        let calls = bench.run(Audience::Viewing, again, again + MINUTE).await;
        assert_eq!(board_seconds(&calls, again), [0, 10, 30]);
    }
}

#[tokio::test]
async fn a_live_game_stays_on_screen_through_a_short_outage() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.run(Audience::Viewing, START, START + MINUTE).await;
    let from = START + MINUTE;
    let back = from + 151 * SECOND;
    let end = from + 4 * MINUTE;
    bench.down(Some(0));
    bench.run(Audience::Viewing, from, back).await;
    assert_eq!(bench.states(back).len(), 1);
    bench.down(None);
    bench.run(Audience::Viewing, back, end).await;
    assert_eq!(bench.sports.games(end)[0].stale_since, None);
}

#[tokio::test]
async fn a_refusal_after_an_outage_grows_from_its_own_count() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.run(Audience::Viewing, START, START + MINUTE).await;
    let from = START + MINUTE;
    let refused = from + 190 * SECOND;
    bench.down(Some(0));
    bench.run(Audience::Viewing, from, refused).await;
    bench.down(Some(429));
    let calls = bench
        .run(Audience::Viewing, refused, refused + 15 * MINUTE)
        .await;
    assert_eq!(
        board_seconds(&calls, refused),
        [0, 60, 120, 180, 260, 420, 720]
    );
}

#[tokio::test]
async fn failures_after_a_quiet_hour_start_with_short_pauses() {
    for status in [429, 0] {
        let bench = Bench::new();
        bench.board(&[live("1", START)]);
        bench.run(Audience::Viewing, START, START + MINUTE).await;
        bench.down(Some(status));
        let from = START + MINUTE;
        let left = from + 10 * MINUTE;
        bench.run(Audience::Viewing, from, left).await;
        let again = left + HOUR;
        let calls = bench.run(Audience::Viewing, again, again + MINUTE).await;
        assert_eq!(board_seconds(&calls, again), [0, 10, 30], "{status}");
    }
}

#[tokio::test]
async fn a_refusal_that_names_a_wait_is_obeyed_up_to_the_longest_pause() {
    for (status, told, second) in [
        (429, 3, 10),
        (429, 45, 45),
        (429, 120, 120),
        (429, 86_400, 300),
        (503, 120, 120),
        (503, 86_400, 300),
    ] {
        let bench = Bench::new();
        bench.board(&[live("1", START)]);
        bench.run(Audience::Viewing, START, START + MINUTE).await;
        bench.down(Some(status));
        *bench.script.retry_after.lock().unwrap() = Some(Duration::from_secs(told));
        let from = START + MINUTE;
        let calls = bench.run(Audience::Viewing, from, from + 6 * MINUTE).await;
        assert_eq!(board_seconds(&calls, from)[..2], [0, second], "{told}");
        bench.poll(Audience::Viewing, from + HOUR).await;
        let wait = second * SECOND;
        assert!(bench.sports.next_wake(Audience::Viewing, from + HOUR) >= Some(from + HOUR + wait));
    }
}

#[test]
fn one_refusing_league_does_not_slow_another() {
    let mut tracker = tracker::Tracker::default();
    tracker.follow(vec![key("nfl/har"), key("nba/lin")]);
    tracker.observe(START, 0);
    for target in tracker.begin(Audience::Viewing) {
        if target.league() == League::Nfl {
            let failure = Failure {
                error: "ESPN answered 429".into(),
                refused: true,
                told_to_wait: Some(2 * MINUTE),
            };
            tracker.failed(target, failure, 0);
        }
    }
    tracker.observe(START + 70 * SECOND, 70 * SECOND);
    let due = tracker.begin(Audience::Viewing);
    assert!(!due.is_empty());
    assert!(due.iter().all(|target| target.league() == League::Nba));
}

#[tokio::test]
async fn a_live_game_missing_from_a_reply_ages_out() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Viewing, START).await;
    bench.board(&[]);
    bench
        .run(Audience::Viewing, START + 10 * SECOND, START + 2 * MINUTE)
        .await;
    let games = bench.sports.games(START + 2 * MINUTE);
    assert_eq!(games[0].stale_since, Some(START));
    assert!(bench.sports.games(START + 5 * MINUTE).is_empty());
}

#[tokio::test]
async fn a_silent_source_times_out() {
    struct Silent;
    impl Fetch for Silent {
        fn fetch(&self, _: String, _: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
            std::future::pending().boxed()
        }
    }
    let sports = Sports::with_fetch(Arc::new(Silent), API, Duration::from_millis(1));
    sports.follow(vec![key("nfl/har")]);
    sports.poll(Audience::Viewing, START).await;
    assert_eq!(sports.health().error, some("ESPN did not answer in time"));
}

// ---- teams, logos and the wire format ----

#[tokio::test]
async fn teams_are_sorted_by_name_and_cached() {
    let bench = Bench::new();
    bench.sports.follow(Vec::new());
    let teams = bench.sports.teams(League::Nfl, START).await.unwrap();
    assert_eq!(teams.len(), 8);
    assert_eq!(
        serde_json::to_value(&teams[0]).unwrap(),
        json!({"key": "nfl/ash", "abbr": "ASH", "name": "Ashford Anvils"})
    );
    assert!(teams.is_sorted_by(|a, b| a.name <= b.name));
    bench.down(Some(500));
    assert!(bench.sports.teams(League::Nfl, START).await.is_ok());
    assert_eq!(bench.script.calls.lock().unwrap().len(), 1);
    assert!(bench.sports.teams(League::Nba, START).await.is_err());
}

#[tokio::test]
async fn logos_come_only_from_listed_teams_and_current_games() {
    let bench = Bench::new();
    assert!(bench.sports.logo_urls(&key("nfl/har")).is_empty());
    bench.sports.teams(League::Nfl, START).await.unwrap();
    let logos = bench.sports.logo_urls(&key("nfl/har"));
    assert_eq!(
        logos[0],
        "https://a.espncdn.com/i/teamlogos/nfl/500-dark/har.png"
    );
    assert_eq!(
        logos[1],
        "https://a.espncdn.com/i/teamlogos/nfl/500/har.png"
    );
    assert!(bench.sports.logo_urls(&key("nfl/zzz")).is_empty());
    assert!(bench.sports.logo_urls(&key("nba/lal")).is_empty());
}

#[tokio::test]
async fn a_team_is_followed_by_its_listed_name_when_the_scoreboard_differs() {
    struct Hockey;
    impl Fetch for Hockey {
        fn fetch(&self, url: String, _: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
            let name = if url.ends_with("teams") {
                "nhl-teams"
            } else {
                "nhl-live"
            };
            async move { Ok((200, fixture(name))) }.boxed()
        }
    }
    let sports = Sports::with_fetch(Arc::new(Hockey), API, TIMEOUT);
    sports.follow(vec![key("nhl/nord")]);
    let now = espn::instant("2030-01-06T03:30Z").unwrap();
    sports.poll(Audience::Viewing, now).await;
    let games = sports.games(now);
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].away.abbr, "NOR");
    assert_eq!(games[0].away.logo_url, some("/sports/logo/nhl/nord"));
    assert!(!sports.logo_urls(&key("nhl/nord")).is_empty());
}

#[tokio::test]
async fn games_serialize_as_the_contract_says() {
    let bench = Bench::new();
    bench.board(&[live("1001", START)]);
    bench.poll(Audience::Viewing, START).await;
    let games = serde_json::to_value(bench.sports.games(START)).unwrap();
    assert_eq!(
        games,
        json!([{
            "id": "nfl:1001", "league": "nfl", "state": "in", "start": START,
            "period": "3rd", "clock": "8:41", "channel": "Demo Sports",
            "away": {"abbr": "PIN", "score": 10, "color": "2456a6",
                "logoUrl": "/sports/logo/nfl/pin", "record": "5-8", "winner": false},
            "home": {"abbr": "HAR", "score": 17, "color": "c2452d",
                "logoUrl": "/sports/logo/nfl/har", "record": "8-5", "winner": false},
            "situation": {"text": "2nd & 6 at PIN 41", "possession": "away",
                "bases": null, "outs": null, "balls": null, "strikes": null},
            "lineScore": {"labels": ["1", "2", "3", "4"],
                "away": [3, 7, 0, null], "home": [7, 3, 7, null], "totals": null},
            "staleSince": null
        }])
    );
}

// ---- replays ----

struct Theatre {
    clock: Arc<AtomicU64>,
    sports: Sports,
    recorded_start: u64,
}

impl Theatre {
    fn open(league: League) -> Self {
        let recording = Recording::parse(&fixture_text(&format!("{}-game", league.slug())));
        let recording = recording.unwrap();
        assert_eq!(recording.league(), league);
        Self::play(recording)
    }

    fn play(recording: Recording) -> Self {
        let recorded_start = recording.start();
        let clock = Arc::new(AtomicU64::new(START));
        let ticking = clock.clone();
        let ticking: Clock = Arc::new(move || ticking.load(Ordering::SeqCst));
        let teams = recording.teams();
        let scene = Scene {
            recording,
            speed: 1.0,
            before: Duration::ZERO,
            after: Duration::from_secs(3600),
            skip: Duration::ZERO,
        };
        let sports = Sports::with_fetch(Arc::new(Replay::once(vec![scene], ticking)), API, TIMEOUT);
        sports.follow(teams);
        Self {
            clock,
            sports,
            recorded_start,
        }
    }

    async fn at(&self, recorded: u64) -> Option<Game> {
        let now = START + recorded - self.recorded_start;
        self.clock.store(now, Ordering::SeqCst);
        self.sports.poll(Audience::Viewing, now).await;
        self.sports.games(now).into_iter().next()
    }
}

fn score(game: &Game) -> (u32, u32) {
    (game.away.score.unwrap(), game.home.score.unwrap())
}

fn board(game: &Game) -> (u32, u32, &str, Option<&str>) {
    let (away, home) = score(game);
    let period = game.period.as_deref().unwrap_or_default();
    (away, home, period, game.clock.as_deref())
}

fn line(game: &Game) -> &str {
    game.situation.as_ref().map_or("", |s| &s.text)
}

#[tokio::test]
async fn replays_baseball_with_runners_outs_and_count() {
    let theatre = Theatre::open(League::Mlb);
    let game = theatre.at(1_908_203_770_000).await.unwrap();
    assert_eq!((game.state, game.away.score), (State::Pre, None));
    assert_eq!(game.away.record, some("38-36"));
    let game = theatre.at(1_908_204_558_000).await.unwrap();
    assert_eq!(board(&game), (0, 1, "Bot 1st", None));
    assert_eq!(line(&game), "Walk");
    let game = theatre.at(1_908_204_630_000).await.unwrap();
    assert_eq!(line(&game), "1-1 · Strike 1 Looking");
    let now = game.situation.unwrap();
    assert_eq!(now.bases, Some([true, false, false]));
    assert_eq!(
        (now.outs, now.balls, now.strikes),
        (Some(0), Some(1), Some(1))
    );
    let game = theatre.at(1_908_204_785_000).await.unwrap();
    assert_eq!(board(&game), (0, 5, "Bot 1st", None));
    assert_eq!(line(&game), "0-1 · Home run to left field");
    let game = theatre.at(1_908_205_040_000).await.unwrap();
    assert_eq!((board(&game).2, &game.situation), ("End 1st", &None));
    let game = theatre.at(1_908_210_170_000).await.unwrap();
    assert_eq!(game.period, some("Top 6th"));
    let now = game.situation.unwrap();
    assert_eq!((now.bases, now.outs), (Some([true, true, false]), Some(0)));
    theatre.at(1_908_213_700_000).await.unwrap();
    let game = theatre.at(1_908_213_710_000).await.unwrap();
    assert_eq!(
        (game.state, board(&game)),
        (State::Post, (6, 7, "Final", None))
    );
    assert!(game.home.winner && !game.away.winner);
}

#[tokio::test]
async fn replays_soccer_with_a_rising_clock() {
    let theatre = Theatre::open(League::Mls);
    let game = theatre.at(1_908_327_153_000).await.unwrap();
    assert_eq!(board(&game), (0, 1, "1st half", Some("45+2'")));
    assert_eq!(line(&game), "Yellow card, 38' · Player 6");
    let game = theatre.at(1_908_327_300_000).await.unwrap();
    assert_eq!(board(&game), (0, 1, "Halftime", None));
    let game = theatre.at(1_908_328_880_000).await.unwrap();
    assert_eq!(board(&game), (1, 1, "2nd half", Some("57'")));
    assert_eq!(line(&game), "Goal, 57' · Player 10");
    let game = theatre.at(1_908_330_970_000).await.unwrap();
    assert_eq!(
        (score(&game), line(&game)),
        ((1, 2), "Goal, 90+2' · Player 14")
    );
    let game = theatre.at(1_908_331_210_000).await.unwrap();
    assert_eq!(
        (game.state, board(&game)),
        (State::Post, (1, 2, "Final", None))
    );
}

#[tokio::test]
async fn replays_basketball_with_overtime() {
    let theatre = Theatre::open(League::Wnba);
    let game = theatre.at(1_910_800_221_000).await.unwrap();
    assert_eq!(board(&game), (43, 42, "2nd", Some("1:28")));
    assert_eq!(line(&game), "Layup made");
    let game = theatre.at(1_910_800_430_000).await.unwrap();
    assert_eq!(board(&game), (47, 43, "Halftime", None));
    theatre.at(1_910_804_150_000).await.unwrap();
    let game = theatre.at(1_910_804_160_000).await.unwrap();
    assert_eq!(board(&game), (103, 87, "Final", None));
    let theatre = Theatre::open(League::Nba);
    let game = theatre.at(1_894_505_725_000).await.unwrap();
    assert_eq!(board(&game), (21, 28, "1st", Some("9.5")));
    let game = theatre.at(1_894_505_760_000).await.unwrap();
    assert_eq!(board(&game), (21, 29, "End 1st", None));
    let game = theatre.at(1_894_511_800_000).await.unwrap();
    assert_eq!(board(&game), (112, 112, "OT", Some("4:37")));
    let game = theatre.at(1_894_512_390_000).await.unwrap();
    assert_eq!(board(&game), (123, 125, "Final/OT", None));
}

#[tokio::test]
async fn replays_football_and_hockey() {
    let theatre = Theatre::open(League::Nfl);
    let game = theatre.at(1_894_500_694_000).await.unwrap();
    assert_eq!(board(&game), (7, 0, "2nd", Some("4:49")));
    assert_eq!(line(&game), "1st & Goal at HAR 7");
    assert_eq!(game.situation.unwrap().possession, Some(HomeAway::Away));
    let theatre = Theatre::open(League::Nhl);
    let game = theatre.at(1_894_500_033_000).await.unwrap();
    assert_eq!(board(&game), (1, 2, "3rd", Some("7:44")));
    assert_eq!(line(&game), "Off-side");
    let game = theatre.at(1_894_501_819_000).await.unwrap();
    assert_eq!((score(&game), game.period), ((2, 2), some("OT")));
    let game = theatre.at(1_894_501_920_000).await.unwrap();
    assert_eq!(board(&game), (2, 3, "Final/OT", None));
}

#[tokio::test]
async fn replays_the_line_score_as_the_game_goes_on() {
    let row = |game: Game| {
        let line = game.line_score.unwrap();
        (line.labels, line.away, line.home)
    };
    let theatre = Theatre::open(League::Mlb);
    assert_eq!(
        theatre.at(1_908_203_770_000).await.unwrap().line_score,
        None
    );
    let game = theatre.at(1_908_210_170_000).await.unwrap();
    let totals = game.line_score.as_ref().unwrap().totals.as_ref().unwrap();
    assert_eq!((totals.away[0], totals.home[0]), score(&game));
    let innings = columns(
        "1 2 3 4 5 6 7 8 9",
        "0 2 2 0 0 0 x x x",
        "5 2 0 0 0 x x x x",
    );
    assert_eq!(row(game), innings);
    let theatre = Theatre::open(League::Nba);
    let game = theatre.at(1_894_505_725_000).await.unwrap();
    assert_eq!(row(game), columns("1 2 3 4", "21 x x x", "28 x x x"));
    let game = theatre.at(1_894_511_800_000).await.unwrap();
    let overtime = columns("1 2 3 4 OT", "21 29 31 31 0", "29 23 28 32 0");
    assert_eq!(row(game), overtime);
    let theatre = Theatre::open(League::Mls);
    let game = theatre.at(1_908_327_300_000).await.unwrap();
    assert_eq!(row(game), columns("1 2", "0 x", "1 x"));
}

#[tokio::test]
async fn every_moment_of_every_invented_game_has_a_line_score() {
    for league in League::ALL {
        let recording = Recording::parse(&fixture_text(&format!("{}-game", league.slug())));
        let recording = recording.unwrap();
        let (start, end) = (recording.start(), recording.end());
        let theatre = Theatre::play(recording);
        for moment in (start..end + 12 * SECOND).step_by(11 * SECOND as usize) {
            let game = theatre.at(moment).await.unwrap();
            let shown = game.line_score.is_some();
            assert_eq!(shown, game.state != State::Pre, "{league:?} {moment}");
        }
    }
}

// ---- local recordings ----

fn local_recordings() -> Vec<(String, League, String)> {
    let Some(directory) = std::env::var_os("TUXTHING_SPORTS_RECORDINGS") else {
        println!("skipped: TUXTHING_SPORTS_RECORDINGS names no directory");
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let league = name.split('-').next().unwrap().parse().unwrap();
        found.push((name, league, std::fs::read_to_string(&path).unwrap()));
    }
    assert!(!found.is_empty(), "no recordings in the directory");
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

#[tokio::test]
async fn local_recordings_parse_and_replay_if_their_directory_is_named() {
    for (name, league, text) in local_recordings() {
        let body: Value = serde_json::from_str(&text).unwrap();
        if name.ends_with("-game") {
            let recording = Recording::parse(&text).unwrap();
            let (start, end) = (recording.start(), recording.end());
            let theatre = Theatre::play(recording);
            let mut lines = 0;
            for moment in (start..end).step_by(30 * SECOND as usize) {
                let game = theatre.at(moment).await.unwrap();
                lines += usize::from(game.situation.is_some());
            }
            assert!(lines > 0, "{name}");
            let game = theatre.at(end + 11 * SECOND).await.unwrap();
            assert_eq!(game.state, State::Post, "{name}");
            for side in body["event"]["competitions"][0]["competitors"]
                .as_array()
                .unwrap()
            {
                let shown = if side["homeAway"] == "home" {
                    &game.home
                } else {
                    &game.away
                };
                assert_eq!(
                    json!(shown.score.unwrap().to_string()),
                    side["score"],
                    "{name}"
                );
            }
            println!(
                "{name}: replayed to {:?}, {lines} situation lines",
                score(&game)
            );
        } else if name.ends_with("-teams") {
            let teams = espn::teams(&body).unwrap();
            let listed = body["sports"][0]["leagues"][0]["teams"].as_array().unwrap();
            assert_eq!(teams.len(), listed.len(), "{name}");
            for away in &teams {
                for home in teams.iter().filter(|home| home.id != away.id) {
                    let (a, h) = colors::pair(away.colors, home.colors);
                    let apart = colors::distance(a, h);
                    assert!(apart >= 120.0, "{} {} {apart}", away.abbr, home.abbr);
                }
            }
            println!("{name}: {} teams", teams.len());
        } else {
            let events = espn::scoreboard(league, &body).unwrap();
            assert_eq!(
                events.len(),
                body["events"].as_array().unwrap().len(),
                "{name}"
            );
            let lines = events.iter().filter(|e| e.line_score.is_some()).count();
            println!("{name}: {} games, {lines} line scores", events.len());
        }
    }
}

#[tokio::test]
async fn the_demo_shows_several_states_and_keeps_looping() {
    let clock = Arc::new(AtomicU64::new(START));
    let ticking = clock.clone();
    let demo = Replay::demo(Arc::new(move || ticking.load(Ordering::SeqCst)));
    let (replay, teams) = demo.unwrap();
    let sports = Sports::with_fetch(Arc::new(replay), API, TIMEOUT);
    sports.follow(teams);
    let mut seen = [0; 3];
    let mut now = START;
    while now < START + 3 * HOUR {
        clock.store(now, Ordering::SeqCst);
        sports.poll(Audience::Viewing, now).await;
        let games = sports.games(now);
        assert_eq!(games.len(), 3, "{} s in", (now - START) / SECOND);
        for game in games {
            assert_eq!(game.stale_since, None);
            seen[game.state as usize] += 1;
        }
        now = sports.next_wake(Audience::Viewing, now).unwrap();
    }
    assert!(seen.iter().all(|count| *count > 20), "{seen:?}");
    assert_eq!(sports.health().source, Source::Ok);
}

#[tokio::test]
async fn the_demo_starts_with_one_game_ahead_and_two_in_play() {
    let (replay, teams) = Replay::demo(Arc::new(|| START)).unwrap();
    let sports = Sports::with_fetch(Arc::new(replay), API, TIMEOUT);
    sports.follow(teams);
    sports.poll(Audience::Viewing, START).await;
    let states: Vec<State> = sports.games(START).iter().map(|g| g.state).collect();
    assert_eq!(states, [State::In, State::In, State::Pre]);
}

#[tokio::test]
async fn a_team_list_nobody_follows_is_refreshed_after_a_day() {
    let bench = Bench::new();
    bench.sports.follow(Vec::new());
    let mut asked = Vec::new();
    for hours in [0, 23, 25, 26] {
        let now = START + hours * HOUR;
        bench.sports.teams(League::Nfl, now).await.unwrap();
        asked.push(bench.script.calls.lock().unwrap().len());
    }
    assert_eq!(asked, [1, 1, 2, 2]);
}

#[tokio::test]
async fn an_unlisted_opponent_with_a_followed_abbreviation_is_not_followed() {
    let bench = Bench::new();
    let mut other = live("1", START);
    let sides = &mut other["competitions"][0]["competitors"];
    for side in sides.as_array_mut().unwrap() {
        if side["team"]["abbreviation"] == "HAR" {
            side["team"]["id"] = json!("99999");
        }
    }
    bench.board(std::slice::from_ref(&other));
    bench.poll(Audience::Viewing, START).await;
    assert!(bench.states(START).is_empty());
    bench.sports.follow(vec![key("nfl/pin")]);
    let games = bench.sports.games(START);
    assert_eq!(games[0].home.abbr, "HAR");
    assert_eq!(games[0].home.logo_url, None);
}

#[tokio::test]
async fn switching_off_and_on_keeps_the_ten_second_spacing_and_the_games() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    let mut asked = Vec::new();
    for second in 0..25 {
        let now = START + second * SECOND;
        bench.sports.follow(vec![key("nfl/har")]);
        let calls = bench.poll(Audience::Viewing, now).await;
        asked.extend(calls.into_iter().map(|call| (second, call)));
        assert_eq!(bench.states(now).len(), 1);
        bench.sports.follow(Vec::new());
        assert!(bench.states(now).is_empty());
    }
    let boards = asked.iter().filter(|(_, call)| call.contains("scoreboard"));
    let boards: Vec<u64> = boards.map(|(second, _)| *second).collect();
    assert_eq!(boards, [0, 10, 20]);
    assert_eq!(asked.len() - boards.len(), 1);
}

#[tokio::test]
async fn an_outage_is_forgotten_while_its_league_is_not_followed() {
    let bench = Bench::new();
    bench.down(Some(503));
    bench.poll(Audience::Viewing, START).await;
    assert_eq!(bench.sports.health().source, Source::Failing);
    bench.sports.follow(Vec::new());
    assert_eq!(bench.sports.health().source, Source::Ok);
    bench.sports.follow(vec![key("nfl/har")]);
    let health = bench.sports.health();
    assert_eq!((health.source, health.since), (Source::Ok, None));
    let again = bench.sports.next_wake(Audience::Viewing, START + SECOND);
    assert_eq!(again, Some(START + 10 * SECOND));
}

#[tokio::test]
async fn a_league_followed_again_is_asked_soon_after_many_failures() {
    for status in [429, 0] {
        let bench = Bench::new();
        bench.board(&[live("1", START)]);
        bench.run(Audience::Viewing, START, START + MINUTE).await;
        bench.down(Some(status));
        let from = START + MINUTE;
        let now = from + 560 * SECOND;
        let calls = bench.run(Audience::Viewing, from, now).await;
        assert!(board_seconds(&calls, from).len() >= 6);
        let paused = bench.sports.next_wake(Audience::Viewing, now);
        assert!(paused > Some(now + 10 * SECOND), "{status}");
        bench.sports.follow(Vec::new());
        bench.sports.follow(vec![key("nfl/har")]);
        let again = bench.sports.next_wake(Audience::Viewing, now);
        assert!(again <= Some(now + 10 * SECOND), "{status}");
    }
}

#[tokio::test]
async fn a_league_followed_again_still_gets_the_wait_espn_named() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.run(Audience::Viewing, START, START + MINUTE).await;
    bench.down(Some(429));
    *bench.script.retry_after.lock().unwrap() = Some(Duration::from_secs(120));
    let from = START + MINUTE;
    bench.poll(Audience::Viewing, from).await;
    bench.sports.follow(Vec::new());
    bench.sports.follow(vec![key("nfl/har")]);
    let calls = bench.run(Audience::Viewing, from, from + 3 * MINUTE).await;
    assert_eq!(board_seconds(&calls, from), [120]);
}

#[tokio::test]
async fn a_dropped_request_is_repeated_soon() {
    struct Hanging(Arc<Mutex<usize>>);
    impl Fetch for Hanging {
        fn fetch(&self, _: String, _: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
            *self.0.lock().unwrap() += 1;
            std::future::pending().boxed()
        }
    }
    let asked = Arc::new(Mutex::new(0));
    let sports = Sports::with_fetch(Arc::new(Hanging(asked.clone())), API, TIMEOUT);
    sports.follow(vec![key("nfl/har")]);
    assert!(
        sports
            .poll(Audience::Connected, START)
            .now_or_never()
            .is_none()
    );
    sports.follow(Vec::new());
    sports.follow(vec![key("nfl/har")]);
    let soon = START + 10 * SECOND;
    assert_eq!(sports.next_wake(Audience::Connected, START), Some(soon));
    let before = *asked.lock().unwrap();
    assert!(
        sports
            .poll(Audience::Connected, soon)
            .now_or_never()
            .is_none()
    );
    assert_eq!(*asked.lock().unwrap(), before + 2);
}

// ---- clock changes ----

fn with_score(mut game: Value, score: &str) -> Value {
    for side in 0..2 {
        game["competitions"][0]["competitors"][side]["score"] = json!(score);
    }
    game
}

#[tokio::test]
async fn a_clock_set_back_keeps_the_age_of_a_score_and_the_polling() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Viewing, START + 3 * HOUR).await;
    bench.board(&[with_score(live("1", START), "42")]);
    let now = START + HOUR;
    assert_eq!(bench.sports.games(now)[0].stale_since, None);
    bench.time_passes(2 * MINUTE);
    let stale_since = bench.sports.games(now)[0].stale_since;
    assert_eq!(stale_since, Some(now - 2 * MINUTE));
    bench.time_passes(3 * MINUTE);
    assert!(bench.sports.games(now).is_empty());
    assert_eq!(bench.sports.next_wake(Audience::Viewing, now), Some(now));
    bench.poll(Audience::Viewing, now).await;
    let games = bench.sports.games(now);
    assert_eq!(
        (games[0].home.score, games[0].stale_since),
        (Some(42), None)
    );
}

#[tokio::test]
async fn a_clock_set_back_while_nobody_is_connected_hides_the_old_score() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Connected, START + HOUR).await;
    bench.board(&[with_score(live("1", START), "42")]);
    bench.time_passes(4 * HOUR);
    let corrected = START + HOUR + 15 * SECOND;
    assert!(bench.sports.games(corrected).is_empty());
    bench.poll(Audience::Connected, corrected).await;
    let games = bench.sports.games(corrected);
    assert_eq!(
        (games[0].home.score, games[0].stale_since),
        (Some(42), None)
    );
}

#[tokio::test]
async fn a_clock_that_jumps_ahead_and_back_takes_nothing_from_a_final_or_a_delay() {
    let ended = START + 3 * HOUR;
    let delayed = game("1", START, "in", "STATUS_DELAYED");
    for (last, minutes) in [(finished("1", START), 15), (delayed, 60)] {
        let bench = Bench::new();
        bench.board(&[live("1", START)]);
        bench.poll(Audience::Viewing, ended - 10 * SECOND).await;
        bench.board(&[last]);
        bench.poll(Audience::Viewing, ended).await;
        bench.poll(Audience::Viewing, ended + 4 * HOUR).await;
        bench.poll(Audience::Viewing, ended + MINUTE).await;
        let closes = ended + minutes * MINUTE;
        bench
            .run(Audience::Viewing, ended + 70 * SECOND, closes - SECOND)
            .await;
        assert_eq!(bench.states(closes - SECOND).len(), 1);
        assert!(bench.states(closes).is_empty());
    }
}

#[tokio::test]
async fn a_clock_set_back_keeps_the_ten_second_spacing() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Viewing, START + 3 * HOUR).await;
    let now = START + HOUR;
    let calls = bench.run(Audience::Viewing, now, now + MINUTE).await;
    let boards = calls.iter().filter(|(_, call)| call.contains("scoreboard"));
    let boards: Vec<u64> = boards.map(|(at, _)| at - now).collect();
    assert_eq!(boards, [10_000, 20_000, 30_000, 40_000, 50_000]);
}

#[tokio::test]
async fn a_final_keeps_its_fifteen_minutes_when_the_clock_is_set_back() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    let ended = START + 3 * HOUR;
    bench.poll(Audience::Viewing, ended - 10 * SECOND).await;
    bench.board(&[finished("1", START)]);
    bench.poll(Audience::Viewing, ended).await;
    bench.poll(Audience::Viewing, ended + 5 * MINUTE).await;
    let now = START + HOUR;
    bench.run(Audience::Viewing, now, now + 9 * MINUTE).await;
    assert_eq!(bench.states(now + 9 * MINUTE)[0].1, State::Post);
    assert!(bench.states(now + 10 * MINUTE).is_empty());
    assert!(bench.states(ended + MINUTE).is_empty());
}

#[tokio::test]
async fn a_delay_keeps_its_hour_when_the_clock_is_set_back() {
    let bench = Bench::new();
    bench.board(&[game("1", START, "in", "STATUS_DELAYED")]);
    let wrong = START + 3 * HOUR;
    bench.poll(Audience::Viewing, wrong).await;
    bench.poll(Audience::Viewing, wrong + 20 * MINUTE).await;
    let now = START + HOUR;
    bench.run(Audience::Viewing, now, now + 39 * MINUTE).await;
    assert_eq!(bench.states(now + 39 * MINUTE).len(), 1);
    bench
        .run(Audience::Viewing, now + 39 * MINUTE, now + 41 * MINUTE)
        .await;
    assert!(bench.states(now + 41 * MINUTE).is_empty());
}

#[tokio::test]
async fn team_lists_are_refreshed_a_day_after_the_clock_is_set_back() {
    let bench = Bench::new();
    bench.sports.follow(Vec::new());
    let wrong = START + 1000 * HOUR;
    for now in [wrong, START, START + 23 * HOUR, START + 25 * HOUR] {
        bench.sports.teams(League::Nfl, now).await.unwrap();
    }
    assert_eq!(bench.script.calls.lock().unwrap().len(), 2);
}

#[test]
fn a_reply_that_outlives_a_clock_change_keeps_its_age() {
    let mut tracker = tracker::Tracker::default();
    tracker.follow(vec![key("nfl/har")]);
    tracker.observe(START + 3 * HOUR, 0);
    let asked_at = tracker.elapsed();
    let day = Day::at(START);
    let asked = tracker.begin(Audience::Viewing);
    assert!(asked.contains(&Target::Scoreboard(League::Nfl, day)));
    let now = START + HOUR;
    tracker.observe(now, 5 * SECOND);
    let game = events(League::Nfl, "nfl-live");
    tracker.scoreboard_loaded(League::Nfl, day, game, asked_at);
    assert_eq!(tracker.games()[0].stale_since, None);
    tracker.observe(now, 100 * SECOND);
    assert_eq!(tracker.games()[0].stale_since, Some(now - 100 * SECOND));
    tracker.observe(now, 5 * MINUTE);
    assert!(tracker.games().is_empty());
}

#[tokio::test]
async fn a_small_step_back_does_not_blank_the_page() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Viewing, START + HOUR).await;
    let now = START + HOUR - 5 * SECOND;
    bench.poll(Audience::Viewing, now).await;
    assert_eq!(bench.sports.games(now)[0].stale_since, None);
}

#[tokio::test]
async fn waking_from_suspend_hides_the_old_score_and_asks_at_once() {
    let bench = Bench::new();
    bench.board(&[live("1", START)]);
    bench.poll(Audience::Viewing, START).await;
    bench.board(&[with_score(live("1", START), "42")]);
    let awake = START + 2 * HOUR;
    assert!(bench.sports.games(awake).is_empty());
    bench.poll(Audience::Viewing, awake).await;
    let games = bench.sports.games(awake);
    assert_eq!(
        (games[0].home.score, games[0].stale_since),
        (Some(42), None)
    );
}

// ---- the invariant ----

struct Truth {
    passed: AtomicU64,
    down: AtomicU64,
}

struct Telling(Arc<Truth>);

impl Fetch for Telling {
    fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        let reply = if self.0.down.load(Ordering::SeqCst) == 1 {
            (503, Value::Null)
        } else if url.ends_with("teams") {
            (200, fixture("nfl-teams"))
        } else if params[0].1 == Day::at(START).param() {
            let second = self.0.passed.load(Ordering::SeqCst) / SECOND;
            let (hundreds, rest) = (second / 1000, second % 1000);
            let mut game = live("1", START);
            for side in game["competitions"][0]["competitors"]
                .as_array_mut()
                .unwrap()
            {
                let home = side["homeAway"] == "home";
                side["score"] = json!(if home { rest } else { hundreds }.to_string());
            }
            (200, json!({"events": [game]}))
        } else {
            (200, json!({"events": []}))
        };
        async move { Ok(reply) }.boxed()
    }
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, sides: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) % sides
    }
}

#[tokio::test]
async fn a_score_is_current_only_if_its_answer_is_recent_whatever_the_clock_does() {
    let (mut current, mut greyed, mut hidden) = (0, 0, 0);
    for round in 0..60 {
        let mut dice = Dice(round * 7919 + 1);
        let truth = Arc::new(Truth {
            passed: AtomicU64::new(0),
            down: AtomicU64::new(0),
        });
        let mut sports = Sports::with_fetch(Arc::new(Telling(truth.clone())), API, TIMEOUT);
        let running = truth.clone();
        sports.uptime = Box::new(move || running.passed.load(Ordering::SeqCst));
        sports.follow(vec![key("nfl/har")]);
        let mut wrong_by = 0_i64;
        let mut audience = Audience::Viewing;
        for _ in 0..200 {
            let passes = match dice.below(20) {
                0 => dice.below(2 * HOUR),
                1..4 => dice.below(6 * MINUTE),
                _ => dice.below(20 * SECOND),
            };
            let passed = truth.passed.fetch_add(passes, Ordering::SeqCst) + passes;
            match dice.below(12) {
                0 => wrong_by = dice.below(6 * HOUR) as i64 - 3 * HOUR as i64,
                1 => wrong_by -= passes as i64,
                2 => wrong_by -= dice.below(5 * SECOND) as i64,
                3 => wrong_by = 0,
                _ => {}
            }
            let now = (START + HOUR + passed).saturating_add_signed(wrong_by);
            match dice.below(8) {
                0 => audience = Audience::Nobody,
                1 => audience = Audience::Connected,
                2 | 3 => audience = Audience::Viewing,
                4 => truth.down.store(dice.below(2), Ordering::SeqCst),
                _ => {}
            }
            let check = |sports: &Sports| {
                let games = sports.games(now);
                let Some(game) = games.iter().find(|game| game.state == State::In) else {
                    return 0;
                };
                let (away, home) = score(game);
                let answered = u64::from(away * 1000 + home) * SECOND;
                let age = passed - answered;
                assert!(age < 5 * MINUTE + 2 * SECOND, "{age} ms old and shown");
                match game.stale_since {
                    None => assert!(age < 92 * SECOND, "{age} ms old and shown as current"),
                    Some(since) => assert!(now - since + 2 * SECOND >= age, "a wrong age"),
                }
                1 + usize::from(game.stale_since.is_some())
            };
            check(&sports);
            sports.poll(audience, now).await;
            match check(&sports) {
                0 => hidden += 1,
                1 => current += 1,
                _ => greyed += 1,
            }
            let wake = sports.next_wake(audience, now);
            assert_eq!(wake.is_none(), audience == Audience::Nobody);
            assert!(wake.is_none_or(|at| (now..=now + 10 * MINUTE).contains(&at)));
        }
    }
    let seen = [current, greyed, hidden];
    assert!(seen.iter().all(|count| *count > 200), "{seen:?}");
}

#[test]
fn interruptions_are_recognised_in_any_status_text() {
    for (field, words, label) in [
        ("shortDetail", "Rain Delay, Top 5th", "Delayed"),
        ("shortDetail", "DELAYED", "Delayed"),
        ("detail", "Game delayed - weather", "Delayed"),
        ("description", "Suspended", "Suspended"),
        ("detail", "Postponed", "Postponed"),
        ("detail", "Cancelled", "Canceled"),
    ] {
        for state in ["pre", "in", "post"] {
            let mut value = playing(5, "STATUS_IN_PROGRESS", "Top 5th", "0:00");
            value["type"]["state"] = json!(state);
            value["type"][field] = json!(words);
            let game = status(League::Mlb, value);
            assert!(
                matches!(game.phase, Phase::Delayed { .. }),
                "{state} {words}"
            );
            assert_eq!((game.period, game.clock), (some(label), None));
            assert_eq!(game.situation, None);
        }
    }
}

#[test]
fn ordinary_status_text_is_not_an_interruption() {
    let texts = [
        "Top 5th",
        "8:41 - 3rd Quarter",
        "End of 2nd Period",
        "Halftime",
        "In Progress",
        "12/22 - 7:00 PM EST",
        "Tue, December 22nd at 7:00 PM EST",
        "90'+6'",
        "Final/10",
    ];
    for text in texts {
        let mut value = playing(2, "STATUS_IN_PROGRESS", text, "5:00");
        value["type"]["detail"] = json!(text);
        value["type"]["description"] = json!(text);
        assert_eq!(status(League::Nba, value).phase, Phase::Live, "{text}");
    }
    let mut value = playing(7, "STATUS_FINAL", "Final/7", "0:00");
    value["type"]["state"] = json!("post");
    value["type"]["completed"] = json!(true);
    value["type"]["detail"] = json!("Final/7 (rain delay)");
    let game = status(League::Mlb, value);
    assert_eq!((game.phase, game.period), (Phase::Post, some("Final/7")));
}

#[test]
fn a_down_outside_one_to_four_shows_no_down_text() {
    let text = |down: Value, distance: Value, words: &str| {
        let value = json!({"situation": {"down": down, "distance": distance,
            "downDistanceText": words, "lastPlay": {"text": "Kickoff"}}});
        situation(League::Nfl, value).unwrap().text
    };
    for down in [
        json!(-1),
        json!(0),
        json!(5),
        json!(2.5),
        json!("x"),
        json!({}),
    ] {
        assert_eq!(
            text(down.clone(), json!(7), "2nd & 7 at HAR 34"),
            "Kickoff",
            "{down}"
        );
    }
    for (distance, words) in [
        (json!(-3), "2nd & 7 at HAR 34"),
        (json!(100), "2nd & 7 at HAR 34"),
        (json!(null), "2nd & -3 at HAR 34"),
        (json!(null), "2nd & 7 at HAR 340"),
        (json!(null), "-1 & 0"),
        (json!(null), "5th & 1"),
    ] {
        assert_eq!(text(json!(2), distance, words), "Kickoff", "{words}");
    }
    for words in ["2nd & 7 at HAR 34", "1st & Goal at HAR 5", "1st & 10 at 50"] {
        assert_eq!(text(json!(1), json!(10), words), words);
        assert_eq!(text(json!(null), json!(null), words), words);
    }
}

#[test]
fn impossible_periods_and_clocks_are_left_out() {
    let live = "STATUS_IN_PROGRESS";
    for (league, period, clock) in [
        (League::Nfl, 40, "99:99"),
        (League::Nba, 5000, "1:75"),
        (League::Nba, 40, "61.2"),
        (League::Nhl, 40, "5"),
        (League::Mlb, 99, "0:00"),
        (League::Mls, 6, "999'"),
        (League::Mls, 9, "45'+99'"),
        (League::Mls, 9, "3-4"),
    ] {
        let value = playing(period, live, "", clock);
        assert_eq!(labels(league, value), (None, None), "{league:?} {clock}");
    }
    for (league, clock) in [
        (League::Nhl, "20:00"),
        (League::Nba, "0.0"),
        (League::Nfl, "0:05"),
        (League::Mls, "120'"),
    ] {
        assert_eq!(labels(league, playing(1, live, "", clock)).1, some(clock));
    }
    let done = |detail: &str| {
        let value = json!({"period": 77, "type":
            {"name": "STATUS_FINAL", "state": "post", "completed": true, "shortDetail": detail}});
        labels(League::Mlb, value).0
    };
    assert_eq!(done("Final/-1"), some("Final"));
    assert_eq!(done("Final/400"), some("Final"));
    assert_eq!(done("Final/12"), some("Final/12"));
}

#[test]
fn impossible_counts_and_minutes_are_left_out() {
    let odd = json!({"situation": {"balls": 9, "strikes": 1, "outs": -1, "onFirst": true,
        "lastPlay": {"text": "Foul"}}});
    let line = situation(League::Mlb, odd).unwrap();
    assert_eq!((line.text.as_str(), line.outs), ("Foul", None));
    assert_eq!((line.balls, line.strikes), (None, None));
    let goal = json!({"details": [{"type": {"text": "Goal"}, "clock": {"displayValue": "-5'"},
        "scoringPlay": true, "athletesInvolved": [{"displayName": "A B"}]}]});
    assert_eq!(situation(League::Mls, goal).unwrap().text, "Goal · A B");
}

#[tokio::test]
async fn a_failing_team_list_is_not_a_scores_outage() {
    let mut tracker = tracker::Tracker::default();
    tracker.follow(vec![key("nfl/har")]);
    tracker.observe(START, 0);
    tracker.begin(Audience::Viewing);
    let day = Day::at(START);
    tracker.scoreboard_loaded(League::Nfl, day, events(League::Nfl, "nfl-live"), 0);
    let failure = Failure {
        error: "ESPN answered 503".into(),
        ..Failure::default()
    };
    tracker.failed(Target::Teams(League::Nfl), failure, 0);
    let health = tracker.health();
    assert_eq!((health.source, health.error), (Source::Ok, None));
}

#[tokio::test]
async fn an_outage_is_forgotten_with_the_day_it_belongs_to() {
    let bench = Bench::new();
    let yesterday = Day::at(START - 12 * HOUR);
    let mut leaves = START;
    while Day::at(leaves - 12 * HOUR) == yesterday {
        leaves += MINUTE;
    }
    let old = format!("football/nfl/scoreboard?{}", yesterday.param());
    let games = json!({"events": [finished("9", leaves - 20 * HOUR)]});
    bench.script.boards.lock().unwrap().insert(old, games);
    let fails = leaves - 150 * MINUTE;
    let recovers = leaves + 5 * MINUTE;
    bench
        .run(Audience::Connected, leaves - 8 * HOUR, fails)
        .await;
    assert_eq!(bench.sports.health().source, Source::Ok);
    bench.down(Some(503));
    bench.run(Audience::Connected, fails, recovers).await;
    assert_eq!(bench.sports.health().source, Source::Failing);
    bench.down(None);
    bench
        .run(Audience::Connected, recovers, recovers + 11 * MINUTE)
        .await;
    assert_eq!(bench.sports.health().source, Source::Ok);
}
