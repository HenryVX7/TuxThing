use super::*;
use bytes::Bytes;
use futures_util::future::join_all;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use tuxthing::sports::{Params, Reply, State};

const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const START: u64 = 1_797_962_400_000;

const TEAMS_PAUSE: u64 = 5 * SECOND;
const LEAGUES: [&str; 6] = ["nfl", "nba", "mlb", "nhl", "mls", "wnba"];

struct Source {
    replay: Replay,
    calls: Mutex<Vec<String>>,
    hang: Mutex<&'static str>,
    broken: AtomicBool,
    dropped: Arc<AtomicUsize>,
}

struct Dropped(Arc<AtomicUsize>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Shared(Arc<Source>);

impl Fetch for Shared {
    fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        lock(&self.0.calls).push(url.clone());
        let hang = *lock(&self.0.hang);
        if !hang.is_empty() && url.ends_with(hang) {
            let dropped = Dropped(self.0.dropped.clone());
            return async move {
                let _dropped = dropped;
                pending().await
            }
            .boxed();
        }
        if self.0.broken.load(Ordering::SeqCst) {
            return async { Ok((503, Value::Null)) }.boxed();
        }
        self.0.replay.fetch(url, params)
    }
}

#[derive(Default)]
struct Pictures {
    asked: Mutex<Vec<String>>,
    missing: Mutex<&'static str>,
    closed: AtomicBool,
}

struct Album(Arc<Pictures>);

impl Logos for Album {
    fn load(&self, url: String) -> BoxFuture<'static, Option<Image>> {
        lock(&self.0.asked).push(url.clone());
        let missing = *lock(&self.0.missing);
        let found = missing.is_empty() || !url.contains(missing);
        let image = found.then(|| (Bytes::from(url), "image/png".to_owned()));
        async move { image }.boxed()
    }

    fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }
}

struct Bench {
    scores: Arc<Scores>,
    source: Arc<Source>,
    pictures: Arc<Pictures>,
    clock: Arc<AtomicU64>,
    reads: Arc<AtomicUsize>,
    stop: watch::Sender<bool>,
    driver: Option<tokio::task::JoinHandle<()>>,
}

fn bench() -> Bench {
    let clock = Arc::new(AtomicU64::new(START));
    let reads = Arc::new(AtomicUsize::new(0));
    let (time, counter) = (clock.clone(), reads.clone());
    let now: Clock = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        time.load(Ordering::SeqCst)
    });
    let source = Arc::new(Source {
        replay: Replay::demo(now.clone()).unwrap().0,
        calls: Mutex::default(),
        hang: Mutex::default(),
        broken: AtomicBool::new(false),
        dropped: Arc::default(),
    });
    let pictures = Arc::new(Pictures::default());
    let album = pictures.clone();
    let fetch = Arc::new(Shared(source.clone()));
    let scores = Arc::new(Scores::with(
        Sports::with_fetch(fetch, sports::API, sports::TIMEOUT),
        None,
        Box::new(move || Some(Arc::new(Album(album.clone())))),
        now,
        Duration::from_millis(5),
    ));
    let (stop, shutdown) = watch::channel(false);
    let driver = Some(tokio::spawn(scores.clone().run(shutdown)));
    Bench {
        scores,
        source,
        pictures,
        clock,
        reads,
        stop,
        driver,
    }
}

impl Bench {
    fn choose(&self, enabled: Option<bool>, teams: &str) {
        self.scores.apply(|| Choice {
            enabled,
            teams: teams.into(),
        });
    }

    fn calls(&self, what: &str) -> usize {
        let calls = lock(&self.source.calls);
        calls.iter().filter(|url| url.ends_with(what)).count()
    }

    fn hang(&self, what: &'static str) {
        *lock(&self.source.hang) = what;
    }

    async fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
        let seen = self.reads.load(Ordering::SeqCst);
        until("the driver going round", || {
            self.reads.load(Ordering::SeqCst) >= seen + 20
        })
        .await;
    }

    async fn rest(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    async fn stopped(&mut self) {
        self.stop.send_replace(true);
        let driver = self.driver.take().unwrap();
        let limit = Duration::from_millis(500);
        tokio::time::timeout(limit, driver).await.unwrap().unwrap();
    }
}

