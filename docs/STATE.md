# Burmalda — Project State Snapshot

- **Brand / Binary:** `Burmalda` (`burmalda.exe`, `BURMALDA_BUILD_ID`, Title ID `7952987A`)
- **Last `TESTED_OK` Baseline:** `burmalda-m30g-hle-mips-vram` (`0%` guest shader & `0%` `4009 MB` `data.bin` rebuild vs `m30f`, Fat LTO + target `x86-64-v3`, `775 passed / 0 failed` по 7 крейтам, [builds/burmalda-m30g-hle-mips-vram/](../builds/burmalda-m30g-hle-mips-vram/))
  - **4-Way A/B (`LARP_CARD_TIMES=1`, Rig C):** `all-on` **`32.78 avg / 32.65 med FPS`**, `Prep 6.98 ms` (`-1.55 ms` vs `m30f-all-on`), `7,594 draws`, `avgP95=34.50 ms`, `deltaMed=1.10 ms`; `BIN_6k_8k` **`33.31 FPS`**, `BIN_8k+` **`32.15 FPS`** (`+5.30 FPS` vs `m30f` `26.85 FPS`). `0 ERROR`, `0` dropped PSOs, тёплый DXIL shed `-347.2 MiB` (`count=6749`), VRAM `8.46–8.51 / 11.32 GB` (`over_target=0, refused=0`). Дефолт: **`LARP_INFLATE_CACHE_MB=96`** (`reused_mb=1865` при `192 MB`, но `96 MB` быстрее/тише по `CS`/`WR31`).
  - **ETW (`benchmarks/play-m30g-*.etl`):** `all-on` `CS=18,646/s` (vs `19,023/s`), `emu/g=0.534` (vs `0.554`), `nv/g=0.151` (vs `0.154`), `d3d12core=0.40%` (vs `0.48%`), `dxgmms2=0.06%`, `WR31=10.12%` (vs `11.91%`), `mi_malloc_aligned=0.26%`, `decompress_fastloop_unchecked_bmi2` выбыл из Top-25.
  - **Scope (`m30g`):** warm-cache `shed_dxil_async()` в `make.rs` (`startup queue drained`); HLE (`dstorage` `4 MiB` scratch + `inflate_cache` `96 MiB` auto, `placement` `<=12T` cap, `xmem` `LOW4G_CUSHION` без `24-17`, `xasync`/`xgamesave` очередь сохранений, `closes_game_window`, `audio_mix_unlock`); Mips/VRAM (`heaps` + `CardTilesFixed` + `OVERBUDGET_TRIM`, `poolheap` float-alias, `cardmem` `BAND_DROP=auto <10 GiB`, `mips` read pool + batched `sent`, 9 env в `RUNTIME_ONLY`).
- **Previous `TESTED_OK` Ancestors:**
  - `burmalda-m30f-anchor-hlsl-ramshield` (`all-on` `31.64 avg / 31.60 med FPS`, `Prep 8.53 ms`, `CS=19,023/s`, `emu/g=0.555`, `nv/g=0.154`, `-879.0 MiB` DXIL shed; якоря `barriers.rs`, `poolheap.rs`, `191ecaed` `-O3`, RAM shield).
  - `burmalda-m29b-native-passthrough-fixes` (GitHub `origin/main` `befc8e1`): VIrage `35.61 FPS`, `dxgmms2.sys=0.08%`.
- **Previous Candidates:**
  - `burmalda-m30d-pool-retire-regions` (`debug/m30d` `9d462ce`, 17-min Rig C smoke passed `0` `alias pool, shared` leak across 10+ resets, `38–40 FPS`, `0` crashes)
  - `burmalda-m30e-native-aa-shadow-registered` (Mode 6 `off` TAA vs Mode 7 `passthrough`, exact 1080p FSR/XeSS Native AA, `#6706` dead-view guard; `0 ERROR`, `Mutex::lock_contended=0.03%`, `CSwitches/s=18.6k`)
- **Fleet Hardware Matrix:**
  - Rig A: `Ryzen 5 8400F` / `16 GB RAM` / `RTX 3060 8 GB`
  - Rig B: `Intel i5-14400F` / `16 GB RAM` / `RTX 5070 12 GB` (Blackwell SM 12.0)
  - Rig C: `Intel i7-14700KF` / `16 GB RAM` / `RTX 3080 Ti 12 GB`
- **Next Milestones:**
  - Branch `burmalda-m30h` from `m30g` (RT/RR + Lock-Free/Barriers + Streamline/Input) -> `m31` (1x Unpromoted VSH5 + Shader Opt A/B) -> audit Friend PR #1 (`#6738` ReBAR staging, `#6757`, `LARP_VRS`, `#6555`, `#6491`) -> `m32-pgo`.

## Commands & Active Paths
- **Unit Tests (skip `larp-ultrawide` due to pre-existing `/tmp` Unix path test):**
  `$env:RUSTUP_TOOLCHAIN='stable'; cargo test -p larp-gpu -p larp-hle -p larp -p larp-core -p larp-game`
- **One-Button Verify & Package:**
  `powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-and-package.ps1 -Version <ver> -Parent <parent> [-ZeroCache]`
- **AFK VIrage + Pass 6 ETW:** `scripts\run-virage-etw.bat`
- **Code Map:** [CODE_MAP.md](CODE_MAP.md) (`scripts\gen-code-map.ps1`)
- **Active Dirs:** `sources\burmalda-m29b-native-passthrough-fixes`, `sources\burmalda-m30d-pool-retire-regions`, `sources\burmalda-m30e-native-aa-shadow-registered`, `sources\burmalda-m30f-anchor-hlsl-ramshield`, `sources\burmalda-m30g-hle-mips-vram`, `builds\burmalda-m30e-native-aa-shadow-registered`, `builds\burmalda-m30f-anchor-hlsl-ramshield`, `builds\burmalda-m30g-hle-mips-vram`, `github-repo\`, `archive\`.
