use super::{PREFIX, Session, bus_call};
use crate::model::{Artwork, MediaAction, Misses, Player, now_ms};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use zbus::{
    blocking::Connection,
    zvariant::{ObjectPath, OwnedValue},
};

const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
type Props = HashMap<String, OwnedValue>;

#[derive(Default)]
pub struct Media {
    session: Session,
    known: HashMap<String, (Player, Misses)>,
}

impl Media {
    pub fn players(&mut self) -> Result<Vec<Player>> {
        let known = &mut self.known;
        self.session.with(|bus| {
            let mut names: Vec<String> = bus_call(bus, "ListNames", &())?;
            names.retain(|name| name.starts_with(PREFIX));
            names.sort_unstable();
            known.retain(|id, _| names.contains(id));
            Ok(names
                .into_iter()
                .filter_map(|id| latest(known, &id, read_player(bus, id.clone())))
                .collect())
        })
    }

    pub fn control(&mut self, id: &str, action: MediaAction) -> Result<()> {
        ensure!(id.starts_with(PREFIX), "invalid MPRIS destination");
        self.session.with(|bus| {
            let method = match action {
                MediaAction::PlayPause => "PlayPause",
                MediaAction::Next => "Next",
                MediaAction::Previous => "Previous",
                MediaAction::Seek(ms) => return seek(bus, id, ms),
            };
            bus.call_method(Some(id), PATH, Some(PLAYER), method, &())?;
            Ok(())
        })
    }
}

fn latest(
    known: &mut HashMap<String, (Player, Misses)>,
    id: &str,
    read: Result<Player>,
) -> Option<Player> {
    if let Ok(player) = read {
        known.insert(id.to_owned(), (player.clone(), Misses::default()));
        return Some(player);
    }
    let (player, misses) = known.get_mut(id)?;
    if misses.tolerate() {
        return Some(player.clone());
    }
    known.remove(id);
    None
}

fn properties(bus: &Connection, id: &str) -> Result<Props> {
    Ok(bus
        .call_method(Some(id), PATH, Some(PROPERTIES), "GetAll", &(PLAYER,))?
        .body()
        .deserialize()?)
}

fn metadata(props: &mut Props) -> Props {
    props
        .remove("Metadata")
        .and_then(|v| Props::try_from(v).ok())
        .unwrap_or_default()
}

fn text(props: &Props, key: &str) -> String {
    props
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
        .to_owned()
}

fn micros(props: &Props, key: &str) -> Option<i64> {
    let value = props.get(key)?;
    i64::try_from(value)
        .ok()
        .or_else(|| u64::try_from(value).ok()?.try_into().ok())
        .or_else(|| i32::try_from(value).ok().map(i64::from))
        .or_else(|| u32::try_from(value).ok().map(i64::from))
        .or_else(|| {
            f64::try_from(value)
                .ok()
                .filter(|v| v.is_finite())
                .map(|v| v as i64)
        })
        .map(|v| v.max(0))
}

fn read_player(bus: &Connection, id: String) -> Result<Player> {
    let props = properties(bus, &id)?;
    let position_at = now_ms();
    let root: Props = bus
        .call_method(
            Some(id.as_str()),
            PATH,
            Some(PROPERTIES),
            "GetAll",
            &(ROOT,),
        )
        .ok()
        .and_then(|m| m.body().deserialize().ok())
        .unwrap_or_default();
    let identity = text(&root, "Identity");
    let name = Some(identity.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            id.trim_start_matches(PREFIX)
                .split('.')
                .next()
                .unwrap_or_default()
                .to_owned()
        });
    let mut player = parse_player(id, name, props, position_at);
    player.app_id = text(&root, "DesktopEntry");
    player.identity = identity;
    Ok(player)
}

