use crate::model::Player;
use anyhow::{anyhow, ensure};
use futures_util::{
    StreamExt,
    future::{BoxFuture, FutureExt, Shared, WeakShared},
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub const API: &str = "https://lrclib.net/api";
pub const TIMEOUT: Duration = Duration::from_secs(8);
pub const CACHE_MAX: usize = 100;
const MAX_REPLY: usize = 2 * 1024 * 1024;
const MAX_LINES: usize = 5000;
const MAX_LINE_CHARS: usize = 1000;
const MAX_TAGS: usize = 500;
const MAX_TEXT: usize = 256 * 1024;
pub const DEBOUNCE: Duration = Duration::from_millis(300);
pub const USER_AGENT: &str = "tuxthing";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    None,
    Error,
    Loading,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Line {
    pub t: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Lookup {
    pub status: Status,
    pub lines: Option<Vec<Line>>,
}

impl Lookup {
    fn found(lines: Vec<Line>) -> Self {
        Self {
            status: Status::Ok,
            lines: Some(lines),
        }
    }

    fn none() -> Self {
        Self {
            status: Status::None,
            lines: None,
        }
    }

    fn error() -> Self {
        Self {
            status: Status::Error,
            lines: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_s: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub key: String,
    pub meta: Meta,
}

impl Track {
    pub fn from_player(player: &Player) -> Option<Track> {
        if player.title.is_empty() && player.artist.is_empty() {
            return None;
        }
        Some(Track {
            key: format!("{}|{}|{}", player.id, player.title, player.artist),
            meta: Meta {
                title: player.title.clone(),
                artist: player.artist.clone(),
                album: player.album.clone(),
                duration_s: player
                    .length_ms
                    .filter(|&ms| ms > 0)
                    .map(|ms| ms as f64 / 1000.0),
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub track_key: Option<String>,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<Line>>,
}

impl Message {
    pub fn new(track_key: Option<String>, status: Status, lines: Option<Vec<Line>>) -> Self {
        let lines = (status == Status::Ok).then(|| lines.unwrap_or_default());
        Self {
            kind: "lyrics",
            track_key,
            status,
            lines,
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

fn digits(s: &[u8], at: usize, max: usize) -> Option<(u64, usize)> {
    let run = s
        .get(at..)?
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if run == 0 || run > max {
        return None;
    }
    let value = s[at..at + run]
        .iter()
        .fold(0, |n, b| n * 10 + u64::from(b - b'0'));
    Some((value, run))
}

fn time_tag(s: &[u8], pos: usize, open: u8, close: u8) -> Option<(u64, usize)> {
    if s.get(pos) != Some(&open) {
        return None;
    }
    let (minutes, n) = digits(s, pos + 1, 3)?;
    let mut at = pos + 1 + n;
    if s.get(at) != Some(&b':') {
        return None;
    }
    let (seconds, n) = digits(s, at + 1, 2)?;
    at += 1 + n;
    let mut ms = 0;
    if matches!(s.get(at), Some(b'.' | b':')) {
        let (frac, n) = digits(s, at + 1, 3)?;
        ms = frac * 10u64.pow(3 - n as u32);
        at += 1 + n;
    }
    if s.get(at) != Some(&close) {
        return None;
    }
    Some(((minutes * 60 + seconds) * 1000 + ms, at + 1))
}

fn offset_tag(line: &str) -> Option<i64> {
    let rest = line.trim_start().strip_prefix('[')?;
    let head = rest.get(..7)?;
    if !head.eq_ignore_ascii_case("offset:") {
        return None;
    }
    let rest = rest[7..].trim_start();
    let (negative, unsigned) = match rest.as_bytes().first() {
        Some(b'-') => (true, &rest[1..]),
        Some(b'+') => (false, &rest[1..]),
        _ => (false, rest),
    };
    let run = unsigned.bytes().take_while(u8::is_ascii_digit).count();
    if run == 0 {
        return None;
    }
    let tail = unsigned[run..].trim_start().strip_prefix(']')?;
    if !tail.trim().is_empty() {
        return None;
    }
    let magnitude = unsigned[..run].parse::<i64>().unwrap_or(i64::MAX);
    Some(if negative { -magnitude } else { magnitude })
}

fn strip_word_tags(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut at = 0;
    while at < bytes.len() {
        if let Some((_, end)) = time_tag(bytes, at, b'<', b'>') {
            out.push_str(&text[start..at]);
            start = end;
            at = end;
        } else {
            at += 1;
        }
    }
    out.push_str(&text[start..]);
    out
}

fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() && chars.peek().is_some_and(|n| n.is_whitespace()) {
            while chars.peek().is_some_and(|n| n.is_whitespace()) {
                chars.next();
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_lrc(text: &str) -> anyhow::Result<Vec<Line>> {
    let mut offset = 0i64;
    let mut size = 0;
    let mut entries: Vec<(u64, usize, String)> = Vec::new();
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for raw in normalized.split('\n') {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if let Some(value) = offset_tag(line) {
            offset = value;
            continue;
        }
        let bytes = line.as_bytes();
        let mut times = Vec::new();
        let mut pos = 0;
        loop {
            if let Some((ms, end)) = time_tag(bytes, pos, b'[', b']') {
                ensure!(times.len() < MAX_TAGS, "a lyrics line has too many times");
                times.push(ms);
                pos = end;
                continue;
            }
            let skip = bytes[pos..]
                .iter()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            if !times.is_empty() && skip > 0 && time_tag(bytes, pos + skip, b'[', b']').is_some() {
                pos += skip;
                continue;
            }
            break;
        }
        if times.is_empty() {
            continue;
        }
        let lyric = collapse_spaces(strip_word_tags(&line[pos..]).trim());
        if lyric.is_empty() {
            continue;
        }
        ensure!(
            lyric.chars().count() <= MAX_LINE_CHARS,
            "a lyrics line is too long"
        );
        size += lyric.len() * times.len();
        ensure!(
            entries.len() + times.len() <= MAX_LINES && size <= MAX_TEXT,
            "the lyrics are too long"
        );
        for t in times {
            let seq = entries.len();
            entries.push((t, seq, lyric.clone()));
        }
    }
    entries.sort();
    Ok(entries
        .into_iter()
        .map(|(t, _, text)| Line {
            t: (t as i64).saturating_sub(offset).max(0) as u64,
            text,
        })
        .collect())
}

fn decompose(c: char) -> Option<&'static str> {
    Some(match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' => "d",
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' => "h",
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => "i",
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ŉ' => "\u{2bc}n",
        'ò'..='ö' | 'ō' | 'ŏ' | 'ő' => "o",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ſ' => "s",
        'ß' => "ss",
        'ţ' | 'ť' => "t",
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ς' => "σ",
        _ => return None,
    })
}

fn casefold(s: &str) -> String {
    s.to_lowercase().replace('ß', "ss").replace('ς', "σ")
}

fn fold(s: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    for c in s.to_lowercase().chars() {
        match decompose(c) {
            Some(base) => out.extend(base.chars()),
            None => out.push(c),
        }
    }
    out
}

fn strip_brackets(chars: &[char]) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        let close = matches!(c, '(' | '[')
            .then(|| chars[at + 1..].iter().position(|n| matches!(n, ')' | ']')))
            .flatten();
        match close {
            Some(offset) => {
                while out.last().is_some_and(|l| l.is_whitespace()) {
                    out.pop();
                }
                at += offset + 2;
            }
            None => {
                out.push(c);
                at += 1;
            }
        }
    }
    out
}

fn strip_dash_suffix(chars: &[char]) -> &[char] {
    for at in 0..chars.len() {
        if !chars[at].is_whitespace() {
            continue;
        }
        let dash = at + chars[at..].iter().take_while(|c| c.is_whitespace()).count();
        if chars.get(dash) == Some(&'-') && chars.get(dash + 1).is_some_and(|c| c.is_whitespace()) {
            return &chars[..at];
        }
    }
    chars
}

fn norm(s: &str) -> String {
    let folded = fold(s);
    let bracketless = strip_brackets(&folded);
    strip_dash_suffix(&bracketless)
        .iter()
        .filter(|c| c.is_alphanumeric() || **c == '_')
        .collect()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn text_or_empty(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(s)) => Some(s),
        Some(v) if truthy(v) => None,
        _ => Some(""),
    }
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn truthy_duration(duration_s: Option<f64>) -> Option<f64> {
    duration_s.filter(|d| *d != 0.0)
}

pub fn pick_best<'a>(
    results: &'a [Value],
    title: &str,
    artist: &str,
    duration_s: Option<f64>,
) -> anyhow::Result<Option<&'a Value>> {
    let mut best: Option<(&Value, f64)> = None;
    let nt = norm(title);
    let na = norm(artist.split(',').next().unwrap_or(""));
    for result in results {
        if !result.is_object() || !result.get("syncedLyrics").is_some_and(truthy) {
            continue;
        }
        let malformed = || anyhow!("malformed search result");
        let rt = norm(text_or_empty(result.get("trackName")).ok_or_else(malformed)?);
        let ra = norm(text_or_empty(result.get("artistName")).ok_or_else(malformed)?);
        let mut score = 0.0;
        if rt != nt {
            score += if !nt.is_empty() && (rt.contains(&nt) || nt.contains(&rt)) {
                50.0
            } else {
                200.0
            };
        }
        if !na.is_empty() && !ra.contains(&na) {
            score += 100.0;
        }
        match (truthy_duration(duration_s), number(result.get("duration"))) {
            (Some(wanted), Some(d)) => score += (d - wanted).abs().min(60.0),
            _ => score += 30.0,
        }
        if best.is_none_or(|(_, s)| score < s) {
            best = Some((result, score));
        }
    }
    Ok(best.filter(|(_, score)| *score < 200.0).map(|(r, _)| r))
}

pub type Params = Vec<(&'static str, String)>;
pub type Reply = (u16, Value);

pub trait Fetch: Send + Sync {
    fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>>;
}

pub struct HttpFetch {
    client: reqwest::Client,
}

impl HttpFetch {
    pub fn new(timeout: Duration) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(timeout)
            .build()?;
        Ok(Self { client })
    }
}

impl Fetch for HttpFetch {
    fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
        let request = self.client.get(url).query(&params);
        async move {
            let response = request.send().await?;
            let status = response.status().as_u16();
            if status != 200 {
                return Ok((status, Value::Null));
            }
            let mut body = Vec::new();
            let mut chunks = response.bytes_stream();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk?;
                ensure!(
                    body.len() + chunk.len() <= MAX_REPLY,
                    "the reply is too large"
                );
                body.extend_from_slice(&chunk);
            }
            if body.trim_ascii().is_empty() {
                return Ok((status, Value::Null));
            }
            Ok((status, serde_json::from_slice(&body)?))
        }
        .boxed()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey(String, String, String, Option<i64>);

impl CacheKey {
    pub fn of(meta: &Meta) -> Self {
        Self(
            casefold(&meta.title),
            casefold(&meta.artist),
            casefold(&meta.album),
            truthy_duration(meta.duration_s).map(|d| d.round_ties_even() as i64),
        )
    }
}

type Pending = BoxFuture<'static, Result<Lookup, String>>;

#[derive(Default)]
struct Store {
    cache: VecDeque<(CacheKey, Lookup)>,
    inflight: HashMap<CacheKey, WeakShared<Pending>>,
}

struct Client {
    fetch: Arc<dyn Fetch>,
    api: String,
    timeout: Duration,
}

impl Client {
    async fn call(&self, path: &str, params: Params) -> anyhow::Result<Reply> {
        let url = format!("{}/{path}", self.api);
        tokio::time::timeout(
            self.timeout + Duration::from_secs(1),
            self.fetch.fetch(url, params),
        )
        .await?
    }

    async fn lookup(&self, meta: Meta) -> anyhow::Result<Lookup> {
        let Meta {
            title,
            artist,
            album,
            duration_s,
        } = meta;
        let mut errored = false;
        if let Some(duration) = truthy_duration(duration_s)
            && !title.is_empty()
            && !artist.is_empty()
            && !album.is_empty()
        {
            let params = vec![
                ("track_name", title.clone()),
                ("artist_name", artist.clone()),
                ("album_name", album),
                ("duration", (duration.round_ties_even() as i64).to_string()),
            ];
            match self.call("get", params).await {
                Ok((200, data)) if data.is_object() => {
                    match text_or_empty(data.get("syncedLyrics")).map(parse_lrc) {
                        Some(Ok(lines)) if !lines.is_empty() => return Ok(Lookup::found(lines)),
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => errored = true,
                    }
                }
                Ok((404, _)) => {}
                _ => errored = true,
            }
        }
        let mut params = vec![("track_name", title.clone())];
        if !artist.is_empty() {
            params.push(("artist_name", artist.clone()));
        }
        let Ok((status, data)) = self.call("search", params).await else {
            return Ok(Lookup::error());
        };
        let (200, Value::Array(results)) = (status, data) else {
            return Ok(if status >= 500 || status == 0 || errored {
                Lookup::error()
            } else {
                Lookup::none()
            });
        };
        if let Some(best) = pick_best(&results, &title, &artist, duration_s)? {
            let text = text_or_empty(best.get("syncedLyrics"))
                .ok_or_else(|| anyhow!("malformed syncedLyrics"))?;
            let lines = parse_lrc(text)?;
            if !lines.is_empty() {
                return Ok(Lookup::found(lines));
            }
        }
        Ok(Lookup::none())
    }
}

pub struct Lyrics {
    client: Arc<Client>,
    cache_max: usize,
    store: Mutex<Store>,
}

impl Lyrics {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self::with_fetch(
            Arc::new(HttpFetch::new(TIMEOUT)?),
            API,
            CACHE_MAX,
            TIMEOUT,
        ))
    }

    pub fn with_fetch(
        fetch: Arc<dyn Fetch>,
        api: &str,
        cache_max: usize,
        timeout: Duration,
    ) -> Self {
        let client = Client {
            fetch,
            api: api.trim_end_matches('/').to_string(),
            timeout,
        };
        Self {
            client: Arc::new(client),
            cache_max,
            store: Mutex::default(),
        }
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn peek(&self, meta: &Meta) -> Option<Lookup> {
        let key = CacheKey::of(meta);
        let mut store = self.store();
        let at = store.cache.iter().position(|(k, _)| *k == key)?;
        let entry = store.cache.remove(at)?;
        let hit = entry.1.clone();
        store.cache.push_back(entry);
        Some(hit)
    }

    fn remember(&self, key: CacheKey, found: &Lookup) {
        let mut store = self.store();
        store.cache.retain(|(k, _)| *k != key);
        store.cache.push_back((key, found.clone()));
        while store.cache.len() > self.cache_max {
            store.cache.pop_front();
        }
    }

    fn pending(&self, key: &CacheKey, meta: &Meta) -> Shared<Pending> {
        let mut store = self.store();
        if let Some(running) = store.inflight.get(key).and_then(WeakShared::upgrade) {
            return running;
        }
        let client = self.client.clone();
        let meta = meta.clone();
        let pending: Pending =
            async move { client.lookup(meta).await.map_err(|e| format!("{e:#}")) }.boxed();
        let shared = pending.shared();
        store.inflight.retain(|_, weak| weak.upgrade().is_some());
        if let Some(weak) = shared.downgrade() {
            store.inflight.insert(key.clone(), weak);
        }
        shared
    }

    pub async fn get(&self, meta: &Meta) -> Lookup {
        if meta.title.is_empty() {
            return Lookup::none();
        }
        if let Some(hit) = self.peek(meta) {
            return hit;
        }
        let key = CacheKey::of(meta);
        let pending = self.pending(&key, meta);
        let result = pending.clone().await;
        {
            let mut store = self.store();
            let current = store.inflight.get(&key).and_then(WeakShared::upgrade);
            if current.is_none_or(|c| c.ptr_eq(&pending)) {
                store.inflight.remove(&key);
            }
        }
        match result {
            Ok(found) => {
                if matches!(found.status, Status::Ok | Status::None) {
                    self.remember(key, &found);
                }
                found
            }
            Err(e) => {
                log::warn!(
                    "Lyrics lookup failed for {} - {}: {e}",
                    meta.artist,
                    meta.title
                );
                Lookup::error()
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub track: Option<Track>,
    pub enabled: bool,
    pub subscribed: bool,
}

#[derive(Default)]
struct Inner {
    key: Option<String>,
    msg: Option<Message>,
    epoch: u64,
    timer: Option<JoinHandle<()>>,
    task: Option<JoinHandle<()>>,
    timer_pending: bool,
    fetching: bool,
    subscribed: bool,
}

impl Inner {
    fn cancel(&mut self) {
        self.epoch += 1;
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.timer_pending = false;
        self.fetching = false;
    }

    fn reset(&mut self) {
        self.cancel();
        self.key = None;
        self.msg = None;
    }
}

struct Hub {
    lyrics: Arc<Lyrics>,
    debounce: Duration,
    tx: mpsc::UnboundedSender<Message>,
    inner: Mutex<Inner>,
}

impl Hub {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, inner: &mut Inner, msg: Message) {
        inner.msg = Some(msg.clone());
        let _ = self.tx.send(msg);
    }

    fn check(self: &Arc<Self>, inner: &mut Inner, view: &View) {
        inner.subscribed = view.subscribed;
        if !view.subscribed {
            return;
        }
        let key = view.track.as_ref().map(|t| t.key.clone());
        if !view.enabled {
            let msg = Message::new(key, Status::Disabled, None);
            if inner.msg.as_ref() != Some(&msg) {
                inner.reset();
                self.publish(inner, msg);
            }
            return;
        }
        if key == inner.key && inner.msg.is_some() {
            return;
        }
        inner.key = key.clone();
        inner.cancel();
        let Some(track) = &view.track else {
            self.publish(inner, Message::new(None, Status::None, None));
            return;
        };
        if let Some(hit) = self.lyrics.peek(&track.meta) {
            self.publish(inner, Message::new(key, hit.status, hit.lines));
            return;
        }
        self.publish(inner, Message::new(key, Status::Loading, None));
        let hub = self.clone();
        let epoch = inner.epoch;
        let track = track.clone();
        inner.timer_pending = true;
        inner.timer = Some(tokio::spawn(async move {
            tokio::time::sleep(hub.debounce).await;
            hub.fire(epoch, track);
        }));
    }

    fn fire(self: &Arc<Self>, epoch: u64, track: Track) {
        let mut inner = self.inner();
        if inner.epoch != epoch {
            return;
        }
        inner.timer = None;
        inner.timer_pending = false;
        if inner.key.as_deref() != Some(track.key.as_str()) {
            return;
        }
        if !inner.subscribed {
            inner.key = None;
            inner.msg = None;
            return;
        }
        let hub = self.clone();
        inner.fetching = true;
        inner.task = Some(tokio::spawn(async move {
            let found = hub.lyrics.get(&track.meta).await;
            hub.finish(epoch, track.key, found);
        }));
    }

    fn finish(&self, epoch: u64, key: String, found: Lookup) {
        let mut inner = self.inner();
        if inner.epoch != epoch {
            return;
        }
        inner.task = None;
        inner.fetching = false;
        if inner.key.as_deref() == Some(key.as_str()) {
            self.publish(
                &mut inner,
                Message::new(Some(key), found.status, found.lines),
            );
        }
    }

    fn subscribe(self: &Arc<Self>, inner: &mut Inner, view: &View) -> Option<Message> {
        inner.subscribed = view.subscribed;
        let key = view.track.as_ref().map(|t| t.key.clone());
        if !view.enabled {
            return Some(Message::new(key, Status::Disabled, None));
        }
        let Some(msg) = inner.msg.clone().filter(|_| key == inner.key) else {
            self.check(inner, view);
            return None;
        };
        let stalled = msg.status == Status::Loading && !inner.timer_pending && !inner.fetching;
        if msg.status == Status::Error || stalled {
            inner.key = None;
            inner.msg = None;
            self.check(inner, view);
            return None;
        }
        Some(msg)
    }
}

#[derive(Clone)]
pub struct Coordinator {
    hub: Arc<Hub>,
}

impl Coordinator {
    pub fn new(
        lyrics: Arc<Lyrics>,
        debounce: Duration,
    ) -> (Self, mpsc::UnboundedReceiver<Message>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let hub = Hub {
            lyrics,
            debounce,
            tx,
            inner: Mutex::default(),
        };
        (Self { hub: Arc::new(hub) }, rx)
    }

    pub fn check(&self, view: &View) {
        self.hub.check(&mut self.hub.inner(), view);
    }

    pub fn on_subscribe(&self, view: &View) -> Option<Message> {
        self.hub.subscribe(&mut self.hub.inner(), view)
    }

    pub fn on_topics(
        &self,
        was_subscribed: bool,
        now_subscribed: bool,
        view: &View,
    ) -> Option<Message> {
        let mut inner = self.hub.inner();
        let failed = inner
            .msg
            .as_ref()
            .is_some_and(|m| m.status == Status::Error);
        if now_subscribed && (!was_subscribed || failed) {
            return self.hub.subscribe(&mut inner, view);
        }
        inner.subscribed = view.subscribed;
        None
    }

    pub fn set_subscribed(&self, subscribed: bool) {
        self.hub.inner().subscribed = subscribed;
    }

    pub fn enabled_changed(&self, view: &View) {
        let mut inner = self.hub.inner();
        inner.reset();
        self.hub.check(&mut inner, view);
    }

    pub fn last(&self) -> Option<Message> {
        self.hub.inner().msg.clone()
    }

    pub fn close(&self) {
        self.hub.inner().cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Notify;

    type Responder = Box<dyn Fn(&str, &Params) -> anyhow::Result<Reply> + Send + Sync>;

    struct FakeFetch {
        calls: Mutex<Vec<(String, Params)>>,
        respond: Responder,
        gate: Option<Arc<Notify>>,
        dropped: AtomicUsize,
    }

    struct DropCounter(Arc<FakeFetch>);

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl FakeFetch {
        fn new(
            respond: impl Fn(&str, &Params) -> anyhow::Result<Reply> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Self::build(respond, None)
        }

        fn gated(
            respond: impl Fn(&str, &Params) -> anyhow::Result<Reply> + Send + Sync + 'static,
            gate: Arc<Notify>,
        ) -> Arc<Self> {
            Self::build(respond, Some(gate))
        }

        fn build(
            respond: impl Fn(&str, &Params) -> anyhow::Result<Reply> + Send + Sync + 'static,
            gate: Option<Arc<Notify>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::default(),
                respond: Box::new(respond),
                gate,
                dropped: AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> Vec<(String, Params)> {
            self.calls.lock().unwrap().clone()
        }

        fn urls(&self) -> Vec<String> {
            self.calls().into_iter().map(|(u, _)| u).collect()
        }
    }

    struct Handle(Arc<FakeFetch>);

    impl Fetch for Handle {
        fn fetch(&self, url: String, params: Params) -> BoxFuture<'static, anyhow::Result<Reply>> {
            let fake = self.0.clone();
            fake.calls
                .lock()
                .unwrap()
                .push((url.clone(), params.clone()));
            async move {
                let guard = DropCounter(fake.clone());
                if let Some(gate) = &fake.gate {
                    gate.notified().await;
                }
                std::mem::forget(guard);
                (fake.respond)(&url, &params)
            }
            .boxed()
        }
    }

    fn lyrics_with(fake: &Arc<FakeFetch>) -> Arc<Lyrics> {
        Arc::new(Lyrics::with_fetch(
            Arc::new(Handle(fake.clone())),
            "https://x.test/api/",
            100,
            TIMEOUT,
        ))
    }

    fn meta(title: &str, artist: &str, album: &str, duration_s: Option<f64>) -> Meta {
        Meta {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration_s,
        }
    }

    fn lines(pairs: &[(u64, &str)]) -> Vec<Line> {
        pairs
            .iter()
            .map(|(t, s)| Line {
                t: *t,
                text: s.to_string(),
            })
            .collect()
    }

    #[test]
    fn parses_tags_fractions_and_multiple_times() {
        let text = "[ar:Someone]\r\n[00:01]one\r\n[00:02.5]two\r[00:03.52] three\n[00:04.523]four\n[01:00:25]colon\n\
                    [00:10.00][00:05.00]repeat\n[00:20.00] [00:21.00]  spaced   out  \n[00:30.00]\n[00:31.00]<00:31.10>word <00:31.50>tags\n\
                    plain text\n\u{feff}[00:40.00]bom\n[00:41.1234]bad\n[1000:00]bad";
        assert_eq!(
            parse_lrc(text).unwrap(),
            lines(&[
                (1000, "one"),
                (2500, "two"),
                (3520, "three"),
                (4523, "four"),
                (5000, "repeat"),
                (10000, "repeat"),
                (20000, "spaced out"),
                (21000, "spaced out"),
                (31000, "word tags"),
                (40000, "bom"),
                (60250, "colon"),
            ])
        );
    }

    #[test]
    fn parse_applies_offset_and_keeps_order_of_equal_times() {
        let text = "[00:01.00]a\n[offset: +500]\n[00:00.20]b\n[00:01.00]c";
        assert_eq!(
            parse_lrc(text).unwrap(),
            lines(&[(0, "b"), (500, "a"), (500, "c")])
        );
        assert_eq!(
            parse_lrc("[OFFSET:-250]\n[00:01.00]a").unwrap(),
            lines(&[(1250, "a")])
        );
        assert_eq!(parse_lrc("").unwrap(), Vec::new());
        assert_eq!(
            parse_lrc("[00:01.00]  \n[00:02]\t<00:02.00>  ").unwrap(),
            Vec::new()
        );
        assert_eq!(
            parse_lrc("[00:01.00]a\tb").unwrap(),
            lines(&[(1000, "a\tb")])
        );
    }

    #[tokio::test]
    async fn lyrics_that_unfold_to_more_than_any_song_are_errors() {
        let tag = "[00:01.00]";
        let hostile = [
            format!("{}{}", tag.repeat(2000), "x".repeat(100_000)),
            format!("{}{}", tag.repeat(10_000), "x".repeat(1_900_000)),
            format!("{}{}\n", tag.repeat(400), "é".repeat(900)).repeat(300),
            format!("{tag}x\n").repeat(160_000),
            format!("{tag}{}", "x".repeat(2_000_000)),
        ];
        for text in hostile {
            assert!(text.len() < MAX_REPLY);
            let fake = FakeFetch::new(move |url, _| {
                let found = json!({"trackName": "T", "artistName": "A", "syncedLyrics": text});
                Ok(if url.ends_with("/get") {
                    (200, found)
                } else {
                    (200, json!([found]))
                })
            });
            let lyrics = lyrics_with(&fake);
            let asked = meta("T", "A", "Al", Some(200.0));
            let found = lyrics.get(&asked).await;
            let kept = found.lines.iter().flatten().map(|line| line.text.len());
            assert_eq!(kept.sum::<usize>(), 0);
            assert_eq!(found.status, Status::Error);
            assert!(lyrics.peek(&asked).is_none());
        }
    }

    #[test]
    fn lyrics_at_the_limits_are_kept() {
        let tag = "[00:01.00]";
        let repeated = format!("{}around", tag.repeat(MAX_TAGS));
        assert_eq!(parse_lrc(&repeated).unwrap().len(), MAX_TAGS);
        assert!(parse_lrc(&format!("{tag}{repeated}")).is_err());
        let longest = format!("{tag}{}", "é".repeat(MAX_LINE_CHARS));
        assert_eq!(parse_lrc(&longest).unwrap().len(), 1);
        assert!(parse_lrc(&format!("{longest}é")).is_err());
        let most = format!("{tag}x\n").repeat(MAX_LINES);
        assert_eq!(parse_lrc(&most).unwrap().len(), MAX_LINES);
        assert!(parse_lrc(&format!("{most}{tag}x")).is_err());
        let line = format!("{tag}{}\n", "x".repeat(1000));
        assert_eq!(parse_lrc(&line.repeat(262)).unwrap().len(), 262);
        assert!(parse_lrc(&line.repeat(263)).is_err());
    }

    #[test]
    fn normalizes_titles_like_python() {
        assert_eq!(norm("Song (feat. X) [Remastered]"), "song");
        assert_eq!(norm("Song - 2011 Remaster"), "song");
        assert_eq!(norm("Beyoncé – Déjà Vu!"), "beyoncedejavu");
        assert_eq!(norm("Straße"), "strasse");
        assert_eq!(norm("A-ha (open"), "ahaopen");
        assert_eq!(norm("snake_case"), "snake_case");
    }

    #[test]
    fn picks_the_closest_synced_result() {
        let results = vec![
            json!({"trackName":"Song","artistName":"Band","duration":250,"syncedLyrics":""}),
            json!({"trackName":"Song (Live)","artistName":"Band","duration":300,"syncedLyrics":"[00:01]live"}),
            json!({"trackName":"Song","artistName":"Band","duration":201,"syncedLyrics":"[00:01]studio"}),
            json!("junk"),
        ];
        let best = pick_best(&results, "Song", "Band, Guest", Some(200.0))
            .unwrap()
            .unwrap();
        assert_eq!(best["syncedLyrics"], "[00:01]studio");
        let far =
            vec![json!({"trackName":"Other","artistName":"Someone","syncedLyrics":"[00:01]x"})];
        assert!(pick_best(&far, "Song", "Band", None).unwrap().is_none());
        let partial = vec![
            json!({"trackName":"Song Extended","artistName":"Band","syncedLyrics":"[00:01]x"}),
        ];
        assert!(pick_best(&partial, "Song", "Band", None).unwrap().is_some());
        let malformed = vec![json!({"trackName":5,"syncedLyrics":"[00:01]x"})];
        assert!(pick_best(&malformed, "Song", "Band", None).is_err());
    }

    #[test]
    fn messages_match_python_json() {
        let ok = Message::new(
            Some("p|T|A".into()),
            Status::Ok,
            Some(lines(&[(12340, "hi")])),
        );
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"type":"lyrics","trackKey":"p|T|A","status":"ok","lines":[{"t":12340,"text":"hi"}]}"#
        );
        let empty = Message::new(Some("k".into()), Status::Ok, None);
        assert_eq!(
            empty.to_value(),
            json!({"type":"lyrics","trackKey":"k","status":"ok","lines":[]})
        );
        let none = Message::new(None, Status::None, Some(lines(&[(1, "x")])));
        assert_eq!(
            serde_json::to_string(&none).unwrap(),
            r#"{"type":"lyrics","trackKey":null,"status":"none"}"#
        );
        for (status, text) in [
            (Status::Loading, "loading"),
            (Status::Error, "error"),
            (Status::Disabled, "disabled"),
        ] {
            assert_eq!(Message::new(None, status, None).to_value()["status"], text);
        }
    }

    #[test]
    fn track_from_player_matches_python_key_and_meta() {
        let player = Player {
            id: "org.mpris.MediaPlayer2.spotify".into(),
            title: "T".into(),
            artist: "A".into(),
            album: "Al".into(),
            length_ms: Some(215_500),
            ..Player::default()
        };
        let track = Track::from_player(&player).unwrap();
        assert_eq!(track.key, "org.mpris.MediaPlayer2.spotify|T|A");
        assert_eq!(track.meta, meta("T", "A", "Al", Some(215.5)));
        assert!(
            Track::from_player(&Player {
                length_ms: Some(0),
                ..player.clone()
            })
            .unwrap()
            .meta
            .duration_s
            .is_none()
        );
        assert!(Track::from_player(&Player::default()).is_none());
    }

    #[test]
    fn cache_key_folds_case_and_rounds_half_even() {
        assert_eq!(
            CacheKey::of(&meta("ABC", "Straße", "X", Some(2.5))),
            CacheKey::of(&meta("abc", "STRASSE", "x", Some(2.4)))
        );
        assert_eq!(CacheKey::of(&meta("a", "", "", Some(0.0))).3, None);
        assert_eq!(CacheKey::of(&meta("a", "", "", Some(3.5))).3, Some(4));
    }

    #[tokio::test]
    async fn get_uses_exact_endpoint_first() {
        let fake = FakeFetch::new(|url, _| {
            assert!(url.ends_with("/get"));
            Ok((200, json!({"syncedLyrics":"[00:01.00]hello"})))
        });
        let lyrics = lyrics_with(&fake);
        let found = lyrics.get(&meta("T", "A", "Al", Some(200.5))).await;
        assert_eq!(found, Lookup::found(lines(&[(1000, "hello")])));
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "https://x.test/api/get");
        let expected: Params = vec![
            ("track_name", "T".into()),
            ("artist_name", "A".into()),
            ("album_name", "Al".into()),
            ("duration", "200".into()),
        ];
        assert_eq!(calls[0].1, expected);
        assert_eq!(lyrics.get(&meta("t", "a", "al", Some(200.4))).await, found);
        assert_eq!(fake.calls().len(), 1);
    }

    #[tokio::test]
    async fn falls_back_to_search() {
        let fake = FakeFetch::new(|url, _| {
            if url.ends_with("/get") {
                Ok((404, Value::Null))
            } else {
                Ok((
                    200,
                    json!([{"trackName":"T","artistName":"A","duration":200,"syncedLyrics":"[00:02]found"}]),
                ))
            }
        });
        let lyrics = lyrics_with(&fake);
        let found = lyrics.get(&meta("T", "A", "Al", Some(200.0))).await;
        assert_eq!(found.status, Status::Ok);
        assert_eq!(
            fake.urls(),
            ["https://x.test/api/get", "https://x.test/api/search"]
        );
        let search: Params = vec![("track_name", "T".into()), ("artist_name", "A".into())];
        assert_eq!(fake.calls()[1].1, search);
    }

    #[tokio::test]
    async fn skips_exact_endpoint_without_all_fields() {
        let fake = FakeFetch::new(|_, _| Ok((200, json!([]))));
        let lyrics = lyrics_with(&fake);
        assert_eq!(
            lyrics.get(&meta("T", "", "Al", Some(1.0))).await.status,
            Status::None
        );
        assert_eq!(
            lyrics.get(&meta("U", "A", "", Some(1.0))).await.status,
            Status::None
        );
        assert_eq!(
            lyrics.get(&meta("V", "A", "Al", None)).await.status,
            Status::None
        );
        assert_eq!(fake.urls(), vec!["https://x.test/api/search"; 3]);
        assert_eq!(fake.calls()[0].1, vec![("track_name", "T".to_string())]);
        assert_eq!(
            lyrics.get(&meta("", "A", "Al", Some(1.0))).await.status,
            Status::None
        );
        assert_eq!(fake.calls().len(), 3);
    }

    async fn status_for(get: anyhow::Result<Reply>, search: anyhow::Result<Reply>) -> Status {
        let replies = Mutex::new(vec![search, get]);
        let fake = FakeFetch::new(move |_, _| replies.lock().unwrap().pop().unwrap());
        lyrics_with(&fake)
            .get(&meta("T", "A", "Al", Some(10.0)))
            .await
            .status
    }

    #[tokio::test]
    async fn statuses_follow_python_rules() {
        let empty = || Ok((200, json!([])));
        assert_eq!(
            status_for(Ok((404, Value::Null)), empty()).await,
            Status::None
        );
        assert_eq!(
            status_for(Ok((500, Value::Null)), empty()).await,
            Status::None
        );
        assert_eq!(
            status_for(Ok((404, Value::Null)), Ok((404, Value::Null))).await,
            Status::None
        );
        assert_eq!(
            status_for(Ok((500, Value::Null)), Ok((404, Value::Null))).await,
            Status::Error
        );
        assert_eq!(
            status_for(Ok((200, json!([]))), Ok((404, Value::Null))).await,
            Status::Error
        );
        assert_eq!(
            status_for(Err(anyhow!("down")), Ok((429, Value::Null))).await,
            Status::Error
        );
        assert_eq!(
            status_for(Ok((404, Value::Null)), Ok((503, Value::Null))).await,
            Status::Error
        );
        assert_eq!(
            status_for(Ok((404, Value::Null)), Ok((200, json!({})))).await,
            Status::None
        );
        assert_eq!(
            status_for(Ok((404, Value::Null)), Err(anyhow!("down"))).await,
            Status::Error
        );
        assert_eq!(
            status_for(Ok((200, json!({"syncedLyrics":""}))), empty()).await,
            Status::None
        );
        assert_eq!(
            status_for(Ok((200, json!({"syncedLyrics":5}))), Ok((404, Value::Null))).await,
            Status::Error
        );
        let bad = Ok((
            200,
            json!([{"trackName":"T","artistName":"A","syncedLyrics":["x"]}]),
        ));
        assert_eq!(status_for(Ok((404, Value::Null)), bad).await, Status::Error);
    }

    #[tokio::test]
    async fn caches_ok_and_none_but_not_errors_with_lru_eviction() {
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failing = fail.clone();
        let fake = FakeFetch::new(move |_, _| {
            if failing.load(Ordering::SeqCst) {
                Ok((503, Value::Null))
            } else {
                Ok((200, json!([])))
            }
        });
        let lyrics = Arc::new(Lyrics::with_fetch(
            Arc::new(Handle(fake.clone())),
            API,
            2,
            TIMEOUT,
        ));
        assert_eq!(
            lyrics.get(&meta("A", "", "", None)).await.status,
            Status::Error
        );
        assert!(lyrics.peek(&meta("A", "", "", None)).is_none());
        fail.store(false, Ordering::SeqCst);
        for title in ["A", "B", "A", "C"] {
            lyrics.get(&meta(title, "", "", None)).await;
        }
        assert_eq!(fake.calls().len(), 4);
        assert!(lyrics.peek(&meta("A", "", "", None)).is_some());
        assert!(lyrics.peek(&meta("B", "", "", None)).is_none());
        assert!(lyrics.peek(&meta("C", "", "", None)).is_some());
    }

    #[tokio::test]
    async fn concurrent_gets_share_one_lookup() {
        let gate = Arc::new(Notify::new());
        let fake = FakeFetch::gated(|_, _| Ok((200, json!([]))), gate.clone());
        let lyrics = lyrics_with(&fake);
        let m = meta("T", "A", "", None);
        let (a, b, _) = tokio::join!(lyrics.get(&m), lyrics.get(&m), async {
            tokio::task::yield_now().await;
            gate.notify_waiters();
        });
        assert_eq!((a.status, b.status), (Status::None, Status::None));
        assert_eq!(fake.calls().len(), 1);
    }

    #[tokio::test]
    async fn slow_fetch_times_out_as_error() {
        let fake = FakeFetch::gated(|_, _| Ok((200, json!([]))), Arc::new(Notify::new()));
        let lyrics = Lyrics::with_fetch(
            Arc::new(Handle(fake.clone())),
            API,
            100,
            Duration::from_millis(1),
        );
        let started = std::time::Instant::now();
        assert_eq!(
            lyrics.get(&meta("T", "", "", None)).await.status,
            Status::Error
        );
        assert!(started.elapsed() >= Duration::from_secs(1));
    }

    #[tokio::test]
    async fn http_fetch_sends_user_agent_and_query() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for body in ["{\"syncedLyrics\":\"[00:01]x\"}", ""] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                requests.push(String::from_utf8_lossy(&buf).to_lowercase());
                let status = if body.is_empty() {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
            requests
        });
        let fetch = HttpFetch::new(TIMEOUT).unwrap();
        let url = format!("http://{addr}/api/get");
        let ok = fetch
            .fetch(
                url.clone(),
                vec![("track_name", "A B".into()), ("duration", "3".into())],
            )
            .await
            .unwrap();
        assert_eq!(ok, (200, json!({"syncedLyrics":"[00:01]x"})));
        assert_eq!(fetch.fetch(url, vec![]).await.unwrap(), (404, Value::Null));
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("get /api/get?track_name=a+b&duration=3 http/1.1"));
        assert!(requests[0].contains("user-agent: tuxthing\r\n"));
    }

    #[tokio::test]
    async fn oversized_replies_are_cut_off_as_errors() {
        use axum::{Router, body::Body};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let sent = Arc::new(AtomicUsize::new(0));
        let counted = sent.clone();
        let app = Router::new().fallback(move || {
            let counted = counted.clone();
            async move {
                let head =
                    futures_util::stream::iter(["{\"syncedLyrics\":\"[00:01]x\"}".to_owned()]);
                let padding = futures_util::stream::iter((0..2048).map(move |_| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    " ".repeat(16 * 1024)
                }));
                Body::from_stream(head.chain(padding).map(Ok::<_, std::io::Error>))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}/api", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let fetch = Arc::new(HttpFetch::new(TIMEOUT).unwrap());
        let lyrics = Lyrics::with_fetch(fetch, &api, CACHE_MAX, TIMEOUT);
        let found = lyrics.get(&meta("T", "A", "B", Some(100.0))).await;
        assert_eq!(found.status, Status::Error);
        assert!(sent.load(Ordering::SeqCst) < 2 * 2048);
    }

    const STEP: Duration = Duration::from_millis(20);

    fn track(key: &str, title: &str) -> Track {
        Track {
            key: key.into(),
            meta: meta(title, "A", "", None),
        }
    }

    fn view(track: Option<Track>) -> View {
        View {
            track,
            enabled: true,
            subscribed: true,
        }
    }

    async fn settle() {
        tokio::time::sleep(STEP * 4).await;
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<Message>) -> Vec<(Option<String>, Status)> {
        let mut out = Vec::new();
        while let Ok(m) = rx.try_recv() {
            out.push((m.track_key, m.status));
        }
        out
    }

    fn found_for_search() -> Arc<FakeFetch> {
        FakeFetch::new(|_, params| {
            let title = &params[0].1;
            Ok((
                200,
                json!([{"trackName":title,"artistName":"A","syncedLyrics":format!("[00:01]{title}")}]),
            ))
        })
    }

    fn k(key: &str) -> Option<String> {
        Some(key.into())
    }

    #[tokio::test]
    async fn never_fetches_without_subscribers_or_when_disabled() {
        let fake = found_for_search();
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        coordinator.check(&View {
            subscribed: false,
            ..view(Some(track("p|T|A", "T")))
        });
        settle().await;
        assert!(drain(&mut rx).is_empty());
        let disabled = View {
            enabled: false,
            ..view(Some(track("p|T|A", "T")))
        };
        coordinator.check(&disabled);
        coordinator.check(&disabled);
        settle().await;
        assert_eq!(drain(&mut rx), [(k("p|T|A"), Status::Disabled)]);
        let direct = coordinator.on_subscribe(&disabled).unwrap();
        assert_eq!(
            (direct.track_key, direct.status),
            (k("p|T|A"), Status::Disabled)
        );
        assert!(fake.calls().is_empty());
    }

    #[tokio::test]
    async fn debounces_and_publishes_loading_then_result() {
        let fake = found_for_search();
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        coordinator.check(&view(Some(track("p|A|A", "A"))));
        coordinator.check(&view(Some(track("p|B|A", "B"))));
        coordinator.check(&view(Some(track("p|B|A", "B"))));
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [
                (k("p|A|A"), Status::Loading),
                (k("p|B|A"), Status::Loading),
                (k("p|B|A"), Status::Ok)
            ]
        );
        assert_eq!(fake.calls().len(), 1);
        let last = coordinator.last().unwrap();
        assert_eq!(last.lines, Some(lines(&[(1000, "B")])));
        coordinator.check(&view(Some(track("p|A|A", "A"))));
        coordinator.check(&view(Some(track("q|B|A", "B"))));
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [(k("p|A|A"), Status::Loading), (k("q|B|A"), Status::Ok)]
        );
        assert_eq!(fake.calls().len(), 1);
        coordinator.check(&view(None));
        assert_eq!(drain(&mut rx), [(None, Status::None)]);
    }

    #[tokio::test]
    async fn stale_fetches_are_cancelled() {
        let gate = Arc::new(Notify::new());
        let fake = FakeFetch::gated(|_, _| Ok((200, json!([]))), gate.clone());
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        coordinator.check(&view(Some(track("p|A|A", "A"))));
        settle().await;
        assert_eq!(fake.calls().len(), 1);
        coordinator.check(&view(Some(track("p|B|A", "B"))));
        settle().await;
        assert_eq!(fake.dropped.load(Ordering::SeqCst), 1);
        gate.notify_waiters();
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [
                (k("p|A|A"), Status::Loading),
                (k("p|B|A"), Status::Loading),
                (k("p|B|A"), Status::None)
            ]
        );
    }

    #[tokio::test]
    async fn unsubscribed_before_debounce_skips_fetch() {
        let fake = found_for_search();
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        coordinator.check(&view(Some(track("p|A|A", "A"))));
        coordinator.set_subscribed(false);
        settle().await;
        assert!(fake.calls().is_empty());
        assert!(coordinator.last().is_none());
        assert_eq!(drain(&mut rx), [(k("p|A|A"), Status::Loading)]);
        let direct = coordinator.on_topics(false, true, &view(Some(track("p|A|A", "A"))));
        assert!(direct.is_none());
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [(k("p|A|A"), Status::Loading), (k("p|A|A"), Status::Ok)]
        );
    }

    #[tokio::test]
    async fn resubscribe_retries_after_error_and_replays_otherwise() {
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failing = fail.clone();
        let fake = FakeFetch::new(move |_, _| {
            if failing.load(Ordering::SeqCst) {
                Ok((503, Value::Null))
            } else {
                Ok((
                    200,
                    json!([{"trackName":"A","artistName":"A","syncedLyrics":"[00:01]a"}]),
                ))
            }
        });
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        let current = view(Some(track("p|A|A", "A")));
        coordinator.check(&current);
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [(k("p|A|A"), Status::Loading), (k("p|A|A"), Status::Error)]
        );
        coordinator.check(&current);
        settle().await;
        assert!(drain(&mut rx).is_empty());
        fail.store(false, Ordering::SeqCst);
        assert!(coordinator.on_topics(true, true, &current).is_none());
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [(k("p|A|A"), Status::Loading), (k("p|A|A"), Status::Ok)]
        );
        assert_eq!(fake.calls().len(), 2);
        assert!(coordinator.on_topics(true, true, &current).is_none());
        let replay = coordinator.on_topics(false, true, &current).unwrap();
        assert_eq!(
            (replay.status, replay.lines),
            (Status::Ok, Some(lines(&[(1000, "a")])))
        );
        assert!(drain(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn cached_tracks_publish_without_loading() {
        let fake = found_for_search();
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        coordinator.check(&view(Some(track("p|A|A", "A"))));
        settle().await;
        coordinator.check(&view(Some(track("p|B|A", "B"))));
        settle().await;
        drain(&mut rx);
        coordinator.check(&view(Some(track("p|A|A", "A"))));
        assert_eq!(drain(&mut rx), [(k("p|A|A"), Status::Ok)]);
        assert_eq!(fake.calls().len(), 2);
    }

    #[tokio::test]
    async fn toggling_enabled_resets_and_rechecks() {
        let fake = found_for_search();
        let (coordinator, mut rx) = Coordinator::new(lyrics_with(&fake), STEP);
        let on = view(Some(track("p|A|A", "A")));
        let off = View {
            enabled: false,
            ..on.clone()
        };
        coordinator.check(&on);
        coordinator.enabled_changed(&off);
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [
                (k("p|A|A"), Status::Loading),
                (k("p|A|A"), Status::Disabled)
            ]
        );
        assert!(fake.calls().is_empty());
        coordinator.enabled_changed(&on);
        settle().await;
        assert_eq!(
            drain(&mut rx),
            [(k("p|A|A"), Status::Loading), (k("p|A|A"), Status::Ok)]
        );
        coordinator.close();
    }
}
