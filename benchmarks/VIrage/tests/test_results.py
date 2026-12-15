"""Frame statistics, background load and exit codes, on fixed data."""

import csv
import io
import json
import os
import queue
import re
from argparse import Namespace

import pytest

from virage import record


def test_interval_statistics():
    summary = record.summarize_intervals({"a": [float(n) for n in range(1, 101)], "b": [500.0]})
    assert summary["swap_chain"] == "a"
    assert summary["samples"] == 100
    assert summary["fps_mean"] == pytest.approx(1000 * 100 / 5050)
    assert summary["frametime_p50_ms"] == 50
    assert summary["frametime_p95_ms"] == 95
    assert summary["frametime_p99_ms"] == 99
    assert record.summarize_intervals({}) is None


def test_only_intervals_inside_a_pass_count(tmp_path):
    raw, output = tmp_path / "presents.csv", tmp_path / "frames.csv"
    # 1 MHz clock: one frame before the passes, three in each pass, a long gap
    # between them, a line of another program and one cut short by a crash.
    ticks = [5_000, 10_000, 20_000, 40_000, 900_000, 910_000, 920_000]
    rows = [f"{tick},1000000,A" for tick in ticks] + ["garbage", "930"]
    raw.write_text("\n".join(["qpc_ticks,qpc_hz,swap_chain", *rows]), encoding="ascii")
    ms = 1_000_000
    windows = [(1, "flight_1", 10 * ms, 50 * ms), (2, "flight_1", 900 * ms, 950 * ms)]
    summary = record.capture_summary(raw, output, windows)
    assert summary["samples"] == 4
    assert summary["passes"][1]["fps_mean"] == pytest.approx(2000 / 30)
    assert summary["passes"][2]["fps_mean"] == pytest.approx(100)
    with output.open(newline="", encoding="ascii") as data:
        frames = list(csv.DictReader(data))
    assert [row["frametime_ms"] for row in frames] == ["", "10.0", "20.0", "", "10.0", "10.0"]


def test_no_frames_gives_no_summary(tmp_path):
    missing = tmp_path / "presents.csv"
    assert record.capture_summary(missing, tmp_path / "frames.csv", [(1, "x", 0, 1)]) is None


@pytest.mark.parametrize(("gpu", "overloaded"), [(15, False), (25, True)])
def test_background_load_leaves_out_the_game(gpu, overloaded):
    game = 4242
    data = {
        "cpu": [
            {"IDProcess": game, "Name": "game", "PercentProcessorTime": 100 * os.cpu_count()},
            {"IDProcess": 7, "Name": "other", "PercentProcessorTime": 5 * os.cpu_count()},
        ],
        "gpu": [
            {"Name": f"pid_{game}_engtype_3D", "UtilizationPercentage": 99},
            {"Name": "pid_7_engtype_3D", "UtilizationPercentage": gpu},
            {"Name": "pid_8_engtype_3D", "UtilizationPercentage": 10**9},
        ],
    }
    monitor = object.__new__(record.LoadMonitor)
    monitor.process = Namespace(pid=1)
    monitor.rows = queue.Queue()
    monitor.rows.put((123, json.dumps(data)))
    monitor.log_file = io.StringIO()
    limits = Namespace(max_background_cpu=15, max_background_gpu=20)
    entry = monitor.sample("capture", limits, game)
    assert entry["overloaded"] is overloaded
    assert entry["background_cpu_percent"] == pytest.approx(5)
    assert entry["background_gpu_busiest_engine_percent"] == gpu
    assert entry["invalid_gpu_counters"] == 1


def test_slow_counters_are_awaited_once(monkeypatch):
    waits = []

    class Rows:
        def get(self, timeout):
            waits.append(timeout)
            if len(waits) == 3:
                raise queue.Empty
            return (1, '{"cpu": [], "gpu": []}')

    monitor = object.__new__(record.LoadMonitor)
    monitor.process, monitor.rows, monitor.log_file = Namespace(pid=1), Rows(), io.StringIO()
    limits = Namespace(max_background_cpu=15, max_background_gpu=20, idle_timeout=30)
    monitor.wait_for_idle(limits)
    with pytest.raises(record.RunFailure, match="stopped responding"):
        monitor.sample("capture", limits)
    assert waits == [60, 12, 12]


def test_exit_codes_match_the_documentation():
    text = (record.ROOT / "docs/failures.md").read_text(encoding="utf-8")
    documented = {name: int(code) for code, name in re.findall(r"^\| (\d+) \| `(\w+)`", text, re.M)}
    # The one code documented by its status instead of a failure.code.
    assert documented | {"contaminated": 3} == record.EXIT_CODES
    for code, number in record.EXIT_CODES.items():
        assert record.exit_code({"status": "failed", "failure": {"code": code}}) == number
    assert record.exit_code({"status": "complete"}) == 0
    assert record.exit_code({"status": "contaminated"}) == 3
    assert record.exit_code({"status": "cancelled"}) == 4
