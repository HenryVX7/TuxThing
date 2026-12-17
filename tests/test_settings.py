import os
import tomllib
from pathlib import Path

import pytest

from tuxthing import config
from tuxthing.settings import DEFAULTS, Settings, defaults, dumps, ensure_config_file, validate


# ------------------------------------------------------------ validate/clamp
def test_defaults_match_spec():
    assert DEFAULTS == {
        "knob": {"volume_step": 2, "target": "player"},
        "seek": {"step_s": 5, "idle_s": 5},
        "idle": {"auto_clock_s": 30, "dim_min": 10},
        "device": {"sleep_after_min": 30, "wake_for_s": 30, "auto_repair": True},
        "mic": {"match": ""},
        "features": {"lyrics": True, "stats": True},
        "discord": {"enabled": False, "client_id": "", "demo": False},
    }


def test_discord_settings_validation():
    cfg, warnings = validate({"discord": {"enabled": "true", "client_id": " 1234567890123456789 "}})
    assert cfg["discord"] == {"enabled": True, "client_id": "1234567890123456789", "demo": False}
    assert warnings == []
    cfg, warnings = validate({"discord": {"client_id": 1234}})
    assert cfg["discord"]["client_id"] == "1234" and warnings == []
    base = validate({"discord": {"client_id": "42"}})[0]
    for bad in ("12a4", "-1", "1 2", "١٢٣", "1" * 33, True, 1.5, ["1"], -5):
        cfg, warnings = validate({"discord": {"client_id": bad}}, base=base)
        assert cfg["discord"]["client_id"] == "42", bad  # rejected: previous value kept
        assert len(warnings) == 1 and warnings[0].startswith("discord.client_id"), bad
    cfg, warnings = validate({"discord": {"client_id": ""}}, base=base)
    assert cfg["discord"]["client_id"] == "" and warnings == []
    cfg, warnings = validate({"discord": {"client_id": "1" * 32}})
    assert cfg["discord"]["client_id"] == "1" * 32 and warnings == []


def test_discord_never_a_page_and_roundtrips(tmp_path):
    s = Settings(tmp_path / "config.toml", data={"discord": {"enabled": True, "client_id": "77"}})
    assert "discord" not in s.pages()
    assert "discord" not in s.client_config()["pages"]
    s.save()
    text = s.path.read_text()
    assert "[discord]" in text and 'client_id = "77"' in text
    assert tomllib.loads(text)["discord"] == {"enabled": True, "client_id": "77", "demo": False}


def test_validate_clamps_and_coerces():
    cfg, warnings = validate({
        "knob": {"volume_step": 50, "target": "SYSTEM"},
        "seek": {"step_s": "7", "idle_s": 0},
        "idle": {"auto_clock_s": -5, "dim_min": 2.6},
        "mic": {"match": "  Yeti  "},
        "features": {"lyrics": "false", "stats": 0},
    })
    assert cfg["knob"] == {"volume_step": 10, "target": "system"}
    assert cfg["seek"] == {"step_s": 7, "idle_s": 1}
    assert cfg["idle"] == {"auto_clock_s": 0, "dim_min": 3}
    assert cfg["mic"]["match"] == "Yeti"
    assert cfg["features"] == {"lyrics": False, "stats": False}
    assert warnings == []


def test_validate_rejects_bad_types_keeps_base_and_drops_unknown():
    base = defaults()
    base["knob"]["volume_step"] = 4
    cfg, warnings = validate({
        "knob": {"volume_step": "lots", "target": "speaker", "extra": 1},
        "seek": "nope",
        "bogus": {"x": 1},
        "features": {"lyrics": [], "stats": True},
        "mic": {"match": 5},
    }, base=base)
    assert cfg["knob"] == {"volume_step": 4, "target": "player"}
    assert cfg["features"]["lyrics"] is True
    assert cfg["mic"]["match"] == ""
    assert "extra" not in cfg["knob"] and "bogus" not in cfg
    assert len(warnings) == 7
    assert validate({"knob": {"volume_step": True}})[0]["knob"]["volume_step"] == 2
    assert validate({"knob": {"volume_step": float("nan")}})[0]["knob"]["volume_step"] == 2
    assert validate("garbage")[0] == defaults()


def test_partial_merge_keeps_other_values():
    base = validate({"knob": {"volume_step": 5}})[0]
    cfg, _ = validate({"features": {"stats": False}}, base=base)
    assert cfg["knob"]["volume_step"] == 5 and cfg["features"]["stats"] is False


