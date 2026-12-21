use crate::{demo, selection::Selection};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
#[cfg(target_os = "linux")]
use tuxthing::linux as platform;
use tuxthing::model::{Audio, AudioAction, AudioPrefs, Input, MediaAction};
#[cfg(windows)]
use tuxthing::windows as platform;

pub type Ack = Arc<AtomicU64>;

const INPUTS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Snapshot {
    pub selection: Selection,
    pub audio: Option<Audio>,
    pub media_ok: bool,
}

enum MediaRequest {
    Refresh,
    Cycle,
    Control(String, MediaAction),
}

enum AudioRequest {
    Refresh,
    Adjust(AudioAction, Option<(Ack, u64)>),
    Inputs(oneshot::Sender<anyhow::Result<Vec<Input>>>),
}

#[derive(Clone)]
pub struct Runtime {
    pub state: watch::Receiver<Snapshot>,
    media: mpsc::Sender<MediaRequest>,
    sound: mpsc::Sender<AudioRequest>,
    prefs: Arc<watch::Sender<AudioPrefs>>,
}

impl Runtime {
    pub fn start(demo_mode: bool, prefs: AudioPrefs) -> anyhow::Result<Self> {
        let mut simulator = demo::Demo::default();
        let mut simulated = demo::Sound::default();
        let mut initial = Snapshot::default();
        if demo_mode {
            initial.selection.update(simulator.refresh(None));
            let player = initial.selection.current().cloned();
            initial.audio = Some(simulated.audio(player.as_ref(), None, &prefs));
            initial.media_ok = true;
        }
        let (prefs, current_prefs) = watch::channel(prefs);
        let (updates, state) = watch::channel(initial);
        let (media, mut media_rx) = mpsc::channel(16);
        let (sound, mut audio_rx) = mpsc::channel::<AudioRequest>(32);
        let service = Self {
            state,
            media,
            sound,
            prefs: Arc::new(prefs),
        };
        let audio_refresh = service.sound.clone();
        let snapshots = updates.clone();
        std::thread::Builder::new()
            .name("media".into())
            .spawn(move || {
                let mut backend = (!demo_mode).then(platform::Media::default);
                let mut failed = false;
                while let Some(request) = media_rx.blocking_recv() {
                    let previous = snapshots.borrow().selection.current().map(|p| p.id.clone());
                    let cycle = matches!(request, MediaRequest::Cycle);
                    let action = match request {
                        MediaRequest::Control(id, action) if Some(&id) == previous.as_ref() => {
                            Some((id, action))
                        }
                        MediaRequest::Control(..) => continue,
                        _ => None,
                    };
                    let result = if let Some(media) = &mut backend {
                        if let Some((id, action)) = action
                            && let Err(e) = media.control(&id, action)
                        {
                            log::warn!("Playback command failed: {e}");
                        }
                        media.players()
                    } else {
                        Ok(simulator.refresh(action.map(|(_, a)| a)))
                    };
                    if let Err(e) = &result
                        && !failed
                    {
                        log::warn!("Media unavailable: {e}");
                    }
                    failed = result.is_err();
                    let mut changed = false;
                    snapshots.send_modify(|s| {
                        s.media_ok = !failed;
                        s.selection.update(result.unwrap_or_default());
                        if cycle {
                            s.selection.cycle();
                        }
                        changed = s.selection.current().map(|p| &p.id) != previous.as_ref();
                        if changed {
                            s.audio = None;
                        }
                    });
                    if changed {
                        let _ = audio_refresh.try_send(AudioRequest::Refresh);
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut backend = (!demo_mode).then(platform::Sound::default);
                let mut failed = false;
                while let Some(request) = audio_rx.blocking_recv() {
                    let (action, ack) = match request {
                        AudioRequest::Inputs(reply) => {
                            let inputs = match &mut backend {
                                Some(sound) => sound.inputs(),
                                None => Ok(simulated.inputs()),
                            };
                            let _ = reply.send(inputs);
                            continue;
                        }
                        AudioRequest::Refresh => (None, None),
                        AudioRequest::Adjust(action, ack) => (Some(action), ack),
                    };
                    let prefs = current_prefs.borrow().clone();
                    let player = updates.borrow().selection.current().cloned();
                    let result = if let Some(sound) = &mut backend {
                        sound.audio(player.as_ref(), action, &prefs)
                    } else {
                        Ok(simulated.audio(player.as_ref(), action, &prefs))
                    };
                    if let Err(e) = &result
                        && !failed
                    {
                        log::warn!("Audio unavailable: {e}");
                    }
                    failed = result.is_err();
                    updates.send_if_modified(|s| {
                        if player.as_ref().map(|p| &p.id) != s.selection.current().map(|p| &p.id) {
                            return false;
                        }
                        let audio = result.ok();
                        let changed = s.audio != audio;
                        s.audio = audio;
                        if let Some((ack, id)) = ack
                            && !failed
                        {
                            ack.fetch_max(id, Ordering::Relaxed);
                            return true;
                        }
                        changed
                    });
                }
            })?;
        let poll = service.clone();
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(1));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                if poll.media.capacity() == poll.media.max_capacity() {
                    let _ = poll.media.try_send(MediaRequest::Refresh);
                }
                if poll.sound.capacity() == poll.sound.max_capacity() {
                    let _ = poll.sound.try_send(AudioRequest::Refresh);
                }
            }
        });
        Ok(service)
    }

    pub fn playback(&self, action: MediaAction) -> bool {
        let state = self.state.borrow();
        let Some(p) = state.selection.current() else {
            return false;
        };
        let action = match action {
            MediaAction::Seek(ms) if p.can_seek => {
                MediaAction::Seek(ms.min(p.length_ms.unwrap_or(ms)))
            }
            MediaAction::Seek(_) => return false,
            other => other,
        };
        self.media
            .try_send(MediaRequest::Control(p.id.clone(), action))
            .is_ok()
    }

    pub fn cycle(&self) -> bool {
        self.media.try_send(MediaRequest::Cycle).is_ok()
    }

    pub fn adjust(&self, action: AudioAction, ack: Option<(Ack, u64)>) -> bool {
        self.sound
            .try_send(AudioRequest::Adjust(action, ack))
            .is_ok()
    }

    pub fn set_prefs(&self, prefs: AudioPrefs) {
        if self.prefs.send_if_modified(|current| {
            let changed = *current != prefs;
            *current = prefs;
            changed
        }) {
            let _ = self.sound.try_send(AudioRequest::Refresh);
        }
    }

    pub async fn inputs(&self) -> anyhow::Result<Vec<Input>> {
        let (reply, answer) = oneshot::channel();
        self.sound
            .send_timeout(AudioRequest::Inputs(reply), INPUTS_TIMEOUT)
            .await
            .map_err(|_| anyhow::anyhow!("The audio worker is busy."))?;
        tokio::time::timeout(INPUTS_TIMEOUT, answer)
            .await
            .map_err(|_| anyhow::anyhow!("Listing inputs timed out."))?
            .map_err(|_| anyhow::anyhow!("The audio worker stopped."))?
    }
}
