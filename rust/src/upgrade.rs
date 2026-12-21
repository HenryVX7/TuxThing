use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub const RESTART_EXIT_CODE: i32 = 75;
pub const CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    file: (u64, u64),
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let file = (
        meta.created()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as u64),
        0,
    );
    Some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        file,
    })
}

pub fn in_cargo_target(path: &Path) -> bool {
    path.ancestors()
        .any(|dir| dir.join("CACHEDIR.TAG").is_file() && dir.join(".rustc_info.json").is_file())
}

pub fn installed_executable() -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?;
    let deleted = path.to_string_lossy().ends_with(" (deleted)");
    (!deleted && !in_cargo_target(&path)).then_some(path)
}

pub struct Watch {
    path: PathBuf,
    started: Stamp,
    candidate: Option<Stamp>,
}

impl Watch {
    pub fn new(path: PathBuf) -> Option<Self> {
        let started = stamp(&path)?;
        Some(Self {
            path,
            started,
            candidate: None,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn replaced(&mut self) -> bool {
        let now = stamp(&self.path).filter(|s| *s != self.started);
        let settled = now.is_some() && now == self.candidate;
        self.candidate = now;
        settled
    }
}

pub async fn replaced(watch: Option<Watch>, interval: Duration) {
    let Some(mut watch) = watch else {
        return std::future::pending().await;
    };
    let mut timer = tokio::time::interval(interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer.tick().await;
    loop {
        timer.tick().await;
        let mut check = watch;
        let (back, done) = tokio::task::spawn_blocking(move || {
            let done = check.replaced();
            (check, done)
        })
        .await
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
        if done {
            log::info!(
                "{} was replaced on disk; exiting with {RESTART_EXIT_CODE} so the new version starts",
                back.path().display()
            );
            return;
        }
        watch = back;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tuxthing-upgrade-{name}-{}-{}",
            std::process::id(),
            crate::model::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn replace(path: &Path, text: &str) {
        let staged = path.with_extension("new");
        fs::write(&staged, text).unwrap();
        fs::rename(staged, path).unwrap();
    }

    #[test]
    fn a_replacement_counts_once_it_is_stable() {
        let dir = scratch("stable");
        let exe = dir.join("tuxthing");
        fs::write(&exe, "old").unwrap();
        let mut watch = Watch::new(exe.clone()).unwrap();
        assert!(!watch.replaced());
        replace(&exe, "new build");
        assert!(!watch.replaced());
        assert!(watch.replaced());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_or_still_changing_file_is_not_an_upgrade() {
        let dir = scratch("changing");
        let exe = dir.join("tuxthing");
        fs::write(&exe, "old").unwrap();
        let mut watch = Watch::new(exe.clone()).unwrap();
        fs::remove_file(&exe).unwrap();
        assert!(!watch.replaced());
        assert!(!watch.replaced());
        replace(&exe, "partial");
        assert!(!watch.replaced());
        replace(&exe, "partial, more");
        assert!(!watch.replaced());
        assert!(watch.replaced());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cargo_builds_are_not_watched() {
        let dir = scratch("cargo");
        let target = dir.join("target");
        fs::create_dir_all(target.join("debug")).unwrap();
        let exe = target.join("debug/tuxthing");
        assert!(!in_cargo_target(&exe));
        fs::write(
            target.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        )
        .unwrap();
        fs::write(target.join(".rustc_info.json"), "{}").unwrap();
        assert!(in_cargo_target(&exe));
        assert!(Watch::new(dir.join("missing")).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_watch_resolves_after_a_replacement() {
        let dir = scratch("async");
        let exe = dir.join("tuxthing");
        fs::write(&exe, "old").unwrap();
        let watch = Watch::new(exe.clone());
        let task = tokio::spawn(replaced(watch, Duration::from_millis(10)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!task.is_finished());
        replace(&exe, "new");
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        let disabled = tokio::spawn(replaced(None, Duration::from_millis(10)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!disabled.is_finished());
        disabled.abort();
        fs::remove_dir_all(dir).unwrap();
    }
}
