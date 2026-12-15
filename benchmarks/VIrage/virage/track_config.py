"""Read and validate the run settings in a track before starting the port."""

import hashlib
import math
import re
import tomllib
from argparse import Namespace
from itertools import pairwise

WEATHER = ("sunny", "overcast", "fog")


def table(value, keys, label):
    if not isinstance(value, dict):
        raise ValueError(f"{label} must be a table")
    if extra := value.keys() - set(keys.split()):
        raise ValueError(f"Unknown {label} setting: {', '.join(sorted(extra))}")
    return value


def number(value, lower, upper, label, integer=False):
    types = (int,) if integer else (int, float)
    if type(value) not in types or not lower <= value <= upper:
        raise ValueError(f"{label} must be in [{lower}, {upper}]")
    return value


def point(value, label):
    if (
        not isinstance(value, list)
        or len(value) != 3
        or not any(value)
        or not all(type(v) in (int, float) and math.isfinite(v) for v in value)
    ):
        raise ValueError(f"{label} must contain three finite world coordinates")
    return value


PASS_KEYS = (
    "name seconds speed_mps hour hour_after_half weather weather_after_half hour_changes "
    "pedestrian_density vehicle_density trace camera_nudge_s"
)
# What a track made of other tracks may impose on every pass it includes.
OVERRIDE_KEYS = "camera_nudge_s pedestrian_density vehicle_density trace motion"


def include_path(parent, name, suffix=".toml"):
    """`name` as a track gives it: relative to that track, extension optional."""
    if not isinstance(name, str) or not name or "\\" in name:
        raise ValueError("Paths in a track must be relative, with forward slashes")
    target = (parent.parent / name).with_suffix(suffix)
    if not target.is_file():
        raise ValueError(f"File not found: {target}")
    return target.resolve()


PATH_COLUMNS = "seconds,x,y,z,pitch_deg,yaw_deg"


def check_camera_samples(rows, label):
    """Camera samples as tuples of seconds, x, y, z, pitch_deg, yaw_deg: 2 to 36000,
    six finite numbers each, times increasing."""
    samples = []
    for number_, row in enumerate(rows, 1):
        sample = tuple(row) if isinstance(row, list | tuple) else ()
        if (
            len(sample) != 6
            or not all(type(v) in (int, float) and math.isfinite(v) for v in sample)
            or (samples and sample[0] <= samples[-1][0])
        ):
            raise ValueError(f"{label}: sample {number_} is not a later sample of six numbers")
        samples.append(tuple(float(v) for v in sample))
    if not 2 <= len(samples) <= 36000:
        raise ValueError(f"{label}: a path needs 2 to 36000 samples")
    return samples


def read_camera_path(data, label):
    """The samples of a recording made with route_scout (M): a CSV with the header
    seconds,x,y,z,pitch_deg,yaw_deg. Only path_tool.py reads recordings; a track holds
    the cleaned path itself, in its [path] table."""
    lines = data.decode("utf-8").splitlines()
    if not lines or lines[0].strip() != PATH_COLUMNS:
        raise ValueError(f"{label}: expected the header {PATH_COLUMNS}")
    rows = []
    for line in lines[1:]:
        try:
            rows.append([float(value) for value in line.split(",")])
        except ValueError:
            rows.append(None)
    return check_camera_samples(rows, label)


def camera_path_csv(samples):
    """A track's path as the plugin reads it (BENCHMARK_FLIGHT_PATH), as written."""
    rows = [PATH_COLUMNS, *(",".join(map(repr, sample)) for sample in samples)]
    return ("\n".join(rows) + "\n").encode("utf-8")


def hour_schedule(value, seconds, name):
    """`hour_changes`: up to 8 [seconds into the flight, hour] pairs, times increasing
    and inside the flight. The clock is set to each hour at its time."""
    label = f"{name}.hour_changes"
    if not isinstance(value, list) or len(value) > 8:
        raise ValueError(f"{label} must list up to 8 [seconds, hour] pairs")
    changes = []
    for change in value:
        if not isinstance(change, list) or len(change) != 2:
            raise ValueError(f"{label} must list [seconds, hour] pairs")
        at = number(change[0], 1, seconds - 1, f"{label} time")
        hour = number(change[1], 0, 23, f"{label} hour", integer=True)
        if changes and at <= changes[-1][0]:
            raise ValueError(f"{label} times must increase")
        changes.append((at, hour))
    return changes


