"""Turn a route_scout recording into the clean camera path of a track.

A recording (route_scout, M) is raw: the walk bobs, the mouse moves in jerks, the
driver changes lanes. The run never cleans it: this tool does, once, and writes the
result into the track's [path] table, where the run reads it as it is.

    walk  replays the recording at its own speed, smoothed (a walk, a look around)
    fly   keeps only the shape of a recorded drive and flies it fast and steady

    uv run --locked python path_tool.py walk path-1.csv tracks/zones/jason-house.toml
    uv run --locked python path_tool.py fly path-10.csv tracks/zones/fast-drive.toml \\
        --speed-kmh 180 --seconds 120

The track must exist, with its [route] and [[passes]]; the tool replaces its [path]
table (always the last table of the file) and keeps everything above it.
"""

import argparse
import math
import sys
import tomllib
from pathlib import Path

from virage.track_config import check_camera_samples, read_camera_path

PATH_HEADER = "[path]"
NOTE = "# Camera path written by path_tool.py, not by hand; the run replays it as it is."


def unwrap(angles):
    """Degrees without the jump at +-180, so they can be averaged."""
    result = [angles[0]]
    for angle in angles[1:]:
        result.append(result[-1] + (angle - result[-1] + 180) % 360 - 180)
    return result


def wrap(angle):
    return (angle + 180) % 360 - 180


def gaussian(times, values, sigma):
    """Each value as a Gaussian-weighted average of its neighbours in time, over
    `sigma` seconds. The window reaches as far after a sample as before it, so it
    narrows near both ends: the path starts and ends where it did, and steady motion
    is not pulled back."""
    begin, end = times[0], times[-1]
    result = []
    first = 0
    for time in times:
        reach = min(3 * sigma, time - begin, end - time)
        while times[first] < time - reach:
            first += 1
        total = weighted = 0.0
        other = first
        while other < len(times) and times[other] <= time + reach:
            weight = math.exp(-0.5 * ((times[other] - time) / sigma) ** 2)
            total += weight
            weighted += weight * values[other]
            other += 1
        result.append(weighted / total)
    return result


def walk(args):
    samples = read_camera_path(args.recording.read_bytes(), args.recording.name)

    def moved(a, b):
        return (
            math.dist(a[1:4], b[1:4]) > 0.05
            or abs(a[4] - b[4]) > 0.5
            or abs(wrap(a[5] - b[5])) > 0.5
        )

    # Cut the still seconds before and after the walk to `--still-s`.
    first = next((i for i, s in enumerate(samples) if moved(s, samples[0])), None)
    if first is None:
        sys.exit("The recording does not move")
    last = next(i for i in range(len(samples) - 1, -1, -1) if moved(samples[i], samples[-1]))
    begin = samples[first - 1][0] - args.still_s
    end = samples[last + 1][0] + args.still_s
    samples = [s for s in samples if begin <= s[0] <= end]
    times = [s[0] - samples[0][0] for s in samples]
    columns = list(zip(*samples, strict=True))
    position = [gaussian(times, columns[axis], args.position_s) for axis in (1, 2, 3)]
    pitch = gaussian(times, columns[4], args.rotation_s)
    yaw = gaussian(times, unwrap(columns[5]), args.rotation_s)
    path = [
        (t, x, y, z, p, wrap(w))
        for t, x, y, z, p, w in zip(times, *position, pitch, yaw, strict=True)
    ]
    length = sum(math.dist(a[1:4], b[1:4]) for a, b in zip(path, path[1:], strict=False))
    write_path(
        args,
        path,
        f"walk: {times[-1]:.0f} s, {length:.0f} m, still ends cut to {args.still_s:g} s, "
        f"position smoothed over {args.position_s:g} s, view over {args.rotation_s:g} s",
    )


def resample(points, step):
    """Points every `step` metres along the polyline through `points`."""
    result = [points[0]]
    carried = 0.0
    for a, b in zip(points, points[1:], strict=False):
        length = math.dist(a, b)
        position = step - carried
        while position <= length:
            t = position / length
            result.append(tuple(a[i] + (b[i] - a[i]) * t for i in range(3)))
            position += step
        carried = length - (position - step)
    if math.dist(result[-1], points[-1]) > step / 2:
        result.append(points[-1])
    return result


def smooth_line(points, step, sigma_m):
    """Gaussian average of each point with its neighbours along the line."""
    reach = int(3 * sigma_m / step)
    weights = [math.exp(-0.5 * (k * step / sigma_m) ** 2) for k in range(-reach, reach + 1)]
    result = []
    for index in range(len(points)):
        total = 0.0
        sums = [0.0, 0.0, 0.0]
        for k, weight in zip(range(-reach, reach + 1), weights, strict=True):
            other = points[min(max(index + k, 0), len(points) - 1)]
            total += weight
            for axis in range(3):
                sums[axis] += weight * other[axis]
        result.append(tuple(value / total for value in sums))
    return result


