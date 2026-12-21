use super::{Call, Caps, Channel, Error, Kind, Link, Me, Message, Person, State, Status};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

const PEOPLE: [(&str, bool, bool, u8); 8] = [
    ("Robin", false, false, 100),
    ("Sam Okafor", false, false, 100),
    ("Kai", true, false, 70),
    ("Jules", false, false, 130),
    ("Morgan Vale", false, false, 100),
    ("Tess", true, true, 85),
    ("Noor", false, false, 100),
    ("Rowan Pike", false, false, 155),
];
const CHANNELS: [&str; 4] = [
    "Late Night Lounge",
    "Game Room",
    "Study Hall",
    "Quiet Corner",
];
pub const TICK: Duration = Duration::from_millis(250);
pub const REJOIN: Duration = Duration::from_secs(5);
const NOT_IN_CALL: &str = "Not connected to a Discord call.";

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn random(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.random()
    }

    fn choice(&mut self, len: usize) -> usize {
        ((self.random() * len as f64) as usize).min(len.saturating_sub(1))
    }
}

struct Shared {
    state: State,
    in_call: bool,
    back_at: Option<Instant>,
    me: Me,
    kind: Kind,
    channel: String,
    people: Vec<Person>,
    floor: Option<usize>,
    last: Option<usize>,
    wait: u32,
    chime: HashMap<usize, u32>,
    rng: Rng,
    tick: Duration,
    rejoin: Duration,
}