async fn until(what: &str, check: impl Fn() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < Duration::from_secs(5), "never: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn games(seat: &mut Seat, wanted: &[&str]) -> Value {
    let limit = Duration::from_secs(5);
    let found = tokio::time::timeout(limit, async {
        loop {
            let message = seat.message();
            let games = message["games"].as_array().unwrap();
            let homes: Vec<_> = games.iter().map(|g| g["home"]["abbr"].clone()).collect();
            if homes == wanted {
                return message;
            }
            seat.changed().await.unwrap();
        }
    });
    let found = found.await;
    found.unwrap_or_else(|_| panic!("never showed {wanted:?}"))
}

fn error<T>(result: anyhow::Result<T>) -> String {
    match result {
        Ok(_) => panic!("expected an error"),
        Err(error) => format!("{error:#}"),
    }
}

// ---- off ----

#[tokio::test]
async fn espn_is_never_contacted_while_sports_is_off_or_unset() {
    let mut b = bench();
    let mut seat = b.scores.seat();
    seat.subscribe(true);
    for enabled in [None, Some(false)] {
        b.choose(enabled, "nfl/har, mlb/ced");
        b.choose(enabled, "nfl/har, mlb/ced, mls/fox");
        for _ in 0..4 {
            b.rest(7 * HOUR).await;
        }
        for league in LEAGUES {
            let asked = b.scores.teams(&json!({"league": league})).await;
            assert_eq!(error(asked), "Sports is off");
        }
        assert!(b.scores.logo("nfl", "har").await.is_none());
        assert_eq!(seat.message()["games"], json!([]));
        assert_eq!(
            b.scores.status(),
            json!({"enabled": false, "source": "off", "since": null, "error": null, "games": []})
        );
    }
    b.choose(Some(true), "");
    b.rest(HOUR).await;
    b.stopped().await;
    assert_eq!(*lock(&b.source.calls), Vec::<String>::new());
    assert_eq!(*lock(&b.pictures.asked), Vec::<String>::new());
}

#[tokio::test]
async fn turning_sports_off_drops_a_request_and_clears_the_games() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    b.hang("scoreboard");
    b.advance(2 * MINUTE).await;
    until("a hanging poll", || b.calls("scoreboard") >= 2).await;
    b.choose(Some(false), "nfl/har");
    assert_eq!(seat.message()["games"], json!([]));
    until("the request dropped", || {
        b.source.dropped.load(Ordering::SeqCst) >= 1
    })
    .await;
    let asked = lock(&b.source.calls).len();
    b.rest(HOUR).await;
    assert_eq!(lock(&b.source.calls).len(), asked);
    b.hang("");
    b.choose(Some(true), "nfl/har");
    games(&mut seat, &["HAR"]).await;
}

#[tokio::test]
async fn turning_sports_off_ends_a_team_list_request() {
    let b = bench();
    b.choose(Some(true), "");
    b.hang("teams");
    let scores = b.scores.clone();
    let args = json!({"league": "nfl"});
    let asked = tokio::spawn(async move { scores.teams(&args).await });
    until("the request", || b.calls("teams") == 1).await;
    b.choose(Some(false), "");
    assert_eq!(error(asked.await.unwrap()), "Sports is off");
    until("it dropped", || {
        b.source.dropped.load(Ordering::SeqCst) == 1
    })
    .await;
}

// ---- the driver ----

#[tokio::test]
async fn games_follow_the_setting_and_its_order() {
    let b = bench();
    let mut seat = b.scores.seat();
    b.choose(Some(true), "nfl/har, junk, mlb/ced, epl/ars");
    let message = games(&mut seat, &["HAR", "CED"]).await;
    assert_eq!(message["type"], "sports");
    assert_eq!(message["serverTime"], json!(START));
    b.choose(Some(true), "mlb/ced, nfl/pin");
    games(&mut seat, &["CED", "HAR"]).await;
    b.choose(Some(true), "mlb/ced");
    games(&mut seat, &["CED"]).await;
    assert_eq!(b.scores.status()["games"], seat.message()["games"]);
    assert_eq!(b.scores.status()["source"], "ok");
}

