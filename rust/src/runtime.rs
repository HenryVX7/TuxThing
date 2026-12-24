use crate::{demo, selection::Selection};
use futures_util::FutureExt;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, oneshot, watch};
#[cfg(target_os = "linux")]
use tuxthing::linux as platform;
use tuxthing::model::{
    Audio, AudioAction, AudioMisses, AudioPrefs, Input, MediaAction, Misses, Player,
};
#[cfg(windows)]
use tuxthing::windows as platform;

pub type Ack = Arc<AtomicU64>;

const AUDIO_QUEUE: usize = 256;
const INPUTS_TIMEOUT: Duration = Duration::from_secs(5);
const LISTENER_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_secs(1);
const FOLLOWED_POLL: Duration = Duration::from_secs(10);
const EVENT_DEBOUNCE: Duration = Duration::from_millis(50);
const EVENT_GAP: Duration = Duration::from_millis(500);
const FRESH_WAIT: Duration = Duration::from_secs(1);
const UNHEARD_REFRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Snapshot {
    pub selection: Selection,
    pub audio: Audio,
    pub media_ok: bool,
    audio_read_at: Option<Instant>,
    audio_failed: bool,
}

impl Snapshot {
    fn read_media(&mut self, players: anyhow::Result<Vec<Player>>, misses: &mut Misses) {
        self.media_ok = players.is_ok();
        match players {
            Ok(players) => {
                misses.clear();
                self.selection.update(players);
            }
            Err(_) if misses.tolerate() => {}
            Err(_) => self.selection.update(Vec::new()),
        }
    }

    fn player_changed(&mut self) {
        self.audio.known = false;
    }

    fn page_arrived(&mut self) -> bool {
        std::mem::take(&mut self.audio.known)
    }
}

enum MediaRequest {
    Refresh,
    Cycle,
    Control(String, MediaAction),
}

enum AudioRequest {
    Refresh,
    Fresh(oneshot::Sender<()>),
    Adjust(AudioAction, Option<(Ack, u64)>),
    Inputs(oneshot::Sender<anyhow::Result<Vec<Input>>>),
}

fn merge_steps(
    delta: &mut i32,
    acks: &mut Vec<(Ack, u64)>,
    queue: &mut mpsc::Receiver<AudioRequest>,
) -> Option<AudioRequest> {
    loop {
        match queue.try_recv().ok()? {
            AudioRequest::Adjust(AudioAction::Step(more), ack)
                if delta.signum() * more.signum() >= 0 =>
            {
                *delta = delta.saturating_add(more);
                acks.extend(ack);
            }
            other => return Some(other),
        }
    }
}

#[derive(Clone)]
pub struct Runtime {
    pub state: watch::Receiver<Snapshot>,
    updates: watch::Sender<Snapshot>,
    media: mpsc::Sender<MediaRequest>,
    sound: mpsc::Sender<AudioRequest>,
    prefs: Arc<watch::Sender<AudioPrefs>>,
    listeners: Arc<watch::Sender<usize>>,
    listening: Arc<AtomicBool>,
    follower: Arc<Follower>,
}

#[derive(Default)]
struct Follower {
    wanted: Notify,
    changed: Notify,
    running: AtomicBool,
}

#[cfg(target_os = "linux")]
impl Follower {
    const RETRY: Duration = Duration::from_secs(1);
    const RETRY_MAX: Duration = Duration::from_secs(30);
    const STEADY: Duration = Duration::from_secs(60);

    fn start(self: Arc<Self>, listening: Arc<AtomicBool>) -> anyhow::Result<()> {
        let handle = tokio::runtime::Handle::current();
        std::thread::Builder::new()
            .name("audio-events".into())
            .spawn(move || {
                let mut retry = Self::RETRY;
                loop {
                    while !listening.load(Ordering::Relaxed) {
                        handle.block_on(self.wanted.notified());
                    }
                    let since = Instant::now();
                    let ended = platform::follow_audio(
                        || {
                            self.running.store(true, Ordering::Relaxed);
                            self.changed.notify_one();
                        },
                        || self.changed.notify_one(),
                    );
                    self.running.store(false, Ordering::Relaxed);
                    if let Err(e) = ended {
                        log::debug!("Audio events: {e:#}");
                    }
                    if since.elapsed() >= Self::STEADY {
                        retry = Self::RETRY;
                    }
                    std::thread::sleep(retry);
                    retry = (retry * 2).min(Self::RETRY_MAX);
                }
            })?;
        Ok(())
    }
}

pub struct Listener(Arc<watch::Sender<usize>>);

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

