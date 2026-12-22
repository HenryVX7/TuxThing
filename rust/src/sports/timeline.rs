const SLACK: i64 = 1000;

pub type Uptime = Box<dyn Fn() -> u64 + Send + Sync>;

struct Anchor {
    wall: u64,
    uptime: u64,
    elapsed: u64,
}

#[derive(Default)]
pub struct Timeline {
    anchor: Option<Anchor>,
    wall: u64,
    elapsed: u64,
}

impl Timeline {
    pub fn wall(&self) -> u64 {
        self.wall
    }

    pub fn elapsed(&self) -> u64 {
        self.elapsed
    }

    pub fn advance(&mut self, wall: u64, uptime: u64) -> u64 {
        let elapsed = self.elapsed;
        let anchor = self.anchor.get_or_insert(Anchor {
            wall,
            uptime,
            elapsed,
        });
        let by_wall = wall as i64 - anchor.wall as i64;
        let by_uptime = uptime as i64 - anchor.uptime as i64;
        let set_back = by_uptime - by_wall;
        let passed = if set_back > SLACK { by_uptime } else { by_wall };
        self.wall = wall;
        self.elapsed = anchor.elapsed.saturating_add_signed(passed);
        if set_back.abs() > SLACK {
            *anchor = Anchor {
                wall,
                uptime,
                elapsed: self.elapsed,
            };
        }
        if set_back > SLACK { set_back as u64 } else { 0 }
    }
}

#[cfg(target_os = "linux")]
pub fn uptime() -> Uptime {
    Box::new(|| {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) };
        time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000
    })
}

#[cfg(not(target_os = "linux"))]
pub fn uptime() -> Uptime {
    let started = std::time::Instant::now();
    Box::new(move || started.elapsed().as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_longer_of_the_two_clocks() {
        let mut time = Timeline::default();
        let mut step = |wall, uptime| (time.advance(wall, uptime), time.elapsed());
        assert_eq!(step(100_000, 0), (0, 0));
        assert_eq!(step(110_000, 10_400), (0, 10_000));
        assert_eq!(step(500_000, 20_000), (0, 400_000));
        assert_eq!(step(120_000, 30_000), (390_000, 410_000));
        assert_eq!(step(125_000, 95_000), (60_000, 475_000));
        assert_eq!(step(124_500, 95_000), (0, 474_500));
    }

    #[test]
    fn small_differences_never_add_up_beyond_a_second() {
        let mut time = Timeline::default();
        for tick in 0..10_000 {
            time.advance(100_000 + tick * 900, tick * 1000);
            assert!(time.elapsed() + 1000 >= tick * 1000);
        }
    }

    #[test]
    fn the_uptime_clock_moves() {
        let uptime = uptime();
        let before = uptime();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!((before + 19..before + 5000).contains(&uptime()));
    }
}
