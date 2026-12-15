# VIrage reproducible benchmark specification

**Branch** `codex/001-reproducible-benchmark`
**Date** 2026-11-30
**Status** Draft ready for planning

Give developers a replayable scenario for a recent, widely known retail game and usable measurements for evaluating build or settings changes.

## User scenarios and validation

### 1 — Record a reference run (P1)

An operator loads a local reference save and starts an automated free-roam route. The result records run conditions and raw frametimes. Test three runs on the same machine and compare checkpoints and capture durations. With the reference save, the route starts from the expected state, visits checkpoints in order and completes. When a scenario requires a reference save and it is missing or different, stop before capture and identify the mismatch.

### 2 — Compare two variants (P2)

A developer compares FPS and frametime consistency for two series on one machine. Test two sets of three complete runs plus an interrupted run and one with incompatible conditions. Read mean FPS and P50, P95 and P99 per run, identify the tested variant and inspect the spread. Exclude incompatible or incomplete runs and provide a reason.

### 3 — Attach team metrics (P3)

Kelvaroq can attach its own time series, such as a queue depth or memory latency, and analyze them with its own tools. Test two series with different units and rates. A compliant series is identifiable by source and unit and aligned with the route timeline. If data are invalid or the producer stops, flag the problem while keeping the main capture status verifiable.

### Edge cases

- An unexpected game exit produces a failed run, the last phase and any raw data already captured.
- Missing a checkpoint, losing focus, aborting the route or detecting a frame-capture gap produces an incomplete result with a reason.
- An unreadable artifact or unknown schema version is ineligible for comparison.
- A frame-generation change is the declared variation. Measurements with different sources or definitions remain identifiable and are excluded from direct comparison.

## Functional requirements

| ID | Requirement |
| --- | --- |
| FR-001 | Verify the local reference save before capture. Identify it and the scenario version in the result. |
| FR-002 | Define verifiable preconditions, timed actions, checkpoints, tolerances, stop conditions and warm-up. The nominal capture lasts 60 seconds. |
| FR-003 | Identify each run and retain game and emulator builds, hardware, driver, runtime and capture-tool versions, resolution, settings, active mods, frame-generation mode and capture conditions. Let operators report known background load and warm-up or cache conditions. |
| FR-004 | Export raw observed frame intervals with relative timing and phase. Document the observation point and frame-generation handling. Provide reproducible mean FPS and P50, P95 and P99. |
| FR-005 | Write versioned, script-readable context, status, summaries and available data. Document fields and units. Readers can extract individual results and values for both series. |
| FR-006 | Declare the A/B variable. Match the scenario, starting state, controlled conditions and measurement definitions otherwise. Report per-run values, observed ranges and reasons for exclusions. |
| FR-007 | Accept named numeric samples with units, source and timestamps that align to the run. A compliant collector can add a series independently of the harness. |
| FR-008 | Flag rejected samples or detected collector loss. Preserve a complete primary capture and mark affected third-party series as partial. |
| FR-009 | Survive game failure and retain terminal status, captured data, phase and observable reason. Only complete runs qualify for comparison. |
| FR-010 | Define a protocol for measuring collection overhead and data volume with a constant scenario and environment. |
| FR-011 | Define and interpolate flyover checkpoints across several environments. Record checked positions, nearby populations and scheduled time or weather changes. |

The main entities are a **scenario** with preconditions, timed actions and tolerances, a **run** with a timeline and terminal state, a **metric series** with a name, unit and source, and a **comparison** with two run series, a declared variation, statistics and exclusions.

## Success criteria

- **SC-001** — Three consecutive runs use the reference save, complete without intervention, reach all checkpoints within tolerance and capture 59–61 seconds.
- **SC-002** — Three A and three B runs on one machine expose the tested variation, six summaries and each observed range. Independent calculations agree within documented rounding.
- **SC-003** — Two test metrics at different sample rates are recoverable with identifiers, units and emitted values. Invalid input is reported and excluded.
- **SC-004** — Force the game to stop mid-route. The failed run retains the last phase and existing data. Comparisons exclude it with a reason.
- **SC-005** — Measure output volume and frametime overhead on a reference scenario. Use a common independent measurement for capture disabled, primary capture, and primary capture plus representative external metrics.
- **SC-006** — A roughly five-minute flyover covers several differently loaded areas, with complete capture and comparable frametimes and population at checkpoints.

## Assumptions

V0 targets a compatible Windows setup, one machine per comparison, with locally supplied game files, emulator and save. An approximately one-minute free-roam scenario anchors the baseline. Validate the specific save, route and tolerances in-game. Assess frametime variation across repetitions. Each team chooses and instruments its internal metrics. Select storage using representative per-frame throughput. V0 covers local export and scriptable comparisons. Dashboards, remote execution and automated root-cause analysis are outside this specification.