def read_track(path, override=None, stack=()):
    """The passes of the track at `path`, in order.

    A track either describes a route and its passes, or lists other tracks under
    `[[include]]` (each with an optional `passes` subset) and may impose
    `[override]` settings and `[environment]` variables on all of them.
    """
    path = path.resolve()
    if path in stack:
        raise ValueError(f"Track includes itself: {' -> '.join(p.stem for p in (*stack, path))}")
    raw = path.read_bytes()
    source = tomllib.loads(raw.decode("utf-8"))
    if "include" in source:
        return read_composite(path, raw, source, override or {}, (*stack, path))
    source = table(source, "route start_state passes environment path", "track")
    route = table(source.get("route"), "motion start waypoints end step_ms", "route")
    # A track made of tracks may fly every route it includes in one mode.
    override = dict(override or {})
    motion = override.pop("motion", route.get("motion", "actor"))
    fingerprint = hashlib.sha256(raw)
    flight_path = path_seconds = None
    if "path" in source:
        # A camera path cleaned by path_tool.py, written in the track itself.
        if motion != "camera" or {"start", "waypoints", "end"} & route.keys():
            raise ValueError("[path] needs motion = camera and no start, waypoints or end")
        rows = table(source["path"], "samples", "path").get("samples", [])
        flight_path = samples = check_camera_samples(rows, f"{path.name} [path]")
        path_seconds = samples[-1][0] - samples[0][0]
        start, end, vias = list(samples[0][1:4]), list(samples[-1][1:4]), []
        route_length = sum(math.dist(a[1:4], b[1:4]) for a, b in pairwise(samples))
    else:
        start = point(route.get("start"), "route.start")
        end = point(route.get("end"), "route.end")
        vias = route.get("waypoints", [])
        if not isinstance(vias, list) or len(vias) > 14:
            raise ValueError("route.waypoints must contain up to 14 points")
        points = [start, *(point(v, "route waypoint") for v in vias), end]
        leg_lengths = [math.dist(a, b) for a, b in pairwise(points)]
        if any(not 2 < length < math.inf for length in leg_lengths):
            raise ValueError("Consecutive route points must be more than 2 m apart")
        route_length = sum(leg_lengths)
    if motion not in ("actor", "camera", "position", "smooth"):
        raise ValueError("route.motion must be actor, camera, position or smooth")
    step = route.get(
        "step_ms", {"actor": 500, "camera": 500, "position": 400, "smooth": 250}[motion]
    )
    if not (motion == "smooth" and type(step) is int and step == 0):
        number(
            step, 50 if motion in ("actor", "camera") else 100, 1000, "route.step_ms", integer=True
        )

    state = table(source.get("start_state", {}), "position radius_m", "start_state")
    anchor = point(state["position"], "start_state.position") if "position" in state else None
    if "radius_m" in state and anchor is None:
        raise ValueError("start_state.radius_m requires start_state.position")
    radius = number(state.get("radius_m", 2), 0.001, 10000, "start_state.radius_m")
    environment = check_environment(source.get("environment", {}))

    passes = source.get("passes")
    if not isinstance(passes, list) or not passes:
        raise ValueError("A track must contain at least one [[passes]] entry")
    settings = []
    fingerprint = fingerprint.hexdigest()
    names = set()
    for entry in passes:
        entry = table(entry, PASS_KEYS, "pass") | (override or {})
        name = entry.get("name")
        if (
            not isinstance(name, str)
            or not re.fullmatch(r"[a-z0-9][a-z0-9-]*", name)
            or name in names
        ):
            raise ValueError("Pass names must be distinct lowercase identifiers")
        names.add(name)
        for key in ("hour", "hour_after_half"):
            if key in entry:
                number(entry[key], 0, 23, key, integer=True)
        for key in ("weather", "weather_after_half"):
            if key in entry and entry[key] not in WEATHER:
                raise ValueError(f"{key} must be one of {', '.join(WEATHER)}")
        if flight_path is not None:
            if "seconds" in entry or "speed_mps" in entry:
                raise ValueError(f"{name}: a recorded path sets its own duration")
            requested_speed = None
            seconds = number(round(path_seconds), 8, 3600, "[path] duration")
        elif "speed_mps" in entry:
            if "seconds" in entry:
                raise ValueError(f"{name}: choose either seconds or speed_mps")
            requested_speed = number(
                entry["speed_mps"], route_length / 3600, route_length / 8, f"{name}.speed_mps"
            )
            seconds = round(route_length / requested_speed)
        else:
            requested_speed = None
            seconds = number(entry.get("seconds", 300), 8, 3600, "seconds", integer=True)
        hour_changes = hour_schedule(entry.get("hour_changes", []), seconds, name)
        if hour_changes and "hour_after_half" in entry:
            raise ValueError(f"{name}: choose either hour_after_half or hour_changes")
        camera_nudge = entry.get("camera_nudge_s")
        if camera_nudge is not None:
            camera_nudge = number(camera_nudge, 5, 600, f"{name}.camera_nudge_s")
        trace = entry.get("trace", False)
        if type(trace) is not bool:
            raise ValueError("trace must be a boolean")
        densities = {
            key: number(entry[key], 0, 1, key)
            for key in ("pedestrian_density", "vehicle_density")
            if key in entry
        }
        settings.append(
            Namespace(
                track=path.stem,
                track_sha256=fingerprint,
                pass_name=name,
                port_environment=environment,
                densities=densities,
                scenario="flyover",
                seconds=seconds,
                requested_speed_mps=requested_speed,
                anchor=anchor,
                anchor_radius=radius,
                flight_start=start,
                flight_via=vias,
                flight_end=end,
                flight_motion=motion,
                flight_path=flight_path,
                flight_step_ms=step,
                flight_hour=entry.get("hour", 22),
                flight_hour_after_half=entry.get("hour_after_half"),
                flight_weather=entry.get("weather"),
                flight_weather_after_half=entry.get("weather_after_half"),
                flight_hour_changes=hour_changes,
                camera_nudge_s=camera_nudge,
                flight_trace=trace,
            )
        )
    return settings