impl Runtime {
    pub fn start(demo_mode: bool, prefs: AudioPrefs) -> anyhow::Result<Self> {
        let mut simulator = demo::Demo::default();
        let mut simulated = demo::Sound::default();
        let mut initial = Snapshot::default();
        if demo_mode {
            initial.selection.update(simulator.refresh(None));
            let player = initial.selection.current().cloned();
            initial.audio = simulated.audio(player.as_ref(), None, &prefs).combine(
                &initial.audio,
                true,
                &mut AudioMisses::default(),
            );
            initial.media_ok = true;
        }
        let (prefs, current_prefs) = watch::channel(prefs);
        let (updates, state) = watch::channel(initial);
        let (media, mut media_rx) = mpsc::channel(16);
        let (sound, mut audio_rx) = mpsc::channel::<AudioRequest>(AUDIO_QUEUE);
        let service = Self {
            state,
            updates: updates.clone(),
            media,
            sound,
            prefs: Arc::new(prefs),
            listeners: Arc::new(watch::Sender::new(0)),
            listening: Arc::default(),
            follower: Arc::default(),
        };
        let audio_refresh = service.sound.clone();
        let snapshots = updates.clone();
        std::thread::Builder::new()
            .name("media".into())
            .spawn(move || {
                let mut backend = (!demo_mode).then(platform::Media::default);
                let mut failed = false;
                let mut misses = Misses::default();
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
                    snapshots.send_if_modified(|s| {
                        let before = (s.media_ok, s.selection.clone());
                        s.read_media(result, &mut misses);
                        if cycle {
                            s.selection.cycle();
                        }
                        changed = s.selection.current().map(|p| &p.id) != previous.as_ref();
                        if changed {
                            s.player_changed();
                        }
                        before.0 != s.media_ok || before.1 != s.selection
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
                let mut misses = AudioMisses::default();
                let mut next = None;
                while let Some(request) = next.take().or_else(|| audio_rx.blocking_recv()) {
                    let mut waiting = None;
                    let mut acks = Vec::new();
                    let mut action = match request {
                        AudioRequest::Inputs(reply) => {
                            let inputs = match &mut backend {
                                Some(sound) => sound.inputs(),
                                None => Ok(simulated.inputs()),
                            };
                            let _ = reply.send(inputs);
                            continue;
                        }
                        AudioRequest::Refresh => None,
                        AudioRequest::Fresh(reply) => {
                            waiting = Some(reply);
                            None
                        }
                        AudioRequest::Adjust(action, ack) => {
                            acks.extend(ack);
                            Some(action)
                        }
                    };
                    if let Some(AudioAction::Step(delta)) = &mut action {
                        next = merge_steps(delta, &mut acks, &mut audio_rx);
                    }
                    let prefs = current_prefs.borrow().clone();
                    let player = updates.borrow().selection.current().cloned();
                    let reading = if let Some(sound) = &mut backend {
                        sound.audio(player.as_ref(), action, &prefs)
                    } else {
                        simulated.audio(player.as_ref(), action, &prefs)
                    };
                    if let Err(e) = &reading.output
                        && !failed
                    {
                        log::warn!("Audio unavailable: {e}");
                    }
                    failed = reading.output.is_err();
                    let any_failed = failed || matches!(reading.mic, Some(Err(_)));
                    updates.send_if_modified(|s| {
                        s.audio_read_at = Some(Instant::now());
                        s.audio_failed = any_failed;
                        if player.as_ref().map(|p| &p.id) != s.selection.current().map(|p| &p.id) {
                            return false;
                        }
                        let audio = reading.combine(&s.audio, action.is_none(), &mut misses);
                        let changed = s.audio != audio;
                        s.audio = audio;
                        if failed || acks.is_empty() {
                            return changed;
                        }
                        for (ack, id) in &acks {
                            ack.fetch_max(*id, Ordering::Relaxed);
                        }
                        true
                    });
                    if let Some(reply) = waiting {
                        let _ = reply.send(());
                    }
                }
            })?;
        #[cfg(target_os = "linux")]
        if !demo_mode {
            service.follower.clone().start(service.listening.clone())?;
        }
        let events = service.clone();
        tokio::spawn(async move {
            loop {
                events.follower.changed.notified().await;
                tokio::time::sleep(EVENT_DEBOUNCE).await;
                let _ = events.follower.changed.notified().now_or_never();
                if events.listening.load(Ordering::Relaxed) {
                    let (reply, read) = oneshot::channel();
                    if events.sound.send(AudioRequest::Fresh(reply)).await.is_err() {
                        return;
                    }
                    let _ = read.await;
                }
                tokio::time::sleep(EVENT_GAP).await;
            }
        });
        let poll = service.clone();
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(POLL);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut heard = None;
            let mut started = false;
            loop {
                timer.tick().await;
                if *poll.listeners.borrow() > 0 {
                    heard = Some(Instant::now());
                }
                let listening = heard.is_some_and(|at: Instant| at.elapsed() < LISTENER_GRACE);
                if listening {
                    poll.start_listening();
                } else {
                    poll.listening.store(false, Ordering::Relaxed);
                }
                if poll.media.capacity() == poll.media.max_capacity() {
                    let _ = poll.media.try_send(MediaRequest::Refresh);
                }
                if !started || listening && poll.audio_due() {
                    poll.refresh_audio();
                }
                started = true;
            }
        });
        Ok(service)
    }

