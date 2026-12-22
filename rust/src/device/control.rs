use serde_json::{Value, json};

use super::install::{
    BACKLIGHT_DIM, BACKLIGHT_DIR, BACKLIGHT_PROGRAM, Layout, PROC_CMDLINE, SLEEPD_REMOTE, quote,
    sleepd_build_line,
};

pub const BRIGHTNESS_FILE: &str = "/var/lib/tuxthing/brightness";
const FIRMWARE_FILE: &str = "/etc/superbird/version";
const USID_FILE: &str = "/sys/class/efuse/usid";
const MAC_FILE: &str = "/sys/class/efuse/mac_bt";
const FALLBACK_MAX: u32 = 255;
// The panel is driven inverted: raw 1 is brightest and raw 255 is dark. 235 is the darkest level the
// stock light sensor program picks. Raw 0 cuts the backlight power.
const DARKEST: u32 = 235;
pub const OUTDATED: &str = "outdated";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    Reboot,
    Off,
}

impl Power {
    pub fn verb(self) -> &'static str {
        match self {
            Power::Reboot => "reboot",
            Power::Off => "power off",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brightness {
    pub percent: u32,
    pub raw: u32,
    pub max: u32,
    pub auto: bool,
    pub dimmed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub firmware: Option<String>,
    pub usid: Option<String>,
    pub bt_mac: Option<String>,
    pub slot: Option<String>,
    pub brightness: Option<Brightness>,
}

impl Info {
    pub fn to_json(&self, serial: &str) -> Value {
        json!({
            "serial": serial,
            "firmware": self.firmware,
            "usid": self.usid,
            "btMac": self.bt_mac,
            "slot": self.slot,
            "brightness": self.brightness.as_ref().map(|b| json!({
                "percent": b.percent,
                "raw": b.raw,
                "max": b.max,
                "auto": b.auto,
                "dimmed": b.dimmed,
            })),
        })
    }
}

impl Layout {
    pub fn info(&self) -> String {
        let backlight = self.at(BACKLIGHT_DIR);
        [
            format!(
                "echo firmware=$(sed -n 's/.*SHORT_VERSION[[:space:]]*\\([^[:space:]]*\\).*/\\1/p' {} 2>/dev/null | head -n 1)",
                self.at(FIRMWARE_FILE)
            ),
            format!(
                "echo usid=$(head -c 64 {} 2>/dev/null | tr -d '\\n\\r')",
                self.at(USID_FILE)
            ),
            format!(
                "echo btmac=$(head -c 64 {} 2>/dev/null | tr '\\n\\r' '  ')",
                self.at(MAC_FILE)
            ),
            format!(
                "sed -n 's/.*androidboot.slot_suffix=\\(_[ab]\\).*/slot=\\1/p' {} 2>/dev/null",
                self.at(PROC_CMDLINE)
            ),
            format!("echo brightness=$(cat {backlight}/brightness 2>/dev/null)"),
            format!("echo max=$(cat {backlight}/max_brightness 2>/dev/null)"),
            format!(
                "echo manual=$(head -c 8 {} 2>/dev/null | tr -d '\\n\\r')",
                self.at(BRIGHTNESS_FILE)
            ),
        ]
        .join("; ")
    }

    pub fn save_brightness(&self, percent: u32) -> String {
        let file = self.at(BRIGHTNESS_FILE);
        if percent == 0 {
            return format!("rm -f {file}");
        }
        format!(
            "{raw}; mkdir -p {dir} && echo \"$raw\" > {file}.tmp && mv -f {file}.tmp {file} || exit 1",
            raw = self.raw_level(percent),
            dir = self.at(BRIGHTNESS_FILE.rsplit_once('/').map_or("/", |(dir, _)| dir)),
        )
    }

    pub fn set_brightness(&self, percent: u32) -> String {
        let save = self.save_brightness(percent);
        let backlight = self.at(BACKLIGHT_DIR);
        if percent == 0 {
            return format!(
                "p={BACKLIGHT_PROGRAM}; {save}; supervisorctl start $p >/dev/null 2>&1; \
                 echo 0 > {backlight}/bl_power; echo auto"
            );
        }
        format!(
            "p={BACKLIGHT_PROGRAM}; {save}; echo \"$raw\" > {backlight}/brightness; \
             supervisorctl stop $p >/dev/null 2>&1; \
             echo 0 > {backlight}/bl_power; echo \"$raw\" > {backlight}/brightness && echo raw=$raw"
        )
    }

    pub fn attach_brightness(&self, percent: u32) -> String {
        format!(
            "now=$(cat {backlight}/brightness 2>/dev/null); \
             if [ \"$now\" -ge {BACKLIGHT_DIM} ] 2>/dev/null; then {save}; else {set}; fi",
            backlight = self.at(BACKLIGHT_DIR),
            save = self.save_brightness(percent),
            set = self.set_brightness(percent),
        )
    }

    fn raw_level(&self, percent: u32) -> String {
        format!(
            "max=$(cat {}/max_brightness 2>/dev/null); \
             case \"$max\" in ''|*[!0-9]*) max={FALLBACK_MAX} ;; esac; \
             darkest=$(( max * {DARKEST} / {FALLBACK_MAX} )); \
             raw=$(( 1 + ({} * (darkest - 1) + 49) / 99 )); [ \"$raw\" -ge 1 ] || raw=1",
            self.at(BACKLIGHT_DIR),
            100 - percent.clamp(1, 100),
        )
    }

    pub fn release_brightness(&self) -> String {
        let file = self.at(BRIGHTNESS_FILE);
        let power = self.at(&format!("{BACKLIGHT_DIR}/bl_power"));
        format!(
            "if [ -f {file} ]; then p={BACKLIGHT_PROGRAM}; rm -f {file}; \
             supervisorctl start $p >/dev/null 2>&1; echo 0 > {power}; fi"
        )
    }

    pub fn backlight_level(&self, percent: u32) -> String {
        let backlight = self.at(BACKLIGHT_DIR);
        format!(
            "p={BACKLIGHT_PROGRAM}; {raw}; echo \"$raw\" > {backlight}/brightness; \
             supervisorctl stop $p >/dev/null 2>&1; \
             echo 0 > {backlight}/bl_power; echo \"$raw\" > {backlight}/brightness",
            raw = self.raw_level(percent),
        )
    }

    pub fn sleepd_outdated(&self) -> String {
        let script = self.at(SLEEPD_REMOTE);
        let build = sleepd_build_line();
        format!("if [ -f {script} ] && ! grep -q {build} {script}; then echo {OUTDATED}; fi")
    }

    pub fn power(&self, power: Power) -> String {
        let command = match power {
            Power::Reboot => "reboot",
            Power::Off => "poweroff",
        };
        format!("sync; {}", quote(command))
    }
}

fn clean(value: &str, limit: usize, allowed: impl Fn(u8) -> bool) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= limit && value.bytes().all(allowed))
        .then(|| value.to_owned())
}

