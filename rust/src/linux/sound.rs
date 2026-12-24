use super::{Session, TIMEOUT, bus_call, streams};
use crate::model::{
    AudioAction, AudioPrefs, Input, Mic, Misses, Output, Player, Reading, reads_mic,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    ffi::{c_int, c_ulong},
    io::{self, BufRead, BufReader, Read},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Instant,
};
use wait_timeout::ChildExt;

const WP_SINK: &str = "@DEFAULT_AUDIO_SINK@";
const PA_SINK: &str = "@DEFAULT_SINK@";
const PR_SET_PDEATHSIG: c_int = 1;
const SIGKILL: c_ulong = 9;

unsafe extern "C" {
    fn prctl(option: c_int, ...) -> c_int;
}

fn die_with_parent() -> io::Result<()> {
    match unsafe { prctl(PR_SET_PDEATHSIG, SIGKILL) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn start(program: &str, args: &[&str]) -> Result<Child> {
    let mut command = Command::new(program);
    unsafe { command.pre_exec(die_with_parent) };
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {program}"))
}

fn concerns_audio(event: &str) -> bool {
    event
        .split_once(" on ")
        .and_then(|(_, object)| object.split_whitespace().next())
        .is_some_and(|kind| matches!(kind, "sink" | "sink-input" | "source" | "server"))
}

pub fn follow_audio(started: impl FnOnce(), changed: impl Fn()) -> Result<()> {
    let mut child = start("pactl", &["subscribe"])?;
    if let Some(stdout) = child.stdout.take() {
        started();
        for line in BufReader::new(stdout).split(b'\n') {
            let Ok(line) = line else { break };
            if concerns_audio(&String::from_utf8_lossy(&line)) {
                changed();
            }
        }
    }
    let _ = child.kill();
    let status = child.wait()?;
    bail!("pactl subscribe ended: {status}")
}

fn run(program: &str, args: &[&str]) -> Result<String> {
    let started = Instant::now();
    let mut child = start(program, args)?;
    let stdout = child.stdout.take().context("missing audio command pipe")?;
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new().spawn(move || {
        let mut out = String::new();
        let result = stdout.take(8 * 1024 * 1024).read_to_string(&mut out);
        let _ = tx.send(result.map(|_| out));
    });
    let status = reader.and_then(|_| child.wait_timeout(TIMEOUT));
    let status = match status {
        Ok(Some(status)) => status,
        other => {
            let _ = child.kill();
            let _ = child.wait();
            other?;
            bail!("{program} timed out")
        }
    };
    ensure!(status.success(), "{program} {}: {status}", args.join(" "));
    Ok(rx.recv_timeout(TIMEOUT.saturating_sub(started.elapsed()))??)
}

fn list(kind: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_str(&run(
        "pactl",
        &["-f", "json", "list", kind],
    )?)?)
}

fn wp_volume(output: &str) -> Option<(u8, bool)> {
    let value = output
        .split_once("Volume:")?
        .1
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()?;
    value.is_finite().then(|| {
        (
            (value * 100.0).round().clamp(0.0, 100.0) as u8,
            output.contains("[MUTED]"),
        )
    })
}

fn pa_volume(output: &str) -> Option<u8> {
    let percent = output
        .split_once('/')?
        .1
        .split_once('%')?
        .0
        .trim()
        .parse::<u32>()
        .ok()?;
    Some(percent.min(100) as u8)
}

fn pa_mute(output: &str) -> Result<bool> {
    match output.trim() {
        "Mute: yes" => Ok(true),
        "Mute: no" => Ok(false),
        _ => bail!("unknown pactl mute state"),
    }
}

fn mic_label(source: &Value) -> Option<&str> {
    let name = source["name"].as_str()?;
    let props = &source["properties"];
    if name.is_empty()
        || name.ends_with(".monitor")
        || props["device.class"] == "monitor"
        || !source["monitor_of_sink"].is_null()
            && !matches!(source["monitor_of_sink"].as_str(), Some("" | "n/a"))
    {
        return None;
    }
    [
        &props["node.nick"],
        &source["description"],
        &props["device.description"],
        &source["name"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .map(str::trim)
    .find(|s| !s.is_empty())
}

fn mic_names(source: &Value) -> impl Iterator<Item = &str> {
    let props = &source["properties"];
    [
        &source["description"],
        &props["node.nick"],
        &props["device.description"],
        &props["device.product.name"],
        &props["node.description"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
}

fn chosen_source<'a>(sources: &'a [Value], prefs: &AudioPrefs) -> Result<Option<&'a Value>> {
    if prefs.mic_match.trim().is_empty() {
        let default = run("pactl", &["get-default-source"])?;
        let name = default.trim();
        return Ok(sources.iter().find(|s| s["name"] == name));
    }
    Ok(sources
        .iter()
        .find(|s| mic_label(s).is_some() && prefs.mic_matches(mic_names(s))))
}

fn microphone(prefs: &AudioPrefs, toggle: bool) -> Result<Mic> {
    let sources = list("sources")?;
    let Some((source, label)) =
        chosen_source(&sources, prefs)?.and_then(|source| Some((source, mic_label(source)?)))
    else {
        return Ok(Mic::missing(prefs));
    };
    let name = source["name"].as_str().unwrap_or_default();
    let muted = if toggle {
        run("pactl", &["set-source-mute", name, "toggle"])?;
        pa_mute(&run("pactl", &["get-source-mute", name])?)?
    } else {
        source["mute"]
            .as_bool()
            .context("missing microphone mute state")?
    };
    Ok(Mic::found(label.to_owned(), muted))
}

fn input(source: &Value, default: &str) -> Option<Input> {
    let label = mic_label(source)?;
    let name = source["name"].as_str()?;
    let description = source["description"]
        .as_str()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or(label);
    Some(Input {
        name: name.to_owned(),
        description: description.to_owned(),
        is_default: name == default,
        muted: source["mute"].as_bool().unwrap_or(false),
    })
}

enum Target {
    WirePlumber,
    Pulse,
    Streams(Vec<u64>),
}

impl Target {
    fn set(&self, value: &str, mute: bool) -> Result<()> {
        match self {
            Self::WirePlumber => {
                let cmd = if mute { "set-mute" } else { "set-volume" };
                run("wpctl", &[cmd, WP_SINK, value])?;
            }
            Self::Pulse => {
                let cmd = if mute {
                    "set-sink-mute"
                } else {
                    "set-sink-volume"
                };
                run("pactl", &[cmd, PA_SINK, value])?;
            }
            Self::Streams(indices) => {
                let cmd = if mute {
                    "set-sink-input-mute"
                } else {
                    "set-sink-input-volume"
                };
                for index in indices {
                    run("pactl", &[cmd, &index.to_string(), value])?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Sound {
    session: Session,
    stream_misses: Misses,
}

impl Sound {
    fn streams(&mut self, refresh: bool) -> Result<Option<Vec<Value>>> {
        match list("sink-inputs") {
            Ok(inputs) => {
                self.stream_misses.clear();
                Ok(Some(inputs))
            }
            Err(_) if refresh && !self.stream_misses.tolerate() => Ok(None),
            Err(_) if !refresh && self.stream_misses.exhausted() => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn output(&mut self, player: Option<&Player>, refresh: bool) -> Result<(Target, Output)> {
        if let Some(player) = player {
            let pid = self
                .session
                .with(|bus| bus_call(bus, "GetConnectionUnixProcessID", &(player.id.as_str(),)))
                .ok();
            if let Some(inputs) = self.streams(refresh)?
                && let Some(streams) = streams::resolve(player, pid, &inputs)
            {
                return Ok((
                    Target::Streams(streams.indices),
                    Output {
                        level: streams.level,
                        muted: streams.muted,
                        player_id: Some(player.id.clone()),
                    },
                ));
            }
        }
        if let Ok(output) = run("wpctl", &["get-volume", WP_SINK])
            && let Some((level, muted)) = wp_volume(&output)
        {
            return Ok((
                Target::WirePlumber,
                Output {
                    level,
                    muted,
                    player_id: None,
                },
            ));
        }
        let level = pa_volume(&run("pactl", &["get-sink-volume", PA_SINK])?)
            .context("missing system volume")?;
        let muted = pa_mute(&run("pactl", &["get-sink-mute", PA_SINK])?)?;
        Ok((
            Target::Pulse,
            Output {
                level,
                muted,
                player_id: None,
            },
        ))
    }

    pub fn audio(
        &mut self,
        player: Option<&Player>,
        action: Option<AudioAction>,
        prefs: &AudioPrefs,
    ) -> Reading {
        let toggle = action == Some(AudioAction::ToggleMic);
        Reading {
            mic: reads_mic(action).then(|| match microphone(prefs, toggle) {
                Err(_) if toggle => microphone(prefs, false),
                read => read,
            }),
            output: self.adjusted(prefs.knob_player(player), action),
        }
    }

    fn adjusted(&mut self, player: Option<&Player>, action: Option<AudioAction>) -> Result<Output> {
        let refresh = action.is_none();
        let (target, mut output) = self.output(player, refresh)?;
        match action {
            Some(AudioAction::Step(delta)) if delta != 0 => {
                let level = i32::from(output.level).saturating_add(delta).clamp(0, 100);
                if delta > 0 && output.muted {
                    target.set("0", true)?;
                }
                target.set(&format!("{level}%"), false)?;
                output = self.output(player, refresh)?.1;
            }
            Some(AudioAction::ToggleMute) => {
                target.set(if output.muted { "0" } else { "1" }, true)?;
                output = self.output(player, refresh)?.1;
            }
            _ => {}
        }
        Ok(output)
    }

    pub fn inputs(&mut self) -> Result<Vec<Input>> {
        let sources = list("sources")?;
        let default = run("pactl", &["get-default-source"]).unwrap_or_default();
        Ok(sources
            .iter()
            .filter_map(|source| input(source, default.trim()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_cli_levels_and_mute() {
        assert_eq!(wp_volume("Volume: 0.47 [MUTED]\n"), Some((47, true)));
        assert_eq!(wp_volume("Volume: 1.20"), Some((100, false)));
        assert_eq!(wp_volume("Volume: NaN"), None);
        assert_eq!(
            pa_volume("Volume: front-left: 32768 /  50% / -18.06 dB"),
            Some(50)
        );
        assert!(pa_mute("Mute: yes\n").unwrap());
        assert!(pa_mute("").is_err());
    }

    #[test]
    fn follows_levels_and_devices_but_not_the_clients_that_read_them() {
        for event in [
            "Event 'change' on sink #56",
            "Event 'new' on sink-input #301",
            "Event 'remove' on source #57",
            "Event 'change' on server",
        ] {
            assert!(concerns_audio(event), "{event}");
        }
        for event in [
            "Event 'new' on client #302",
            "Event 'change' on source-output #9",
            "Event 'change' on card #41",
            "",
        ] {
            assert!(!concerns_audio(event), "{event}");
        }
    }

    #[test]
    fn prefers_nick_and_rejects_monitor_inputs() {
        let mut src = json!({"name":"alsa_input","description":"USB","monitor_of_sink":"n/a","properties":{"node.nick":"Headset"}});
        assert_eq!(mic_label(&src), Some("Headset"));
        src["monitor_of_sink"] = json!(0);
        assert_eq!(mic_label(&src), None);
        assert_eq!(mic_label(&json!({"name":"sink.monitor"})), None);
    }

    #[test]
    fn matches_an_input_by_any_of_its_names_and_skips_monitors() {
        let sources = [
            json!({"name":"mon","description":"Monitor of Headset","monitor_of_sink":"sink","properties":{}}),
            json!({"name":"usb","description":"USB Audio","monitor_of_sink":"n/a","properties":{"node.nick":"Desk Mic","device.product.name":"Yeti"}}),
        ];
        let prefs = |m: &str| AudioPrefs {
            mic_match: m.into(),
            ..AudioPrefs::default()
        };
        for needle in ["desk", "YETI", "usb audio"] {
            assert_eq!(
                chosen_source(&sources, &prefs(needle)).unwrap().unwrap()["name"],
                "usb"
            );
        }
        assert!(
            chosen_source(&sources, &prefs("headset"))
                .unwrap()
                .is_none()
        );
        let listed: Vec<_> = sources.iter().filter_map(|s| input(s, "usb")).collect();
        assert_eq!(
            listed,
            [Input {
                name: "usb".into(),
                description: "USB Audio".into(),
                is_default: true,
                muted: false
            }]
        );
    }
}
