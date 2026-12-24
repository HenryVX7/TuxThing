use anyhow::{anyhow, bail};
use bytes::Bytes;
use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, Shared, WeakShared},
    stream::{FuturesUnordered, Stream},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::pending,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::sync::watch;
use tuxthing::{
    art::{Art, Image, Limits},
    logs::one_line,
    model::now_ms,
    sports::{
        self, Audience, Fetch, Game, League, Source, Sports, Team, TeamKey, parse_team_list,
        replay::Replay,
    },
};

const RECHECK: Duration = Duration::from_secs(30);
const SHORTEST_WAIT: Duration = Duration::from_millis(5);
const TEAMS_TIMEOUT: Duration = Duration::from_secs(10);
const OFF: &str = "Sports is off";

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;
type OpenLogos = Box<dyn Fn() -> Option<Arc<dyn Logos>> + Send + Sync>;

// ---- logos ----

pub trait Logos: Send + Sync {
    fn load(&self, url: String) -> BoxFuture<'static, Option<Image>>;
    fn close(&self);
}

impl Logos for Art {
    fn load(&self, url: String) -> BoxFuture<'static, Option<Image>> {
        let art = self.clone();
        async move {
            art.allow(&url)?;
            art.get(&url).await
        }
        .boxed()
    }

    fn close(&self) {
        let art = self.clone();
        tokio::spawn(async move { art.shutdown().await });
    }
}

const LOGO_SIDE: u32 = 300;

fn logo_limits() -> Limits {
    Limits {
        max_bytes: 1024 * 1024,
        budget: 8 * 1024 * 1024,
        allow_max: 128,
        side: LOGO_SIDE,
        fetches: 4,
        timeout: Duration::from_secs(5),
        ..Limits::default()
    }
}

const LOGO_ROUTE: &str = "/sports/logo/";

const DEMO_LOGOS: [(&str, &[u8]); 6] = [
    (
        "nfl/har",
        include_bytes!("../assets/sports-demo/nfl-har.png"),
    ),
    (
        "nfl/pin",
        include_bytes!("../assets/sports-demo/nfl-pin.png"),
    ),
    (
        "mlb/ced",
        include_bytes!("../assets/sports-demo/mlb-ced.png"),
    ),
    (
        "mlb/lin",
        include_bytes!("../assets/sports-demo/mlb-lin.png"),
    ),
    (
        "mls/fox",
        include_bytes!("../assets/sports-demo/mls-fox.png"),
    ),
    (
        "mls/marb",
        include_bytes!("../assets/sports-demo/mls-marb.png"),
    ),
];

fn demo_logo(team: &str) -> Option<Image> {
    let (_, image) = DEMO_LOGOS.iter().find(|(key, _)| *key == team)?;
    Some((Bytes::from_static(image), "image/png".into()))
}

fn has_demo_logo(url: &str) -> bool {
    let team = url.strip_prefix(LOGO_ROUTE);
    team.and_then(demo_logo).is_some()
}

fn keep_demo_logos(games: &mut [Game]) {
    for game in games {
        for side in [&mut game.away, &mut game.home] {
            side.logo_url = side.logo_url.take().filter(|url| has_demo_logo(url));
        }
    }
}

// ---- settings ----

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub enabled: Option<bool>,
    pub teams: String,
}

#[derive(Default)]
struct Applied {
    choice: Option<Choice>,
    logos: Option<Arc<dyn Logos>>,
}

type Listing = BoxFuture<'static, Option<Vec<Team>>>;

#[derive(Default)]
struct Crowd {
    connected: usize,
    viewing: usize,
}

impl Crowd {
    fn audience(&self) -> Audience {
        match (self.connected, self.viewing) {
            (0, _) => Audience::Nobody,
            (_, 0) => Audience::Connected,
            _ => Audience::Viewing,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Scores {
    sports: Sports,
    demo: Option<Vec<TeamKey>>,
    open_logos: OpenLogos,
    clock: Clock,
    recheck: Duration,
    applied: Mutex<Applied>,
    listings: Mutex<HashMap<League, WeakShared<Listing>>>,
    enabled: watch::Sender<bool>,
    changed: watch::Sender<()>,
    crowd: Mutex<Crowd>,
    audience: watch::Sender<Audience>,
    games: watch::Sender<Vec<Game>>,
}

impl Scores {
    pub fn native() -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self::with(
            Sports::new()?,
            None,
            Box::new(|| Some(Arc::new(Art::with_limits(logo_limits())))),
            Arc::new(now_ms),
            RECHECK,
        )))
    }