fn parse_mac(value: &str) -> Option<String> {
    let value = value.trim();
    let value = match value.split_once(": ") {
        Some((offset, bytes)) if offset.starts_with("0x") => bytes,
        _ => value,
    };
    let digits: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':' && *c != '-')
        .collect();
    if digits.len() != 12 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let lower = digits.to_ascii_lowercase();
    Some(
        lower
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap_or(""))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

fn number(value: &str) -> Option<u32> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

pub fn parse_info(text: &str) -> Info {
    let mut info = Info {
        firmware: None,
        usid: None,
        bt_mac: None,
        slot: None,
        brightness: None,
    };
    let mut raw = None;
    let mut max = None;
    let mut manual = None;
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match key {
            "firmware" => {
                info.firmware = clean(value, 32, |b| {
                    b.is_ascii_alphanumeric() || b"._+-".contains(&b)
                });
            }
            "usid" => {
                info.usid = clean(value, 64, |b| {
                    b.is_ascii_alphanumeric() || b"_-".contains(&b)
                });
            }
            "btmac" => info.bt_mac = parse_mac(value),
            "slot" => info.slot = clean(value, 8, |b| b.is_ascii_alphanumeric() || b == b'_'),
            "brightness" => raw = number(value),
            "max" => max = number(value).filter(|max| *max > 0),
            "manual" => manual = number(value).filter(|level| *level > 0),
            _ => {}
        }
    }
    let max = max.unwrap_or(FALLBACK_MAX);
    let dimmed = raw.is_some_and(|raw| raw == 0 || raw >= BACKLIGHT_DIM);
    info.brightness = match (manual, raw) {
        (Some(level), _) => Some(Brightness {
            percent: percent_of(level, max),
            raw: level,
            max,
            auto: false,
            dimmed,
        }),
        (None, Some(raw)) => Some(Brightness {
            percent: percent_of(raw, max),
            raw,
            max,
            auto: true,
            dimmed,
        }),
        (None, None) => None,
    };
    info
}

fn percent_of(raw: u32, max: u32) -> u32 {
    if raw == 0 {
        return 1;
    }
    let steps = (max * DARKEST / FALLBACK_MAX).saturating_sub(1).max(1);
    100u32
        .saturating_sub(((raw - 1) * 99 + steps / 2) / steps)
        .clamp(1, 100)
}

#[cfg(test)]
mod tests;
