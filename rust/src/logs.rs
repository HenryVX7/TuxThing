use log::{Level, LevelFilter, Log, Metadata, Record};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::doctor::masked;

pub const CAPACITY: usize = 1000;
pub const DEFAULT_LINES: usize = 200;
pub const MAX_LINE_BYTES: usize = 2048;
pub const REPLY_BUDGET: usize = 60 * 1024;

pub struct Buffer {
    capacity: usize,
    lines: Mutex<VecDeque<String>>,
}

impl Buffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            lines: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    pub fn push(&self, mut line: String) {
        if line.len() > MAX_LINE_BYTES {
            let mut end = MAX_LINE_BYTES;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
            line.push('…');
        }
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() >= self.capacity {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    pub fn tail(&self, n: usize, budget: usize) -> (Vec<String>, bool) {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted = n.min(lines.len());
        let mut used = 0;
        let mut tail: Vec<String> = Vec::with_capacity(wanted);
        for line in lines.iter().rev().take(wanted) {
            let size = serde_json::to_string(line).map_or(usize::MAX, |s| s.len() + 1);
            if used + size > budget {
                break;
            }
            used += size;
            tail.push(line.clone());
        }
        let truncated = tail.len() < wanted;
        tail.reverse();
        (tail, truncated)
    }

    pub fn reply(&self, args: &Value) -> Value {
        let n = args
            .get("n")
            .and_then(Value::as_i64)
            .map_or(DEFAULT_LINES, |n| n.clamp(1, CAPACITY as i64) as usize);
        let (lines, truncated) = self.tail(n, REPLY_BUDGET);
        json!({"lines": lines, "truncated": truncated})
    }
}

pub fn buffer() -> &'static Buffer {
    static BUFFER: OnceLock<Buffer> = OnceLock::new();
    BUFFER.get_or_init(|| Buffer::new(CAPACITY))
}

#[derive(Default)]
struct Hidden(Mutex<BTreeSet<String>>);

impl Hidden {
    fn add(&self, serial: &str) {
        if masked(serial) == serial {
            return;
        }
        let mut serials = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !serials.contains(serial) {
            serials.insert(serial.to_owned());
        }
    }

    fn apply(&self, message: String) -> String {
        let serials = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        serials.iter().fold(message, |text, serial| {
            if text.contains(serial.as_str()) {
                text.replace(serial.as_str(), &masked(serial))
            } else {
                text
            }
        })
    }
}

fn hidden() -> &'static Hidden {
    static HIDDEN: OnceLock<Hidden> = OnceLock::new();
    HIDDEN.get_or_init(Hidden::default)
}

pub fn hide_serial(serial: &str) {
    hidden().add(serial);
}

pub fn one_line(text: &str) -> String {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    text.chars().fold(String::new(), |mut line, c| {
        if breaks(c) {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
        line
    })
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "ERROR",
        Level::Warn => "WARNING",
        Level::Info => "INFO",
        Level::Debug => "DEBUG",
        Level::Trace => "TRACE",
    }
}

fn logger_name(target: &str) -> String {
    target.replace("::", ".")
}

fn timestamp() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

pub fn format_line(level: Level, target: &str, message: &str, at: &str) -> String {
    format!(
        "{at} {} {}: {message}",
        level_name(level),
        logger_name(target)
    )
}

const OWN_CRATE: &str = "tuxthing";
pub const FILTER_ENV: &str = "RUST_LOG";

#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    own: LevelFilter,
    others: LevelFilter,
    targets: Vec<(String, LevelFilter)>,
}

fn under(target: &str, prefix: &str) -> bool {
    target == prefix
        || target
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with("::"))
}

fn crate_path(target: &str) -> String {
    target.trim().replace('.', "::")
}

impl Filter {
    pub fn parse(spec: Option<&str>) -> Self {
        let mut filter = Self {
            own: LevelFilter::Info,
            others: LevelFilter::Warn,
            targets: Vec::new(),
        };
        for directive in spec.unwrap_or("").split(',').map(str::trim) {
            match directive.split_once('=') {
                Some((target, level)) => {
                    if let Ok(level) = level.trim().parse() {
                        filter.targets.push((crate_path(target), level));
                    }
                }
                None => {
                    if let Ok(level) = directive.parse() {
                        filter.own = level;
                    }
                }
            }
        }
        filter
    }

    pub fn level(&self, target: &str) -> LevelFilter {
        if let Some((_, level)) = self
            .targets
            .iter()
            .filter(|(prefix, _)| under(target, prefix))
            .max_by_key(|(prefix, _)| prefix.len())
        {
            return *level;
        }
        if under(target, OWN_CRATE) {
            self.own
        } else {
            self.others
        }
    }

    pub fn max(&self) -> LevelFilter {
        self.targets
            .iter()
            .map(|(_, level)| *level)
            .chain([self.own, self.others])
            .max()
            .unwrap_or(LevelFilter::Info)
    }
}

struct Logger(OnceLock<Filter>);