    fn audio_due(&self) -> bool {
        let state = self.state.borrow();
        !self.follower.running.load(Ordering::Relaxed)
            || state.audio_failed
            || !state.audio.known
            || state
                .audio_read_at
                .is_none_or(|at| at.elapsed() >= FOLLOWED_POLL)
    }

    fn refresh_audio(&self) {
        if self.sound.capacity() == self.sound.max_capacity() {
            let _ = self.sound.try_send(AudioRequest::Refresh);
        }
    }

    fn start_listening(&self) -> bool {
        let started = !self.listening.swap(true, Ordering::Relaxed);
        if started {
            self.updates.send_if_modified(Snapshot::page_arrived);
            self.follower.wanted.notify_one();
        }
        started
    }

    pub async fn listen(&self) -> Listener {
        self.listeners.send_modify(|count| *count += 1);
        let listener = Listener(self.listeners.clone());
        if self.start_listening() {
            let (reply, read) = oneshot::channel();
            if self.sound.try_send(AudioRequest::Fresh(reply)).is_ok() {
                let _ = tokio::time::timeout(FRESH_WAIT, read).await;
            }
        }
        listener
    }

    pub fn looked_at(&self) {
        let read_at = self.state.borrow().audio_read_at;
        if !self.listening.load(Ordering::Relaxed)
            && read_at.is_some_and(|at| at.elapsed() >= UNHEARD_REFRESH)
        {
            self.refresh_audio();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn player(id: &str, status: &str) -> Player {
        Player {
            id: id.into(),
            title: id.into(),
            status: status.into(),
            ..Player::default()
        }
    }

    #[test]
    fn failed_media_reads_keep_the_pin_until_they_persist() {
        let mut s = Snapshot::default();
        let mut misses = Misses::default();
        let players = || vec![player("a", "Paused"), player("b", "Playing")];
        s.read_media(Ok(players()), &mut misses);
        s.selection.cycle();
        for _ in 0..2 {
            for _ in 0..3 {
                s.read_media(Err(anyhow::anyhow!("no bus")), &mut misses);
                assert!(!s.media_ok);
                assert_eq!(s.selection.current().unwrap().id, "a");
            }
            s.read_media(Ok(players()), &mut misses);
            assert_eq!(s.selection.pinned.as_deref(), Some("a"));
        }
        for _ in 0..4 {
            s.read_media(Err(anyhow::anyhow!("no bus")), &mut misses);
        }
        assert!(s.selection.current().is_none() && s.selection.pinned.is_none());
    }

    #[test]
    fn queued_steps_in_one_direction_become_one() {
        let (tx, mut rx) = mpsc::channel(16);
        let (a, b) = (Ack::default(), Ack::default());
        let step = |delta, ack: &Ack, id| {
            AudioRequest::Adjust(AudioAction::Step(delta), Some((ack.clone(), id)))
        };
        for request in [
            step(-2, &a, 2),
            step(0, &b, 7),
            step(-4, &a, 3),
            step(2, &a, 4),
            AudioRequest::Refresh,
            step(2, &a, 5),
        ] {
            tx.try_send(request).ok().unwrap();
        }
        let mut merge = |mut delta| {
            let mut acks = Vec::new();
            let next = merge_steps(&mut delta, &mut acks, &mut rx);
            (
                delta,
                acks.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
                next,
            )
        };
        let (delta, ids, next) = merge(-2);
        assert_eq!((delta, ids), (-8, vec![2, 7, 3]));
        assert!(matches!(
            next,
            Some(AudioRequest::Adjust(AudioAction::Step(2), Some((_, 4))))
        ));
        let (delta, ids, next) = merge(2);
        assert_eq!((delta, ids), (2, vec![]));
        assert!(matches!(next, Some(AudioRequest::Refresh)));
        let (delta, ids, next) = merge(2);
        assert_eq!((delta, ids), (4, vec![5]));
        assert!(next.is_none());
    }
}
