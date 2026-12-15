# Burmalda (`m30g`)

Windows Direct3D 12 / HLE / DXIL compatibility layer (`GPL-3.0-or-later`) for running Xbox Series X|S titles on PC (`burmalda.exe`, `BURMALDA_BUILD_ID`).

## Build & Test

```powershell
$env:RUSTUP_TOOLCHAIN = 'stable'
cargo build --release -p larp
cargo test -p larp-formats -p larp-loader -p larp-core -p larp-game -p larp-gpu -p larp-hle -p larp
```

Or use `scripts/build-pgo.ps1` for reproducible 2-pass LLVM IR-PGO builds (`Generate` / `Merge` / `Use`).

## Automated Benchmarking (`VIrage` + ETW)

This repository includes the full [VIrage](benchmarks/VIrage/README.md) benchmark harness under `benchmarks/VIrage/` alongside ETW automation scripts:

1. Prepare VIrage tools (`uv sync --locked` + `prepare_tools.py`) in `benchmarks/VIrage/`.
2. Run the 6-pass automated flyover + Pass 6 ETW CPU capture:
   ```bat
   scripts\run-virage-etw.bat -BuildDir <path-to-burmalda-build>
   ```
3. Inspect ETW hotspot & wait-reason breakdowns with `scripts\analyze-etw.bat`.

See [docs/STATE.md](docs/STATE.md), [docs/CHANGELOG.md](docs/CHANGELOG.md), and [docs/releases/burmalda-m30g-hle-mips-vram.md](docs/releases/burmalda-m30g-hle-mips-vram.md) for verified telemetry.

## License & Lineage

Fork based on LarpCity / VODKA (`GPL-3.0-or-later`). See [LICENSE](LICENSE) and [benchmarks/VIrage/LICENSE](benchmarks/VIrage/LICENSE).