fn parse_player(id: String, name: String, mut props: Props, position_at: u64) -> Player {
    let mut md = metadata(&mut props);
    let artist = md
        .remove("xesam:artist")
        .map(|v| {
            if let Ok(s) = <&str>::try_from(&v) {
                s.to_owned()
            } else {
                Vec::<String>::try_from(v).unwrap_or_default().join(", ")
            }
        })
        .unwrap_or_default();
    let flag = |key: &str| {
        props
            .get(key)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or_default()
    };
    let art = Some(text(&md, "mpris:artUrl").trim().to_owned())
        .filter(|url| !url.is_empty())
        .map(Artwork::Url);
    Player {
        id,
        name,
        status: match text(&props, "PlaybackStatus").as_str() {
            "Playing" => "Playing",
            "Paused" => "Paused",
            _ => "Stopped",
        }
        .into(),
        title: text(&md, "xesam:title"),
        artist,
        album: text(&md, "xesam:album"),
        length_ms: micros(&md, "mpris:length")
            .filter(|v| *v > 0)
            .map(|v| v as u64 / 1000),
        position_ms: micros(&props, "Position").unwrap_or_default() as u64 / 1000,
        position_at,
        rate: props
            .get("Rate")
            .and_then(|v| f64::try_from(v).ok())
            .filter(|v| v.is_finite())
            .unwrap_or(1.0),
        can_seek: flag("CanSeek"),
        can_go_next: flag("CanGoNext"),
        can_go_previous: flag("CanGoPrevious"),
        can_play_pause: flag("CanPlay") || flag("CanPause"),
        art,
        ..Default::default()
    }
}

fn seek(bus: &Connection, id: &str, ms: u64) -> Result<()> {
    let mut props = properties(bus, id)?;
    let md = metadata(&mut props);
    let length = micros(&md, "mpris:length")
        .filter(|v| *v > 0)
        .unwrap_or(i64::MAX);
    let target = ms.saturating_mul(1000).min(length as u64) as i64;
    let track = md
        .get("mpris:trackid")
        .and_then(|v| {
            <&ObjectPath>::try_from(v)
                .ok()
                .map(|p| p.as_str())
                .or_else(|| <&str>::try_from(v).ok())
        })
        .filter(|p| *p != "/org/mpris/MediaPlayer2/TrackList/NoTrack")
        .and_then(|p| ObjectPath::try_from(p).ok());
    if let Some(track) = track {
        bus.call_method(
            Some(id),
            PATH,
            Some(PLAYER),
            "SetPosition",
            &(track, target),
        )?;
    } else {
        let position = micros(&props, "Position").context("missing position for relative seek")?;
        bus.call_method(Some(id), PATH, Some(PLAYER), "Seek", &(target - position,))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::{Str, Value};

    #[test]
    fn a_silent_player_is_kept_for_three_reads() {
        let mut known = HashMap::new();
        let player = Player {
            id: "a".into(),
            ..Player::default()
        };
        let silent = || Err(anyhow::anyhow!("timed out"));
        assert_eq!(latest(&mut known, "a", silent()), None);
        for _ in 0..2 {
            assert!(latest(&mut known, "a", Ok(player.clone())).is_some());
            for _ in 0..3 {
                assert_eq!(latest(&mut known, "a", silent()), Some(player.clone()));
            }
        }
        for _ in 0..2 {
            assert_eq!(latest(&mut known, "a", silent()), None);
        }
    }

    #[test]
    fn reads_mpris_variants_and_converts_microseconds() {
        let mut md = Props::new();
        md.insert("xesam:title".into(), Str::from("Song").into());
        md.insert(
            "xesam:artist".into(),
            OwnedValue::try_from(Value::from(vec!["A", "B"])).unwrap(),
        );
        md.insert("mpris:length".into(), 9_000_000i64.into());
        md.insert(
            "mpris:artUrl".into(),
            Str::from(" file:///tmp/cover.png ").into(),
        );
        let mut props = Props::new();
        props.insert("Metadata".into(), md.into());
        props.insert("Position".into(), 123_999i64.into());
        props.insert("CanPause".into(), true.into());
        let mut doubles = Props::new();
        doubles.insert("mpris:length".into(), 2_500_000.9f64.into());
        assert_eq!(micros(&doubles, "mpris:length"), Some(2_500_000));
        let p = parse_player("id".into(), "app".into(), props, 42);
        assert_eq!(p.title, "Song");
        assert_eq!(p.artist, "A, B");
        assert_eq!(
            (p.position_ms, p.length_ms, p.position_at),
            (123, Some(9000), 42)
        );
        assert!(p.can_play_pause);
        assert_eq!(p.rate, 1.0);
        assert_eq!(p.art, Some(Artwork::Url("file:///tmp/cover.png".into())));
        let bare = parse_player("id".into(), "app".into(), Props::new(), 0);
        assert_eq!(bare.art, None);
    }
}
