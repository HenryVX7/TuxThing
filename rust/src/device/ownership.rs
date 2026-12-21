use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::Result;
use tokio::time::timeout;

use super::{DEVICE_PORT, adb::Adb, key::Secret};

pub const PROBE_PATH: &str = "/ownership-probe/";
const FETCH_TIMEOUT_S: u64 = 3;
const SHELL_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_LIMIT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Ownership {
    pending: Mutex<BTreeMap<String, bool>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Us,
    Elsewhere(String),
}

struct Ticket<'a> {
    ownership: &'a Ownership,
    nonce: String,
}

impl Ticket<'_> {
    fn arrived(&self) -> bool {
        self.ownership
            .pending()
            .get(&self.nonce)
            .copied()
            .unwrap_or(false)
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.ownership.pending().remove(&self.nonce);
    }
}

pub fn fetch_command(nonce: &str) -> String {
    format!(
        "wget -q -T {FETCH_TIMEOUT_S} -O - http://127.0.0.1:{DEVICE_PORT}{PROBE_PATH}{nonce} \
         >/dev/null"
    )
}

impl Ownership {
    fn pending(&self) -> MutexGuard<'_, BTreeMap<String, bool>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn answer(&self, nonce: &str) -> bool {
        match self.pending().get_mut(nonce) {
            Some(arrived @ false) => {
                *arrived = true;
                true
            }
            _ => false,
        }
    }

    fn ticket(&self) -> Result<Ticket<'_>> {
        let nonce = Secret::generate()?.hex();
        self.pending().insert(nonce.clone(), false);
        Ok(Ticket {
            ownership: self,
            nonce,
        })
    }

    pub async fn reaches_us(&self, adb: &Adb, serial: &str) -> Result<Reach> {
        let ticket = self.ticket()?;
        let fetched = timeout(
            PROBE_LIMIT,
            adb.shell(serial, &fetch_command(&ticket.nonce), SHELL_TIMEOUT),
        )
        .await;
        if ticket.arrived() {
            return Ok(Reach::Us);
        }
        Ok(Reach::Elsewhere(match fetched {
            Ok(Ok(_)) => "it answered, but not as this service".to_owned(),
            Ok(Err(error)) => format!("{error:#}"),
            Err(_) => "timed out".to_owned(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nonce_is_answered_once_and_only_while_pending() {
        let ownership = Ownership::default();
        assert!(!ownership.answer("unknown"));
        let ticket = ownership.ticket().unwrap();
        let nonce = ticket.nonce.clone();
        assert_eq!(nonce.len(), 64);
        assert!(!ticket.arrived());
        assert!(ownership.answer(&nonce));
        assert!(ticket.arrived());
        assert!(!ownership.answer(&nonce), "a nonce is answered once");
        drop(ticket);
        assert!(
            !ownership.answer(&nonce),
            "a finished probe forgets its nonce"
        );
        assert!(ownership.pending().is_empty());
    }

    #[test]
    fn the_device_fetches_through_its_own_forwarded_port() {
        let command = fetch_command("abc");
        assert!(
            command.starts_with("wget -q -T 3 -O - http://127.0.0.1:8780/ownership-probe/abc"),
            "{command}"
        );
    }
}
