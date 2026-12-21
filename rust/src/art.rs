use crate::model::{Artwork, Player};
use bytes::Bytes;
use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, Shared, join_all},
};
use reqwest::{StatusCode, header::CONTENT_TYPE, redirect::Policy};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::AbortHandle;

pub const INLINE_SCHEME: &str = "tuxthing-art:";
pub const MAX_BYTES: usize = 15 * 1024 * 1024;
pub const CACHE_BUDGET: usize = 32 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 4096 * 4096;
const MAX_URL_LEN: usize = 16 * 1024;

pub type Image = (Bytes, String);

#[derive(Clone, Debug)]
pub struct Limits {
    pub max_bytes: usize,
    pub budget: usize,
    pub allow_max: usize,
    pub fetches: usize,
    pub timeout: Duration,
    pub retry_after: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_BYTES,
            budget: CACHE_BUDGET,
            allow_max: 50,
            fetches: 2,
            timeout: Duration::from_secs(10),
            retry_after: Duration::from_secs(30),
        }
    }
}

#[derive(Clone)]
pub struct Art(Arc<Inner>);

struct Inner {
    limits: Limits,
    client: reqwest::Client,
    permits: Semaphore,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    tick: u64,
    allowed: HashMap<String, Allowed>,
    cache: HashMap<String, Cached>,
    cached_bytes: usize,
    loading: HashMap<String, Loading>,
    closed: bool,
}

struct Allowed {
    source: Source,
    used: u64,
    failed_at: Option<Instant>,
}

struct Cached {
    image: Image,
    used: u64,
}

struct Loading {
    result: Shared<BoxFuture<'static, Option<Image>>>,
    abort: AbortHandle,
}

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Http(String),
    File(PathBuf),
    Inline,
}

impl Default for Art {
    fn default() -> Self {
        Self::new()
    }
}

impl Art {
    pub fn new() -> Self {
        Self::with_limits(Limits::default())
    }

    pub fn with_limits(limits: Limits) -> Self {
        let client = reqwest::Client::builder()
            .timeout(limits.timeout)
            .user_agent("tuxthing")
            .redirect(Policy::limited(5))
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self(Arc::new(Inner {
            permits: Semaphore::new(limits.fetches.max(1)),
            limits,
            client,
            state: Mutex::default(),
        }))
    }

    pub fn publish(&self, player: &Player) -> Option<String> {
        match player.art.as_ref()? {
            Artwork::Url(url) => self.allow(url),
            Artwork::Inline { key, data } => self.allow_inline(key, data),
        }
    }

    pub fn allow(&self, url: &str) -> Option<String> {
        let url = url.trim();
        if url.is_empty() || url.len() > MAX_URL_LEN {
            return None;
        }
        let source = source_for(url)?;
        self.lock().admit(url, source, self.0.limits.allow_max);
        Some(art_path(url))
    }

    fn allow_inline(&self, hash: &str, data: &Bytes) -> Option<String> {
        if data.is_empty() || data.len() > self.0.limits.max_bytes || !fits(data) {
            return None;
        }
        let key = format!("{INLINE_SCHEME}{hash}");
        let mut state = self.lock();
        state.admit(&key, Source::Inline, self.0.limits.allow_max);
        if !state.cache.contains_key(&key) {
            let content_type = sniff_content_type(data, "image/jpeg").to_owned();
            state.store(&key, (data.clone(), content_type), self.0.limits.budget);
        }
        Some(art_path(&key))
    }

    pub fn is_allowed(&self, key: &str) -> bool {
        self.lock().allowed.contains_key(key)
    }

    pub async fn get(&self, key: &str) -> Option<Image> {
        let pending = {
            let mut state = self.lock();
            let tick = state.next_tick();
            let allowed = state.allowed.get(key)?;
            let source = allowed.source.clone();
            let recently_failed = allowed
                .failed_at
                .is_some_and(|at| at.elapsed() < self.0.limits.retry_after);
            if let Some(hit) = state.cache.get_mut(key) {
                hit.used = tick;
                return Some(hit.image.clone());
            }
            if state.closed || recently_failed || source == Source::Inline {
                return None;
            }
            match state.loading.get(key) {
                Some(loading) => loading.result.clone(),
                None => {
                    let task = tokio::spawn(self.clone().load(key.to_owned(), source));
                    let abort = task.abort_handle();
                    let result = async move { task.await.ok().flatten() }.boxed().shared();
                    state.loading.insert(
                        key.to_owned(),
                        Loading {
                            result: result.clone(),
                            abort,
                        },
                    );
                    result
                }
            }
        };
        pending.await
    }

