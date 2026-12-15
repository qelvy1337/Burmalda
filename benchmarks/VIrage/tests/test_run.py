"""Whole runs of record.py against a fake port: no game, no ScriptHook."""

import json
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

from virage import record

FAKE_PORT = Path(__file__).with_name("fake_port.py")


class FakeMonitor:
    """Background load as the test wants it, instead of the PC's own."""

    process = None
    overloaded = False
    interrupt = False

    def __init__(self, log_file, errors):
        pass

    def wait_for_idle(self, args):
        pass

    def sample(self, phase, args, *exclude):
        if self.interrupt:
            raise KeyboardInterrupt
        time.sleep(0.02)
        return {"qpc_ns": time.perf_counter_ns(), "overloaded": self.overloaded}


@pytest.fixture
def launch(tmp_path, monkeypatch, write_track):
    """Run record.py's command line; returns its exit code and run.json."""
    files = {
        name: tmp_path / name
        for name in (
            "port/victory.exe",
            "game/game.exe",
            "tools/shvi/shvi_core.dll",
            "tools/shvi/plugins/hello_engine.asi",
            "tools/shvi/natives/1794606036.json",
            "tools/shvi/scenarios/benchmark_flyover.asi",
            "tools/shvi/revision.txt",
            "title/saves/slot/save.dat",
        )
    }
    for path in files.values():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("revision\npatch\n", encoding="utf-8")
    port = files["port/victory.exe"].resolve()
    real_popen = subprocess.Popen
    games = []

    def popen(command, **options):
        assert command[0] == port
        games.append(real_popen([sys.executable, FAKE_PORT, *command[1:]], **options))
        return games[-1]

    def start(mode, *extra):
        monkeypatch.setenv("FAKE_PORT_MODE", mode)
        arguments = {
            "--executable": port,
            "--game": files["game/game.exe"],
            "--tools": tmp_path / "tools",
            "--runs": tmp_path / "runs",
            "--track": write_track(),
            "--save": tmp_path / "title/saves",
        }
        line = [str(part) for pair in arguments.items() for part in pair]
        monkeypatch.setattr(sys, "argv", ["record.py", *line, *extra])
        code = record.main()
        [report] = (tmp_path / "runs").glob("*/run.json")
        assert all(game.poll() is not None for game in games), "the game was left running"
        return code, json.loads(report.read_text(encoding="utf-8"))

    monkeypatch.setattr(record, "LoadMonitor", FakeMonitor)
    monkeypatch.setattr(record.subprocess, "Popen", popen)
    return start


def speed_up_timeouts(monkeypatch, factor):
    clock = SimpleNamespace(
        monotonic=lambda: time.monotonic() * factor,
        perf_counter_ns=time.perf_counter_ns,
        sleep=time.sleep,
    )
    monkeypatch.setattr(record, "time", clock)


def test_complete_run(launch):
    code, report = launch("complete")
    assert (code, report["status"]) == (0, "complete"), report.get("reason")
    assert [entry["status"] for entry in report["passes"]] == ["complete", "complete"]
    assert report["summary"]["fps_mean"] == pytest.approx(100)
    assert report["summary"]["fps_mean_of_passes"] == pytest.approx(100)
    assert len(report["track"]["sha256"]) == len(report["save_sha256"]) == 64


def test_background_load_contaminates_the_run(launch, monkeypatch):
    monkeypatch.setattr(FakeMonitor, "overloaded", True)
    code, report = launch("loaded")
    assert (code, report["status"]) == (3, "contaminated"), report.get("reason")


@pytest.mark.parametrize(
    ("mode", "number", "name"),
    [
        ("scenario_error", 10, "scenario_error"),
        ("crash", 13, "game_exited"),
        ("save_failed", 15, "save_failed"),
        ("skipped_event", 17, "scenario_mismatch"),
        ("no_frames", 18, "frame_data"),
    ],
)
def test_failed_run(launch, mode, number, name):
    code, report = launch(mode)
    assert (code, report["status"]) == (number, "failed"), report.get("reason")
    assert report["failure"]["code"] == name
    if mode == "scenario_error":
        assert report["failure"]["event"] == "camera_not_on_route"
    if mode == "crash":
        # What finished before the crash stays usable.
        assert report["failure"]["game_exit_code"] == 7
        assert report["failure"]["pass"] == 2
        assert [entry["status"] for entry in report["passes"]] == ["complete", "failed"]
        assert report["passes"][0]["summary"]["fps_mean"] == pytest.approx(100)


def test_frozen_game(launch, monkeypatch):
    speed_up_timeouts(monkeypatch, 10)
    code, report = launch("stall")
    assert (code, report["failure"]["code"]) == (14, "frames_stalled"), report["reason"]


def test_game_that_never_starts_the_flight(launch):
    code, report = launch("silent", "--startup-timeout", "1")
    assert (code, report["failure"]["code"]) == (11, "startup_timeout"), report["reason"]


def test_interrupted_by_the_operator(launch, monkeypatch):
    monkeypatch.setattr(FakeMonitor, "interrupt", True)
    code, report = launch("silent")
    assert (code, report["status"]) == (4, "cancelled")


def test_unknown_track_is_a_usage_error():
    result = subprocess.run(
        [sys.executable, record.ROOT / "record.py", "--executable", "x", "--game", "x"]
        + ["--track", "no-such-track"],
        capture_output=True,
    )
    assert result.returncode == 2