#[tokio::test]
async fn names_espn_does_not_list_are_found_without_another_request() {
    let b = bench();
    let mut seat = b.scores.seat();
    assert_eq!(b.scores.unknown_names(), None);
    b.choose(Some(true), "nfl/har, nfl/zzz");
    games(&mut seat, &["HAR"]).await;
    until("the names checked", || b.scores.unknown_names().is_some()).await;
    assert_eq!(b.scores.unknown_names(), Some(vec!["nfl/zzz".to_owned()]));
    assert_eq!(b.calls("teams"), 1);
}

#[tokio::test]
async fn a_new_team_asks_nothing_while_nobody_is_connected() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    drop(seat);
    b.rest(SECOND).await;
    let before = lock(&b.source.calls).len();
    b.choose(Some(true), "nfl/har, mlb/ced");
    b.rest(SECOND).await;
    let calls = lock(&b.source.calls)[before..].to_vec();
    assert_eq!(calls, Vec::<String>::new());
}

#[tokio::test]
async fn polling_follows_the_audience() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    b.rest(HOUR).await;
    assert_eq!(b.calls("scoreboard"), 0, "nobody is connected");

    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    for _ in 0..6 {
        b.advance(10 * SECOND).await;
    }
    let settled = b.calls("scoreboard");
    for _ in 0..12 {
        b.advance(10 * SECOND).await;
    }
    assert_eq!(b.calls("scoreboard") - settled, 2, "once a minute");

    seat.subscribe(true);
    b.advance(MINUTE).await;
    let settled = b.calls("scoreboard");
    for _ in 0..12 {
        b.advance(10 * SECOND).await;
    }
    assert_eq!(b.calls("scoreboard") - settled, 12, "every 10 seconds");

    drop(seat);
    b.rest(SECOND).await;
    let settled = b.calls("scoreboard");
    b.rest(HOUR).await;
    assert_eq!(b.calls("scoreboard"), settled, "nobody is left");
}

#[tokio::test]
async fn a_new_connection_never_hides_a_change_from_the_next_poll() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    let mut first = b.scores.seat();
    games(&mut first, &["HAR"]).await;
    drop(first);
    b.source.broken.store(true, Ordering::SeqCst);
    b.rest(3 * MINUTE).await;
    let mut seat = b.scores.seat();
    let shown = seat.message();
    assert_ne!(shown["games"][0]["staleSince"], Value::Null);
    b.source.broken.store(false, Ordering::SeqCst);
    b.advance(2 * MINUTE).await;
    until("a fresh game", || {
        b.scores.status()["games"][0]["staleSince"] == Value::Null
    })
    .await;
    let limit = Duration::from_secs(2);
    let mut told = shown;
    while told["games"][0]["staleSince"] != Value::Null {
        tokio::time::timeout(limit, seat.changed())
            .await
            .unwrap()
            .unwrap();
        told = seat.message();
    }
}

#[tokio::test]
async fn an_outage_is_reported_and_the_game_leaves() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    b.source.broken.store(true, Ordering::SeqCst);
    b.advance(2 * MINUTE).await;
    until("the outage", || b.scores.source()["source"] == "failing").await;
    let source = b.scores.source();
    assert_eq!(source["error"], "ESPN answered 503");
    assert!(source["since"].as_u64().unwrap() > START);
    b.advance(5 * MINUTE).await;
    games(&mut seat, &[]).await;
}

#[tokio::test]
async fn an_outage_is_not_reported_while_nobody_asks() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    b.source.broken.store(true, Ordering::SeqCst);
    b.advance(2 * MINUTE).await;
    until("the outage", || b.scores.source()["source"] == "failing").await;
    drop(seat);
    b.rest(10 * HOUR).await;
    assert_eq!(
        b.scores.source(),
        json!({"enabled": true, "source": "ok", "since": null, "error": null})
    );
    let _seat = b.scores.seat();
    until("the outage again", || {
        b.scores.source()["source"] == "failing"
    })
    .await;
}

#[tokio::test]
async fn shutdown_does_not_wait_for_espn() {
    let mut b = bench();
    b.hang("scoreboard");
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    until("a hanging poll", || b.calls("scoreboard") == 1).await;
    assert_eq!(seat.message()["games"], json!([]));
    b.stopped().await;
    assert_eq!(b.source.dropped.load(Ordering::SeqCst), 1);
    assert!(b.pictures.closed.load(Ordering::SeqCst));
}

// ---- connections ----