    pub async fn shutdown(&self) {
        let pending: Vec<_> = {
            let mut state = self.lock();
            state.closed = true;
            state
                .loading
                .drain()
                .map(|(_, loading)| {
                    loading.abort.abort();
                    loading.result
                })
                .collect()
        };
        self.0.permits.close();
        join_all(pending).await;
    }

    pub fn cached_bytes(&self) -> usize {
        self.lock().cached_bytes
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn load(self, key: String, source: Source) -> Option<Image> {
        let image = match self.0.permits.acquire().await {
            Ok(_permit) => self.fetch(&source).await,
            Err(_) => None,
        }
        .filter(|(data, _)| fits(data));
        let mut state = self.lock();
        state.loading.remove(&key);
        if let Some(allowed) = state.allowed.get_mut(&key) {
            match &image {
                Some(image) => {
                    allowed.failed_at = None;
                    state.store(&key, image.clone(), self.0.limits.budget);
                }
                None => allowed.failed_at = Some(Instant::now()),
            }
        }
        image
    }

    async fn fetch(&self, source: &Source) -> Option<Image> {
        let limits = &self.0.limits;
        match source {
            Source::Http(url) => self.fetch_http(url).await.ok().flatten(),
            Source::File(path) => {
                let path = path.clone();
                let max = limits.max_bytes;
                let read = tokio::task::spawn_blocking(move || read_file(&path, max));
                tokio::time::timeout(limits.timeout, read)
                    .await
                    .ok()?
                    .ok()
                    .flatten()
            }
            Source::Inline => None,
        }
    }

    async fn fetch_http(&self, url: &str) -> reqwest::Result<Option<Image>> {
        let max = self.0.limits.max_bytes;
        let response = self.0.client.get(url).send().await?;
        if response.status() != StatusCode::OK
            || response.content_length().is_some_and(|n| n > max as u64)
        {
            return Ok(None);
        }
        let declared = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|v| v.starts_with("image/"));
        let capacity = response.content_length().unwrap_or(0) as usize;
        let mut data = Vec::with_capacity(capacity.min(max));
        let mut body = response.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            if data.len() + chunk.len() > max {
                return Ok(None);
            }
            data.extend_from_slice(&chunk);
        }
        let content_type = declared
            .unwrap_or_else(|| sniff_content_type(&data, "application/octet-stream").to_owned());
        Ok(Some((Bytes::from(data), content_type)))
    }
}

impl State {
    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn admit(&mut self, key: &str, source: Source, allow_max: usize) {
        let tick = self.next_tick();
        if let Some(cached) = self.cache.get_mut(key) {
            cached.used = tick;
        }
        if let Some(allowed) = self.allowed.get_mut(key) {
            allowed.used = tick;
            return;
        }
        self.allowed.insert(
            key.to_owned(),
            Allowed {
                source,
                used: tick,
                failed_at: None,
            },
        );
        while self.allowed.len() > allow_max.max(1) {
            let Some(oldest) = oldest(self.allowed.iter().map(|(k, a)| (k, a.used))) else {
                break;
            };
            self.allowed.remove(&oldest);
            self.evict(&oldest);
        }
    }

    fn store(&mut self, key: &str, image: Image, budget: usize) {
        let size = image.0.len();
        self.evict(key);
        if size > budget {
            return;
        }
        while self.cached_bytes + size > budget {
            let Some(oldest) = oldest(self.cache.iter().map(|(k, c)| (k, c.used))) else {
                break;
            };
            self.evict(&oldest);
        }
        let used = self.next_tick();
        self.cached_bytes += size;
        self.cache.insert(key.to_owned(), Cached { image, used });
    }

