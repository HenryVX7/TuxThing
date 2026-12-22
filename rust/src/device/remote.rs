use std::{
    io::{self, BufRead, Write},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tuxthing::{
    admin::{self, ClientError},
    doctor::masked,
};

const LIST_LIMIT: Duration = Duration::from_secs(8);
const INFO_LIMIT: Duration = Duration::from_secs(15);
const POWER_LIMIT: Duration = Duration::from_secs(20);
const CONFIG_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Auto,
    Percent(u32),
}

impl Level {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("auto") {
            return Ok(Level::Auto);
        }
        match text.trim_end_matches('%').parse::<u32>() {
            Ok(percent @ 1..=100) => Ok(Level::Percent(percent)),
            _ => Err("use a number from 1 to 100, or auto".into()),
        }
    }

    fn percent(self) -> u32 {
        match self {
            Level::Auto => 0,
            Level::Percent(percent) => percent,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remote {
    Info { serial: Option<String> },
    Brightness { level: Level },
    Reboot { serial: Option<String>, yes: bool },
    PowerOff { serial: Option<String>, yes: bool },
}

fn failure(error: ClientError) -> anyhow::Error {
    anyhow::anyhow!("{error}")
}

async fn ask(endpoint: &admin::Endpoint, op: &str, args: Value, limit: Duration) -> Result<Value> {
    admin::call(endpoint, op, args, limit)
        .await
        .map_err(failure)
}

pub fn pick(list: &Value, serial: Option<&str>) -> Result<String> {
    let devices = list["devices"].as_array().cloned().unwrap_or_default();
    let usable: Vec<String> = devices
        .iter()
        .filter(|device| device["enrolled"] == json!(true))
        .filter_map(|device| device["serial"].as_str().map(str::to_owned))
        .collect();
    if let Some(serial) = serial {
        if usable.iter().any(|known| known == serial) {
            return Ok(serial.to_owned());
        }
        bail!("Car Thing {serial} is not connected and enrolled");
    }
    match usable.as_slice() {
        [only] => Ok(only.clone()),
        [] => bail!("no enrolled Car Thing is connected; run tuxthing setup first"),
        _ => bail!(
            "more than one Car Thing is connected ({}); choose one with --serial",
            usable.join(", ")
        ),
    }
}

fn field(value: &Value) -> String {
    value.as_str().unwrap_or("unknown").to_owned()
}

pub fn describe(info: &Value) -> String {
    let brightness = &info["brightness"];
    let level = match (brightness["percent"].as_u64(), brightness["auto"].as_bool()) {
        (Some(percent), Some(true)) => format!("{percent}% (automatic)"),
        (Some(percent), _) => format!("{percent}%"),
        _ => "unknown".to_owned(),
    };
    let serial = masked(info["serial"].as_str().unwrap_or(""));
    format!(
        "Car Thing {serial}\n  Firmware      {}\n  USID          {}\n  Bluetooth     {}\n  System slot   {}\n  Brightness    {level}\n",
        field(&info["firmware"]),
        field(&info["usid"]),
        field(&info["btMac"]),
        field(&info["slot"]),
    )
}

fn confirmed(question: &str, yes: bool) -> bool {
    if yes {
        return true;
    }
    print!("{question} [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

async fn serial_of(endpoint: &admin::Endpoint, serial: Option<&str>) -> Result<String> {
    let list = ask(endpoint, "device.list", json!({}), LIST_LIMIT).await?;
    pick(&list, serial)
}

async fn execute(command: Remote) -> Result<i32> {
    let endpoint = admin::default_endpoint().context("no admin channel for this user")?;
    match command {
        Remote::Info { serial } => {
            let serial = serial_of(&endpoint, serial.as_deref()).await?;
            let info = ask(
                &endpoint,
                "device.info",
                json!({"serial": serial}),
                INFO_LIMIT,
            )
            .await?;
            print!("{}", describe(&info));
        }
        Remote::Brightness { level } => {
            ask(
                &endpoint,
                "config.set",
                json!({"device": {"brightness": level.percent()}}),
                CONFIG_LIMIT,
            )
            .await?;
            match level {
                Level::Auto => println!("Brightness is automatic again."),
                Level::Percent(percent) => println!("Brightness set to {percent}%."),
            }
        }
        Remote::Reboot { serial, yes } => {
            let serial = serial_of(&endpoint, serial.as_deref()).await?;
            if !confirmed("Restart the Car Thing?", yes) {
                println!("Left it alone.");
                return Ok(1);
            }
            ask(
                &endpoint,
                "device.reboot",
                json!({"serial": serial}),
                POWER_LIMIT,
            )
            .await?;
            println!("The Car Thing is restarting.");
        }
        Remote::PowerOff { serial, yes } => {
            let serial = serial_of(&endpoint, serial.as_deref()).await?;
            if !confirmed(
                "Power off the Car Thing? It stays off until you unplug and replug it.",
                yes,
            ) {
                println!("Left it alone.");
                return Ok(1);
            }
            ask(
                &endpoint,
                "device.poweroff",
                json!({"serial": serial}),
                POWER_LIMIT,
            )
            .await?;
            println!("The Car Thing is powering off.");
        }
    }
    Ok(0)
}

pub async fn run(command: Remote) -> i32 {
    match execute(command).await {
        Ok(code) => code,
        Err(error) => {
            println!("  [FAIL] {error:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Value {
        json!({"devices": [
            {"serial": "SB0000000001", "enrolled": true, "forwarding": true},
            {"serial": "SB0000000002", "enrolled": false, "forwarding": false},
        ]})
    }

    #[test]
    fn levels_are_percentages_or_auto() {
        assert_eq!(Level::parse("auto"), Ok(Level::Auto));
        assert_eq!(Level::parse(" AUTO "), Ok(Level::Auto));
        assert_eq!(Level::parse("40"), Ok(Level::Percent(40)));
        assert_eq!(Level::parse("40%"), Ok(Level::Percent(40)));
        for bad in ["0", "101", "-3", "", "bright", "4.5"] {
            assert!(Level::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Level::Auto.percent(), 0);
    }

    #[test]
    fn the_only_enrolled_car_thing_is_the_default() {
        assert_eq!(pick(&list(), None).unwrap(), "SB0000000001");
        assert_eq!(pick(&list(), Some("SB0000000001")).unwrap(), "SB0000000001");
    }

    #[test]
    fn unenrolled_missing_or_several_car_things_need_a_choice() {
        assert!(pick(&list(), Some("SB0000000002")).is_err());
        assert!(pick(&list(), Some("nope")).is_err());
        assert!(pick(&json!({"devices": []}), None).is_err());
        let two = json!({"devices": [
            {"serial": "A", "enrolled": true},
            {"serial": "B", "enrolled": true},
        ]});
        let error = pick(&two, None).unwrap_err().to_string();
        assert!(error.contains("--serial"), "{error}");
    }

    #[test]
    fn info_shows_identifiers_in_full_and_hides_most_of_the_serial() {
        let text = describe(&json!({
            "serial": "SB0000000001",
            "firmware": "8.9.2",
            "usid": "ABCD1234EF",
            "btMac": "aa:bb:cc:dd:ee:ff",
            "slot": null,
            "brightness": {"percent": 42, "raw": 108, "max": 255, "auto": true},
        }));
        assert!(text.contains("Car Thing …0001"), "{text}");
        assert!(!text.contains("SB0000000001"));
        assert!(text.contains("ABCD1234EF"));
        assert!(text.contains("aa:bb:cc:dd:ee:ff"));
        assert!(text.contains("System slot   unknown"));
        assert!(text.contains("42% (automatic)"));
    }
}
