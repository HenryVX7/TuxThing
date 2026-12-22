use super::*;

const SAMPLE: &str = "firmware=v8.9.2-release\nusid=ABCD1234EF\nbtmac=AA:BB:CC:DD:EE:FF\nslot=_a\nbrightness=108\nmax=255\nmanual=\n";

#[test]
fn the_info_script_reads_only_and_names_every_field() {
    let script = Layout::default().info();
    for needle in [
        "/etc/superbird/version",
        "/sys/class/efuse/usid",
        "/sys/class/efuse/mac_bt",
        "androidboot.slot_suffix",
        "/sys/class/backlight/aml-bl/brightness",
        "/var/lib/tuxthing/brightness",
    ] {
        assert!(script.contains(needle), "{needle} missing in {script}");
    }
    for write in ["mount", "> /", "rm ", "reboot", "supervisorctl"] {
        assert!(!script.contains(write), "{write} in {script}");
    }
}

#[test]
fn info_is_parsed_and_cleaned() {
    let info = parse_info(SAMPLE);
    assert_eq!(info.firmware.as_deref(), Some("v8.9.2-release"));
    assert_eq!(info.usid.as_deref(), Some("ABCD1234EF"));
    assert_eq!(info.bt_mac.as_deref(), Some("aa:bb:cc:dd:ee:ff"));
    assert_eq!(info.slot.as_deref(), Some("_a"));
    assert_eq!(
        info.brightness,
        Some(Brightness {
            percent: 55,
            raw: 108,
            max: 255,
            auto: true,
            dimmed: false
        })
    );
}

#[test]
fn a_saved_level_means_manual_brightness() {
    let info = parse_info("brightness=0\nmax=255\nmanual=128\n");
    assert_eq!(
        info.brightness,
        Some(Brightness {
            percent: 46,
            raw: 128,
            max: 255,
            auto: false,
            dimmed: true
        })
    );
}

#[test]
fn junk_and_missing_values_become_none() {
    let info = parse_info(
        "firmware=\nusid=bad value;rm\nbtmac=not a mac\nslot=\nbrightness=abc\nmax=0\nmanual=x\n",
    );
    assert_eq!(info.firmware, None);
    assert_eq!(info.usid, None);
    assert_eq!(info.bt_mac, None);
    assert_eq!(info.slot, None);
    assert_eq!(info.brightness, None);
    assert_eq!(parse_info("").brightness, None);
}

#[test]
fn a_mac_without_separators_or_with_dashes_is_normalised() {
    assert_eq!(
        parse_mac("AABBCCDDEEFF").as_deref(),
        Some("aa:bb:cc:dd:ee:ff")
    );
    assert_eq!(
        parse_mac("aa-bb-cc-dd-ee-ff ").as_deref(),
        Some("aa:bb:cc:dd:ee:ff")
    );
    assert_eq!(
        parse_mac("  0x00: a0 bb cc 0d ee ff ").as_deref(),
        Some("a0:bb:cc:0d:ee:ff")
    );
    assert_eq!(parse_mac("aa:bb:cc:dd:ee"), None);
    assert_eq!(parse_mac("zz:bb:cc:dd:ee:ff"), None);
}

#[test]
fn percent_stays_within_one_to_one_hundred() {
    assert_eq!(percent_of(0, 255), 1);
    assert_eq!(percent_of(1, 255), 100);
    assert_eq!(percent_of(119, 255), 50);
    assert_eq!(percent_of(235, 255), 1);
    assert_eq!(percent_of(255, 255), 1);
    assert_eq!(percent_of(5, 1), 1);
}

fn run(script: &str) -> String {
    let done = std::process::Command::new("/bin/sh")
        .args(["-c", script])
        .output()
        .unwrap();
    String::from_utf8(done.stdout).unwrap()
}

#[test]
fn a_higher_percentage_is_a_lower_raw_level_and_reads_back_the_same() {
    let mut last = 236;
    for percent in 1..=100 {
        let script = Layout::default().raw_level(percent);
        let script = script.replace(BACKLIGHT_DIR, "/nonexistent");
        let raw: u32 = run(&format!("{script}; echo $raw")).trim().parse().unwrap();
        assert!((1..last).contains(&raw), "{percent}% is {raw}");
        assert_eq!(percent_of(raw, 255), percent);
        assert!(raw < BACKLIGHT_DIM);
        last = raw;
    }
}

#[test]
fn the_firmware_version_is_read_from_the_single_line_of_a_real_device() {
    let file = std::env::temp_dir().join(format!("tuxthing-version-{}", std::process::id()));
    for text in [
        "VERSION v8.9.2-release-406d0eb SHORT_VERSION v8.9.2-release GIT_HASH 406d0eb\n",
        "VERSION v8.9.2-release-406d0eb\nSHORT_VERSION v8.9.2-release\nGIT_HASH 406d0eb\n",
    ] {
        std::fs::write(&file, text).unwrap();
        let script = Layout::default().info();
        let first = script.split("; ").next().unwrap();
        let out = run(&first.replace(FIRMWARE_FILE, file.to_str().unwrap()));
        assert_eq!(parse_info(&out).firmware.as_deref(), Some("v8.9.2-release"));
    }
    std::fs::remove_file(&file).unwrap();
}

#[test]
fn power_scripts_sync_first() {
    let layout = Layout::default();
    assert_eq!(layout.power(Power::Reboot), "sync; reboot");
    assert_eq!(layout.power(Power::Off), "sync; poweroff");
}