    fn evict(&mut self, key: &str) {
        if let Some(old) = self.cache.remove(key) {
            self.cached_bytes -= old.image.0.len();
        }
    }
}

fn oldest<'a>(entries: impl Iterator<Item = (&'a String, u64)>) -> Option<String> {
    entries
        .min_by_key(|(_, used)| *used)
        .map(|(key, _)| key.clone())
}

fn source_for(url: &str) -> Option<Source> {
    let (scheme, _) = url.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => Some(Source::Http(url.to_owned())),
        "file" => file_path(url).map(Source::File),
        _ => None,
    }
}

fn file_path(url: &str) -> Option<PathBuf> {
    let rest = url
        .get(..7)?
        .eq_ignore_ascii_case("file://")
        .then(|| &url[7..])?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let path = path.split(['?', '#']).next()?;
    let decoded = percent_decode(path)?;
    if decoded.contains('\0') {
        return None;
    }
    let decoded = if cfg!(windows) && decoded.as_bytes().get(2) == Some(&b':') {
        &decoded[1..]
    } else {
        &decoded[..]
    };
    let path = PathBuf::from(decoded);
    path.is_absolute().then_some(path)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn read_file(path: &Path, max: usize) -> Option<Image> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max as u64 {
        return None;
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .ok()?
        .take(max as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.is_empty() || data.len() > max {
        return None;
    }
    let content_type = sniff_content_type(&data, guess_content_type(path)).to_owned();
    Some((Bytes::from(data), content_type))
}

fn guess_content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/vnd.microsoft.icon",
        _ => "application/octet-stream",
    }
}

pub fn art_path(key: &str) -> String {
    format!("/art?u={}", quote(key))
}

pub fn quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            quoted.push(byte as char);
        } else {
            quoted.push_str(&format!("%{byte:02X}"));
        }
    }
    quoted
}

pub fn content_key(data: &[u8]) -> String {
    let mut halves = [0u64; 2];
    for (seed, half) in halves.iter_mut().enumerate() {
        let mut hasher = DefaultHasher::new();
        seed.hash(&mut hasher);
        data.hash(&mut hasher);
        *half = hasher.finish();
    }
    format!("{:016x}{:016x}", halves[0], halves[1])
}

pub fn sniff_content_type<'a>(data: &[u8], fallback: &'a str) -> &'a str {
    if data.starts_with(b"\xff\xd8\xff") {
        return "image/jpeg";
    }
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        return "image/webp";
    }
    let head = data[..data.len().min(256)]
        .trim_ascii_start()
        .to_ascii_lowercase();
    let xml_svg = || {
        let start = data[..data.len().min(1024)].to_ascii_lowercase();
        start.windows(4).any(|w| w == b"<svg")
    };
    if head.starts_with(b"<svg") || (head.starts_with(b"<?xml") && xml_svg()) {
        return "image/svg+xml";
    }
    fallback
}

pub fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let be16 = |i: usize| Some(u16::from_be_bytes(data.get(i..i + 2)?.try_into().ok()?) as u32);
    let le16 = |i: usize| Some(u16::from_le_bytes(data.get(i..i + 2)?.try_into().ok()?) as u32);
    let be32 = |i: usize| Some(u32::from_be_bytes(data.get(i..i + 4)?.try_into().ok()?));
    let le24 = |i: usize| {
        let b = data.get(i..i + 3)?;
        Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
    };
    match sniff_content_type(data, "") {
        "image/png" if data.get(12..16) == Some(b"IHDR") => Some((be32(16)?, be32(20)?)),
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/webp" => match data.get(12..16)? {
            b"VP8 " if data.get(23..26) == Some(&[0x9d, 0x01, 0x2a]) => {
                Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff))
            }
            b"VP8L" if data.get(20) == Some(&0x2f) => {
                let b = data.get(21..25)?;
                let (b0, b1, b2, b3) = (b[0] as u32, b[1] as u32, b[2] as u32, b[3] as u32);
                Some((
                    1 + (b0 | (b1 & 0x3f) << 8),
                    1 + (b1 >> 6 | b2 << 2 | (b3 & 0x0f) << 10),
                ))
            }
            b"VP8X" => Some((1 + le24(24)?, 1 + le24(27)?)),
            _ => None,
        },
        "image/jpeg" => {
            let mut i = 2;
            loop {
                while data.get(i) == Some(&0xff) && data.get(i + 1) == Some(&0xff) {
                    i += 1;
                }
                if *data.get(i)? != 0xff {
                    return None;
                }
                let marker = *data.get(i + 1)?;
                match marker {
                    0x01 | 0xd0..=0xd8 => i += 2,
                    0xda | 0xd9 => return None,
                    0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                        return Some((be16(i + 7)?, be16(i + 5)?));
                    }
                    _ => i += 2 + be16(i + 2)? as usize,
                }
            }
        }
        _ => None,
    }
}

