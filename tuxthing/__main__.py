"""TuxThing: a now-playing screen for the Spotify Car Thing, driven by this PC.

Commands:
  serve (default)     run the service (127.0.0.1:PORT)
  setup               set up the Car Thing (and the PC side) — see `tuxthing setup -h`
  doctor              check everything and explain what's wrong
  uninstall-device    restore the Car Thing's stock daemons, remove the sleep daemon
  install-loader      (re)install the loader page on the Car Thing
  install-sleepd      (re)install the device sleep daemon
"""

from __future__ import annotations

import argparse
import asyncio
import inspect
import logging
import signal
import sys

from . import config
from .version import RESTART_EXIT_CODE, full_version, watch_for_upgrade

log = logging.getLogger("tuxthing")

COMMANDS = ["serve", "setup", "doctor", "uninstall-device", "install-loader", "install-sleepd"]


def _load_device_module():
    try:
        from . import device  # agent B
    except Exception as e:  # missing or broken: keep serving without the device side
        log.warning("device support unavailable: %s", e)
        return None
    return device


def _kwargs_for(fn, wanted: dict) -> dict:
    try:
        params = inspect.signature(fn).parameters
    except (TypeError, ValueError):
        return {}
    if any(p.kind == p.VAR_KEYWORD for p in params.values()):
        return dict(wanted)
    return {k: v for k, v in wanted.items() if k in params}


def _call(fn, *args, **wanted) -> int:
    """Call a sync or async function with the kwargs it accepts; map the result to an exit code."""
    result = fn(*args, **_kwargs_for(fn, wanted))
    if inspect.isawaitable(result):
        result = asyncio.run(_await(result))
    if isinstance(result, bool):
        return 0 if result else 1
    return int(result) if isinstance(result, int) else 0


async def _await(aw):
    return await aw


def _discord_factory(client_id: str, on_change, avatar_url):
    """Builds the real Discord voice backend (imported lazily: a broken module only
    disables the feature)."""
    from .discord import DiscordVoice

    return DiscordVoice(client_id, on_change=on_change, avatar_url=avatar_url)


def _discord_mock(hub):
    try:
        from .discord import MockVoice
    except Exception as e:
        log.warning("discord mock unavailable: %s", e)
        return None
    from .server import call_kwargs

    wanted = {"client_id": "0", "on_change": hub.schedule_discord, "avatar_url": hub.discord_avatar_url}
    kwargs = call_kwargs(MockVoice, wanted)
    try:
        return MockVoice(**kwargs)
    except Exception as e:
        log.warning("cannot create the discord mock: %s", e)
        return None


def _discord_demo_factory(on_change, avatar_url):
    """[discord] demo = true: a fake call with fictional people (to try the page)."""
    from .discord import MockVoice

    return MockVoice(on_change=on_change, avatar_url=avatar_url)


async def serve(port: int, use_device: bool = True, discord_mock: bool = False) -> int:
    from aiohttp import web

    from .api import install_log_buffer
    from .lyrics import Lyrics
    from .macros import Macros
    from .mic import Mic
    from .mpris import MprisWatcher
    from .server import HUB_KEY, create_app
    from .settings import Settings, ensure_config_file
    from .stats import Stats
    from .volume import Volume, watch_pactl

    log_buffer = install_log_buffer()

    device_mod = _load_device_module() if use_device else None
    device = None
    if device_mod is not None:
        try:
            device = device_mod.DeviceManager(port)
        except Exception as e:
            log.warning("cannot create DeviceManager: %s", e)

    settings = Settings(config.config_path())
    macros = Macros()
    mic = Mic()
    ensure_config_file(settings)
    settings.load()
    macros.ensure_file()
    macros.reload_if_changed()

    mpris = MprisWatcher()
    volume = Volume()
    app = create_app(
        mpris, volume, device=device, mic=mic, macros=macros, lyrics=Lyrics(), stats=Stats(),
        settings=settings, device_module=device_mod, port=port, log_buffer=log_buffer,
        discord_factory=_discord_factory, discord_mock_factory=_discord_demo_factory,
    )
    hub = app[HUB_KEY]
    if discord_mock:
        voice = _discord_mock(hub)
        if voice is not None:
            hub.use_discord(voice)
            log.info("discord: using the mock call (--discord-mock)")

    runner = web.AppRunner(app, access_log=None)
    await runner.setup()
    site = web.TCPSite(runner, config.BIND_HOST, port)
    await site.start()
    log.info("serving on http://%s:%d/ (settings: http://127.0.0.1:%d/settings)", config.BIND_HOST, port, port)

    await volume.refresh()
    await mic.refresh()
    tasks = [
        asyncio.ensure_future(mpris.run()),
        asyncio.ensure_future(watch_pactl(hub.on_pactl_event)),
    ]
    if device is not None:
        tasks.append(asyncio.ensure_future(device.run()))

    stop = asyncio.Event()
    exit_code = 0

    def _upgraded(old: str, new: str) -> None:
        nonlocal exit_code
        exit_code = RESTART_EXIT_CODE
        stop.set()

    tasks.append(asyncio.ensure_future(watch_for_upgrade(_upgraded)))
    loop = asyncio.get_running_loop()
    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            loop.add_signal_handler(sig, stop.set)
        except NotImplementedError:
            pass

    def _done(t: asyncio.Task) -> None:
        if not t.cancelled() and t.exception() is not None:
            log.error("background task crashed", exc_info=t.exception())

    for t in tasks:
        t.add_done_callback(_done)

    await stop.wait()
    log.info("shutting down")
    for t in tasks:
        t.cancel()
    await asyncio.gather(*tasks, return_exceptions=True)
    await mpris.stop()
    await runner.cleanup()
    return exit_code


