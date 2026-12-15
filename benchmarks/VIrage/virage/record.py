"""Run a local benchmark and record raw frame data, load and external metrics."""

import argparse
import csv
import ctypes
import hashlib
import json
import math
import os
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
from collections import Counter
from datetime import UTC, datetime
from itertools import pairwise
from pathlib import Path
from uuid import uuid4

from virage.track_config import camera_path_csv, read_track

# True in virage.exe, the runner packaged with its own Python.
PACKAGED = getattr(sys, "frozen", False)


def find_root():
    """The folder with tracks/ and sample-load.ps1: next to virage.exe, in the
    installed package, or the checkout."""
    if PACKAGED:
        return Path(sys.executable).resolve().parent
    package = Path(__file__).resolve().parent
    return package if (package / "tracks").is_dir() else package.parent


ROOT = find_root()
# Releases come with the tools; in a checkout prepare_tools.py builds them.
DEFAULT_TOOLS = ROOT / "tools" if (ROOT / "tools").is_dir() else Path("local/tools")
# Settings the runner gives the port, as VICTORY_<NAME> and KELVAROQ_<NAME>.
# What --title-settings copies next to the save: the game's settings, and the profile's
# settings kept among the player's saves (the legal notices accepted, the language...).
TITLE_SETTINGS = ("settings.ini", "storage/settings")
PROFILE_SETTINGS = "saves/*/*/SettingsProfileSettings~*"


def title_settings_files(root):
    """What --title-settings takes from `root`, as paths relative to it."""
    names = [Path(name) for name in TITLE_SETTINGS if (root / name).exists()]
    return names + sorted(path.relative_to(root) for path in root.glob(PROFILE_SETTINGS))


PORT_SETTINGS = ("GAME_DIR", "LOAD_DLLS", "DATA_DIR", "CACHE_DIR", "KEYS", "KEYS_FILE")
TRACKS = ROOT / "tracks"

# Process exit codes and `run.json` `failure.code` values. Hosts rely on them:
# docs/failures.md is the contract, and a published number keeps its meaning.
EXIT_CODES = {
    "internal": 1,
    "usage": 2,
    "contaminated": 3,
    "cancelled": 4,
    "scenario_error": 10,
    "startup_timeout": 11,
    "scenario_timeout": 12,
    "game_exited": 13,
    "frames_stalled": 14,
    "save_failed": 15,
    "host_busy": 16,
    "scenario_mismatch": 17,
    "frame_data": 18,
    "tooling": 19,
}


class RunFailure(RuntimeError):
    """A failure with a stable code; `details` are added to `run.json` `failure`."""

    def __init__(self, code, message, **details):
        super().__init__(message)
        self.failure = {"code": code, **details}


def exit_code(report):
    status = report["status"]
    if status == "complete":
        return 0
    if status == "failed":
        return EXIT_CODES[report.get("failure", {}).get("code", "internal")]
    return EXIT_CODES.get(status, EXIT_CODES["internal"])


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def tree_digest(root):
    entries = [
        (path.relative_to(root).as_posix(), digest(path))
        for path in sorted(root.rglob("*"))
        if path.is_file()
    ]
    if not entries:
        raise ValueError(f"Empty save snapshot: {root}")
    return hashlib.sha256(json.dumps(entries).encode("utf-8")).hexdigest()


def save_report(path, report):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    temporary.replace(path)


def check_file(path):
    resolved = path.resolve(strict=True)
    if not resolved.is_file():
        raise ValueError(f"Expected a file: {resolved}")
    return resolved


def terminate(process):
    if process and process.poll() is None:
        process.terminate()
        process.wait(timeout=10)


def summarize_intervals(intervals):
    if not intervals:
        return None
    chain = max(intervals, key=lambda key: len(intervals[key]))
    samples = sorted(intervals[chain])

    def percentile(fraction):
        return samples[math.ceil(fraction * len(samples)) - 1]

    return {
        "swap_chain": chain,
        "samples": len(samples),
        "fps_mean": 1000 * len(samples) / sum(samples),
        "frametime_p50_ms": percentile(0.50),
        "frametime_p95_ms": percentile(0.95),
        "frametime_p99_ms": percentile(0.99),
    }


