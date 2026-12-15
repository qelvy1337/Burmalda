# Troubleshooting

Each section starts from what you see: the reason printed by `record.py`
(also in `run.json` → `reason`) or what the game shows on screen. The exit
codes and `failure.code` values are listed in [Failure codes](failures.md).

## "Victory could not write a game save"

**What you see.** The run stops with
`Victory could not write a game save; the game's save-failed screen blocks the run`.
If you watch the game, it shows **Sauvegarde automatique impossible**
(*Autosave failed*) with *Retry* and *Got it* buttons, and stays on that
screen. `victory.log` in the run directory contains a line such as:

~~~text
WARN victory_hle::modules::xgamesave: game save dir=...\runs\<run>\data\7952987A\saves\...\Player~333dc56ddffd8ea0 e=Access is denied. (os error 5)
~~~

**Cause.** The game autosaves several times during a run, into the copy of
the reference save that each run gets under `runs\<run>\data\`. The port
writes each new save version into a `v<N>.new` folder, then renames it to
`v<N>` in one step, so that a save is never half written. Windows refuses to
rename a folder while another program has one of its files open. Programs
that watch a folder — an editor or IDE open on the repository, an indexer,
a sync client — open new files for a few milliseconds right after they are
written. When the rename lands in that window, it fails with *Access is
denied*. The upstream port tries the rename only once, so the game shows its
save-failed screen, which waits for a button, covers the scene and stops
the scripted flight. The runner then stops the run instead of measuring that
screen.

We measured it by replaying the port's save sequence (write, hard link,
rename, delete) 3,000 times in different folders on the same machine, with
an editor open on the repository:

| Folder | Failed renames / 3,000 |
| --- | --- |
| A folder of the repository that Git tracks | 4 |
| `runs\` (Git-ignored, excluded from Microsoft Defender) | 1 |
| `local\` (Git-ignored) | 1 |
| A folder next to the repository | 0 |
| The temporary folder | 0 |

It only happens inside the folder that tools are watching, Defender
exclusion or not, and a second try a few milliseconds later always worked.
During a run, the run folder changes constantly (frame timestamps, logs,
video), which keeps watchers busy right next to the saves; a 10-minute
session failed every time.

**Fix: use our fork of the port.** VIrage runs on a fork of the port. In
that fork, `crates/victory-hle/src/modules/xgamesave.rs` retries the rename
(and the rename that deletes a save) every 10 ms for up to 2 seconds while
Windows answers *access denied* or *sharing violation*, and logs
`game save rename retried` when it had to wait. A refusal that lasts longer
still fails, as before. The upstream port does not have this change yet:
build the port from our fork, or apply the same change, before recording.

If you cannot use a fixed port, keep the runs folder out of anything that
watches files: close the editor that has the repository open, or pass
`--runs` a folder outside the repository and outside synced folders
(OneDrive, Dropbox). Excluding the folder from Microsoft Defender does not
help: Defender was not the cause.

## The game stays on its title screen

`record.py` presses Enter 10 s after the game starts reading input. When the
title screen appears later than that (a first launch that still prepares
shaders, a slow disk), it presses again every 10 s until ScriptHook logs the
first `script linked` line in `shvi/shvi.log`. `run.json` →
`scenario.launch_retries` counts the extra presses. The port must support
`VICTORY_KEYS_FILE`.

## The game stops presenting frames ("No frames presented for 12 s")

See [Diagnose a flyover freeze](development.md#diagnose-a-flyover-freeze).

## "post_physics_move_not_scheduled"

The actor flight moves the character from ScriptHook's post-physics
callback. `record.py` turns it on with `BENCHMARK_POST_PHYSICS_TICK=1`, and
`shvi/shvi.log` then contains `experimental movement callback after physics
fence`. If that line is missing, the ScriptHook build does not include the
callback: rebuild with `uv run --locked python prepare_tools.py`. If it is
present, look for a screen that pauses the game, such as the save-failed
screen above.
