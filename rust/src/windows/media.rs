use super::Apartment;
use crate::art::MAX_BYTES;
use crate::icons::aumid::{self, mozilla_hash};
use crate::model::{Artwork, MediaAction, Misses, Player, now_ms};
use crate::spotify::clean_cover;
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use std::sync::mpsc;
use std::time::Duration;
use windows::ApplicationModel::AppInfo;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Properties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::{
    DataReader, IRandomAccessStreamReference, IRandomAccessStreamWithContentType,
};
use windows::core::HSTRING;

const TICKS_PER_MS: i64 = 10_000;
const EPOCH_MS: i64 = 11_644_473_600_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
const ART_ATTEMPTS: u8 = 3;

type Done<T> = Box<dyn FnOnce(windows::core::Result<T>) + Send>;

pub(super) fn wait<T: Send + 'static>(
    when: impl FnOnce(Done<T>) -> windows::core::Result<()>,
    cancel: impl FnOnce() -> windows::core::Result<()>,
) -> Result<T> {
    let (done, finished) = mpsc::sync_channel(1);
    when(Box::new(move |result| {
        let _ = done.send(result);
    }))?;
    match finished.recv_timeout(CALL_TIMEOUT) {
        Ok(result) => Ok(result?),
        Err(_) => {
            let _ = cancel();
            bail!("SMTC call timed out")
        }
    }
}

pub(super) fn mozilla_install(source: &str) -> Option<(String, String)> {
    use winreg::{RegKey, enums::*};
    let hash = mozilla_hash(source)?;
    for (hive, view) in [
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, 0),
    ] {
        let Ok(root) =
            RegKey::predef(hive).open_subkey_with_flags(r"Software\Mozilla", KEY_READ | view)
        else {
            continue;
        };
        for product in root.enum_keys().flatten() {
            let Ok(ids) =
                root.open_subkey_with_flags(format!(r"{product}\TaskBarIDs"), KEY_READ | view)
            else {
                continue;
            };
            if let Some((dir, _)) = ids.enum_values().flatten().find(|(dir, _)| {
                ids.get_value::<String, _>(dir)
                    .is_ok_and(|id| id.eq_ignore_ascii_case(hash))
            }) {
                return Some((product, dir));
            }
        }
    }
    None
}

pub(super) fn display_name(source: &str) -> String {
    if let Some((product, _)) = mozilla_install(source) {
        return product;
    }
    aumid::display_name(source, || {
        AppInfo::GetFromAppUserModelId(&HSTRING::from(source))
            .and_then(|info| info.DisplayInfo())
            .and_then(|display| display.DisplayName())
            .map(|name| name.to_string())
            .ok()
    })
}

#[derive(Default)]
pub struct Media {
    entries: Vec<Entry>,
    manager: Option<Manager>,
    apartment: Apartment,
}

struct Entry {
    session: Session,
    source: String,
    player: Player,
    timeline: Option<Timeline>,
    art: ArtState,
    misses: Misses,
    known: bool,
}

#[derive(Default)]
struct ArtState {
    track: Option<(String, String, String)>,
    reference: Option<IRandomAccessStreamReference>,
    attempts: u8,
}

pub(super) fn read_reference(
    reference: &IRandomAccessStreamReference,
    limit: u64,
) -> Result<Option<Bytes>> {
    let op = reference.OpenReadAsync()?;
    wait(|done| op.when(move |r| done(r.map(drop))), || op.Cancel())?;
    let stream = op.GetResults()?;
    let data = read_stream(&stream, limit);
    let _ = stream.Close();
    data
}