#[tokio::test]
async fn the_audience_counts_each_connection_once() {
    let b = bench();
    let audience = || *b.scores.audience.borrow();
    assert_eq!(audience(), Audience::Nobody);
    let mut device = b.scores.seat();
    let mut preview = b.scores.seat();
    assert_eq!(audience(), Audience::Connected);
    device.subscribe(true);
    device.subscribe(true);
    assert_eq!(audience(), Audience::Viewing);
    device.dim(true);
    assert_eq!(audience(), Audience::Connected, "dimmed");
    preview.subscribe(true);
    assert_eq!(audience(), Audience::Viewing, "a preview still counts");
    preview.subscribe(false);
    device.subscribe(false);
    device.dim(false);
    assert_eq!(audience(), Audience::Connected);
    device.subscribe(true);
    drop(device);
    assert_eq!(audience(), Audience::Connected, "released on disconnect");
    drop(preview);
    assert_eq!(audience(), Audience::Nobody);
}

// ---- team lists ----

#[tokio::test]
async fn six_team_lists_at_once_do_not_wait_for_a_poll() {
    let b = bench();
    b.hang("scoreboard");
    b.choose(Some(true), "nfl/har, mlb/ced");
    let _seat = b.scores.seat();
    until("hanging polls", || b.calls("scoreboard") == 2).await;
    let asked = LEAGUES.map(|league| {
        let scores = b.scores.clone();
        async move { (league, scores.teams(&json!({"league": league})).await) }
    });
    let limit = Duration::from_secs(1);
    let answers = tokio::time::timeout(limit, join_all(asked)).await.unwrap();
    for (league, answer) in answers {
        match league {
            "nfl" => assert_eq!(
                answer.unwrap(),
                json!({"league": "nfl", "teams": [
                    {"key": "nfl/har", "abbr": "HAR", "name": "Harbor City Herons"},
                    {"key": "nfl/pin", "abbr": "PIN", "name": "Pine Valley Pioneers"},
                ]})
            ),
            "mlb" | "mls" => assert_eq!(answer.unwrap()["teams"].as_array().unwrap().len(), 2),
            _ => assert_eq!(error(answer), "ESPN's team list didn't load"),
        }
    }
    for args in [Value::Null, json!({"league": "epl"}), json!({"league": 1})] {
        assert_eq!(error(b.scores.teams(&args).await), "Unknown league");
    }
}

#[tokio::test]
async fn hanging_team_lists_all_fail_at_the_same_time() {
    let b = bench();
    b.choose(Some(true), "");
    b.hang("teams");
    let started = Instant::now();
    let asked = LEAGUES.map(|league| {
        let scores = b.scores.clone();
        async move { scores.teams(&json!({"league": league})).await }
    });
    for answer in join_all(asked).await {
        assert_eq!(error(answer), "ESPN's team list didn't load");
    }
    assert!(started.elapsed() < Duration::from_secs(11));
}

#[tokio::test]
async fn calls_for_one_league_share_a_request_and_a_failure_pauses_it() {
    let b = bench();
    b.choose(Some(true), "");
    b.source.broken.store(true, Ordering::SeqCst);
    let ask = |league: &'static str| {
        let scores = b.scores.clone();
        async move { scores.teams(&json!({"league": league})).await }
    };
    for answer in join_all([ask("nfl"), ask("nfl"), ask("nfl"), ask("mlb")]).await {
        assert_eq!(error(answer), "ESPN's team list didn't load");
    }
    assert_eq!(b.calls("nfl/teams"), 1);
    assert_eq!(b.calls("mlb/teams"), 1);

    b.source.broken.store(false, Ordering::SeqCst);
    b.rest(TEAMS_PAUSE - 1).await;
    assert_eq!(error(ask("nfl").await), "ESPN's team list didn't load");
    assert!(ask("mls").await.is_ok(), "another league isn't paused");
    assert_eq!(b.calls("nfl/teams"), 1);
    b.rest(1).await;
    assert!(ask("nfl").await.is_ok());
    assert_eq!(b.calls("nfl/teams"), 2);

    b.source.broken.store(true, Ordering::SeqCst);
    assert!(ask("nhl").await.is_err());
    b.clock.fetch_sub(HOUR, Ordering::SeqCst);
    assert!(ask("nhl").await.is_err());
    assert_eq!(b.calls("nhl/teams"), 1, "a clock set back changes nothing");
    b.rest(TEAMS_PAUSE).await;
    assert!(ask("nhl").await.is_err());
    assert_eq!(b.calls("nhl/teams"), 2);
}

