use crate::Failure;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::HashMap, future::Future};
use tokio::sync::Mutex;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Turn {
    page: String,
    number: u64,
}

type Key = (String, String);
type Newest = HashMap<Key, Turn>;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Failed {
    turn: Turn,
    message: String,
    #[serde(skip)]
    keys: Vec<Key>,
}

#[derive(Default)]
struct Known {
    newest: Newest,
    failed: Vec<Failed>,
}

#[derive(Default)]
pub struct Saves(Mutex<Known>);

impl Saves {
    pub async fn run<F>(
        &self,
        turn: Option<Turn>,
        patch: Value,
        send: impl FnOnce(Value) -> F,
    ) -> Result<Value, Failure>
    where
        F: Future<Output = Result<Value, Failure>>,
    {
        let mut known = self.0.lock().await;
        let Some(turn) = turn else {
            return send(patch).await;
        };
        let patch = without_replaced(&known.newest, &turn, patch);
        let reply = send(patch.clone()).await;
        let keys = keys(&patch);
        let problem = problem(&reply);
        let landed = keys.iter().filter(|(section, key)| match &reply {
            Ok(reply) => problem.is_none() || reply["config"][section][key] == patch[section][key],
            Err(failure) => failure.unsure,
        });
        known
            .newest
            .extend(landed.map(|key| (key.clone(), turn.clone())));
        match problem {
            Some(message) => known.failed.push(Failed {
                turn,
                message,
                keys,
            }),
            None => known
                .failed
                .retain(|failed| !failed.keys.iter().all(|key| keys.contains(key))),
        }
        reply
    }

    pub async fn finished(&self) {
        drop(self.0.lock().await);
    }

    pub async fn last_failed(&self) -> Option<Failed> {
        self.0.lock().await.failed.last().cloned()
    }

    pub async fn shown(&self, turn: &Turn) {
        let failed = &mut self.0.lock().await.failed;
        if let Some(at) = failed.iter().position(|failed| failed.turn == *turn) {
            failed.drain(..=at);
        }
    }
}

fn problem(reply: &Result<Value, Failure>) -> Option<String> {
    match reply {
        Ok(reply) => {
            let warnings = reply["warnings"].as_array()?;
            let warnings: Vec<_> = warnings.iter().filter_map(Value::as_str).collect();
            (!warnings.is_empty()).then(|| warnings.join(" "))
        }
        Err(failure) => Some(failure.message.clone()),
    }
}

fn keys(patch: &Value) -> Vec<Key> {
    let sections = patch.as_object().into_iter().flatten();
    sections
        .flat_map(|(section, fields)| {
            let fields = fields.as_object().into_iter().flatten();
            fields.map(move |(key, _)| (section.clone(), key.clone()))
        })
        .collect()
}