def capture_summary(raw_path, output, windows):
    """Frame intervals inside the passes' measured windows.

    `windows` lists `(pass, phase, begin_ns, end_ns)`. Frames outside every
    window (loading, moving between passes) are left out. An interval counts
    for a pass only when both frames are in that pass, and for a phase only
    when both are in that phase.
    """
    if not raw_path.is_file() or not windows:
        return None
    origin = windows[0][2]
    passes = {}
    phases = {}
    overall = {}
    previous = {}
    with (
        raw_path.open(encoding="ascii", newline="") as data,
        output.open("w", newline="", encoding="ascii") as result,
    ):
        writer = csv.writer(result)
        writer.writerow(
            (
                "elapsed_seconds",
                "qpc_ticks",
                "qpc_hz",
                "swap_chain",
                "frametime_ms",
                "pass",
                "phase",
            )
        )
        for row in csv.DictReader(data):
            try:
                ticks, frequency = int(row["qpc_ticks"]), int(row["qpc_hz"])
                chain = row["swap_chain"]
                if frequency <= 0 or not chain:
                    continue
            except (KeyError, ValueError, TypeError):
                continue
            timestamp = ticks * 1_000_000_000 // frequency
            where = next(
                (
                    (index, phase)
                    for index, phase, begin, end in windows
                    if begin <= timestamp < end
                ),
                None,
            )
            if where is None:
                previous.pop(chain, None)
                continue
            index, phase = where
            last_ticks, last_where = previous.get(chain, (ticks, None))
            previous[chain] = (ticks, where)
            same_pass = last_where is not None and last_where[0] == index
            interval = (
                (ticks - last_ticks) * 1000 / frequency
                if same_pass and ticks > last_ticks
                else None
            )
            writer.writerow(
                ((timestamp - origin) / 1e9, ticks, frequency, chain, interval, index, phase)
            )
            if interval is not None:
                overall.setdefault(chain, []).append(interval)
                passes.setdefault(index, {}).setdefault(chain, []).append(interval)
                if last_where == where:
                    phases.setdefault(index, {}).setdefault(phase, {}).setdefault(chain, []).append(
                        interval
                    )
    summary = summarize_intervals(overall)
    if summary is None:
        return None
    summary["passes"] = {}
    for index in sorted({w[0] for w in windows}):
        names = [phase for i, phase, _, _ in windows if i == index]
        entry = summarize_intervals(passes.get(index, {}))
        if entry:
            entry["phases"] = {
                name: summarize_intervals(phases.get(index, {}).get(name, {})) for name in names
            }
        summary["passes"][index] = entry
    return summary


def isolate_children():
    """Keep PyInstaller's own settings from the game: processes inherit its DLL search
    folder, so the game could load the packaged Python's DLLs instead of its own."""
    ctypes.windll.kernel32.SetDllDirectoryW(None)
    for name in [name for name in os.environ if name.upper().startswith("_PYI_")]:
        del os.environ[name]