#[tokio::test]
async fn a_shared_request_lives_as_long_as_someone_waits() {
    let b = bench();
    b.choose(Some(true), "");
    b.hang("teams");
    let ask = || {
        let scores = b.scores.clone();
        tokio::spawn(async move { scores.teams(&json!({"league": "nfl"})).await })
    };
    let (first, second) = (ask(), ask());
    until("the request", || b.calls("teams") == 1).await;
    b.rest(0).await;
    first.abort();
    b.rest(0).await;
    assert_eq!(b.source.dropped.load(Ordering::SeqCst), 0);
    second.abort();
    until("it dropped", || {
        b.source.dropped.load(Ordering::SeqCst) == 1
    })
    .await;
    b.hang("");
    assert!(ask().await.unwrap().is_ok());
    assert_eq!(b.calls("teams"), 2);
}

#[tokio::test]
async fn an_expired_list_is_returned_without_asking_again_during_the_pause() {
    let b = bench();
    b.choose(Some(true), "");
    let args = json!({"league": "nfl"});
    assert!(b.scores.teams(&args).await.is_ok());
    b.rest(25 * HOUR).await;
    b.source.broken.store(true, Ordering::SeqCst);
    for _ in 0..20 {
        assert!(b.scores.teams(&args).await.is_ok());
    }
    assert_eq!(b.calls("nfl/teams"), 2);
}

#[tokio::test]
async fn the_pause_does_not_hide_a_list_that_has_loaded() {
    let b = bench();
    b.choose(Some(true), "");
    let args = json!({"league": "nfl"});
    b.source.broken.store(true, Ordering::SeqCst);
    assert!(b.scores.teams(&args).await.is_err());
    b.source.broken.store(false, Ordering::SeqCst);
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    until("the driver's list", || b.scores.unknown_names().is_some()).await;
    assert!(b.scores.teams(&args).await.is_ok());
}

#[tokio::test]
async fn the_name_check_never_starts_a_request() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    let mut seat = b.scores.seat();
    games(&mut seat, &["HAR"]).await;
    b.hang("mlb/teams");
    b.choose(Some(true), "nfl/har, mlb/ced");
    until("the first request", || b.calls("mlb/teams") >= 1).await;
    b.rest(0).await;
    let first = b.calls("mlb/teams");
    b.choose(Some(false), "nfl/har, mlb/ced");
    b.rest(SECOND).await;
    b.choose(Some(true), "nfl/har, mlb/ced");
    b.rest(SECOND).await;
    b.choose(Some(true), "mlb/ced, nfl/har");
    b.rest(SECOND).await;
    assert_eq!(b.calls("mlb/teams"), first);
}

// ---- logos ----