fn read_stream(stream: &IRandomAccessStreamWithContentType, limit: u64) -> Result<Option<Bytes>> {
    let size = stream.Size()?;
    if size == 0 || size > limit {
        return Ok(None);
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
    let op = reader.LoadAsync(size as u32)?;
    let loaded = wait(|done| op.when(done), || op.Cancel()).map(|n| (n as u64).min(size));
    let data = loaded.and_then(|n| {
        let mut data = vec![0; n as usize];
        reader.ReadBytes(&mut data)?;
        Ok(data)
    });
    let _ = reader.Close();
    Ok(Some(data?).filter(|d| !d.is_empty()).map(Bytes::from))
}

#[derive(PartialEq)]
struct Timeline {
    start: i64,
    end: i64,
    position: i64,
    updated: i64,
}

impl Timeline {
    fn read(session: &Session) -> Result<Self> {
        let t = session.GetTimelineProperties()?;
        Ok(Self {
            start: t.StartTime()?.Duration,
            end: t.EndTime()?.Duration,
            position: t.Position()?.Duration,
            updated: t.LastUpdatedTime()?.UniversalTime,
        })
    }
}

fn advance(player: &mut Player, at: u64) {
    if player.status == "Playing" && player.position_at > 0 {
        let elapsed = at.saturating_sub(player.position_at);
        let position = player.position_ms as f64 + elapsed as f64 * player.rate;
        player.position_ms = (position as u64).min(player.length_ms.unwrap_or(u64::MAX));
    }
    player.position_at = at;
}

impl Entry {
    fn refresh_art(&mut self, props: &Properties) {
        let p = &mut self.player;
        let track = (p.title.clone(), p.artist.clone(), p.album.clone());
        if self.art.track.as_ref() != Some(&track) {
            self.art = ArtState {
                track: Some(track),
                ..ArtState::default()
            };
            p.art = None;
        }
        let Ok(reference) = props.Thumbnail() else {
            p.art = None;
            return;
        };
        if self.art.attempts >= ART_ATTEMPTS || self.art.reference.as_ref() == Some(&reference) {
            return;
        }
        self.art.attempts += 1;
        let data = read_reference(&reference, MAX_BYTES as u64);
        self.art.reference = Some(reference);
        if let Ok(data) = data {
            p.art = data.map(|data| Artwork::inline(clean_cover(&self.source, data)));
        }
    }

    fn refresh(&mut self) -> Result<()> {
        let info = self.session.GetPlaybackInfo()?;
        let status = info.PlaybackStatus()?;
        let controls = info.Controls()?;
        let p = &mut self.player;
        let mut changed = false;
        if let Ok(props) = self
            .session
            .TryGetMediaPropertiesAsync()
            .map_err(anyhow::Error::from)
            .and_then(|op| wait(|done| op.when(done), || op.Cancel()))
        {
            let title = props.Title().unwrap_or_default().to_string();
            let mut artist = props.Artist().unwrap_or_default().to_string();
            if artist.is_empty() {
                artist = props.AlbumArtist().unwrap_or_default().to_string();
            }
            let album = props.AlbumTitle().unwrap_or_default().to_string();
            changed = title != p.title || artist != p.artist || album != p.album;
            (p.title, p.artist, p.album) = (title, artist, album);
            self.refresh_art(&props);
        }
        let p = &mut self.player;
        let at = now_ms();
        advance(p, at);
        p.status = match status {
            Status::Playing => "Playing",
            Status::Paused => "Paused",
            Status::Changing if !p.status.is_empty() => &p.status,
            _ => "Stopped",
        }
        .to_owned();
        p.rate = info
            .PlaybackRate()
            .and_then(|r| r.Value())
            .ok()
            .filter(|r| r.is_finite())
            .unwrap_or(1.0);
        p.can_play_pause = controls.IsPlayPauseToggleEnabled().unwrap_or(false)
            || controls.IsPlayEnabled().unwrap_or(false)
            || controls.IsPauseEnabled().unwrap_or(false);
        p.can_go_next = controls.IsNextEnabled().unwrap_or(false);
        p.can_go_previous = controls.IsPreviousEnabled().unwrap_or(false);
        p.can_seek = controls.IsPlaybackPositionEnabled().unwrap_or(false);
        if let Some(t) = Timeline::read(&self.session)
            .ok()
            .filter(|t| Some(t) != self.timeline.as_ref())
        {
            let length = t.end.saturating_sub(t.start) / TICKS_PER_MS;
            p.length_ms = (length > 0).then_some(length as u64);
            p.position_ms = (t.position.saturating_sub(t.start).max(0) / TICKS_PER_MS) as u64;
            p.position_ms = p.position_ms.min(p.length_ms.unwrap_or(u64::MAX));
            let updated = t.updated / TICKS_PER_MS - EPOCH_MS;
            if updated > 0 {
                p.position_at = updated as u64;
                advance(p, at);
            }
            self.timeline = Some(t);
        } else if changed {
            p.position_ms = 0;
            p.length_ms = None;
        }
        Ok(())
    }
}

impl Media {
    pub fn players(&mut self) -> Result<Vec<Player>> {
        self.apartment.initialize()?;
        if self.manager.is_none() {
            let op = Manager::RequestAsync()?;
            self.manager = Some(wait(|done| op.when(done), || op.Cancel())?);
        }
        let manager = self.manager.as_ref().context("SMTC unavailable")?;
        let sessions = manager.GetSessions().inspect_err(|_| self.manager = None)?;
        let mut live = Vec::new();
        for i in 0..sessions.Size()? {
            let Ok(session) = sessions.GetAt(i) else {
                continue;
            };
            let Ok(source) = session.SourceAppUserModelId() else {
                continue;
            };
            let source = if source.is_empty() {
                "unknown".to_owned()
            } else {
                source.to_string()
            };
            let previous = self
                .entries
                .iter()
                .position(|e| e.session == session && e.source == source);
            live.push((session, source, previous));
        }
        let mut entries = Vec::new();
        let mut old: Vec<_> = self.entries.drain(..).map(Some).collect();
        for (session, source, previous) in &live {
            let existing = previous.and_then(|i| old[i].take()).or_else(|| {
                old.iter_mut()
                    .enumerate()
                    .find(|(i, entry)| {
                        entry.as_ref().is_some_and(|e| e.source == *source)
                            && !live.iter().any(|(_, _, index)| *index == Some(*i))
                    })
                    .and_then(|(_, entry)| entry.take())
            });
            let mut entry = existing.unwrap_or_else(|| {
                let base = format!("smtc:{source}");
                let mut id = base.clone();
                let mut n = 2;
                while entries
                    .iter()
                    .chain(old.iter().flatten())
                    .any(|e: &Entry| e.player.id == id)
                {
                    id = format!("{base}#{n}");
                    n += 1;
                }
                Entry {
                    session: session.clone(),
                    source: source.clone(),
                    player: Player {
                        id,
                        name: display_name(source),
                        app_id: source.clone(),
                        ..Default::default()
                    },
                    timeline: None,
                    art: ArtState::default(),
                    misses: Misses::default(),
                    known: false,
                }
            });
            entry.session = session.clone();
            if entry.refresh().is_ok() {
                entry.known = true;
                entry.misses.clear();
                entries.push(entry);
            } else if entry.known && entry.misses.tolerate() {
                entries.push(entry);
            }
        }
        self.entries = entries;
        Ok(self.entries.iter().map(|e| e.player.clone()).collect())
    }

    pub fn control(&mut self, id: &str, action: MediaAction) -> Result<()> {
        if self.entries.is_empty() {
            self.players()?;
        }
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.player.id == id)
            .context("SMTC session unavailable")?;
        let session = &entry.session;
        let op = match action {
            MediaAction::PlayPause => {
                let info = session.GetPlaybackInfo()?;
                if info.Controls()?.IsPlayPauseToggleEnabled()? {
                    session.TryTogglePlayPauseAsync()?
                } else if info.PlaybackStatus()? == Status::Playing {
                    session.TryPauseAsync()?
                } else {
                    session.TryPlayAsync()?
                }
            }
            MediaAction::Next => session.TrySkipNextAsync()?,
            MediaAction::Previous => session.TrySkipPreviousAsync()?,
            MediaAction::Seek(ms) => {
                let start = entry.timeline.as_ref().map_or(0, |t| t.start);
                let ms = ms.min(entry.player.length_ms.unwrap_or(u64::MAX));
                let ticks = i64::try_from(ms)?
                    .checked_mul(TICKS_PER_MS)
                    .and_then(|t| t.checked_add(start))
                    .context("seek out of range")?;
                session.TryChangePlaybackPositionAsync(ticks)?
            }
        };
        ensure!(
            wait(|done| op.when(done), || op.Cancel())?,
            "SMTC rejected control"
        );
        if let MediaAction::Seek(ms) = action {
            entry.player.position_ms = ms.min(entry.player.length_ms.unwrap_or(u64::MAX));
            entry.player.position_at = now_ms();
        }
        Ok(())
    }
}
