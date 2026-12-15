# Failure codes

How to tell why a run did not complete, whether you start it with `record.py`
or host the scenario plugin yourself.

## `record.py` exit codes

A run that is not `complete` also has `failure.code` in `run.json`, next to the
human-readable `reason`. Test the code, not the wording of `reason`. A number
keeps its meaning once published; new causes get new numbers.

| Exit | `failure.code` | Meaning |
| --- | --- | --- |
| 0 | | Every pass completed |
| 1 | `internal` | Failure without a more specific code; read `reason` |
| 2 | `usage` | Invalid command line, track or local files. No run directory, so no `run.json` |
| 3 | | `status` is `contaminated`: every pass finished, under too much background load |
| 4 | `cancelled` | Interrupted by the operator |
| 10 | `scenario_error` | The plugin stopped the scenario; `failure.event` is the [scenario error](#scenario-errors) |
| 11 | `startup_timeout` | No flight started in time |
| 12 | `scenario_timeout` | A flight had started, then an expected event did not arrive in time |
| 13 | `game_exited` | The game process ended; `failure.game_exit_code` is its exit code |
| 14 | `frames_stalled` | No frame presented for 12 s during a capture |
| 15 | `save_failed` | The port could not write a game save |
| 16 | `host_busy` | Background load stayed above the limits before the launch |
| 17 | `scenario_mismatch` | The events do not match the track: order, timing or start position |
| 18 | `frame_data` | Frame intervals are missing or unreadable |
| 19 | `tooling` | Load counters, Windows Performance Recorder or process cleanup failed |

`failure.pass` is the 1-based pass that was running, when there was one.

## Hosting the plugin without `record.py`

The plugin runs inside the game and cannot set a process exit code: after an
error the game keeps running. The host reads `scenario.jsonl`, one JSON object
per line, and applies these rules in order:

| What the host sees | Outcome |
| --- | --- |
| `{"event": "finish", "name": "session"}` | Success (`benchmark_flyover`) |
| `{"event": "error", "name": …}` | The scenario stopped itself: see [Scenario errors](#scenario-errors). Nothing else follows |
| Neither, and the game process ended | Crash, or closed from outside. Report the process exit code |
| Neither, and no frame for 12 s | The game is frozen |
| No `scenario.jsonl`, or it stays empty | The plugin never ran, or is still waiting for the player. `shvi/shvi.log` tells which: `tick hook failed; staying inert` means ScriptHook could not start scripts, for example because another script hook was loaded first |

The `aircraft` and `lighting` plugins end with `finish` / `flyover` and
`finish` / `lighting` instead of `finish` / `session`.

Keep your own timeout for each step: a scenario that is waiting writes nothing.
Passes that wrote `finish` / `flyover` before a failure are valid.

## Scenario errors

The `name` of an `error` event. Treat an unknown name as a failed scenario.

An upper-case name such as `SET_CLOCK_TIME` means this game build or
ScriptHook does not provide that native.

### Configuration (fix the track or the settings; retrying will not help)

| Name | Meaning |
| --- | --- |
| `invalid_pass_count` | `BENCHMARK_PASS_COUNT` is not 1 to 64 |
| `pass_setting_too_long` | A pass setting is too long to be read |
| `invalid_duration` | Duration outside 8 to 3600 s (lighting) |
| `invalid_flight_route` | Duration, hour, step, start or end is invalid, or two route points coincide |
| `flight_path_unreadable`, `flight_path_invalid` | The camera path the runner wrote from the track cannot be opened, or is not a list of later samples of six numbers (2 to 36000) |
| `flight_path_needs_camera`, `flight_path_start_mismatch` | A camera path in a pass that is not in camera motion, or whose first sample is not the pass start |
| `invalid_flight_waypoint` | A waypoint cannot be read |
| `aircraft_invalid_route` | The aircraft route cannot be read |
| `aircraft_start_too_far_from_save` | The route starts more than 180 m from where the save loads |

### ScriptHook build (rebuild with `prepare_tools.py`)

| Name | Meaning |
| --- | --- |
| `post_physics_callback_unavailable` | The loaded ScriptHook has no post-physics callback |
| `aircraft_task_api_unavailable` | The loaded ScriptHook lacks the API the aircraft scenario needs |

### Before the flight

| Name | Meaning |
| --- | --- |
| `player_or_scene_unavailable` | The player did not stay controllable under the gameplay camera before the startup timeout |
| `player_unavailable` | No player character |
| `camera_not_ready` | The gameplay camera has no usable direction (lighting) |
| `actor_start_teleport_unverified` | The character did not reach the start of the pass |
| `input_route_departure_mismatch` | An input route did not start where requested |
| `flight_camera_initial_alignment_failed` | The camera could not be turned along the route within 60 s |
| `script_camera_no_owner_tick_in_host`, `script_camera_native_missing`, `script_camera_no_owner_tick`, `script_camera_not_created` | Camera mode: the scripted camera could not be created (ScriptHook older than ABI 1.10, a camera native missing from the table, or no owner tick within 10 s). In actor mode the same names are only `setup` events |
| `aircraft_spawn_task_unavailable` | The aircraft could not be requested |
| `aircraft_not_found` | The requested aircraft did not appear |
| `aircraft_boarding_failed` | The character did not get in |
| `aircraft_takeoff_unverified` | The aircraft did not reach its altitude within 20 s |

### During the flight (the pass is lost; a retry may work)

| Name | Meaning |
| --- | --- |
| `post_physics_move_not_scheduled` | A move did not run within 2 s: see [Troubleshooting](troubleshooting.md#post_physics_move_not_scheduled) |
| `flight_position_mismatch` | The character is not where the route puts it |
| `camera_screen_faded` | The screen is faded out |
| `camera_not_following_player` | The camera is too far from the character |
| `player_or_camera_unavailable_at_checkpoint` | The character could not be moved at a checkpoint |
| `actor_telemetry_unavailable` | The flight telemetry file cannot be written |
| `actor_in_vehicle_or_unavailable` | The character is in a vehicle or gone |
| `actor_altitude_outside_bounds` | Less than 3 m or more than 30 m above ground |
| `actor_camera_or_route_unverified` | Screen faded, camera too far, or too far off the route |
| `camera_telemetry_unavailable` | Camera mode: the flight telemetry file cannot be written |
| `camera_not_on_route` | Camera mode: the rendered view stayed farther from where it was placed than the route covers in 0.25 s (at least 6 m; 12.5 m at 180 km/h) for a whole second, checked every second of the flight and at each quarter (a freeze alone does not count) |
| `input_route_player_did_not_move` | An input route moved less than 2 m in a quarter |
| `flight_clock_readback_mismatch`, `clock_readback_mismatch` | The game clock is not the requested hour |
| `viewpoint_changed` | The character or view moved during a lighting capture |
| `aircraft_low_flight_unverified` | The aircraft left its altitude band, did not move or lost its pilot |
| `aircraft_camera_not_following` | Screen faded or camera too far from the aircraft |
| `aircraft_off_route` | More than 25 m off the route |
| `aircraft_destination_not_reached` | The flight ended away from its destination |
