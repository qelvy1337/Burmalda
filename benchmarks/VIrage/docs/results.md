# Read and compare results

Each run (one game launch, all the passes of a track) writes to a separate
directory under `runs/`.

| File | Contents |
| --- | --- |
| `run.json` | Executable identity, save hash, track and hash, status, overall summary, and `passes`: each pass's settings, events, QPC window, status and summary |
| `frames.csv` | Presentation intervals inside the passes, with `pass` and `phase` columns |
| `presents.csv` | Raw timestamps of presentation calls observed since launch |
| `p<pass>-flight-actor.csv` | Position, height above ground, camera distance and route error, per pass |
| `p<pass>-flight-camera.csv` | Camera mode: rendered view position, route error and heading error, once a second, per pass |
| `diagnostics.etl` | Windows Performance Recorder trace when the run uses `--wpr` |
| `metrics/*.jsonl` | Raw [external collector](collectors.md) samples |
| `load.jsonl` | Background CPU/GPU usage and top processes |
| `victory.log` and `shvi/shvi.log` | Launch and plugin logs |

Frametimes are intervals between DXGI Present or Present1 entries on the swap chain with the most measured intervals. Identifying generated frames and determining when a frame reaches the screen require separate validation. Existing partial files remain available after failures.

Only frames inside a pass's flight count. Frames while loading or moving
between passes are left out, and no interval spans two passes. `summary` covers
all passes together. Once every pass is complete, `fps_mean_of_passes` gives
their mean FPS, with each pass counting the same whatever its length. Each
`passes[].summary` has the pass's own figures and `phases` (its four quarters).
A run's status is `complete` only when every pass is. A failed run keeps the
results of the passes that finished before the failure. Compare runs only when
their `track.sha256` matches.

Compare `complete` runs with the same scene, settings and equivalent initial state. `contaminated` indicates excessive background load. Use `failed` and `cancelled` reports for diagnostics. Filter per-sample data using each pass's half-open QPC interval
`[capture_start_qpc_ns, capture_end_qpc_ns)` in `run.json` `passes`.

Exclude runs with `diagnostic: true` from performance comparisons.

When a run fails, `failure.code` and the process exit code say why
([Failure codes](failures.md)); then look up its `reason` in
[Troubleshooting](troubleshooting.md).