class LoadMonitor:
    # Windows can take long to start its counters the first time after a boot.
    FIRST_SAMPLE_SECONDS = 60
    SAMPLE_SECONDS = 12
    started = False

    def __init__(self, log_file, errors):
        self.process = subprocess.Popen(
            [
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                (ROOT / "sample-load.ps1").read_text(encoding="utf-8"),
            ],
            stdout=subprocess.PIPE,
            stderr=errors,
            encoding="utf-8",
            errors="replace",
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        self.rows = queue.Queue()
        self.log_file = log_file
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        with self.process.stdout as output:
            for row in output:
                self.rows.put((time.perf_counter_ns(), row))
        self.rows.put(None)

    def sample(self, phase, args, *exclude):
        excluded = {os.getpid(), self.process.pid, *exclude}
        try:
            received = self.rows.get(
                timeout=self.SAMPLE_SECONDS if self.started else self.FIRST_SAMPLE_SECONDS
            )
        except queue.Empty as error:
            raise RunFailure("tooling", "Windows load counters stopped responding") from error
        if received is None:
            raise RunFailure("tooling", "Windows load counters unavailable; see load.stderr.log")
        self.started = True
        timestamp, line = received
        data = json.loads(line)
        processes = [row for row in data["cpu"] if row["IDProcess"] not in excluded]
        cpu = sum(row["PercentProcessorTime"] for row in processes) / (os.cpu_count() or 1)
        engines = Counter()
        gpu_processes = Counter()
        invalid_gpu_counters = 0
        for row in data["gpu"]:
            match = re.fullmatch(r"pid_(\d+)_(.+)", row["Name"])
            if match and int(match[1]) not in excluded:
                pid, engine = match.groups()
                value = row["UtilizationPercentage"]
                if not 0 <= value <= 100:
                    invalid_gpu_counters += 1
                    continue
                engines[engine] += value
                gpu_processes[pid] = max(gpu_processes[pid], value)
        gpu = max(engines.values(), default=0)
        overloaded = cpu > args.max_background_cpu or gpu > args.max_background_gpu
        entry = {
            "qpc_ns": timestamp,
            "phase": phase,
            "overloaded": overloaded,
            "background_cpu_percent": cpu,
            "background_gpu_busiest_engine_percent": gpu,
            "invalid_gpu_counters": invalid_gpu_counters,
            "top_cpu": sorted(processes, key=lambda row: row["PercentProcessorTime"], reverse=True)[
                :5
            ],
            "top_gpu": gpu_processes.most_common(5),
        }
        self.log_file.write(json.dumps(entry) + "\n")
        self.log_file.flush()
        return entry

    def wait_for_idle(self, args):
        deadline = None
        quiet = 0
        while deadline is None or time.monotonic() < deadline:
            entry = self.sample("preflight", args)
            if deadline is None:
                # Starting the counters does not count as waiting for the PC to be idle.
                deadline = time.monotonic() + args.idle_timeout
            quiet = 0 if entry["overloaded"] else quiet + 1
            if quiet >= 2:
                return
        raise RunFailure("host_busy", "Background CPU/GPU load stayed above limits; see load.jsonl")


FLIGHT_WEATHER = {"sunny": 0x614A1F91, "overcast": 0xBB898D2D, "fog": 0xD61BDE01}
PASS_EVENTS = (
    ("setup", "teleport"),
    ("phase", "warmup"),
    ("phase", "flight"),
    ("checkpoint", "quarter"),
    ("checkpoint", "half"),
    ("checkpoint", "three_quarters"),
    ("finish", "flyover"),
)
# Longest a pass may take to reach its start and warm up after the previous one ends.
PASS_TRANSITION_SECONDS = 90
# Typical times outside the flights, for the announced duration only: measured on one
# PC at about 80 s to load the save and 21 s to reach and warm up each pass.
TYPICAL_LOAD_SECONDS = 80
TYPICAL_PASS_SETUP_SECONDS = 21


def expected_duration(passes):
    """What to tell the user before the game starts."""
    flights = sum(settings.seconds for settings in passes)
    total = flights + TYPICAL_LOAD_SECONDS + TYPICAL_PASS_SETUP_SECONDS * len(passes)
    return (
        f"Expected duration: about {max(1, round(total / 60))} min, "
        f"of which {flights // 60} min {flights % 60:02d} s of measured flight"
    )


def expected_events(count):
    """The plugin's events for a session of `count` passes, in order."""
    events = [("anchor", "player")]
    for index in range(1, count + 1):
        events += [("pass", str(index)), *PASS_EVENTS]
    return [*events, ("finish", "session")]


def event_time(event):
    ticks, frequency = event["qpc_ticks"], event["qpc_hz"]
    if not isinstance(ticks, int) or not isinstance(frequency, int) or ticks <= 0 or frequency <= 0:
        raise RunFailure("scenario_mismatch", "Invalid scenario timestamp")
    return ticks * 1_000_000_000 // frequency


def pass_windows(entry, end):
    """`(phase, begin_ns, end_ns)` for each measured quarter of one pass."""
    starts = [
        (event["name"], event_time(event))
        for event in entry["events"]
        if event["event"] in {"phase", "checkpoint"} and event["name"] != "warmup"
    ]
    if entry["id"].startswith("flyover-"):
        starts = [(f"flight_{index}", time) for index, (_, time) in enumerate(starts, 1)]
    return [
        (name, start, next_start)
        for (name, start), next_start in zip(
            starts, [start for _, start in starts[1:]] + [end], strict=False
        )
    ]


# The title screen can appear after the launch input has already fired, so it is
# repeated at this interval until the game starts loading.
LAUNCH_RETRY_SECONDS = 10


def game_is_loading(hook_log):
    """True once ScriptHook has seen the game link a script: the title screen is behind."""
    try:
        return b"script linked " in hook_log.read_bytes()
    except OSError:
        return False


def press_enter(run):
    with (run / "flight-input.txt").open("a", encoding="ascii") as keys:
        keys.write("Enter 0.200 0.000\n")


def nudge_camera(run):
    """A short right-stick tap left then right (J, L): input the game counts as the player's."""
    with (run / "flight-input.txt").open("a", encoding="ascii") as keys:
        keys.write("J 0.150 0.000\nL 0.150 0.150\n")


class SaveWatch:
    """Notices when Victory fails to write a game save.

    The game then shows a "save failed" screen that waits for a button and
    covers the scene, so frames measured from then on are not the flight.
    """

    MARKER = b"xgamesave: game save dir="

    def __init__(self, log):
        self.log = log
        self.offset = 0
        self.rest = b""

    def failure(self):
        try:
            with self.log.open("rb") as file:
                file.seek(self.offset)
                data = self.rest + file.read()
        except OSError:
            return None
        self.offset += len(data) - len(self.rest)
        lines = data.split(b"\n")
        self.rest = lines.pop()
        for line in lines:
            if self.MARKER in line:
                return line[line.index(self.MARKER) :].decode("utf-8", "replace").strip()
        return None


def wait_for_scenario(game, run, args, passes, monitor, report):
    """Follow the plugin through every pass. True when background load disturbed a capture."""
    order = expected_events(len(passes))
    event_file = run / "scenario.jsonl"
    frame_file = run / "presents.csv"
    events = report["scenario"]["events"]
    entries = report["passes"]
    current = None
    samples = []
    frame_bytes = 0
    last_frame_change = time.monotonic()
    deadline = time.monotonic() + args.startup_timeout
    waiting_for = "the game to load"
    saves = SaveWatch(run / "victory.log")
    loading = False
    next_press = time.monotonic() + 2 * LAUNCH_RETRY_SECONDS
    # The game cuts to its idle camera after ~80 s without player input, and the
    # moves between passes count as none: tap the camera stick all session long,
    # from the moment the save is loaded.
    nudge = min((s.camera_nudge_s for s in passes if s.camera_nudge_s), default=None)
    next_nudge = None
    while time.monotonic() < deadline:
        if not loading and not events:
            loading = game_is_loading(run / "shvi/shvi.log")
            if not loading and time.monotonic() >= next_press:
                press_enter(run)
                report["scenario"]["launch_retries"] += 1
                next_press = time.monotonic() + LAUNCH_RETRY_SECONDS
        # Read what the plugin wrote before looking at the process, so a crash
        # still leaves the passes that finished before it recorded as such.
        exited = game.poll() is not None
        if event_file.is_file():
            lines = event_file.read_text(encoding="utf-8").rpartition("\n")[0].splitlines()
            for line in lines[len(events) :]:
                event = json.loads(line)
                kind, name = event["event"], event["name"]
                timestamp = event_time(event)
                if kind == "error":
                    events.append(event)
                    if current is not None:
                        entries[current]["events"].append(event)
                    raise RunFailure(
                        "scenario_error", f"ScriptHook {args.scenario} failed: {name}", event=name
                    )
                expected = (
                    ("setup", "teleport") if (kind, name) == ("setup", "spawn") else (kind, name)
                )
                if len(events) >= len(order) or expected != order[len(events)]:
                    raise RunFailure(
                        "scenario_mismatch", f"Unexpected {args.scenario} event: {kind}/{name}"
                    )
                if events and timestamp <= event_time(events[-1]):
                    raise RunFailure("scenario_mismatch", f"Out-of-order {args.scenario} timestamp")
                events.append(event)
                if kind == "pass":
                    current = int(name) - 1
                    entries[current]["status"] = "running"
                elif current is not None and (kind, name) != ("finish", "session"):
                    entries[current]["events"].append(event)
                label = f"pass {current + 1}/{len(passes)} " if current is not None else ""
                print(f"{args.scenario.capitalize()}: {label}{kind} {name}", flush=True)
                if kind == "anchor" and args.anchor is not None:
                    if math.dist(args.anchor, event["position"]) > args.anchor_radius:
                        raise RunFailure(
                            "scenario_mismatch",
                            f"Save loaded at {event['position']}; expected within "
                            f"{args.anchor_radius:g} m of {args.anchor}",
                        )
                if name == "flight":
                    settings = passes[current]
                    entries[current]["capture_start_qpc_ns"] = timestamp
                    report.setdefault("capture_start_qpc_ns", timestamp)
                    report["status"] = "recording"
                    last_frame_change = time.monotonic()
                    deadline = last_frame_change + settings.seconds + 12
                    waiting_for = f"pass {current + 1} to finish"
                if (kind, name) == ("finish", "flyover"):
                    entry = entries[current]
                    entry["capture_end_qpc_ns"] = timestamp
                    report["capture_end_qpc_ns"] = timestamp
                    windows = pass_windows(entry, timestamp)
                    expected_seconds = passes[current].seconds / len(windows)
                    if any(
                        abs((finish - begin) / 1e9 - expected_seconds) > 1
                        for _, begin, finish in windows
                    ):
                        raise RunFailure(
                            "scenario_mismatch",
                            f"Pass {current + 1}: phase duration outside the 1 s tolerance",
                        )
                    begin = entry["capture_start_qpc_ns"]
                    disturbed = any(
                        sample["overloaded"] and begin <= sample["qpc_ns"] < timestamp
                        for sample in samples
                    )
                    entry["status"] = "contaminated" if disturbed else "complete"
                    deadline = time.monotonic() + PASS_TRANSITION_SECONDS
                    last = current + 1 == len(passes)
                    waiting_for = "the session to end" if last else f"pass {current + 2} to start"
                if (kind, name) == ("finish", "session"):
                    save_report(run / "run.json", report)
                    return any(entry["status"] == "contaminated" for entry in entries)
            save_report(run / "run.json", report)
        if exited:
            raise RunFailure(
                "game_exited",
                f"Victory exited during {args.scenario} ({game.returncode})",
                game_exit_code=game.returncode,
            )
        if nudge and events:
            now = time.monotonic()
            if next_nudge is None:
                next_nudge = now + nudge
            elif now >= next_nudge:
                nudge_camera(run)
                next_nudge = now + nudge
        if failure := saves.failure():
            report["save_failure"] = failure
            raise RunFailure(
                "save_failed",
                "Victory could not write a game save; the game's save-failed screen "
                f"blocks the run ({failure[:160]}). See docs/troubleshooting.md",
            )
        phase = "capture" if "capture_start_qpc_ns" in report else "startup"
        if phase == "capture":
            try:
                current_bytes = frame_file.stat().st_size
            except FileNotFoundError:
                current_bytes = 0
            now = time.monotonic()
            if current_bytes != frame_bytes:
                frame_bytes = current_bytes
                last_frame_change = now
            elif now - last_frame_change >= 12:
                if passes[current].flight_trace:
                    report["hang_dump"] = write_hang_dump(game.pid, run / "flight-hang.dmp")
                    if "file" in report["hang_dump"]:
                        time.sleep(2)
                        if game.poll() is None:
                            report["hang_dump_followup"] = write_hang_dump(
                                game.pid, run / "flight-hang-followup.dmp"
                            )
                raise RunFailure(
                    "frames_stalled", f"No frames presented for 12 s during {args.scenario}"
                )
        samples.append(monitor.sample(phase, args, game.pid))
    raise RunFailure(
        "scenario_timeout" if "capture_start_qpc_ns" in report else "startup_timeout",
        f"{args.scenario.capitalize()} timed out waiting for {waiting_for}; "
        "see scenario.jsonl and shvi/shvi.log",
    )


def write_hang_dump(pid, path):
    import msvcrt
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    dbghelp = ctypes.WinDLL("Dbghelp", use_last_error=True)
    kernel.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
    dump = dbghelp.MiniDumpWriteDump
    dump.argtypes = (
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.HANDLE,
        wintypes.DWORD,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    )
    dump.restype = wintypes.BOOL
    process = kernel.OpenProcess(0x0450, False, pid)  # QUERY_INFORMATION | VM_READ | DUP_HANDLE
    if not process:
        return {"error": ctypes.get_last_error()}
    try:
        with path.open("wb") as file:
            flags = 0x1004  # MiniDumpWithThreadInfo | MiniDumpWithHandleData
            succeeded = dump(
                process, pid, msvcrt.get_osfhandle(file.fileno()), flags, None, None, None
            )
            error = ctypes.get_last_error()
    finally:
        kernel.CloseHandle(process)
    return {"file": path.name} if succeeded else {"error": error}


def run_wpr(instance, *arguments, timeout):
    executable = Path(os.environ["SystemRoot"]) / "System32" / "wpr.exe"
    result = subprocess.run(
        [executable, *arguments, "-instancename", instance],
        capture_output=True,
        text=True,
        errors="replace",
        timeout=timeout,
        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP,
    )
    if result.returncode:
        detail = (result.stdout + result.stderr).strip()
        raise RuntimeError(f"WPR {arguments[0]} failed: {detail or result.returncode}")


def pass_report(index, settings):
    """What run.json says about one pass before it runs."""
    points = [settings.flight_start, *settings.flight_via, settings.flight_end]
    length = sum(math.dist(a, b) for a, b in pairwise(points))
    if settings.flight_path is not None:
        samples = settings.flight_path
        length = sum(math.dist(a[1:4], b[1:4]) for a, b in pairwise(samples))
    route = {
        "start": settings.flight_start,
        "end": settings.flight_end,
        "hour": settings.flight_hour,
        "step_ms": settings.flight_step_ms,
        "motion": settings.flight_motion,
        "target_speed_mps": length / settings.seconds,
    }
    for setting in ("via", "hour_after_half", "weather", "weather_after_half"):
        value = getattr(settings, f"flight_{setting}")
        if value is not None:
            route[setting] = value
    if settings.flight_hour_changes:
        route["hour_changes"] = [list(change) for change in settings.flight_hour_changes]
    if settings.requested_speed_mps is not None:
        route["requested_speed_mps"] = settings.requested_speed_mps
    if settings.densities:
        route.update(settings.densities)
    if settings.flight_motion == "actor":
        route.update(altitude_agl_m=[3, 30], route_tolerance_m=6, checkpoint_tolerance_m=2)
    elif settings.flight_motion == "camera":
        route.update(route_tolerance_m=6, checkpoint_tolerance_m=2)
    if settings.flight_path is not None:
        route["path"] = {
            "sha256": hashlib.sha256(camera_path_csv(samples)).hexdigest(),
            "samples": len(samples),
        }
    entry = {
        "index": index,
        "name": settings.pass_name,
        "id": "camera-path-v1"
        if settings.flight_path is not None
        else {"actor": "actor-flyover-v1", "camera": "camera-flyover-v1"}.get(
            settings.flight_motion, "flyover-v4"
        ),
        "requested_seconds": settings.seconds,
        "route": route,
    }
    if hasattr(settings, "part"):
        entry.update(part=settings.part, part_sha256=settings.part_sha256)
    if settings.camera_nudge_s:
        entry["camera_nudge_s"] = settings.camera_nudge_s
    if settings.flight_trace:
        entry["trace"] = True
    entry.update(status="not_run", events=[])
    return entry


def pass_environment(index, settings, run):
    """The plugin's settings for pass `index`, as BENCHMARK_P<index>_<NAME>. A camera
    path from the track is written to `run` for the plugin to read."""
    values = {
        "SCENARIO_SECONDS": settings.seconds,
        "FLIGHT_START": " ".join(map(str, settings.flight_start)),
        "FLIGHT_END": " ".join(map(str, settings.flight_end)),
        "FLIGHT_TRACE": int(bool(settings.flight_trace)),
        # The plugin still has stationary, from-spawn and game-input routes; tracks keep them off.
        "FLIGHT_STATIONARY": 0,
        "FLIGHT_FROM_SPAWN": 0,
        "FLIGHT_INPUT": 0,
        "FLIGHT_INPUT_REPOSITION": 0,
        "FLIGHT_SMOOTH": int(settings.flight_motion in {"smooth", "actor", "camera"}),
        "FLIGHT_ACTOR": int(settings.flight_motion == "actor"),
        "FLIGHT_CAMERA": int(settings.flight_motion == "camera"),
        "FLIGHT_HOUR": settings.flight_hour,
        "FLIGHT_HOUR_AFTER_HALF": (
            settings.flight_hour
            if settings.flight_hour_after_half is None
            else settings.flight_hour_after_half
        ),
        "FLIGHT_WEATHER": FLIGHT_WEATHER.get(settings.flight_weather, 0),
        "FLIGHT_WEATHER_AFTER_HALF": FLIGHT_WEATHER.get(settings.flight_weather_after_half, 0),
        "FLIGHT_STEP_MS": settings.flight_step_ms,
    }
    if settings.flight_hour_changes:
        values["FLIGHT_HOUR_CHANGES"] = ";".join(
            f"{round(at * 1000)}:{hour}" for at, hour in settings.flight_hour_changes
        )
    if settings.flight_path is not None:
        path_file = run / f"p{index}-path.csv"
        path_file.write_bytes(camera_path_csv(settings.flight_path))
        values["FLIGHT_PATH"] = str(path_file)
    if settings.flight_via:
        values["FLIGHT_VIA"] = ";".join(" ".join(map(str, point)) for point in settings.flight_via)
    for name in ("pedestrian_density", "vehicle_density"):
        if name in settings.densities:
            values[f"FLIGHT_{name.upper()}"] = round(settings.densities[name] * 1000)
    return {f"BENCHMARK_P{index}_{key}": str(value) for key, value in values.items()}


def record(args, passes):
    """Launch the game once and run every pass of the track in it, in order."""
    executable = check_file(args.executable)
    game_exe = check_file(args.game)
    hook = args.tools.resolve() / "shvi"
    executable_digest = digest(executable)
    for name in (
        "shvi_core.dll",
        "plugins/hello_engine.asi",
        "natives/1794606036.json",
        "revision.txt",
    ):
        check_file(hook / name)
    hook_revision = (hook / "revision.txt").read_text(encoding="utf-8").splitlines()
    if len(hook_revision) != 2:
        raise ValueError("Refresh the ScriptHook runtime with prepare_tools.py")
    build = {
        "executable_sha256": executable_digest,
        "victory_sha256": executable_digest,
        "hook_revision": hook_revision[0],
        "hook_patch": hook_revision[1],
    }
    scenario_plugin = check_file(hook / "scenarios/benchmark_flyover.asi")
    save = args.save.resolve(strict=True) if args.save else None
    if save and (not save.is_dir() or save.name.lower() != "saves"):
        raise ValueError("--save must point to <Victory data>/<title id>/saves")
    title_settings = args.title_settings.resolve(strict=True) if args.title_settings else None
    if title_settings and not save:
        raise ValueError("--title-settings goes with --save")
    if title_settings and not title_settings_files(title_settings):
        raise ValueError(f"--title-settings: no game or profile settings in {title_settings}")
    output = args.runs.resolve()
    for source in (path.parent for path in (game_exe, save) if path):
        if output.is_relative_to(source):
            raise ValueError(
                "The runs directory must be outside the original game and title data folders"
            )
    first = passes[0]
    run = output / (datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ-") + uuid4().hex[:8])
    run.mkdir(parents=True)
    metrics_dir = run / "metrics"
    metrics_dir.mkdir()
    print(f"Run: {run}", flush=True)
    report = {
        "schema": 2,
        "id": run.name,
        "status": "starting",
        "requested_seconds": sum(settings.seconds for settings in passes),
        "build": build,
        "limits": {
            "background_cpu_percent": args.max_background_cpu,
            "background_gpu_engine_percent": args.max_background_gpu,
        },
        "frame_source": "ScriptHook VI DXGI Present/Present1 entry, dominant swap chain",
        "launch": {
            "launcher": "victory",
            "args": args.target_arg,
            "victory_args": args.target_arg,
            "title_args": args.title_arg,
            "environment_keys": sorted(first.port_environment),
        },
        "save_mode": "snapshot" if save else "launcher_default",
        "metrics": {"schema": 1, "directory": "metrics", "clock": "qpc_ns"},
        "track": {"name": first.track, "sha256": first.track_sha256},
        "scenario": {"expected_anchor": first.anchor, "events": []},
        "passes": [pass_report(index, settings) for index, settings in enumerate(passes, 1)],
    }
    if first.anchor is not None:
        report["scenario"]["expected_anchor_radius_m"] = first.anchor_radius
    thread_context = hook / "thread_context.txt"
    if thread_context.is_file():
        report["build"]["hook_thread_context"] = thread_context.read_text(encoding="utf-8").strip()
    if "VICTORY_WINDOW_MAX" in os.environ:
        report["launch"]["window_max"] = os.environ["VICTORY_WINDOW_MAX"]
    report_path = run / "run.json"
    raw_frames = run / "presents.csv"
    wpr_instance = None
    if args.wpr:
        report["diagnostic"] = True
        report["wpr"] = {"status": "pending"}
    save_report(report_path, report)
    game = monitor = None
    try:
        environment = {
            key: value
            for key, value in os.environ.items()
            # Settings from an earlier session in this shell must not reach the plugin.
            if not key.upper().startswith("BENCHMARK_")
        }
        environment.update(first.port_environment)
        environment.update(BENCHMARK_RUN_DIR=str(run), BENCHMARK_METRICS_DIR=str(metrics_dir))
        if save:
            original_hash = tree_digest(save)
            copy = run / "data" / save.parent.name / "saves"
            shutil.copytree(save, copy)
            if tree_digest(copy) != original_hash:
                raise RuntimeError("Save snapshot changed while being copied")
            report["save_sha256"] = original_hash
            if title_settings:
                # The game's and the profile's settings with the save, as Kelvaroq's
                # launcher does: without them the game opens on its first-launch
                # screens and the launch input starts a new game.
                copied = []
                for name in title_settings_files(title_settings):
                    source, target = title_settings / name, copy.parent / name
                    if source.is_dir():
                        shutil.copytree(source, target, dirs_exist_ok=True)
                        copied.append((name.as_posix(), tree_digest(target)))
                    else:
                        target.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copy2(source, target)
                        copied.append((name.as_posix(), digest(target)))
                report["title_settings_sha256"] = hashlib.sha256(
                    json.dumps(copied).encode("utf-8")
                ).hexdigest()
            environment["VICTORY_DATA_DIR"] = str(run / "data")
        shutil.copytree(hook, run / "shvi")
        (run / "shvi/plugins/hello_engine.asi").unlink()
        # A log left by an earlier use of the tools would read as this game loading.
        (run / "shvi/shvi.log").unlink(missing_ok=True)
        shutil.copy2(scenario_plugin, run / "shvi/plugins")
        environment.update(
            VICTORY_GAME_DIR=str(game_exe.parent),
            VICTORY_LOAD_DLLS=str(run / "shvi" / "shvi_core.dll"),
            BENCHMARK_SHVI_ROOT=str(run),
            BENCHMARK_FRAME_FILE=str(raw_frames),
            BENCHMARK_SCENARIO_STARTUP_TIMEOUT=str(args.startup_timeout),
            BENCHMARK_PASS_COUNT=str(len(passes)),
            # Lets ScriptHook run the actor flight's moves after the engine's physics
            # jobs (opt-in in the pinned fork); without it actor passes cannot move.
            BENCHMARK_POST_PHYSICS_TICK="1",
        )
        for index, settings in enumerate(passes, 1):
            environment.update(pass_environment(index, settings, run))
        launch_keys = "10:Enter"
        environment.update(VICTORY_CONTROLS="keyboard", VICTORY_KEYS=launch_keys)
        for setting in ("VICTORY_KEYS_FROM", "VICTORY_INPUT_REPLAY"):
            environment.pop(setting, None)
        (run / "flight-input.txt").touch()
        environment["VICTORY_KEYS_FILE"] = str(run / "flight-input.txt")
        report["scenario"]["launch_retries"] = 0
        if any(settings.camera_nudge_s for settings in passes):
            report["scenario"]["camera_nudge_s"] = min(
                settings.camera_nudge_s for settings in passes if settings.camera_nudge_s
            )
        report["scenario"]["launch_input"] = environment["VICTORY_KEYS"]
        if args.cache:
            environment["VICTORY_CACHE_DIR"] = str(args.cache.resolve())
        # Kelvaroq's engine takes the same command line and reads the same settings
        # under its own prefix: set both, so either port runs the track.
        for name in PORT_SETTINGS:
            if f"VICTORY_{name}" in environment:
                environment[f"KELVAROQ_{name}"] = environment[f"VICTORY_{name}"]
        with (
            (run / "load.jsonl").open("w", encoding="utf-8") as load_log,
            (run / "load.stderr.log").open("wb") as load_errors,
            (run / "victory.log").open("wb") as game_log,
        ):
            monitor = LoadMonitor(load_log, load_errors)
            monitor.wait_for_idle(args)
            if args.wpr:
                instance = f"VIrage-{run.name}"
                try:
                    run_wpr(
                        instance,
                        "-start",
                        "CPU",
                        "-start",
                        "DiskIO",
                        "-start",
                        "FileIO",
                        "-start",
                        "Handle",
                        "-filemode",
                        timeout=30,
                    )
                except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                    report["wpr"] = {"status": "failed", "error": str(error)}
                    raise RunFailure(
                        "tooling",
                        f"{error}\nRun --wpr from a Windows terminal opened as administrator.",
                    ) from error
                wpr_instance = instance
                report["wpr"]["status"] = "recording"
            command = [executable, "run", game_exe, "--execute", *args.target_arg]
            if args.title_arg:
                command += ["--", *args.title_arg]
            game = subprocess.Popen(
                command, env=environment, cwd=run, stdout=game_log, stderr=subprocess.STDOUT
            )
            disturbed = wait_for_scenario(game, run, args, passes, monitor, report)
            report["status"] = "contaminated" if disturbed else "complete"
    except KeyboardInterrupt:
        report.update(
            status="cancelled", reason="Interrupted by operator", failure={"code": "cancelled"}
        )
    except (ValueError, OSError, RuntimeError, subprocess.SubprocessError) as error:
        failure = getattr(error, "failure", {"code": "internal"})
        report.update(status="failed", reason=str(error), failure=failure)
    finally:
        for process in (game, monitor.process if monitor else None):
            try:
                terminate(process)
            except (OSError, subprocess.SubprocessError) as error:
                message = f"Cannot stop PID {process.pid}: {error}"
                report.setdefault("cleanup_errors", []).append(message)
                report.setdefault("reason", message)
                report.setdefault("failure", {"code": "tooling"})
                report["status"] = "failed"
        stopped = time.perf_counter_ns()
        for entry in report["passes"]:
            if entry["status"] == "running":
                # The pass the game was in when the session stopped.
                entry["status"] = "cancelled" if report["status"] == "cancelled" else "failed"
                if "failure" in report:
                    report["failure"]["pass"] = entry["index"]
                if "capture_start_qpc_ns" in entry:
                    entry["capture_end_qpc_ns"] = stopped
        if wpr_instance:
            trace = run / "diagnostics.etl"
            try:
                run_wpr(wpr_instance, "-stop", trace, "-skipPdbGen", timeout=180)
                if not trace.is_file():
                    raise RuntimeError("WPR finished without writing diagnostics.etl")
                report["wpr"] = {"status": "saved", "file": trace.name}
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                report["wpr"] = {"status": "failed", "error": str(error)}
                report.setdefault("reason", str(error))
                report.setdefault("failure", {"code": "tooling"})
                if report["status"] != "cancelled":
                    report["status"] = "failed"
                try:
                    run_wpr(wpr_instance, "-cancel", timeout=30)
                except (OSError, RuntimeError, subprocess.SubprocessError) as cleanup_error:
                    report["wpr"]["cleanup_error"] = str(cleanup_error)
        windows = [
            (entry["index"], phase, begin, end)
            for entry in report["passes"]
            if "capture_end_qpc_ns" in entry
            for phase, begin, end in pass_windows(entry, entry["capture_end_qpc_ns"])
        ]
        if windows:
            report["capture_end_qpc_ns"] = max(end for *_, end in windows)
            try:
                summary = capture_summary(raw_frames, run / "frames.csv", windows)
                if summary:
                    for entry in report["passes"]:
                        if pass_summary := summary["passes"].get(entry["index"]):
                            entry["summary"] = pass_summary
                    del summary["passes"]
                    finished = [entry for entry in report["passes"] if "summary" in entry]
                    if len(finished) == len(report["passes"]) and all(
                        entry["status"] in {"complete", "contaminated"} for entry in finished
                    ):
                        # Every pass counts the same, however many frames it rendered.
                        summary["fps_mean_of_passes"] = sum(
                            entry["summary"]["fps_mean"] for entry in finished
                        ) / len(finished)
                report["summary"] = summary
                if report["status"] in {"complete", "contaminated"}:
                    if not summary:
                        report.update(
                            status="failed",
                            reason="The frame producer did not record frame intervals",
                            failure={"code": "frame_data"},
                        )
                    elif not all(
                        "summary" in entry and all(entry["summary"]["phases"].values())
                        for entry in report["passes"]
                    ):
                        report.update(
                            status="failed",
                            reason="A scenario phase has no frame intervals",
                            failure={"code": "frame_data"},
                        )
            except (OSError, UnicodeError, csv.Error) as error:
                report.update(
                    status="failed",
                    reason=f"Cannot read frame data: {error}",
                    failure={"code": "frame_data"},
                )
        report["finished_utc"] = datetime.now(UTC).isoformat()
        save_report(report_path, report)
    print(f"{report['status']}: {report_path}")
    if report.get("reason"):
        print(report["reason"])
    return exit_code(report)


def main():
    if PACKAGED:
        isolate_children()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--executable",
        "--victory",
        type=Path,
        required=True,
        help="Port executable with hosted ScriptHook support",
    )
    parser.add_argument(
        "--game",
        type=Path,
        required=True,
        help="Main game executable in the original game directory",
    )
    parser.add_argument("--save", type=Path, help="Optional Victory reference snapshot")
    parser.add_argument(
        "--title-settings",
        type=Path,
        help="The title's data folder (<data>/<title id>) whose settings.ini and "
        "storage/settings go next to --save, so the game skips its first-launch screens",
    )
    parser.add_argument("--tools", type=Path, default=DEFAULT_TOOLS)
    parser.add_argument("--runs", type=Path, default=Path("runs"))
    parser.add_argument("--cache", type=Path, help="Override Victory's derived data directory")
    parser.add_argument(
        "--arg",
        "--victory-arg",
        dest="target_arg",
        action="append",
        default=[],
        help="Repeat with --arg=VALUE to pass arguments to the executable",
    )
    parser.add_argument(
        "--title-arg", action="append", default=[], help="Repeat with --title-arg=VALUE"
    )
    parser.add_argument("--track", required=True, help="Built-in track name or path to a TOML file")
    parser.add_argument("--wpr", action="store_true", help="Record a Windows ETW diagnostic trace")
    parser.add_argument("--startup-timeout", type=int, default=300)
    parser.add_argument("--idle-timeout", type=int, default=30)
    parser.add_argument("--max-background-cpu", type=float, default=15)
    parser.add_argument("--max-background-gpu", type=float, default=20)
    args = parser.parse_args()
    if args.startup_timeout < 1 or args.idle_timeout < 1:
        parser.error("Timeouts must be positive")
    if not all(0 <= value <= 100 for value in (args.max_background_cpu, args.max_background_gpu)):
        parser.error("Load limits must be percentages in [0, 100]")
    track = Path(args.track)
    if track.name == args.track and not track.suffix:
        track = TRACKS / f"{args.track}.toml"
    try:
        passes = read_track(track)
        environments = {tuple(sorted(s.port_environment.items())) for s in passes}
        if len(environments) > 1:
            raise ValueError(
                "The included tracks set different [environment] values; "
                "they share one game launch, so set them in the top track"
            )
        # The save is loaded once, so only the first pass's starting state is checked.
        first = passes[0]
        args.scenario, args.anchor, args.anchor_radius = (
            "flyover",
            first.anchor,
            first.anchor_radius,
        )
        for index, settings in enumerate(passes, 1):
            name = (
                f"{settings.part}/{settings.pass_name}"
                if hasattr(settings, "part")
                else (settings.pass_name)
            )
            print(f"Track {settings.track}: pass {index}/{len(passes)} {name}", flush=True)
        print(expected_duration(passes), flush=True)
        if any(settings.flight_motion == "actor" for settings in passes):
            print(
                'Deprecated: motion = "actor" moves the character and can stutter. '
                'Use motion = "camera" (track virage-reference); see docs/scenarios.md.',
                flush=True,
            )
        return record(args, passes)
    except (ValueError, OSError, OverflowError) as error:
        parser.exit(EXIT_CODES["usage"], f"{error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