    pub fn demo() -> anyhow::Result<Arc<Self>> {
        let (replay, teams) = Replay::demo(Arc::new(now_ms))?;
        let source: Arc<dyn Fetch> = Arc::new(replay);
        Ok(Arc::new(Self::with(
            Sports::with_fetch(source, sports::API, sports::TIMEOUT),
            Some(teams),
            Box::new(|| None),
            Arc::new(now_ms),
            RECHECK,
        )))
    }

    fn with(
        sports: Sports,
        demo: Option<Vec<TeamKey>>,
        open_logos: OpenLogos,
        clock: Clock,
        recheck: Duration,
    ) -> Self {
        Self {
            sports,
            demo,
            open_logos,
            clock,
            recheck,
            applied: Mutex::default(),
            listings: Mutex::default(),
            enabled: watch::Sender::new(false),
            changed: watch::Sender::new(()),
            crowd: Mutex::default(),
            audience: watch::Sender::new(Audience::Nobody),
            games: watch::Sender::new(Vec::new()),
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    pub fn apply(&self, read: impl FnOnce() -> Choice) {
        let mut applied = lock(&self.applied);
        let choice = read();
        if applied.choice.as_ref() == Some(&choice) {
            return;
        }
        let on = choice.enabled.unwrap_or(self.demo.is_some());
        self.sports.follow(self.teams_to_follow(on, &choice.teams));
        if !on {
            if let Some(logos) = applied.logos.take() {
                logos.close();
            }
        } else if applied.logos.is_none() {
            applied.logos = (self.open_logos)();
        }
        applied.choice = Some(choice);
        self.enabled.send_replace(on);
        drop(applied);
        self.publish();
        self.changed.send_replace(());
    }

    fn teams_to_follow(&self, on: bool, teams: &str) -> Vec<TeamKey> {
        if !on {
            return Vec::new();
        }
        if let Some(demo) = self.demo.as_ref().filter(|_| teams.is_empty()) {
            return demo.clone();
        }
        let list = parse_team_list(teams);
        if !list.ignored.is_empty() {
            let ignored = one_line(&list.ignored.join(", "));
            log::warn!("Sports: ignored teams: {ignored}");
        }
        list.teams
    }

    fn is_on(&self) -> bool {
        *self.enabled.borrow()
    }

    // ---- the driver ----

    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let mut audience = self.audience.subscribe();
        let mut changed = self.changed.subscribe();
        let mut polls = FuturesUnordered::new();
        let mut due = true;
        let mut names_checked = false;
        loop {
            let watching = *audience.borrow_and_update();
            if due {
                polls.push(self.sports.poll(watching, self.now()));
            }
            self.publish();
            due = tokio::select! {
                biased;
                _ = shutdown.wait_for(|stopping| *stopping) => break,
                _ = changed.changed() => {
                    if !self.is_on() {
                        polls.clear();
                    }
                    names_checked = false;
                    true
                }
                _ = audience.changed() => true,
                () = finished(&mut polls) => {
                    let idle = polls.is_empty() && watching != Audience::Nobody;
                    if !names_checked && idle {
                        names_checked = self.check_names();
                    }
                    false
                }
                () = self.wait(watching) => true,
            };
        }
        drop(polls);
        if let Some(logos) = lock(&self.applied).logos.take() {
            logos.close();
        }
    }

    async fn wait(&self, audience: Audience) {
        let now = self.now();
        match self.sports.next_wake(audience, now) {
            Some(at) => {
                let wait = Duration::from_millis(at.saturating_sub(now));
                tokio::time::sleep(wait.min(self.recheck).max(SHORTEST_WAIT)).await;
            }
            None => pending().await,
        }
    }

    fn check_names(&self) -> bool {
        let Some(unknown) = self.unknown_names() else {
            return false;
        };
        if !unknown.is_empty() {
            log::warn!("Sports: ESPN lists no such teams: {}", unknown.join(", "));
        }
        true
    }

    fn unknown_names(&self) -> Option<Vec<String>> {
        self.sports.health().since?;
        let mut unknown = Vec::new();
        for team in self.sports.followed() {
            let listed = self.sports.listed(team.league())?;
            if !listed.iter().any(|entry| entry.key == team) {
                unknown.push(team.to_string());
            }
        }
        Some(unknown)
    }

    fn current_games(&self) -> Vec<Game> {
        let mut games = self.sports.games(self.now());
        if self.demo.is_some() {
            keep_demo_logos(&mut games);
        }
        games
    }

    fn publish(&self) {
        self.games.send_if_modified(|current| {
            let games = self.current_games();
            let changed = *current != games;
            *current = games;
            changed
        });
    }

    // ---- connections ----

    pub fn seat(self: &Arc<Self>) -> Seat {
        self.count(|crowd| crowd.connected += 1);
        Seat {
            games: self.games.subscribe(),
            scores: self.clone(),
            subscribed: false,
            dimmed: false,
        }
    }

    fn count(&self, change: impl FnOnce(&mut Crowd)) {
        let mut crowd = lock(&self.crowd);
        change(&mut crowd);
        let audience = crowd.audience();
        let changed = self.audience.send_if_modified(|current| {
            let changed = *current != audience;
            *current = audience;
            changed
        });
        if changed {
            log::debug!("Sports: audience is {audience:?}");
        }
    }

    // ---- answers ----

    pub fn source(&self) -> Value {
        if !self.is_on() {
            return json!({"enabled": false, "source": "off", "since": null, "error": null});
        }
        let health = self.sports.health();
        let unasked = *self.audience.borrow() == Audience::Nobody;
        if unasked && health.source == Source::Failing {
            return json!({"enabled": true, "source": "ok", "since": null, "error": null});
        }
        json!({
            "enabled": true,
            "source": health.source,
            "since": health.since,
            "error": health.error.as_deref().map(one_line),
        })
    }

    pub fn status(&self) -> Value {
        let mut status = self.source();
        status["games"] = json!(self.current_games());
        status
    }

    async fn turned_off(&self) {
        let mut enabled = self.enabled.subscribe();
        let _ = enabled.wait_for(|on| !*on).await;
    }

    fn listing(self: &Arc<Self>, league: League) -> Shared<Listing> {
        let mut listings = lock(&self.listings);
        if let Some(loading) = listings.get(&league).and_then(WeakShared::upgrade) {
            return loading;
        }
        let scores = self.clone();
        let request = async move {
            let asked = scores.sports.teams(league, scores.now());
            let listed = tokio::time::timeout(TEAMS_TIMEOUT, asked).await;
            listed.ok().and_then(Result::ok)
        };
        let request = request.boxed().shared();
        if let Some(loading) = request.downgrade() {
            listings.insert(league, loading);
        }
        request
    }

    pub async fn teams(self: &Arc<Self>, args: &Value) -> anyhow::Result<Value> {
        if !self.is_on() {
            bail!(OFF);
        }
        let league: League = args["league"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .map_err(|_| anyhow!("Unknown league"))?;
        let listed = tokio::select! {
            biased;
            () = self.turned_off() => bail!(OFF),
            listed = self.listing(league) => listed,
        };
        let teams = listed.ok_or_else(|| anyhow!("ESPN's team list didn't load"))?;
        Ok(json!({"league": league, "teams": teams}))
    }

    pub async fn logo(&self, league: &str, abbr: &str) -> Option<Image> {
        let team = TeamKey::new(league.parse().ok()?, abbr)?;
        if team.to_string() != format!("{league}/{abbr}") {
            return None;
        }
        if self.demo.is_some() {
            return demo_logo(&team.to_string()).filter(|_| self.is_on());
        }
        let logos = lock(&self.applied).logos.clone()?;
        for url in self.sports.logo_urls(&team) {
            if let Some(image) = logos.load(url).await {
                return Some(image);
            }
        }
        None
    }
}

async fn finished(polls: &mut (impl Stream<Item = ()> + Unpin)) {
    if Pin::new(polls).next().await.is_none() {
        pending::<()>().await;
    }
}

pub struct Seat {
    scores: Arc<Scores>,
    games: watch::Receiver<Vec<Game>>,
    subscribed: bool,
    dimmed: bool,
}

impl Seat {
    pub fn subscribe(&mut self, subscribed: bool) {
        self.update(subscribed, self.dimmed);
    }

    pub fn dim(&mut self, dimmed: bool) {
        self.update(self.subscribed, dimmed);
    }

    fn viewing(&self) -> bool {
        self.subscribed && !self.dimmed
    }

    fn update(&mut self, subscribed: bool, dimmed: bool) {
        let was = self.viewing();
        self.subscribed = subscribed;
        self.dimmed = dimmed;
        match (was, self.viewing()) {
            (false, true) => self.scores.count(|crowd| crowd.viewing += 1),
            (true, false) => self.scores.count(|crowd| crowd.viewing -= 1),
            _ => {}
        }
    }

    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.games.changed().await
    }

    pub fn message(&mut self) -> Value {
        self.scores.publish();
        json!({
            "type": "sports",
            "serverTime": self.scores.now(),
            "games": *self.games.borrow_and_update(),
        })
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let viewing = usize::from(self.viewing());
        self.scores.count(|crowd| {
            crowd.connected -= 1;
            crowd.viewing -= viewing;
        });
    }
}

#[cfg(test)]
mod tests;