def fly(args):
    samples = read_camera_path(args.recording.read_bytes(), args.recording.name)
    points = [sample[1:4] for sample in samples]
    # Drop the samples where the car stood still.
    points = [
        p
        for p, q in zip(points, points[1:] + [None], strict=True)
        if not q or math.dist(p, q) > 0.05
    ]
    if len(points) < 2:
        sys.exit("The recording does not move")
    step = 2.0
    # Smoothing shortens the line where it zigzagged: space it evenly again.
    line = resample(smooth_line(resample(points, step), step, args.smooth_m), step)
    line = [(x, y, z + args.height_m) for x, y, z in line]
    speed = args.speed_kmh / 3.6
    length = (len(line) - 1) * step
    seconds = args.seconds or (length - args.look_ahead_m) / speed
    if speed * seconds > length - args.look_ahead_m:
        sys.exit(
            f"The route is {length:.0f} m: {seconds:.0f} s at {args.speed_kmh:g} km/h needs "
            f"{speed * seconds + args.look_ahead_m:.0f} m. Record a longer drive, or lower "
            "--seconds or --speed-kmh."
        )

    def at(distance):
        index = min(distance / step, len(line) - 1.000001)
        whole = int(index)
        t = index - whole
        a, b = line[whole], line[whole + 1]
        return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))

    path = []
    for tick in range(round(seconds / args.step_s) + 1):
        time = tick * args.step_s
        here = at(speed * time)
        ahead = at(speed * time + args.look_ahead_m)
        yaw = math.degrees(math.atan2(-(ahead[0] - here[0]), ahead[1] - here[1]))
        path.append((time, *here, args.pitch_deg, yaw))
    write_path(
        args,
        path,
        f"fly: {seconds:.0f} s at {args.speed_kmh:g} km/h over {speed * seconds:.0f} m of a "
        f"{length:.0f} m drive, smoothed over {args.smooth_m:g} m, {args.height_m:g} m above "
        f"the recorded camera, looking {args.look_ahead_m:g} m ahead",
    )


def write_path(args, path, summary):
    """Replace the [path] table at the end of the track with `path`."""
    text = args.track.read_text(encoding="utf-8")
    lines = text.splitlines()
    for marker in (NOTE, PATH_HEADER):
        if marker in lines:
            lines = lines[: lines.index(marker)]
    while lines and not lines[-1].strip():
        lines.pop()
    rows = [
        "    [" + ", ".join(f"{value:.3f}" for value in (t, x, y, z, p, w)) + "],"
        for t, x, y, z, p, w in path
    ]
    # The recording by its name only: where it was on this machine is nobody's business.
    words = [args.recording.name if Path(word) == args.recording else word for word in sys.argv[1:]]
    command = " ".join(words).replace("\\", "/")
    lines += [
        "",
        NOTE,
        f"# path_tool.py {command}",
        f"# {summary}.",
        PATH_HEADER,
        "# seconds, x, y, z, pitch_deg, yaw_deg",
        "samples = [",
        *rows,
        "]",
    ]
    result = "\n".join(lines) + "\n"
    source = tomllib.loads(result)
    check_camera_samples(source[PATH_HEADER[1:-1]]["samples"], args.track.name)
    args.track.write_text(result, encoding="utf-8", newline="\n")
    print(f"{args.track}: {len(path)} samples. {summary}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(required=True)

    command = commands.add_parser("walk", help="the recording at its own speed, smoothed")
    command.add_argument("recording", type=Path, help="path-<n>.csv from route_scout")
    command.add_argument("track", type=Path, help="the track whose [path] to write")
    command.add_argument("--position-s", type=float, default=0.3, help="position smoothing")
    command.add_argument("--rotation-s", type=float, default=0.5, help="view smoothing")
    command.add_argument("--still-s", type=float, default=0.5, help="stillness kept at the ends")
    command.set_defaults(run=walk)

    command = commands.add_parser("fly", help="a fast, steady flight along a recorded drive")
    command.add_argument("recording", type=Path, help="path-<n>.csv from route_scout")
    command.add_argument("track", type=Path, help="the track whose [path] to write")
    command.add_argument("--speed-kmh", type=float, default=180)
    command.add_argument("--seconds", type=float, help="flight length (default: the whole route)")
    command.add_argument("--height-m", type=float, default=10, help="lift above the recording")
    command.add_argument(
        "--smooth-m", type=float, default=40, help="how far lane changes are ironed out"
    )
    command.add_argument("--look-ahead-m", type=float, default=60, help="where the camera looks")
    command.add_argument("--pitch-deg", type=float, default=-6, help="negative looks down")
    command.add_argument("--step-s", type=float, default=0.1, help="time between samples")
    command.set_defaults(run=fly)

    args = parser.parse_args()
    args.run(args)


if __name__ == "__main__":
    main()
