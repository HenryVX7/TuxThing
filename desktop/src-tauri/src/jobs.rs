use crate::Failure;
use serde::Serialize;
use serde_json::Value;
use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const RESULT_KEEP: Duration = Duration::from_secs(600);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reply {
    ok: bool,
    value: Option<Value>,
    message: Option<String>,
    unsupported: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Job {
    action: &'static str,
    serial: String,
    started: u64,
    reply: Option<Reply>,
    #[serde(skip)]
    finished: Option<Instant>,
    #[serde(skip)]
    id: u64,
}

#[derive(Default)]
struct Latest {
    job: Option<Job>,
    id: u64,
}

#[derive(Default)]
pub struct Jobs(Mutex<Latest>);

fn action(op: &str) -> Option<&'static str> {
    match op {
        "device.install" => Some("install"),
        "device.uninstall" => Some("uninstall"),
        _ => None,
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

impl Jobs {
    fn latest(&self) -> MutexGuard<'_, Latest> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn begin(&self, op: &str, args: &Value) -> Option<u64> {
        let action = action(op)?;
        let serial = args.get("serial")?.as_str()?.to_owned();
        let mut latest = self.latest();
        latest.id += 1;
        let id = latest.id;
        latest.job = Some(Job {
            action,
            serial,
            started: unix_ms(),
            reply: None,
            finished: None,
            id,
        });
        Some(id)
    }

    pub fn finish(&self, id: u64, result: &Result<Value, Failure>, now: Instant) {
        let mut latest = self.latest();
        let Some(job) = latest.job.as_mut().filter(|job| job.id == id) else {
            return;
        };
        job.finished = Some(now);
        job.reply = Some(match result {
            Ok(value) => Reply {
                ok: true,
                value: Some(value.clone()),
                message: None,
                unsupported: false,
            },
            Err(failure) => Reply {
                ok: false,
                value: None,
                message: Some(failure.message.clone()),
                unsupported: failure.unsupported,
            },
        });
    }

    pub fn collect_setup(&self, serial: &str, now: Instant) -> Option<Job> {
        let ours = self
            .latest()
            .job
            .as_ref()
            .is_some_and(|job| job.action == "install" && job.serial == serial);
        if ours {
            self.collect(now)
        } else {
            None
        }
    }

    pub fn collect(&self, now: Instant) -> Option<Job> {
        let mut latest = self.latest();
        let job = latest.job.take()?;
        match job.finished {
            None => {
                latest.job = Some(job.clone());
                Some(job)
            }
            Some(at) => (now.duration_since(at) < RESULT_KEEP).then_some(job),
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn unread(&self, now: Instant) -> bool {
        self.latest().job.as_ref().is_some_and(|job| {
            job.finished
                .is_none_or(|at| now.duration_since(at) < RESULT_KEEP)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn failed(message: &str) -> Result<Value, Failure> {
        Err(crate::failure(None, message.into()))
    }

    #[test]
    fn a_result_waits_for_a_window_that_was_closed_and_is_handed_over_once() {
        let jobs = Jobs::default();
        let now = Instant::now();
        assert!(jobs.collect(now).is_none());
        let id = jobs
            .begin("device.install", &json!({"serial": "SB1"}))
            .unwrap();
        for _ in 0..2 {
            let running = jobs.collect(now).unwrap();
            assert_eq!((running.action, running.reply), ("install", None));
        }
        jobs.finish(id, &failed("No space left"), now);
        let done = jobs.collect(now).unwrap();
        assert_eq!(done.serial, "SB1");
        assert_eq!(
            done.reply.unwrap().message.as_deref(),
            Some("No space left")
        );
        assert!(jobs.collect(now).is_none());
    }

    #[test]
    fn an_old_result_is_dropped_and_a_later_job_keeps_its_own() {
        let jobs = Jobs::default();
        let now = Instant::now();
        let serial = json!({"serial": "SB1"});
        let first = jobs.begin("device.install", &serial).unwrap();
        let second = jobs.begin("device.uninstall", &serial).unwrap();
        jobs.finish(first, &failed("late"), now);
        assert!(jobs.collect(now).unwrap().reply.is_none());
        jobs.finish(second, &Ok(json!({"warnings": []})), now);
        assert!(jobs.unread(now));
        assert!(!jobs.unread(now + RESULT_KEEP));
        assert!(jobs.collect(now + RESULT_KEEP).is_none());
    }

    #[test]
    fn a_setup_takes_only_the_install_of_its_own_car_thing() {
        let jobs = Jobs::default();
        let now = Instant::now();
        let id = jobs
            .begin("device.uninstall", &json!({"serial": "SB1"}))
            .unwrap();
        jobs.finish(id, &Ok(json!({"warnings": []})), now);
        assert!(jobs.collect_setup("SB1", now).is_none());
        assert_eq!(jobs.collect(now).unwrap().action, "uninstall");
        jobs.begin("device.install", &json!({"serial": "SB2"}));
        assert!(jobs.collect_setup("SB1", now).is_none());
        assert_eq!(jobs.collect_setup("SB2", now).unwrap().serial, "SB2");
    }

    #[test]
    fn only_installs_and_uninstalls_are_jobs() {
        let jobs = Jobs::default();
        for op in ["device.forget", "device.reboot", "config.set"] {
            assert!(jobs.begin(op, &json!({"serial": "SB1"})).is_none(), "{op}");
        }
        assert!(jobs.begin("device.install", &Value::Null).is_none());
        assert!(!jobs.unread(Instant::now()));
    }
}
