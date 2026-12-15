# Benchmark tracks

A track is a TOML file that specifies a world-space route, its starting
conditions and one or more measured passes. Use `--track atlantic`,
`--track atlantic-day-night` or `--track path/to/my-track.toml`.

| Built-in track | Passes |
| --- | --- |
| [VIrage reference](../tracks/virage-reference.toml) | The common baseline, flown by the camera alone (`motion = "camera"`): four zones from [`tracks/zones/`](../tracks/zones/), about 300 m at 5 m/s each (51–60 s), then a recorded walk through Jason's house (46 s), half at 12:00 and half at 22:00; then a fast drive, 8.6 km at 180 km/h (172 s: 12:00 and 22:00 every 30 s, then 22:00 from 90 s) |
| [Atlantic](../tracks/atlantic.toml) | Five-minute solo flyover at 22:00 |
| [Atlantic day and night](../tracks/atlantic-day-night.toml) | The same route at 12:00 and 22:00, with the same weather |

The game launches once per run and plays every pass in order. Before each
pass the character moves to that pass's start, then the pass applies its own
hour, weather, density and route. With `--save`, the run starts from a fresh
copy of the reference save, and only the first pass's `[start_state]` is
checked, because the save loads once. There is no retry: if the game crashes
or a check fails, the pass in progress fails and the run stops there. Passes
that finished before keep their results.

## Route

~~~toml
[route]
motion = "actor"
start = [1876, 1611, 13]
waypoints = [[1874, 1549, 13.94], [1871, 1470, 13.94]]
end = [1874, 1125, 13.94]
step_ms = 500

[start_state]
position = [2010.0856, 1596.4576, 25.2467]
radius_m = 25
~~~

`start`, `waypoints` and `end` are ordered world coordinates `[x, y, z]`.
Set Z for the intended route altitude. Supply up to 14 intermediate points.
`position` and `smooth` move the character through scripted coordinates. Set
`step_ms` to 100–1000 ms in these modes; smooth also accepts 0 for updates on
every ScriptHook tick.

### Actor or camera: which one to choose

**Actor mode is deprecated.** Use `motion = "camera"` for new tracks and the
[VIrage reference](../tracks/virage-reference.toml) for comparisons. Actor
mode stays for tracks that still use it; `record.py` prints a
warning when a track uses it.

Two modes fly the route on the frame clock. They measure the same route at the
same speed, but they do not move the same thing.

| | `motion = "actor"` | `motion = "camera"` |
| --- | --- | --- |
| What moves | The character, with the view held behind it | Only the view; the character stays hidden where the pass started |
| Picture | Can stutter: the character moves after physics and the view can be one frame late | Smooth: the view is placed directly on every ScriptHook tick |
| World around the route | Streams around the character, as in normal play | Streams around the view (VIrage moves the streaming focus with it) |
| Checks | Height above ground (3–30 m), camera close to the character, route error | View on the route (6 m during the flight, 2 m at checkpoints), screen faded in |
| Telemetry | `p<pass>-flight-actor.csv` | `p<pass>-flight-camera.csv` |
| Needs | ScriptHook post-physics callback | ScriptHook VI ABI 1.10 or later (`script_owner_tick`) and the camera natives |
| Use it for | Load that depends on the player: the character, physics around them, streaming as in play | Comparing frame rates and frame times between machines and builds |

Both modes move by the average frame time, so the speed on screen stays steady
when frame times vary. Both accept `step_ms` (50–1000) but ignore it. After a
slowdown the actor can trail the clock by a few metres, and then catches up
gradually. The camera follows the clock directly.

