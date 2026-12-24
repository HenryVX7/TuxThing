use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Start,
    Firmware,
    Flash,
    Plug,
    Install,
    Done,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Prior {
    Found,
    Asked,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    step: Step,
    flashing: bool,
    serial: Option<String>,
    refused: Option<String>,
    known: Option<Vec<String>>,
    used: Vec<String>,
    prior: Option<Prior>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Kept {
    flow: Option<Flow>,
    dismissed: bool,
}

#[derive(Default)]
struct State {
    flow: Option<Flow>,
    dismissed: bool,
}

#[derive(Default)]
pub struct Setup(Mutex<State>);

impl Setup {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn read(&self, dismissed_before: bool) -> Kept {
        let state = self.state();
        Kept {
            flow: state.flow.clone(),
            dismissed: state.dismissed || dismissed_before,
        }
    }

    pub fn keep(&self, flow: Flow) {
        self.state().flow = Some(flow);
    }

    pub fn on_screen(&self) -> bool {
        let state = self.state();
        state
            .flow
            .as_ref()
            .is_some_and(|flow| flow.step != Step::Done)
    }

    pub fn skip(&self) {
        self.state().dismissed = true;
    }

    pub fn leave(&self) {
        *self.state() = State {
            flow: None,
            dismissed: true,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn flow(step: &str) -> Flow {
        serde_json::from_value(json!({
            "step": step, "flashing": true, "serial": "SB1", "refused": null,
            "known": ["SB2"], "used": ["SB2"], "prior": "asked",
        }))
        .unwrap()
    }

    #[test]
    fn a_window_that_opens_again_gets_the_step_it_was_closed_on() {
        let setup = Setup::default();
        assert_eq!(setup.read(false).flow, None);
        for step in ["start", "firmware", "flash", "plug", "install", "done"] {
            setup.keep(flow(step));
            for _ in 0..2 {
                let kept = serde_json::to_value(setup.read(false)).unwrap();
                assert_eq!(kept["flow"]["step"], step);
                assert_eq!(kept["flow"]["serial"], "SB1");
                assert_eq!(kept["flow"]["known"], json!(["SB2"]));
                assert_eq!(kept["flow"]["prior"], "asked");
                assert_eq!(kept["dismissed"], false);
            }
        }
    }

    #[test]
    fn leaving_forgets_the_step_and_is_remembered() {
        let setup = Setup::default();
        setup.keep(flow("flash"));
        setup.leave();
        let left = Kept {
            flow: None,
            dismissed: true,
        };
        assert_eq!(setup.read(false), left);
        assert!(Setup::default().read(true).dismissed);
    }

    #[test]
    fn someone_with_a_car_thing_is_never_asked_and_keeps_an_open_setup() {
        let setup = Setup::default();
        setup.keep(flow("plug"));
        setup.skip();
        let kept = setup.read(false);
        assert!(kept.dismissed);
        assert_eq!(kept.flow, Some(flow("plug")));
    }

    #[test]
    fn the_setup_is_on_screen_until_it_is_left() {
        let setup = Setup::default();
        assert!(!setup.on_screen());
        setup.keep(flow("flash"));
        assert!(setup.on_screen());
        setup.keep(flow("done"));
        assert!(!setup.on_screen());
        setup.keep(flow("plug"));
        setup.leave();
        assert!(!setup.on_screen());
    }

    #[test]
    fn only_known_steps_are_kept() {
        let other = json!({"step": "shell", "flashing": false, "serial": null, "refused": null, "used": []});
        assert!(serde_json::from_value::<Flow>(other).is_err());
    }
}