def read_composite(path, raw, source, override, stack):
    source = table(source, "include override environment", "track")
    own = table(source.get("override", {}), OVERRIDE_KEYS, "override")
    # The outermost track has the last word on what it imposes.
    override = own | override
    environment = check_environment(source.get("environment", {}))
    includes = source["include"]
    if not isinstance(includes, list) or not includes:
        raise ValueError("include must be a list of [[include]] tables")
    settings = []
    for entry in includes:
        entry = table(entry, "track passes", "include")
        child = include_path(path, entry.get("track"))
        found = read_track(child, override, stack)
        wanted = entry.get("passes")
        if wanted is not None:
            if not isinstance(wanted, list) or not wanted:
                raise ValueError(f"include.passes of {child.stem} must be a non-empty list")
            if unknown := set(wanted) - {s.pass_name for s in found}:
                raise ValueError(f"{child.stem} has no pass {', '.join(sorted(unknown))}")
            found = [s for s in found if s.pass_name in wanted]
        for item in found:
            if not hasattr(item, "part"):
                item.part, item.part_sha256 = item.track, item.track_sha256
            item.port_environment = item.port_environment | environment
        settings += found
    seen = set()
    for item in settings:
        key = (item.part, item.pass_name)
        if key in seen:
            raise ValueError(f"Pass {item.part}/{item.pass_name} is included twice")
        seen.add(key)
    # One fingerprint for the whole tree: this file and every track it pulls in.
    tree = hashlib.sha256(raw)
    for item in settings:
        tree.update(f"\n{item.part}:{item.part_sha256}".encode())
    for item in settings:
        item.track, item.track_sha256 = path.stem, tree.hexdigest()
    return settings


def check_environment(environment):
    if not isinstance(environment, dict):
        raise ValueError("environment must be a table of string values")
    reserved = {
        "VICTORY_GAME_DIR",
        "VICTORY_DATA_DIR",
        "VICTORY_LOAD_DLLS",
        "VICTORY_CACHE_DIR",
        "VICTORY_CONTROLS",
        "VICTORY_KEYS",
        "VICTORY_KEYS_FROM",
        "VICTORY_KEYS_FILE",
        "VICTORY_INPUT_REPLAY",
    }
    names = set()
    for key, value in environment.items():
        name = key.upper()
        if (
            not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key)
            or name in reserved
            or name in names
            or name.startswith("BENCHMARK_")
            or not isinstance(value, str)
            or "\0" in value
        ):
            raise ValueError(f"Invalid or reserved environment variable: {key}")
        names.add(name)
    return environment
