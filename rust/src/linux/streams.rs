use super::PREFIX;
use crate::model::Player;
use serde_json::Value;

pub struct Streams {
    pub indices: Vec<u64>,
    pub level: u8,
    pub muted: bool,
}

fn matches_name(a: &str, b: &str) -> bool {
    let a = a.trim().to_lowercase();
    let b = b.trim().to_lowercase();
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short.is_empty() || short.chars().count() < 3 {
        return !short.is_empty() && short == long;
    }
    long.match_indices(&short).any(|(i, _)| {
        !long[..i].ends_with(|c: char| c.is_ascii_alphanumeric())
            && !long[i + short.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
    })
}

fn level(stream: &Value) -> Option<u8> {
    let mut count = 0;
    let mut sum = 0.0;
    for channel in stream["volume"].as_object()?.values() {
        let percent = channel["value"]
            .as_f64()
            .map(|raw| raw * 100.0 / 65536.0)
            .or_else(|| {
                channel["value_percent"]
                    .as_str()?
                    .trim()
                    .trim_end_matches('%')
                    .parse()
                    .ok()
            });
        if let Some(n) = percent.filter(|n| n.is_finite()) {
            count += 1;
            sum += n;
        }
    }
    (count > 0).then(|| (sum / f64::from(count)).round().clamp(0.0, 100.0) as u8)
}

pub fn resolve(player: &Player, pid: Option<u32>, inputs: &[Value]) -> Option<Streams> {
    let suffix = player.id.strip_prefix(PREFIX).unwrap_or(&player.id);
    let suffix = suffix
        .split_once(".instance")
        .map_or(suffix, |(name, _)| name);
    let mut by_pid = Vec::new();
    let mut by_name = Vec::new();
    for stream in inputs {
        let Some(index) = stream["index"].as_u64() else {
            continue;
        };
        let props = &stream["properties"];
        let process = &props["application.process.id"];
        if pid.is_some_and(|p| {
            process.as_u64().or_else(|| process.as_str()?.parse().ok()) == Some(u64::from(p))
        }) {
            by_pid.push((index, stream));
        } else if ["application.name", "application.process.binary"]
            .iter()
            .filter_map(|key| props[*key].as_str())
            .any(|s| matches_name(s, &player.name) || matches_name(s, suffix))
        {
            by_name.push((index, stream));
        }
    }
    let matched = if by_pid.is_empty() { by_name } else { by_pid };
    let (_, reported) = matched
        .iter()
        .find(|(_, s)| s["corked"] != true)
        .or_else(|| matched.first())?;
    Some(Streams {
        indices: matched.iter().map(|(index, _)| *index).collect(),
        level: level(reported)?,
        muted: reported["mute"].as_bool()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefers_owner_and_reports_active_stream() {
        let player = Player {
            id: format!("{PREFIX}firefox.instance_1_109"),
            ..Player::default()
        };
        let inputs = [
            json!({"index":1,"properties":{"application.name":"Mozilla Firefox"},"mute":false,"volume":{"mono":{"value_percent":"40%"}}}),
            json!({"index":2,"properties":{"application.process.id":"42"},"corked":true}),
            json!({"index":3,"properties":{"application.process.id":42},"mute":true,"volume":{"left":{"value":32768},"right":{"value_percent":"30%"}}}),
            json!({"index":4,"properties":{"application.process.binary":"firefoxish"}}),
        ];
        let matched = resolve(&player, Some(42), &inputs).unwrap();
        assert_eq!(matched.indices, [2, 3]);
        assert_eq!(matched.level, 40);
        assert!(matched.muted);
        let fallback = resolve(&player, Some(99), &inputs).unwrap();
        assert_eq!(fallback.indices, [1]);
        assert!(!fallback.muted);
    }
}