struct Inner {
    shared: Mutex<Shared>,
    published: watch::Sender<Message>,
    run: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct Mock(Arc<Inner>);

impl Default for Mock {
    fn default() -> Self {
        let mut seed = [0u8; 8];
        super::oauth::random_bytes(&mut seed);
        Self::new(u64::from_le_bytes(seed), TICK, REJOIN, Kind::Server)
    }
}

impl Mock {
    pub fn new(seed: u64, tick: Duration, rejoin: Duration, kind: Kind) -> Self {
        let people = PEOPLE
            .iter()
            .enumerate()
            .map(|(i, (name, muted, deafened, volume))| Person {
                id: format!("mock-{}", i + 1),
                name: (*name).into(),
                avatar_url: None,
                is_self: i == 0,
                muted: *muted,
                deafened: *deafened,
                speaking: false,
                volume: if i == 0 { 100 } else { *volume },
                local_mute: false,
            })
            .collect();
        let shared = Shared {
            state: State::Connected,
            in_call: true,
            back_at: None,
            me: Me::default(),
            kind,
            channel: CHANNELS[0].into(),
            people,
            floor: None,
            last: None,
            wait: 0,
            chime: HashMap::new(),
            rng: Rng(seed),
            tick,
            rejoin,
        };
        let message = Self::message(&shared);
        Self(Arc::new(Inner {
            shared: Mutex::new(shared),
            published: watch::Sender::new(message),
            run: Mutex::new(None),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.0.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn caps(&self) -> Caps {
        Caps::ALL
    }

    pub fn subscribe(&self) -> watch::Receiver<Message> {
        self.0.published.subscribe()
    }

    pub fn status(&self) -> Status {
        let s = self.lock();
        Status {
            state: s.state,
            in_call: s.state == State::Connected && s.in_call,
            error: None,
        }
    }

    fn message(s: &Shared) -> Message {
        if s.state != State::Connected {
            return Message::OFF;
        }
        Message {
            status: Link::Connected,
            call: s.in_call.then(|| Call {
                kind: s.kind,
                channel: (s.kind == Kind::Server).then(|| s.channel.clone()),
                participants: s.people.clone(),
                me: s.me,
            }),
        }
    }

    fn emit(&self, s: &Shared) {
        let message = Self::message(s);
        self.0.published.send_if_modified(|current| {
            if *current == message {
                return false;
            }
            *current = message;
            true
        });
    }

    pub fn start(&self) {
        let mock = self.clone();
        let task = tokio::spawn(async move {
            let tick = mock.lock().tick;
            let mut timer = tokio::time::interval_at(Instant::now() + tick, tick);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                timer.tick().await;
                let mut s = mock.lock();
                if s.state == State::Connected {
                    Self::rejoin(&mut s, Instant::now());
                    Self::advance(&mut s);
                    mock.emit(&s);
                }
            }
        });
        if let Some(old) = self
            .0
            .run
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(task)
        {
            old.abort();
        }
    }

    pub fn stop(&self) {
        if let Some(task) = self.0.run.lock().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
    }

    pub fn step(&self) {
        let mut s = self.lock();
        Self::advance(&mut s);
        self.emit(&s);
    }

    pub fn rejoin_due(&self, now: Instant) -> bool {
        let mut s = self.lock();
        let back = Self::rejoin(&mut s, now);
        self.emit(&s);
        back
    }

    fn rejoin(s: &mut Shared, now: Instant) -> bool {
        match s.back_at {
            Some(at) if !s.in_call && now >= at => {
                s.in_call = true;
                s.back_at = None;
                true
            }
            _ => false,
        }
    }

    fn ticks(s: &mut Shared, low: f64, high: f64) -> u32 {
        let tick = s.tick.as_secs_f64();
        let value = (s.rng.uniform(low, high) / tick).round_ties_even();
        value.max(1.0) as u32
    }

    fn advance(s: &mut Shared) {
        if !s.in_call {
            return;
        }
        let can: Vec<usize> = (0..s.people.len())
            .filter(|&i| !s.people[i].muted && !s.people[i].deafened)
            .collect();
        for &i in &can {
            let left = s.chime.get(&i).copied().unwrap_or(0);
            if left > 0 {
                s.chime.insert(i, left - 1);
                if left == 1 && s.floor != Some(i) {
                    s.people[i].speaking = false;
                }
            }
        }
        if s.wait > 0 {
            s.wait -= 1;
        } else if let Some(floor) = s.floor.take() {
            s.people[floor].speaking = false;
            s.wait = if s.rng.random() < 0.15 {
                Self::ticks(s, 4.0, 10.0)
            } else {
                Self::ticks(s, 0.3, 2.5)
            };
        } else if !can.is_empty() {
            let previous = s.last;
            let mut others: Vec<usize> = can
                .iter()
                .copied()
                .filter(|&i| Some(i) != previous)
                .collect();
            if others.is_empty() {
                others = can.clone();
            }
            let again = previous.is_some_and(|p| can.contains(&p)) && s.rng.random() < 0.2;
            let next = match previous {
                Some(p) if again => p,
                _ => others[s.rng.choice(others.len())],
            };
            s.people[next].speaking = true;
            s.floor = Some(next);
            s.last = Some(next);
            s.wait = Self::ticks(s, 1.2, 6.0);
        }
        let chance = 0.05 * s.tick.as_secs_f64() / 0.25;
        if s.floor.is_some() && s.rng.random() < chance {
            let quiet: Vec<usize> = can
                .iter()
                .copied()
                .filter(|&i| !s.people[i].speaking)
                .collect();
            if !quiet.is_empty() {
                let q = quiet[s.rng.choice(quiet.len())];
                s.people[q].speaking = true;
                let length = Self::ticks(s, 0.4, 1.4);
                s.chime.insert(q, length);
            }
        }
    }

    fn quiet(s: &mut Shared) {
        s.floor = None;
        s.wait = 0;
        s.chime.clear();
        for p in &mut s.people {
            p.speaking = false;
        }
    }

    fn require_call(s: &Shared) -> Result<(), Error> {
        if s.state != State::Connected || !s.in_call {
            return Err(Error::new(NOT_IN_CALL));
        }
        Ok(())
    }

    pub fn self_voice(&self, mute: Option<bool>, deaf: Option<bool>) -> Result<(), Error> {
        let mut s = self.lock();
        Self::require_call(&s)?;
        if let Some(m) = mute {
            s.me.mute = m;
        }
        if let Some(d) = deaf {
            s.me.deaf = d;
        }
        let me = s.me;
        let person = &mut s.people[0];
        person.muted = me.mute;
        person.deafened = me.deaf;
        if me.mute || me.deaf {
            person.speaking = false;
            if s.floor == Some(0) {
                s.floor = None;
                s.wait = 0;
            }
        }
        self.emit(&s);
        Ok(())
    }

    pub fn leave(&self) -> Result<(), Error> {
        let mut s = self.lock();
        Self::require_call(&s)?;
        s.in_call = false;
        Self::quiet(&mut s);
        s.back_at = Some(Instant::now() + s.rejoin);
        self.emit(&s);
        Ok(())
    }

    fn channel_list() -> Vec<Channel> {
        CHANNELS
            .iter()
            .enumerate()
            .map(|(i, name)| Channel {
                id: format!("mock-ch-{}", i + 1),
                name: (*name).into(),
            })
            .collect()
    }

    pub fn voice_channels(&self) -> Result<Vec<Channel>, Error> {
        let s = self.lock();
        Self::require_call(&s)?;
        if s.kind != Kind::Server {
            return Err(Error::new("Only server voice calls can move."));
        }
        Ok(Self::channel_list()
            .into_iter()
            .filter(|c| c.name != s.channel)
            .collect())
    }

    pub fn move_to(&self, channel_id: &str) -> Result<(), Error> {
        let mut s = self.lock();
        Self::require_call(&s)?;
        if s.kind != Kind::Server {
            return Err(Error::new("Only server voice calls can move."));
        }
        match Self::channel_list()
            .into_iter()
            .find(|c| c.id == channel_id && c.name != s.channel)
        {
            Some(channel) => {
                s.channel = channel.name;
                self.emit(&s);
                Ok(())
            }
            None => Err(Error::new("That channel is not available.")),
        }
    }

    pub fn authorize(&self) {
        let mut s = self.lock();
        s.state = State::Connected;
        s.in_call = true;
        s.back_at = None;
        self.emit(&s);
    }

    pub fn set_user(&self, id: &str, volume: Option<u8>, mute: Option<bool>) -> Result<(), Error> {
        let mut s = self.lock();
        Self::require_call(&s)?;
        let Some(person) = s.people.iter_mut().find(|p| p.id == id) else {
            return Err(Error::new("That person is not in the call."));
        };
        if person.is_self {
            return Err(Error::new("You can't change your own volume."));
        }
        if let Some(v) = volume {
            person.volume = v.min(200);
        }
        if let Some(m) = mute {
            person.local_mute = m;
        }
        self.emit(&s);
        Ok(())
    }

    pub fn forget(&self) {
        let mut s = self.lock();
        s.state = State::NeedsAuth;
        Self::quiet(&mut s);
        self.emit(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people(m: &Mock) -> Vec<Person> {
        m.subscribe().borrow().call.clone().unwrap().participants
    }

    #[test]
    fn conversation_overlaps_and_reaches_late_pages() {
        let m = Mock::new(3, TICK, REJOIN, Kind::Server);
        let first = m.subscribe().borrow().clone();
        assert_eq!(first.status, Link::Connected);
        let call = first.call.unwrap();
        assert_eq!(call.kind, Kind::Server);
        assert!(call.participants.len() > 6);
        assert_eq!(call.participants.iter().filter(|p| p.is_self).count(), 1);
        assert!(call.participants.iter().all(|p| p.avatar_url.is_none()));
        assert!(call.participants.iter().any(|p| p.muted));
        assert!(call.participants.iter().any(|p| p.deafened));
        let (mut overlap, mut late, mut seen) = (false, false, std::collections::HashSet::new());
        for _ in 0..300 {
            m.step();
            let speaking: Vec<usize> = people(&m)
                .iter()
                .enumerate()
                .filter(|(_, p)| p.speaking)
                .map(|(i, _)| i)
                .collect();
            overlap |= speaking.len() >= 2;
            late |= speaking.iter().any(|&i| i >= 6);
            seen.extend(speaking);
        }
        assert!(overlap && late && seen.len() >= 5);
        assert_eq!(
            m.status(),
            Status {
                state: State::Connected,
                in_call: true,
                error: None
            }
        );
        m.forget();
        assert_eq!(*m.subscribe().borrow(), Message::OFF);
        m.authorize();
        assert!(m.subscribe().borrow().call.is_some());
    }

    #[test]
    fn per_person_volume() {
        let m = Mock::new(1, TICK, REJOIN, Kind::Server);
        let list = people(&m);
        assert!(list[0].is_self && list[0].volume == 100);
        let distinct: std::collections::HashSet<_> = list.iter().map(|p| p.volume).collect();
        assert!(distinct.len() >= 3);
        let other = list[2].id.clone();
        m.set_user(&other, Some(215), None).unwrap();
        assert_eq!(people(&m)[2].volume, 200);
        m.set_user(&other, None, Some(true)).unwrap();
        assert!(people(&m)[2].local_mute);
        assert!(m.set_user(&list[0].id, Some(50), None).is_err());
        assert!(m.set_user("nobody", Some(50), None).is_err());
        m.forget();
        assert!(m.set_user(&other, Some(50), None).is_err());
    }

    #[test]
    fn call_controls() {
        let m = Mock::new(2, TICK, REJOIN, Kind::Server);
        m.self_voice(Some(true), None).unwrap();
        let call = m.subscribe().borrow().call.clone().unwrap();
        assert!(call.me.mute && call.participants[0].muted);
        m.self_voice(None, Some(true)).unwrap();
        for _ in 0..200 {
            m.step();
            assert!(!people(&m)[0].speaking);
        }
        m.self_voice(Some(false), Some(false)).unwrap();
        let channels = m.voice_channels().unwrap();
        assert_eq!(channels.len(), 3);
        assert!(channels.iter().all(|c| c.name != "Late Night Lounge"));
        m.move_to(&channels[0].id).unwrap();
        assert_eq!(
            m.subscribe()
                .borrow()
                .call
                .as_ref()
                .unwrap()
                .channel
                .as_deref(),
            Some(channels[0].name.as_str())
        );
        assert!(m.move_to(&channels[0].id).is_err());
        assert!(m.move_to("nope").is_err());
        m.leave().unwrap();
        assert_eq!(
            *m.subscribe().borrow(),
            Message {
                status: Link::Connected,
                call: None
            }
        );
        assert!(!m.status().in_call);
        assert!(m.leave().is_err());
        m.step();
        assert!(!m.rejoin_due(Instant::now() + Duration::from_secs(1)));
        assert!(m.rejoin_due(Instant::now() + Duration::from_millis(5100)));
        assert!(m.status().in_call);
        let dm = Mock::new(4, TICK, REJOIN, Kind::Dm);
        assert!(dm.voice_channels().is_err());
        assert_eq!(dm.subscribe().borrow().call.as_ref().unwrap().channel, None);
    }

    #[tokio::test]
    async fn run_loop_brings_the_call_back() {
        let fast = Mock::new(
            5,
            Duration::from_millis(10),
            Duration::from_millis(30),
            Kind::Server,
        );
        fast.start();
        fast.leave().unwrap();
        let mut rx = fast.subscribe();
        tokio::time::timeout(Duration::from_secs(1), rx.wait_for(|m| m.call.is_some()))
            .await
            .unwrap()
            .unwrap();
        fast.stop();
    }
}
