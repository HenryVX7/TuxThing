from tuxthing import config


def test_legacy_config_migrated_once(tmp_path, monkeypatch):
    monkeypatch.delenv("TUXTHING_CONFIG_DIR", raising=False)
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    old = tmp_path / "carthing-player"
    old.mkdir()
    (old / "macros.toml").write_text('[macros.1]\nlabel = "x"\ncommand = "true"\n')

    d = config.config_dir()
    assert d == tmp_path / "tuxthing"
    assert (d / "macros.toml").read_text() == (old / "macros.toml").read_text()

    # never overwrites once the new dir exists
    (old / "macros.toml").write_text("changed")
    config.config_dir()
    assert (d / "macros.toml").read_text() != "changed"


def test_no_legacy_dir_is_fine(tmp_path, monkeypatch):
    monkeypatch.delenv("TUXTHING_CONFIG_DIR", raising=False)
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    assert config.config_dir() == tmp_path / "tuxthing"
    assert not (tmp_path / "tuxthing").exists()


def test_env_override_skips_migration(tmp_path, monkeypatch):
    monkeypatch.setenv("TUXTHING_CONFIG_DIR", str(tmp_path / "custom"))
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    (tmp_path / "carthing-player").mkdir()
    assert config.config_dir() == tmp_path / "custom"
    assert not (tmp_path / "tuxthing").exists()