#[tokio::test]
async fn only_listed_logos_are_loaded_and_only_while_on() {
    let b = bench();
    b.choose(Some(true), "nfl/har");
    assert!(b.scores.logo("nfl", "har").await.is_none());
    let mut seat = b.scores.seat();
    let message = games(&mut seat, &["HAR"]).await;
    let game = &message["games"][0];
    assert_eq!(game["state"], json!(State::In));
    assert_eq!(game["home"]["logoUrl"], "/sports/logo/nfl/har");
    let (picture, kind) = b.scores.logo("nfl", "har").await.unwrap();
    assert!(picture.starts_with(b"https://a.espncdn.com/i/teamlogos/"));
    assert_eq!(kind, "image/png");
    let asked = lock(&b.pictures.asked).len();
    for (league, abbr) in [
        ("nfl", "gra"),
        ("nfl", "HAR"),
        ("nfl", " har"),
        ("NFL", "har"),
        ("epl", "ars"),
        ("nfl", "../x"),
        ("nfl", ""),
    ] {
        let found = b.scores.logo(league, abbr).await;
        assert!(found.is_none(), "{league}/{abbr}");
    }
    assert_eq!(lock(&b.pictures.asked).len(), asked);

    *lock(&b.pictures.missing) = "500-dark";
    let (picture, _) = b.scores.logo("nfl", "har").await.unwrap();
    assert!(!String::from_utf8_lossy(&picture).contains("500-dark"));

    let asked = lock(&b.pictures.asked).len();
    b.choose(Some(false), "nfl/har");
    assert!(b.scores.logo("nfl", "har").await.is_none());
    assert_eq!(lock(&b.pictures.asked).len(), asked);
    assert!(b.pictures.closed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn logos_are_downloaded_once_and_limited_in_size() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let app = axum::Router::new()
        .route(
            "/small.png",
            axum::routing::get(move || async move {
                counter.fetch_add(1, Ordering::SeqCst);
                PNG
            }),
        )
        .route(
            "/large.png",
            axum::routing::get(|| async { [PNG, &vec![0; 1024 * 1024]].concat() }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let art = Art::with_limits(logo_limits());
    for _ in 0..3 {
        let (body, kind) = art.load(format!("{base}/small.png")).await.unwrap();
        assert_eq!((&body[..], kind.as_str()), (PNG, "image/png"));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(art.load(format!("{base}/large.png")).await.is_none());
    art.shutdown().await;
    assert!(art.load(format!("{base}/other.png")).await.is_none());
}

// ---- demo ----

#[tokio::test]
async fn the_demo_is_on_until_switched_off_and_brings_its_own_logos() {
    let scores = Scores::demo().unwrap();
    let (_stop, shutdown) = watch::channel(false);
    tokio::spawn(scores.clone().run(shutdown));
    let mut seat = scores.seat();
    let choose = |enabled, teams: &str| {
        scores.apply(|| Choice {
            enabled,
            teams: teams.into(),
        })
    };
    choose(None, "");
    let shown = games(&mut seat, &["HAR", "CED", "FOX"]).await;
    let mut embedded = 0;
    for game in shown["games"].as_array().unwrap() {
        for side in ["away", "home"] {
            let url = game[side]["logoUrl"].as_str().unwrap();
            let team = url.strip_prefix(LOGO_ROUTE).unwrap();
            let (league, abbr) = team.split_once('/').unwrap();
            let (image, kind) = scores.logo(league, abbr).await.unwrap();
            let root = env!("CARGO_MANIFEST_DIR");
            let file = format!("{root}/assets/sports-demo/{league}-{abbr}.png");
            assert_eq!(image, std::fs::read(file).unwrap(), "{team}");
            assert!(image.starts_with(b"\x89PNG\r\n\x1a\n"), "{team}");
            assert_eq!(kind, "image/png");
            embedded += 1;
        }
    }
    assert_eq!(embedded, DEMO_LOGOS.len());
    for (league, abbr) in [("nfl", "gra"), ("nba", "riv"), ("nfl", "HAR")] {
        assert!(scores.logo(league, abbr).await.is_none(), "{league}/{abbr}");
    }
    assert!(
        lock(&scores.applied).logos.is_none(),
        "nothing to download with"
    );

    let mut other = scores.games.borrow().clone();
    other[0].home.logo_url = Some("/sports/logo/nfl/gra".into());
    keep_demo_logos(&mut other);
    assert_eq!(other[0].home.logo_url, None);
    assert!(other[0].away.logo_url.is_some());

    choose(None, "mlb/lin");
    games(&mut seat, &["CED"]).await;
    choose(Some(false), "");
    assert_eq!(seat.message()["games"], json!([]));
    assert_eq!(scores.status()["enabled"], json!(false));
    assert!(scores.logo("nfl", "har").await.is_none());
    choose(Some(true), "");
    games(&mut seat, &["HAR", "CED", "FOX"]).await;
}

#[tokio::test]
async fn a_logo_is_twice_its_size_on_the_page_at_most() {
    let art = Art::with_limits(logo_limits());
    let mut logo = Vec::new();
    let mut encoder = png::Encoder::new(&mut logo, 500, 500);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[90; 500 * 500 * 4]).unwrap();
    writer.finish().unwrap();
    let image = tuxthing::model::Artwork::inline(logo.into());
    let key = image.key();
    art.publish(&tuxthing::model::Player {
        art: Some(image),
        ..Default::default()
    });
    let (logo, _) = art.get(&key).await.unwrap();
    assert_eq!(tuxthing::art::dimensions(&logo), Some((300, 300)));
}
