use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};

use super::{
    DEVICE_PORT,
    adb::{Adb, Listing, Reverse},
    ownership::{Ownership, Reach},
};

pub type Bound = BTreeMap<String, Option<u64>>;

const RECHECK_ELSEWHERE: Duration = Duration::from_secs(60);

struct Elsewhere {
    transport: Option<u64>,
    checked: Instant,
}

pub struct Links {
    pub bound: Bound,
    made: Bound,
    elsewhere: BTreeMap<String, Elsewhere>,
    recheck: Duration,
}

impl Default for Links {
    fn default() -> Self {
        Self {
            bound: Bound::new(),
            made: Bound::new(),
            elsewhere: BTreeMap::new(),
            recheck: RECHECK_ELSEWHERE,
        }
    }
}

impl Links {
    fn forget_mappings(&mut self) {
        self.bound.clear();
        self.made.clear();
        self.elsewhere.clear();
    }

    fn known_elsewhere(&self, serial: &str) -> bool {
        self.elsewhere
            .get(serial)
            .is_some_and(|seen| seen.checked.elapsed() < self.recheck)
    }
}

pub struct Pass {
    pub listing: Listing,
    pub attached: Vec<String>,
    pub errors: Vec<anyhow::Error>,
    pub settled: bool,
}

fn not_ours(serial: &str) -> anyhow::Error {
    anyhow!(
        "tcp:{DEVICE_PORT} on {serial} is already forwarded, and not to this service (another \
         TuxThing service, or an earlier run on another port); stop the other service, then \
         replug the device or restart the adb server to hand it over"
    )
}

