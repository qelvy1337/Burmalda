# Collector contract

Probes have no dependency on the title, save format, launcher or track.
A probe can read the application’s logs, sample a counter directly or use any
other source. It controls what to extract and writes the same output format.

Write a collector in any language, inside the emulator or as a separate program. Each producer writes one UTF-8 file under `metrics/<collector-name>.jsonl`. The target process inherits the absolute directory in `BENCHMARK_METRICS_DIR`. Separately launched producers can use the `metrics` subdirectory of the run path printed by the runner.

Write one JSON object per line, with a producer-defined `metric` name, a finite numeric `value`, and the measurement time as `qpc_ns`.

~~~python
import json
import os
from pathlib import Path
import time

path = Path(os.environ["BENCHMARK_METRICS_DIR"]) / "kelvaroq.jsonl"
sample = {"metric": "memory.latency_ns", "value": 82, "qpc_ns": time.perf_counter_ns()}
with path.open("a", encoding="utf-8") as output:
    output.write(json.dumps(sample, allow_nan=False) + "\n")
~~~

For per-frame data, keep the file open and append continuously or in small batches. Flush regularly to retain measurements when the game stops. Use one file per producer to avoid concurrent writes. Document units or include them in the metric name, such as `memory.latency_ns`.

`qpc_ns` is monotonic time in nanoseconds on the same Windows machine as the runner. In C or C++, convert `QueryPerformanceCounter` ticks using `QueryPerformanceFrequency`. In Python, use `time.perf_counter_ns()` at measurement time. Filter samples to each pass's half-open interval `[capture_start_qpc_ns, capture_end_qpc_ns)` in `run.json` `passes`. The top-level pair spans from the first pass's start to the last pass's end, including the moves between passes. The report declares the directory and contract version. The runner preserves raw files. See [run outputs](results.md).