impl Logger {
    fn filter(&self) -> &Filter {
        self.0
            .get_or_init(|| Filter::parse(std::env::var(FILTER_ENV).ok().as_deref()))
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.filter().level(metadata.target())
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format_line(
            record.level(),
            record.target(),
            &hidden().apply(record.args().to_string()),
            &timestamp(),
        );
        eprintln!("{line}");
        buffer().push(line);
    }

    fn flush(&self) {}
}

pub fn init() {
    static LOGGER: Logger = Logger(OnceLock::new());
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LOGGER.filter().max());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_serials_are_shortened_everywhere_in_a_line() {
        let hidden = Hidden::default();
        hidden.add("ABCD1234EF");
        hidden.add("SB1");
        assert_eq!(
            hidden.apply("Car Thing ABCD1234EF: adb -s ABCD1234EF shell; SB1".into()),
            "Car Thing …34EF: adb -s …34EF shell; SB1"
        );
        assert_eq!(hidden.apply("nothing here".into()), "nothing here");
    }

    #[test]
    fn keeps_the_newest_lines_up_to_capacity() {
        let buffer = Buffer::new(3);
        for i in 0..5 {
            buffer.push(format!("line {i}"));
        }
        assert_eq!(
            buffer.tail(10, usize::MAX).0,
            ["line 2", "line 3", "line 4"]
        );
        assert_eq!(
            buffer.tail(2, usize::MAX),
            (vec!["line 3".into(), "line 4".into()], false)
        );
    }

    #[test]
    fn replies_stay_under_the_admin_line_limit() {
        let buffer = Buffer::new(CAPACITY);
        for i in 0..CAPACITY {
            buffer.push(format!("{i} {}", "\"x\"".repeat(MAX_LINE_BYTES)));
        }
        let reply = buffer.reply(&json!({"n": 5000}));
        let lines = reply["lines"].as_array().unwrap();
        assert!(!lines.is_empty() && lines.len() < CAPACITY);
        assert_eq!(reply["truncated"], true);
        assert!(lines.last().unwrap().as_str().unwrap().starts_with("999 "));
        let envelope = json!({"id": u64::MAX, "ok": true, "result": reply});
        assert!(envelope.to_string().len() < crate::admin::MAX_LINE);
    }

    #[test]
    fn long_lines_are_cut_on_a_character_boundary() {
        let buffer = Buffer::new(1);
        buffer.push("é".repeat(MAX_LINE_BYTES));
        let line = &buffer.tail(1, usize::MAX).0[0];
        assert!(line.len() <= MAX_LINE_BYTES + '…'.len_utf8());
        assert!(line.ends_with('…'));
    }

    #[test]
    fn the_count_defaults_and_clamps_like_python() {
        let buffer = Buffer::new(CAPACITY);
        for i in 0..300 {
            buffer.push(i.to_string());
        }
        let count = |args: Value| buffer.reply(&args)["lines"].as_array().unwrap().len();
        assert_eq!(count(Value::Null), DEFAULT_LINES);
        assert_eq!(count(json!({"n": "bogus"})), DEFAULT_LINES);
        assert_eq!(count(json!({"n": 0})), 1);
        assert_eq!(count(json!({"n": -4})), 1);
        assert_eq!(count(json!({"n": 3})), 3);
    }

    #[test]
    fn dependencies_log_warnings_unless_asked_for_by_name() {
        let default = Filter::parse(None);
        assert_eq!(
            default.level("tuxthing::device::manager"),
            LevelFilter::Info
        );
        assert_eq!(default.level("tuxthing"), LevelFilter::Info);
        assert_eq!(default.level("zbus::connection"), LevelFilter::Warn);
        assert_eq!(default.level("tracing::span"), LevelFilter::Warn);
        assert_eq!(default.level("tuxthingx"), LevelFilter::Warn);
        assert_eq!(default.max(), LevelFilter::Info);
        let bare = Filter::parse(Some("info"));
        assert_eq!(bare.level("zbus::handshake"), LevelFilter::Warn);
        let debug = Filter::parse(Some("debug"));
        assert_eq!(debug.level("tuxthing::web"), LevelFilter::Debug);
        assert_eq!(debug.level("zbus"), LevelFilter::Warn);
        let named = Filter::parse(Some(
            " warn , zbus=debug, zbus::handshake=off,tuxthing.lyrics=trace,bogus=loud",
        ));
        assert_eq!(named.level("tuxthing::web"), LevelFilter::Warn);
        assert_eq!(named.level("tuxthing::lyrics"), LevelFilter::Trace);
        assert_eq!(named.level("zbus::connection"), LevelFilter::Debug);
        assert_eq!(named.level("zbus::handshake::client"), LevelFilter::Off);
        assert_eq!(named.level("tracing::span"), LevelFilter::Warn);
        assert_eq!(named.max(), LevelFilter::Trace);
    }

    #[test]
    fn lines_use_the_python_format() {
        assert_eq!(
            format_line(
                Level::Warn,
                "tuxthing::lyrics",
                "lookup failed",
                "2026-12-19 10:00:00,123"
            ),
            "2026-12-19 10:00:00,123 WARNING tuxthing.lyrics: lookup failed"
        );
        assert_eq!(
            format_line(Level::Info, "other::x", "m", "t"),
            "t INFO other.x: m"
        );
    }
}