pub async fn reconcile(
    adb: &Adb,
    wanted: &BTreeSet<String>,
    local: &str,
    lost: bool,
    links: &mut Links,
    ownership: &Ownership,
) -> Result<Pass> {
    if lost {
        links.forget_mappings();
    }
    let listing = adb.devices().await?;
    if listing.restarted {
        links.forget_mappings();
    }
    let current = |serial: &String, transport: &mut Option<u64>| {
        listing
            .find(serial)
            .is_some_and(|entry| entry.transport == *transport)
    };
    links.made.retain(current);
    links
        .elsewhere
        .retain(|serial, seen| wanted.contains(serial) && current(serial, &mut seen.transport));
    links
        .bound
        .retain(|serial, transport| wanted.contains(serial) && current(serial, transport));
    let mut attached = Vec::new();
    let mut errors = Vec::new();
    let mut settled = true;
    for serial in wanted {
        if links.bound.contains_key(serial) {
            continue;
        }
        let Some(entry) = listing.find(serial) else {
            continue;
        };
        let transport = entry.transport;
        if links.known_elsewhere(serial) {
            errors.push(not_ours(serial));
            continue;
        }
        let ours = match adb.reverse(serial, local).await {
            Ok(Reverse::Made) => true,
            Ok(Reverse::Taken) if links.made.get(serial) == Some(&transport) => true,
            Ok(Reverse::Taken) => match ownership.reaches_us(adb, serial).await {
                Ok(Reach::Us) => {
                    log::info!(
                        "Car Thing {serial}: tcp:{DEVICE_PORT} was already forwarded to this \
                         service by an earlier run; using that mapping"
                    );
                    true
                }
                Ok(Reach::Elsewhere(reason)) => {
                    let level = if links.elsewhere.contains_key(serial) {
                        log::Level::Debug
                    } else {
                        log::Level::Info
                    };
                    log::log!(
                        level,
                        "Car Thing {serial}: 127.0.0.1:{DEVICE_PORT} on the device does not reach \
                         this service ({reason}); checking again in {} s, on a new connection or \
                         after an adb server restart",
                        links.recheck.as_secs()
                    );
                    links.elsewhere.insert(
                        serial.clone(),
                        Elsewhere {
                            transport,
                            checked: Instant::now(),
                        },
                    );
                    errors.push(not_ours(serial));
                    false
                }
                Err(error) => {
                    settled = false;
                    errors.push(error.context(not_ours(serial)));
                    false
                }
            },
            Err(error) => {
                settled = false;
                errors.push(error);
                false
            }
        };
        if ours {
            links.elsewhere.remove(serial);
            links.made.insert(serial.clone(), transport);
            links.bound.insert(serial.clone(), transport);
            attached.push(serial.clone());
        }
    }
    Ok(Pass {
        listing,
        attached,
        errors,
        settled,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::device::{fake::Fake, ownership::PROBE_PATH};

    fn wanted(serials: &[&str]) -> BTreeSet<String> {
        serials.iter().map(|s| s.to_string()).collect()
    }

    fn reverses(fake: &Fake) -> Vec<Vec<String>> {
        fake.state()
            .calls
            .iter()
            .filter(|c| c.get(2).is_some_and(|a| a == "reverse"))
            .cloned()
            .collect()
    }

    fn probes(fake: &Fake) -> usize {
        fake.shells()
            .iter()
            .filter(|s| s.starts_with("wget "))
            .count()
    }

    struct Bench {
        fake: Arc<Fake>,
        adb: Adb,
        links: Links,
        ownership: Arc<Ownership>,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            let fake = Fake::new(name);
            fake.plug("SB1", true);
            Self {
                adb: fake.adb(),
                fake,
                links: Links::default(),
                ownership: Arc::new(Ownership::default()),
            }
        }

        fn serve(&self, local: &str) {
            let ownership = self.ownership.clone();
            self.fake.listen(local, move |path| {
                path.strip_prefix(PROBE_PATH)
                    .is_some_and(|nonce| ownership.answer(nonce))
            });
        }

        async fn pass(&mut self, want: &[&str], local: &str, lost: bool) -> Pass {
            reconcile(
                &self.adb,
                &wanted(want),
                local,
                lost,
                &mut self.links,
                &self.ownership,
            )
            .await
            .unwrap()
        }
    }

    #[tokio::test]
    async fn forwards_only_wanted_car_things_once_per_connection() {
        let mut b = Bench::new("forward");
        b.fake.plug("SB2", true);
        b.fake.plug("PHONE", false);
        let pass = b.pass(&["SB1", "PHONE"], "tcp:9876", false).await;
        assert_eq!(pass.attached, ["SB1"]);
        assert_eq!(
            reverses(&b.fake),
            [[
                "-s",
                "SB1",
                "reverse",
                "--no-rebind",
                "tcp:8780",
                "tcp:9876"
            ]]
        );
        for _ in 0..3 {
            let pass = b.pass(&["SB1", "PHONE"], "tcp:9876", false).await;
            assert!(pass.attached.is_empty());
        }
        assert_eq!(reverses(&b.fake).len(), 1);
        b.fake.unplug("SB1");
        b.pass(&["SB1", "PHONE"], "tcp:9876", false).await;
        assert!(b.links.bound.is_empty());
        b.fake.plug("SB1", true);
        let pass = b.pass(&["SB1", "PHONE"], "tcp:9876", false).await;
        assert_eq!(pass.attached, ["SB1"]);
        assert_eq!(reverses(&b.fake).len(), 2);
        assert_eq!(probes(&b.fake), 0);
    }

    #[tokio::test]
    async fn rebinds_after_a_server_restart_or_lost_tracker() {
        let mut b = Bench::new("restart");
        b.pass(&["SB1"], "tcp:1", false).await;
        b.fake.state().restarted = true;
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert_eq!(pass.attached, ["SB1"]);
        b.fake.state().restarted = false;
        b.fake.state().mappings.clear();
        let pass = b.pass(&["SB1"], "tcp:1", true).await;
        assert_eq!(pass.attached, ["SB1"]);
        assert_eq!(reverses(&b.fake).len(), 3);
        assert_eq!(probes(&b.fake), 0);
    }

    #[tokio::test]
    async fn a_lost_tracker_with_the_mapping_still_in_place_proves_it_is_ours() {
        let mut b = Bench::new("lost-kept");
        b.serve("tcp:1");
        b.pass(&["SB1"], "tcp:1", false).await;
        let pass = b.pass(&["SB1"], "tcp:1", true).await;
        assert_eq!(pass.attached, ["SB1"]);
        assert!(pass.errors.is_empty());
        assert_eq!(probes(&b.fake), 1);
    }

    #[tokio::test]
    async fn a_mapping_left_by_an_earlier_run_of_this_service_is_taken_over() {
        let mut b = Bench::new("leftover");
        b.fake.map("SB1", "tcp:9876");
        b.serve("tcp:9876");
        let pass = b.pass(&["SB1"], "tcp:9876", false).await;
        assert_eq!(pass.attached, ["SB1"]);
        assert!(pass.errors.is_empty(), "{:?}", pass.errors);
        assert_eq!(b.links.bound.keys().collect::<Vec<_>>(), ["SB1"]);
        assert_eq!(probes(&b.fake), 1);
        assert!(!b.ownership.answer("stale"));
        let pass = b.pass(&["SB1"], "tcp:9876", false).await;
        assert!(pass.attached.is_empty() && pass.errors.is_empty());
        assert_eq!(reverses(&b.fake).len(), 1, "nothing to redo while bound");
    }

    #[tokio::test]
    async fn a_mapping_owned_by_someone_else_is_left_alone_and_reported() {
        for (name, other) in [("other-nothing", None), ("other-python", Some("tcp:8780"))] {
            let mut b = Bench::new(name);
            b.serve("tcp:9876");
            let other_local = other.unwrap_or("tcp:8781");
            b.fake.map("SB1", other_local);
            if other.is_some() {
                b.fake.listen(other_local, |_| false);
            }
            for _ in 0..3 {
                let pass = b.pass(&["SB1"], "tcp:9876", false).await;
                assert!(pass.attached.is_empty(), "{name}");
                let message = format!("{:#}", pass.errors[0]);
                assert!(message.contains("not to this service"), "{message}");
                assert!(message.contains("replug"), "{message}");
                assert!(b.links.bound.is_empty());
            }
            assert_eq!(
                probes(&b.fake),
                1,
                "{name}: remembered, not probed every poll"
            );
            assert_eq!(reverses(&b.fake).len(), 1, "{name}");
            b.links.recheck = Duration::ZERO;
            b.pass(&["SB1"], "tcp:9876", false).await;
            assert_eq!(probes(&b.fake), 2, "{name}: checked again after a while");
            assert_eq!(
                b.fake.state().mappings["SB1"].1,
                other_local,
                "never replaced"
            );
        }
    }

    #[tokio::test]
    async fn a_mapping_elsewhere_is_checked_again_on_a_new_connection_or_server() {
        let mut b = Bench::new("elsewhere-again");
        b.serve("tcp:9876");
        b.fake.map("SB1", "tcp:8781");
        b.pass(&["SB1"], "tcp:9876", false).await;
        b.pass(&["SB1"], "tcp:9876", false).await;
        assert_eq!(probes(&b.fake), 1);
        b.pass(&["SB1"], "tcp:9876", true).await;
        assert_eq!(probes(&b.fake), 2, "a lost adb server forgets the verdict");
        b.fake.plug("SB1", true);
        b.fake.map("SB1", "tcp:8781");
        b.pass(&["SB1"], "tcp:9876", false).await;
        assert_eq!(probes(&b.fake), 3, "a new transport forgets the verdict");
        b.fake.state().restarted = true;
        let pass = b.pass(&["SB1"], "tcp:9876", false).await;
        assert_eq!(
            pass.attached,
            ["SB1"],
            "a restarted server dropped the mapping"
        );
        assert_eq!(probes(&b.fake), 3);
    }

    #[tokio::test]
    async fn forgetting_and_enrolling_again_reuses_this_runs_own_mapping() {
        let mut b = Bench::new("forget-again");
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert_eq!(pass.attached, ["SB1"]);
        b.pass(&[], "tcp:1", false).await;
        assert!(b.links.bound.is_empty());
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert_eq!(pass.attached, ["SB1"]);
        assert!(pass.errors.is_empty());
        assert_eq!(reverses(&b.fake).len(), 2);
        assert_eq!(probes(&b.fake), 0, "no probe needed for our own mapping");
        b.pass(&[], "tcp:1", false).await;
        b.fake.plug("SB1", true);
        b.fake.map("SB1", "tcp:2");
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert!(pass.attached.is_empty(), "a new connection is not ours");
    }

    #[tokio::test]
    async fn conflicts_are_reported_and_retried() {
        let mut b = Bench::new("conflict");
        b.fake.state().reverse_error = Some("error: cannot rebind existing socket".into());
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert!(format!("{:#}", pass.errors[0]).contains("replug"));
        assert!(b.links.bound.is_empty());
        b.fake.state().reverse_error = None;
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert!(pass.attached.is_empty(), "remembered until the recheck");
        b.links.recheck = Duration::ZERO;
        let pass = b.pass(&["SB1"], "tcp:1", false).await;
        assert_eq!(pass.attached, ["SB1"]);
    }

    #[tokio::test]
    async fn forgetting_a_serial_stops_tracking_it() {
        let mut b = Bench::new("forget");
        b.pass(&["SB1"], "tcp:1", false).await;
        b.pass(&[], "tcp:1", false).await;
        assert!(b.links.bound.is_empty());
    }
}