# -------------------------------------------------------------- persistence
def test_round_trip_and_toml_escaping(tmp_path):
    s = Settings(tmp_path / "config.toml")
    s.load()
    assert s.data == defaults()
    assert not (tmp_path / "config.toml").exists()  # missing file = defaults, not created
    cfg, _ = s.update({"mic": {"match": 'odd "name" \\ ünï\tcode'}, "knob": {"volume_step": 3}})
    text = (tmp_path / "config.toml").read_text()
    assert tomllib.loads(text)["mic"]["match"] == 'odd "name" \\ ünï\tcode'
    s2 = Settings(tmp_path / "config.toml")
    s2.load()
    assert s2.data == cfg
    assert tomllib.loads(dumps(defaults())) == defaults()


def test_load_missing_keys_are_defaults(tmp_path):
    p = tmp_path / "config.toml"
    p.write_text("[knob]\nvolume_step = 6\n")
    s = Settings(p)
    s.load()
    assert s.data["knob"] == {"volume_step": 6, "target": "player"}
    assert s.data["features"] == {"lyrics": True, "stats": True}


def test_broken_file_keeps_current(tmp_path):
    p = tmp_path / "config.toml"
    p.write_text("[knob]\nvolume_step = 6\n")
    s = Settings(p)
    s.load()
    p.write_text("[knob\nbroken")
    assert s.load() is False
    assert s.data["knob"]["volume_step"] == 6


def test_hand_edit_detected_by_mtime_and_notifies(tmp_path):
    p = tmp_path / "config.toml"
    s = Settings(p)
    s.load()
    seen = []
    s.subscribe(lambda old, new: seen.append((old["knob"]["volume_step"], new["knob"]["volume_step"])))
    assert s.check_file() is False
    p.write_text("[knob]\nvolume_step = 9\n")
    os.utime(p, ns=(1, 1_000_000_000_000))
    assert s.check_file() is True
    assert seen == [(2, 9)]
    assert s.check_file() is False  # unchanged mtime
    s.update({"knob": {"volume_step": 9}})  # no actual change -> no notification
    assert seen == [(2, 9)]


def test_listener_errors_are_contained(tmp_path):
    s = Settings(tmp_path / "c.toml")
    s.subscribe(lambda o, n: 1 / 0)
    got = []
    s.subscribe(lambda o, n: got.append(1))
    s.update({"knob": {"volume_step": 3}})
    assert got == [1]


def test_client_config_and_pages():
    s = Settings(data={"seek": {"step_s": 10, "idle_s": 3}, "idle": {"auto_clock_s": 0, "dim_min": 2},
                       "knob": {"volume_step": 5}, "features": {"lyrics": False}})
    assert s.client_config() == {
        "volumeStep": 5, "seekStepMs": 10000, "longPressMs": 600, "autoClockMs": 0,
        "dimMs": 120000, "seekIdleMs": 3000, "pages": ["nowplaying", "stats"],
    }
    s.update({"features": {"lyrics": True, "stats": False}})
    assert s.pages() == ["nowplaying", "lyrics"]


# ------------------------------------------------------------ first start
def test_first_start_writes_defaults_with_system_default_mic(tmp_path):
    s = Settings(tmp_path / "a" / "config.toml")
    assert ensure_config_file(s) is True
    assert tomllib.loads((tmp_path / "a/config.toml").read_text())["mic"]["match"] == ""


def test_first_start_never_touches_existing_file(tmp_path):
    p = tmp_path / "config.toml"
    p.write_text("[knob]\nvolume_step = 4\n")
    assert ensure_config_file(Settings(p)) is False
    assert p.read_text() == "[knob]\nvolume_step = 4\n"


# ----------------------------------------------------------------- data_dir
def test_data_dir_order(tmp_path, monkeypatch):
    monkeypatch.setenv("TUXTHING_DATA_DIR", str(tmp_path / "custom"))
    assert config.data_dir() == tmp_path / "custom"
    assert config.web_dir() == tmp_path / "custom/web"
    assert config.device_dir() == tmp_path / "custom/device"

    monkeypatch.delenv("TUXTHING_DATA_DIR")
    assert (config.REPO_DIR / "web/index.html").is_file()  # running from the checkout
    assert config.data_dir() == config.REPO_DIR

    monkeypatch.setattr(config, "REPO_DIR", tmp_path / "site-packages")
    assert config.data_dir() == Path("/usr/share/tuxthing")


def test_config_path_env(tmp_path, monkeypatch):
    monkeypatch.setenv("TUXTHING_CONFIG_DIR", str(tmp_path))
    assert config.config_path() == tmp_path / "config.toml"