The camera-only flight is the approach of
[GTAVI-Bench](https://github.com/Kiloutre/GTAVI-Bench). VIrage uses none of its
code: it places a scripted camera through ScriptHook natives instead of
patching the game. Results from the two modes are not comparable. The report
records the mode in the route settings and in the scenario id
(`camera-flyover-v1` for the camera).

In actor mode the scripted camera is attached behind the character and turned
along the route on every frame, so every run frames the same picture. Without
ABI 1.10 or the camera natives the actor flight steers the game's own camera,
as before, and `scenario.jsonl` records why in a `setup` event:
`script_camera_no_owner_tick_in_host`, `script_camera_native_missing`,
`script_camera_no_owner_tick` or `script_camera_not_created`. Camera mode has
no fallback: the same reasons stop the pass with an `error` event.

In camera mode the pedestrian and vehicle counts in `scenario.jsonl` are taken
around the view. ScriptHook is used as it is upstream: VIrage only adds the
natives it calls to the native table when `prepare_tools.py` builds it.

## Passes

~~~toml
[[passes]]
name = "day"
seconds = 300
hour = 12
weather = "sunny"
pedestrian_density = 0.6
vehicle_density = 0.8

[[passes]]
name = "night"
seconds = 300
hour = 22
weather = "sunny"
weather_after_half = "fog"
~~~

Repeat `[[passes]]` in execution order. Each pass has a unique name.
Set `seconds` to choose a duration, or set `speed_mps` to request an
average speed in metres per second. For example, `speed_mps = 2.0` on a
486 m route gives a 243-second pass. VIrage divides the distance between the
configured points by the requested speed and rounds to whole seconds. A pass
must last between 8 and 3600 seconds. The report stores the requested speed and
the nominal average after rounding. Check the position telemetry for actual speed.

Choose `sunny`, `overcast` or `fog`. Use `hour_after_half` and
`weather_after_half` to change conditions at the midpoint. To change the hour
several times, list `hour_changes` instead of `hour_after_half`: up to 8
`[seconds, hour]` pairs, at times inside the flight. For example
`hour_changes = [[30, 22], [60, 12], [90, 22]]` after `hour = 12` flies 30 s of
day, 30 s of night, 30 s of day, then night to the end. Set `trace = true`
for movement tracing and a hang dump if presentation stalls.

Without player input, the game cuts to its cinematic idle camera after about
76–86 seconds; the actor flight and the moves between passes count as no
input. Set `camera_nudge_s = 25` (5–600) to tap the right stick left then
right for 0.15 s each every that many seconds, from the moment the save is
loaded until the run ends, flights and moves between passes alike. When
passes set different intervals, the shortest one applies. The taps go through
Victory's emulated pad (`VICTORY_KEYS_FILE`), so the game counts them as
player input. The camera may settle a few degrees from where it started. The
report records the interval as `scenario.camera_nudge_s`.

The optional density settings request spawn multipliers between 0 and 1.
ScriptHook applies them on scenario ticks. The requested values do not guarantee
a particular number of entities. The runner records observed counts at
checkpoints. Density has compile-time coverage and still needs in-game validation.

## Author a zone by playing

`plugins/route_scout.cpp` helps place a route in the game. Load it in a
ScriptHook session together with a trainer, play to the start of a zone and
press **F9** to mark the player's position (`marks.jsonl`, a beep confirms).
`status.json` always holds the player's position, heading, height above
ground and camera direction. Lines appended to `commands.txt` place the
player: `hover X Y Z HEADING` holds them in the air there, facing the
heading, to see what a flight at that height shows; `tp X Y Z` puts them back
on the ground; `free` lets go; `time HOUR` and `weather NAME` change the
scene. The files live in `BENCHMARK_SCOUT_DIR`.

The reference zones were made this way: start marked on the ground, the
route 12 m above it, the arrival 300 m ahead along the camera's direction,
both checked in the air. Where the ground drops, the route descends so that
it stays about 12 m above the ground at both ends; the actor flight stops the
run outside 3–30 m above ground.

### A zone from a recorded camera path

For a journey that turns, slows down and looks around, such as a walk through
a house or a road at speed, record it in the game instead of placing points.
It takes three steps. A recording is raw material: the run never reads it.
The track holds the cleaned path itself, so every run replays the same
numbers, and a change to the path shows in the track's history.

**1. Record (M, and N to drive).** In a session with `route_scout`, press
**M** to start, move and look as the run should, then press **M** again. The
game's help box shows while it records (ScriptHook ABI 1.8 or later).
`path-<n>.csv` (the next free number, in `BENCHMARK_SCOUT_DIR`, else
`<ScriptHook>scout`) holds where the camera was and where it looked, every
0.1 s: `seconds,x,y,z,pitch_deg,yaw_deg`.

For a road, let the game drive: sit in a car, put a waypoint on the map and
press **N**. The character drives there on their own at about 160 km/h,
avoiding traffic and ignoring red lights, and the help box says when they
arrive; without a waypoint they drive anywhere along the roads (`drive 200`
in `commands.txt` sets another speed). Press **M** to record, then **M** and
**N** again. This uses `TASK_VEHICLE_DRIVE_WANDER`,
`SET_DRIVE_TASK_CRUISE_SPEED`, `GET_VEHICLE_PED_IS_USING`, `CLEAR_PED_TASKS`,
`IS_WAYPOINT_ACTIVE`, `_GET_WAYPOINT_COORDS` and
`TASK_VEHICLE_DRIVE_TO_COORD`. Without them, N says which one is missing.

**2. Write the zone.** Create the track with its route and passes, without a
path yet:

~~~toml
[route]
motion = "camera"

[[passes]]
name = "day-night"
hour = 12
hour_after_half = 22
weather = "sunny"
~~~

**3. Clean the recording into the track.** `path_tool.py` reads the
recording and writes the cleaned path at the end of the track, in a `[path]`
table, with the command that made it in a comment above. Run it again to
replace the path; the rest of the track is kept.

- `walk` replays the recording at its own speed. It cuts the still seconds
  before and after to half a second (`--still-s`), then averages each
  position with its neighbours over 0.3 s (`--position-s`) and the view over
  0.5 s (`--rotation-s`): the walk stops bobbing and the view turns gradually
  even where the mouse moved in jerks. In a house at walking speed this cuts
  a corner by a few centimetres.

  ~~~powershell
  uv run --locked python path_tool.py walk path-1.csv tracks/zones/jason-house.toml
  ~~~

- `fly` keeps only the shape of a recorded drive, without its lane changes:
  it smooths the line over `--smooth-m` metres (40 by default), lifts it by
  `--height-m` (10), and flies it at a constant `--speed-kmh` (180) for
  `--seconds` (default: the whole drive), looking `--look-ahead-m` (60) ahead
  and `--pitch-deg` (-6) down, a sample every `--step-s` (0.1 s). It refuses
  a drive too short for the flight asked for.

  ~~~powershell
  uv run --locked python path_tool.py fly path-10.csv tracks/zones/fast-drive.toml --speed-kmh 180 --seconds 120
  ~~~

Then include the zone in a track (see below) and run it. The camera goes
through the samples on a Catmull-Rom curve and turns between them; nothing
else is changed. A path needs `motion = "camera"` and replaces `start`,
`waypoints` and `end`. The pass lasts as long as the path (8 s to 1 hour), so
its passes set no `seconds` or `speed_mps`. The path is part of the track's
fingerprint and the report records its hash and sample count; the pass id is
`camera-path-v1`. The runner hands the path to the plugin as
`p<pass>-path.csv` in the run folder. A path that cannot be read stops the
pass with `flight_path_unreadable` or `flight_path_invalid` (see
[Failure codes](failures.md)).

## Tracks made of tracks

A track can list other tracks instead of describing a route. The included
passes run in order in the same game launch.
[VIrage reference](../tracks/virage-reference.toml) is built this way: run
it with `--track virage-reference` to produce the common baseline. It includes six
zones from [`tracks/zones/`](../tracks/zones/) and sets `motion = "camera"` for
all of them.

~~~toml
[override]
camera_nudge_s = 25
vehicle_density = 0.8

[environment]
VICTORY_WINDOW_MAX = "1"

[[include]]
track = "atlantic-day-night"
passes = ["day", "night"]

[[include]]
track = "zones/downtown-high"
~~~

- `track` is a path relative to the including file, without `.toml`.
- `passes` picks some passes of that track. Leave it out to include them all.
- An included track can include others in turn. A track that includes itself,
  or the same pass twice, is rejected.
- `[override]` imposes `camera_nudge_s`, `pedestrian_density`,
  `vehicle_density` or `trace` on every included pass, and `motion` on every
  included route (for example `motion = "camera"` to fly actor zones with the
  camera alone). When tracks are nested, the outermost one wins.
- `[environment]` adds variables to every included pass and wins over theirs.
  Since all passes share one launch, the included tracks must end up with the
  same variables.
- A pass that sets no weather keeps the weather the previous pass left. Set
  `weather` on every pass of a reference track.

`run.json` records the top track's name and a fingerprint of the whole tree
(`track.sha256`). Each entry of `passes` records the included track that
supplied it (`part`) and that file's own hash (`part_sha256`).

## Port environment

Add an optional `[environment]` table with string values.

~~~toml
[environment]
VICTORY_WINDOW_MAX = "1"
~~~

The variables apply only to the port processes for that track. VIrage reserves
the variables it manages for game paths, input, ScriptHook and measurement.
The report lists the explicitly set variable names.