fn fits(data: &[u8]) -> bool {
    dimensions(data).is_none_or(|(w, h)| u64::from(w) * u64::from(h) <= MAX_PIXELS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, extract::State as Extract, http::header, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x10\0\0\0\x08\x08\x02\0\0\0";

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut data = PNG.to_vec();
        data[16..20].copy_from_slice(&width.to_be_bytes());
        data[20..24].copy_from_slice(&height.to_be_bytes());
        data
    }

    fn player(art: Artwork) -> Player {
        Player {
            art: Some(art),
            ..Player::default()
        }
    }

    #[derive(Clone, Default)]
    struct Counters {
        requests: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    async fn slow(Extract(c): Extract<Counters>) -> impl axum::response::IntoResponse {
        c.requests.fetch_add(1, Ordering::SeqCst);
        let now = c.active.fetch_add(1, Ordering::SeqCst) + 1;
        c.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(150)).await;
        c.active.fetch_sub(1, Ordering::SeqCst);
        ([(header::CONTENT_TYPE, "image/png")], png(4, 4))
    }

    async fn serve(counters: Counters) -> String {
        let big = || {
            let chunks = futures_util::stream::iter(
                (0..8).map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![0u8; 1024]))),
            );
            Body::from_stream(chunks)
        };
        let app = Router::new()
            .route("/slow/{n}", get(slow))
            .route(
                "/text",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        b"\xff\xd8\xff\xe0 jpeg".to_vec(),
                    )
                }),
            )
            .route("/big", get(move || async move { big() }))
            .route(
                "/huge",
                get(|| async { ([(header::CONTENT_TYPE, "image/png")], png(5000, 5000)) }),
            )
            .route(
                "/missing",
                get(|Extract(c): Extract<Counters>| async move {
                    c.requests.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NOT_FOUND
                }),
            )
            .route(
                "/hang",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    "late"
                }),
            )
            .with_state(counters);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{address}")
    }

    fn small() -> Limits {
        Limits {
            max_bytes: 4096,
            budget: 64,
            allow_max: 4,
            timeout: Duration::from_millis(500),
            ..Limits::default()
        }
    }

    #[test]
    fn sniffs_and_measures_like_python() {
        assert_eq!(sniff_content_type(b"\xff\xd8\xff\xdb", "x"), "image/jpeg");
        assert_eq!(sniff_content_type(PNG, "x"), "image/png");
        assert_eq!(sniff_content_type(b"GIF89a\x02\0\x03\0", "x"), "image/gif");
        assert_eq!(
            sniff_content_type(b"RIFF\0\0\0\0WEBPVP8 ", "x"),
            "image/webp"
        );
        assert_eq!(sniff_content_type(b"  <SVG xmlns=", "x"), "image/svg+xml");
        assert_eq!(
            sniff_content_type(b"<?xml version='1.0'?>\n<svg>", "x"),
            "image/svg+xml"
        );
        assert_eq!(sniff_content_type(b"<html>", "fallback"), "fallback");
        assert_eq!(dimensions(PNG), Some((16, 8)));
        assert_eq!(dimensions(b"GIF89a\x02\0\x03\0"), Some((2, 3)));
        let jpeg = b"\xff\xd8\xff\xe0\0\x04ab\xff\xc0\0\x11\x08\x01\x40\x02\x80";
        assert_eq!(dimensions(jpeg), Some((640, 320)));
        let mut vp8x = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
        vp8x.extend([0xff, 0x01, 0, 0x7f, 0, 0]);
        assert_eq!(dimensions(&vp8x), Some((512, 128)));
        let mut vp8l = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
        vp8l.extend([0x09, 0xc0, 0x1f, 0x00]);
        assert_eq!(dimensions(&vp8l), Some((10, 128)));
        assert!(fits(&png(4096, 4096)) && !fits(&png(4097, 4096)));
    }

    #[test]
    fn keys_and_paths() {
        let (url_root, root) = if cfg!(windows) {
            ("/C:/", "C:/")
        } else {
            ("/", "/")
        };
        assert_eq!(content_key(b"a"), content_key(b"a"));
        assert_ne!(content_key(b"a"), content_key(b"b"));
        assert_eq!(content_key(b"a").len(), 32);
        assert_eq!(
            art_path("https://x.test/a b?c=d&e"),
            "/art?u=https%3A%2F%2Fx.test%2Fa%20b%3Fc%3Dd%26e"
        );
        assert_eq!(
            source_for(&format!("FILE://{url_root}tmp/a%20b.png")),
            Some(Source::File(format!("{root}tmp/a b.png").into()))
        );
        assert_eq!(
            source_for(&format!("file://localhost{url_root}tmp/x")),
            Some(Source::File(format!("{root}tmp/x").into()))
        );
        assert_eq!(source_for("file://remote/tmp/x"), None);
        assert_eq!(source_for("file:///tmp/%zz"), None);
        assert_eq!(source_for("data:image/png;base64,AAAA"), None);
        assert_eq!(
            source_for("https://a/b"),
            Some(Source::Http("https://a/b".into()))
        );
    }

    #[tokio::test]
    async fn fetches_only_published_urls_with_type_handling() {
        let base = serve(Counters::default()).await;
        let art = Art::new();
        let url = format!("{base}/slow/1");
        assert_eq!(art.get(&url).await, None);
        let path = art.publish(&player(Artwork::Url(url.clone()))).unwrap();
        assert_eq!(path, art_path(&url));
        let (data, content_type) = art.get(&url).await.unwrap();
        assert_eq!(
            (&data[..], content_type.as_str()),
            (&png(4, 4)[..], "image/png")
        );
        let text = format!("{base}/text");
        art.allow(&text).unwrap();
        assert_eq!(art.get(&text).await.unwrap().1, "image/jpeg");
        assert_eq!(art.publish(&Player::default()), None);
        assert_eq!(art.allow("ftp://x/y"), None);
        assert!(!art.is_allowed("ftp://x/y"));
    }

    #[tokio::test]
    async fn rejects_oversized_slow_and_huge_images() {
        let base = serve(Counters::default()).await;
        let art = Art::with_limits(Limits {
            max_bytes: 4096,
            timeout: Duration::from_millis(300),
            ..Limits::default()
        });
        for route in ["big", "hang", "huge"] {
            let url = format!("{base}/{route}");
            art.allow(&url).unwrap();
            let started = Instant::now();
            assert_eq!(art.get(&url).await, None, "{route}");
            assert!(started.elapsed() < Duration::from_secs(3));
        }
        assert_eq!(art.cached_bytes(), 0);
    }

    #[tokio::test]
    async fn dedups_and_limits_concurrent_fetches() {
        let counters = Counters::default();
        let base = serve(counters.clone()).await;
        let art = Art::new();
        let urls: Vec<_> = (0..5).map(|n| format!("{base}/slow/{n}")).collect();
        for url in &urls {
            art.allow(url).unwrap();
        }
        let same = join_all((0..6).map(|_| art.get(&urls[0]))).await;
        assert!(same.iter().all(Option::is_some));
        assert_eq!(counters.requests.load(Ordering::SeqCst), 1);
        let all = join_all(urls.iter().map(|u| art.get(u))).await;
        assert!(all.iter().all(Option::is_some));
        assert_eq!(counters.requests.load(Ordering::SeqCst), 5);
        assert_eq!(counters.peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn remembers_failures_until_retry() {
        let counters = Counters::default();
        let base = serve(counters.clone()).await;
        let art = Art::with_limits(Limits {
            retry_after: Duration::from_millis(200),
            ..Limits::default()
        });
        let url = format!("{base}/missing");
        art.allow(&url).unwrap();
        assert_eq!(art.get(&url).await, None);
        assert_eq!(art.get(&url).await, None);
        assert_eq!(counters.requests.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(art.get(&url).await, None);
        assert_eq!(counters.requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn inline_images_share_a_byte_budget() {
        let art = Art::with_limits(small());
        let images: Vec<_> = (0..3u8)
            .map(|n| {
                let mut data = vec![0xff, 0xd8, 0xff, n];
                data.resize(30, n);
                Bytes::from(data)
            })
            .collect();
        let keys: Vec<_> = images
            .iter()
            .map(|data| {
                let art_ref = Artwork::inline(data.clone());
                art.publish(&player(art_ref.clone())).unwrap();
                art_ref.key()
            })
            .collect();
        assert!(keys[0].starts_with(INLINE_SCHEME));
        assert_eq!(art.cached_bytes(), 60);
        assert_eq!(art.get(&keys[0]).await, None);
        let (data, content_type) = art.get(&keys[2]).await.unwrap();
        assert_eq!(
            (data, content_type.as_str()),
            (images[2].clone(), "image/jpeg")
        );
        art.publish(&player(Artwork::inline(images[0].clone())))
            .unwrap();
        assert!(art.get(&keys[0]).await.is_some());
        assert_eq!(art.get(&keys[1]).await, None);
        let oversized = Bytes::from(vec![1u8; 5000]);
        assert_eq!(art.publish(&player(Artwork::inline(oversized))), None);
    }

    #[tokio::test]
    async fn allow_list_eviction_drops_cached_bytes() {
        let art = Art::with_limits(Limits {
            allow_max: 2,
            ..Limits::default()
        });
        let first = Artwork::inline(Bytes::from_static(b"\xff\xd8\xffone"));
        art.publish(&player(first.clone())).unwrap();
        art.allow("https://a.test/1").unwrap();
        art.allow("https://a.test/2").unwrap();
        assert!(!art.is_allowed(&first.key()));
        assert_eq!(art.cached_bytes(), 0);
        assert_eq!(art.get(&first.key()).await, None);
    }

    #[tokio::test]
    async fn reads_reported_files_only() {
        let dir = std::env::temp_dir().join(format!("tuxthing-art-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cover = dir.join("cover art.jpg");
        std::fs::write(&cover, png(2, 2)).unwrap();
        let svg = dir.join("icon.svg");
        std::fs::write(&svg, b"<svg/>").unwrap();
        let large = dir.join("large.bin");
        std::fs::write(&large, vec![0u8; 5000]).unwrap();
        let art = Art::with_limits(small());
        let url = |p: &Path| {
            let path = p
                .display()
                .to_string()
                .replace('\\', "/")
                .replace(' ', "%20");
            format!("file:///{}", path.trim_start_matches('/'))
        };
        assert_eq!(art.get(&url(&cover)).await, None);
        art.allow(&url(&cover)).unwrap();
        assert_eq!(art.get(&url(&cover)).await.unwrap().1, "image/png");
        art.allow(&url(&svg)).unwrap();
        assert_eq!(art.get(&url(&svg)).await.unwrap().1, "image/svg+xml");
        art.allow(&url(&large)).unwrap();
        assert_eq!(art.get(&url(&large)).await, None);
        art.allow(&url(&dir)).unwrap();
        assert_eq!(art.get(&url(&dir)).await, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn shutdown_cancels_active_loads() {
        let base = serve(Counters::default()).await;
        let art = Art::new();
        let url = format!("{base}/hang");
        art.allow(&url).unwrap();
        let waiting = tokio::spawn({
            let art = art.clone();
            let url = url.clone();
            async move { art.get(&url).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = Instant::now();
        art.shutdown().await;
        assert_eq!(waiting.await.unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(art.get(&url).await, None);
    }
}
