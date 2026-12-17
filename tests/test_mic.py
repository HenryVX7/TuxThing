import json

from tuxthing.mic import Mic, find_source, parse_mute

AT_IN = "alsa_input.usb-acme_USBMIC_-00.analog-stereo"
AT_MON = "alsa_output.usb-acme_USBMIC_-00.analog-stereo.monitor"


def src(name, desc, nick=None, cls="sound"):
    return {
        "index": 1,
        "name": name,
        "description": desc,
        "mute": False,
        "properties": {"node.nick": nick or desc, "device.description": nick or desc, "device.class": cls},
    }


# Shape mirrors the real `pactl -f json list sources` on the dev machine.
REAL_SOURCES = [
    src("alsa_input.usb-acme_Webcam-00.analog-stereo", "Webcam Analog Stereo"),
    src(AT_MON, "Monitor of USBMIC+ Analog Stereo", "USBMIC+", cls="monitor"),
    src(AT_IN, "USBMIC+ Analog Stereo", "USBMIC+"),
    src("alsa_input.pci-0000_3d_00.4.analog-stereo", "Onboard HD Audio Controller Analog Stereo"),
]


class FakePactl:
    """In-memory pactl for sources. Records every command; never touches the system."""

    def __init__(self, sources=None, muted=False, default=AT_IN):
        self.sources = list(REAL_SOURCES if sources is None else sources)
        self.default = default
        self.mute = {s["name"]: muted for s in self.sources}
        self.calls = []

    async def __call__(self, argv):
        self.calls.append(list(argv))
        assert argv[0] == "pactl"
        if argv[1:] == ["-f", "json", "list", "sources"]:
            return 0, json.dumps(self.sources)
        names = {s["name"] for s in self.sources}
        if argv[1:] == ["get-default-source"]:
            return (0, self.default + "\n") if self.default else (1, "")
        if argv[1] == "get-source-mute":
            if argv[2] not in names:
                return 1, ""
            return 0, "Mute: " + ("yes" if self.mute[argv[2]] else "no") + "\n"
        if argv[1] == "set-source-mute":
            if argv[2] not in names:
                return 1, ""
            assert argv[3] == "toggle"
            self.mute[argv[2]] = not self.mute[argv[2]]
            return 0, ""
        return 1, ""

    def unplug(self):
        self.sources = [s for s in self.sources if "USBMIC" not in s["name"]]


def test_find_source_skips_monitor():
    assert find_source(REAL_SOURCES, "USBMIC+") == AT_IN
    assert find_source(REAL_SOURCES, "usbmic+") == AT_IN
    assert find_source([REAL_SOURCES[1]], "USBMIC+") is None
    assert find_source(REAL_SOURCES, "Yeti") is None
    assert find_source([{"name": "x"}, "junk"], "USBMIC+") is None


def test_find_source_matches_nick_only():
    s = src("alsa_input.weird", "Some Generic Name", "USBMIC+")
    assert find_source([s], "USBMIC+") == "alsa_input.weird"


def test_parse_mute():
    assert parse_mute("Mute: yes\n") is True
    assert parse_mute("Mute: no") is False
    assert parse_mute("") is None


async def test_refresh_present_and_muted():
    fake = FakePactl(muted=True)
    changes = []
    mic = Mic(match="USBMIC+", runner=fake, on_change=lambda: changes.append(1))
    assert mic.to_json() == {"present": False, "muted": False, "name": "USBMIC+"}
    assert await mic.refresh() is True
    assert mic.source == AT_IN
    assert mic.to_json() == {"present": True, "muted": True, "name": "USBMIC+"}
    assert await mic.refresh() is False
    assert changes == [1]


async def test_toggle_uses_pinned_source_only():
    fake = FakePactl()
    mic = Mic(match="USBMIC+", runner=fake)
    await mic.refresh()
    assert await mic.toggle() is True
    assert mic.muted is True
    assert ["pactl", "set-source-mute", AT_IN, "toggle"] in fake.calls
    assert all(c[2] in (AT_IN,) for c in fake.calls if c[1] == "set-source-mute")
    assert fake.mute[AT_MON] is False
    assert await mic.toggle() is True
    assert mic.muted is False


async def test_toggle_absent_and_unplug_replug():
    fake = FakePactl()
    fake.unplug()
    mic = Mic(match="USBMIC+", runner=fake)
    assert await mic.toggle() is False
    assert not any(c[1] == "set-source-mute" for c in fake.calls)

    fake2 = FakePactl(muted=True)
    mic2 = Mic(match="USBMIC+", runner=fake2)
    await mic2.refresh()
    assert mic2.present
    saved = list(fake2.sources)
    fake2.unplug()
    assert await mic2.refresh() is True
    assert mic2.to_json() == {"present": False, "muted": False, "name": "USBMIC+"}
    fake2.sources = saved
    assert await mic2.refresh() is True
    assert mic2.to_json()["muted"] is True


async def test_pactl_failure_means_absent():
    async def broken(argv):
        return 1, ""

    mic = Mic(match="USBMIC+", runner=broken)
    await mic.refresh()
    assert mic.present is False


# ----------------------------------------------------------- v6: default source
CAM = REAL_SOURCES[0]["name"]


async def test_empty_match_uses_default_source():
    fake = FakePactl(default=CAM, muted=False)
    mic = Mic(runner=fake)  # match "" = system default input
    await mic.refresh()
    assert mic.source == CAM
    assert mic.to_json() == {"present": True, "muted": False, "name": "Webcam Analog Stereo"}
    assert await mic.toggle() is True
    assert ["pactl", "set-source-mute", CAM, "toggle"] in fake.calls
    assert fake.mute[AT_IN] is False


async def test_default_follows_system_changes():
    fake = FakePactl(default=CAM)
    mic = Mic(runner=fake)
    await mic.refresh()
    fake.default = AT_IN
    assert await mic.refresh() is True
    assert mic.source == AT_IN and mic.to_json()["name"] == "USBMIC+"


async def test_default_source_missing():
    fake = FakePactl(default="")
    mic = Mic(runner=fake)
    await mic.refresh()
    assert mic.to_json() == {"present": False, "muted": False, "name": "Microphone"}
    fake2 = FakePactl(default="alsa_input.gone")
    mic2 = Mic(runner=fake2)
    await mic2.refresh()
    assert mic2.present is False


async def test_set_match_live():
    fake = FakePactl(default=CAM)
    mic = Mic(runner=fake)
    await mic.refresh()
    assert mic.set_match("USBMIC+") is True
    assert mic.set_match("USBMIC+") is False
    await mic.refresh()
    assert mic.source == AT_IN and mic.to_json()["name"] == "USBMIC+"
    assert mic.set_match("") is True
    await mic.refresh()
    assert mic.source == CAM


async def test_list_sources_and_exists():
    fake = FakePactl(muted=False)
    fake.mute[AT_IN] = True
    mic = Mic(runner=fake)
    lst = await mic.list_sources()
    assert [m["name"] for m in lst] == [CAM, AT_IN, REAL_SOURCES[3]["name"]]  # monitors skipped
    at = next(m for m in lst if m["name"] == AT_IN)
    assert at == {"name": AT_IN, "description": "USBMIC+ Analog Stereo", "is_default": True, "muted": False}
    assert await mic.source_exists("USBMIC+") is True
    assert await mic.source_exists("Yeti") is False