fn without_replaced(newest: &Newest, turn: &Turn, mut patch: Value) -> Value {
    let replaced = |section: &str, key: &str| {
        newest
            .get(&(section.to_owned(), key.to_owned()))
            .is_some_and(|known| known.page == turn.page && known.number > turn.number)
    };
    for (section, fields) in patch.as_object_mut().into_iter().flat_map(Map::iter_mut) {
        if let Some(fields) = fields.as_object_mut() {
            fields.retain(|key, _| !replaced(section, key));
        }
    }
    patch
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{sync::Arc, time::Duration};
    use tokio::sync::{mpsc, oneshot};

    fn turn(page: &str, number: u64) -> Option<Turn> {
        Some(Turn {
            page: page.into(),
            number,
        })
    }

    async fn sent(saves: &Saves, turn: Option<Turn>, patch: Value) -> Value {
        saves
            .run(turn, patch, |patch| async { Ok(patch) })
            .await
            .ok()
            .unwrap()
    }

    #[tokio::test]
    async fn saves_run_in_order_without_their_page_and_a_read_waits_for_them() {
        let saves = Arc::new(Saves::default());
        let (log, mut seen) = mpsc::unbounded_channel();
        let (release, held) = oneshot::channel::<()>();
        let mut held = Some(held);
        for number in 1..=3 {
            let (saves, log, held) = (saves.clone(), log.clone(), held.take());
            tokio::spawn(async move {
                saves
                    .run(turn("a", number), json!({}), |_| async {
                        if let Some(held) = held {
                            held.await.unwrap();
                        }
                        log.send(number).unwrap();
                        Ok(Value::Null)
                    })
                    .await
            });
            tokio::task::yield_now().await;
        }
        let read = tokio::time::timeout(Duration::from_millis(20), saves.finished()).await;
        assert!(read.is_err());
        assert!(seen.try_recv().is_err());
        release.send(()).unwrap();
        saves.finished().await;
        assert_eq!(
            [seen.try_recv(), seen.try_recv(), seen.try_recv()],
            [Ok(1), Ok(2), Ok(3)]
        );
    }

    #[tokio::test]
    async fn an_overtaken_save_does_not_bring_back_an_older_value() {
        let saves = Saves::default();
        let newer = json!({"sports": {"teams": "nfl/kc"}});
        assert_eq!(sent(&saves, turn("a", 2), newer.clone()).await, newer);
        let older = json!({"sports": {"teams": "nfl/buf"}, "knob": {"volume_step": 7}});
        assert_eq!(
            sent(&saves, turn("a", 1), older.clone()).await,
            json!({"sports": {}, "knob": {"volume_step": 7}})
        );
        assert_eq!(sent(&saves, turn("b", 1), older.clone()).await, older);
        assert_eq!(sent(&saves, None, newer.clone()).await, newer);
    }

    async fn answered(saves: &Saves, number: u64, value: u64, reply: Result<Value, Failure>) {
        let patch = json!({"knob": {"volume_step": value}});
        let _ = saves
            .run(turn("a", number), patch, |_| async { reply })
            .await;
    }

    #[tokio::test]
    async fn a_refused_save_does_not_replace_an_older_one() {
        let older = json!({"knob": {"volume_step": 7}});
        for refusal in [
            Err(crate::failure(None, "cannot save config.toml".into())),
            Ok(json!({"warnings": ["not a number"], "config": {"knob": {"volume_step": 5}}})),
        ] {
            let saves = Saves::default();
            answered(&saves, 2, 9, refusal).await;
            assert_eq!(sent(&saves, turn("a", 1), older.clone()).await, older);
        }
    }

    #[tokio::test]
    async fn a_save_that_may_have_landed_is_not_undone_by_an_older_one() {
        let timeout = Failure {
            unsure: true,
            ..crate::failure(None, "No reply from the service in 3 s.".into())
        };
        for reply in [
            Err(timeout),
            Ok(json!({"warnings": [], "config": {"knob": {"volume_step": 8}}})),
            Ok(json!({"warnings": ["another key"], "config": {"knob": {"volume_step": 9}}})),
        ] {
            let saves = Saves::default();
            answered(&saves, 2, 9, reply).await;
            let older = json!({"knob": {"volume_step": 7}});
            assert_eq!(sent(&saves, turn("a", 1), older).await, json!({"knob": {}}));
        }
    }

    #[tokio::test]
    async fn a_failed_save_is_remembered_until_it_was_shown() {
        let saves = Saves::default();
        let failed = |message: &str| Err(crate::failure(None, message.into()));
        answered(&saves, 1, 7, failed("first")).await;
        let rejected = json!({"warnings": ["second"], "config": {}});
        answered(&saves, 2, 8, Ok(rejected)).await;
        let last = saves.last_failed().await.unwrap();
        assert_eq!(last.message, "second");
        assert_eq!(saves.last_failed().await, Some(last.clone()));
        answered(&saves, 3, 9, failed("third")).await;
        saves.shown(&last.turn).await;
        assert_eq!(saves.last_failed().await.unwrap().message, "third");
        sent(&saves, turn("a", 4), json!({"seek": {"step_s": 5}})).await;
        assert!(saves.last_failed().await.is_some());
        sent(&saves, turn("a", 5), json!({"knob": {"volume_step": 5}})).await;
        assert_eq!(saves.last_failed().await, None);
    }
}