def _device_call(name: str, *args, **kwargs) -> int:
    device_mod = _load_device_module()
    fn = getattr(device_mod, name, None) if device_mod is not None else None
    if fn is None:
        print(f"tuxthing: device.{name} is not available in this build", file=sys.stderr)
        return 2
    try:
        return _call(fn, *args, **kwargs)
    except KeyboardInterrupt:
        return 130
    except Exception as e:
        log.error("%s failed: %s", name, e)
        return 1


def _setup_call(name: str, **kwargs) -> int:
    try:
        from . import setup as setup_mod  # agent B
    except Exception as e:
        print(f"tuxthing: setup support is not available ({e})", file=sys.stderr)
        return 2
    fn = getattr(setup_mod, name, None)
    if fn is None:
        print(f"tuxthing: setup.{name} is not available in this build", file=sys.stderr)
        return 2
    try:
        return _call(fn, **kwargs)
    except KeyboardInterrupt:
        return 130


def _sleepd_kwargs() -> dict:
    from .settings import Settings

    s = Settings(config.config_path())
    s.load()
    d = s.data["device"]
    return {"sleep_after_s": d["sleep_after_min"] * 60, "wake_for_s": d["wake_for_s"]}


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="tuxthing", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("command", nargs="?", default="serve", choices=COMMANDS, metavar="COMMAND",
                        help="one of: " + ", ".join(COMMANDS) + " (default: serve)")
    parser.add_argument("--version", action="version", version=f"tuxthing {full_version()}")
    parser.add_argument("--port", type=int, default=config.DEFAULT_PORT, help="local port (default 8780)")
    parser.add_argument("--no-device", action="store_true", help="serve: don't manage the Car Thing via adb")
    parser.add_argument("--discord-mock", action="store_true",
                        help="serve: show a fictional Discord call (preview/screenshots)")
    parser.add_argument("--device-only", action="store_true", help="setup: only set up the Car Thing")
    parser.add_argument("--no-wait", action="store_true", help="setup: don't wait for the Car Thing to appear")
    parser.add_argument("-v", "--verbose", action="store_true", help="debug logging")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if (args.device_only or args.no_wait) and args.command != "setup":
        parser.error("--device-only/--no-wait only apply to `setup`")
    if args.no_device and args.command != "serve":
        parser.error("--no-device only applies to `serve`")
    if args.discord_mock and args.command != "serve":
        parser.error("--discord-mock only applies to `serve`")

    # The server logs at INFO for the journal; interactive commands (setup, doctor, …) print
    # their own ✓/✗ lines, so library INFO logs would just be noise there.
    quiet = args.command in ("setup", "doctor", "uninstall-device")
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else (logging.WARNING if quiet else logging.INFO),
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    if not args.verbose:
        logging.getLogger("aiohttp.access").setLevel(logging.WARNING)

    cmd = args.command
    if cmd == "setup":
        return _setup_call("run_setup", port=args.port, device_only=args.device_only,
                           no_wait=args.no_wait, wait=not args.no_wait)
    if cmd == "doctor":
        return _setup_call("run_doctor", port=args.port)
    if cmd == "uninstall-device":
        return _device_call("uninstall_device")
    if cmd == "install-loader":
        return _device_call("install_loader", args.port, **_sleepd_kwargs())
    if cmd == "install-sleepd":
        return _device_call("install_sleepd", args.port, **_sleepd_kwargs())
    try:
        return asyncio.run(serve(args.port, use_device=not args.no_device, discord_mock=args.discord_mock)) or 0
    except KeyboardInterrupt:
        return 0


if __name__ == "__main__":
    sys.exit(main())
