# `burmalda-m30g-hle-mips-vram` (parent: `burmalda-m30f-anchor-hlsl-ramshield`)

- **Date:** `2026-12-15` | **Status:** `TESTED_OK`
- **Cache impact:** `0%` translated guest shader cache (`SHADER_GUARD_CHECKED=256, SHADER_GUARD_DIFFS=0`) и `0%` пересборка `cache/dstorage/data.bin` (`3,917.5 MB`: `FORMAT=1`, `KEY=48`, `bcpack.rs` 100% идентичен `m30f`) | **Build:** `rustc stable`, `-C target-cpu=x86-64-v3`, `lto="fat"`, `cargo build --release -p larp`
- **Paths:** [sources/burmalda-m30g-hle-mips-vram](sources/burmalda-m30g-hle-mips-vram/) | [builds/burmalda-m30g-hle-mips-vram](builds/burmalda-m30g-hle-mips-vram/)

## Delta vs parent (`m30f`)
- **Warm-Cache DXIL Shed Fix (`pipeline/make.rs`):** Добавлен `super::shed_dxil_async()` на событии `"pipelines: startup queue drained, switching to steady workers"`, чтобы сброс `-879 MiB` DXIL работал и на полностью тёплом кэше (не только при `waiting > 0`).
- **HLE DirectStorage / Memory / Saves (`crates/larp-hle`, `larp-loader`, `larp-game`, `apps/larp`):**
  - `dstorage` (`scratch.rs`, `inflate_cache.rs`, `store.rs`, `stats.rs`, `dstorage.rs`): TLS scratch cap `RETAIN_CAP=4 MiB`, zlib `inflate_cache` (`budget_mb`: 96 MiB auto на 16 GB RAM, `LARP_INFLATE_CACHE_MB` / `LARP_INFLATE_STATS`), без возврата `streaming_workers`/`worker_priority`/`bind_background_ecores` (сохранён `placement.rs`!).
  - `placement.rs`: `dstorage_worker_count_for` ограничивает 2 потока для однородных `<=12T` CPU (`Ryzen 5 8400F`), `title_priority_max()` через `fast_pool_threads`.
  - `xmem.rs`: `LOW4G_CUSHION` (`LARP_LOW4G_CUSHION=1|0`, default `1`) + `XMemMapPhysicalPages` joined rollback + `wine_sentinel` тесты (без отброшенного `24-17` `REGISTRY`/`alloc_default`).
  - `xasync` + `xgamesave` (`layout.rs`, `order.rs`) + `kernel.rs`/`lifecycle.rs`/`d3d12x.rs`/`host.rs`: фоновая очередь сохранений, `drain_saves()`, `flush_on_console_event()`, закрытие окна (`closes_game_window`, `window_gone`); `console_insn.rs` `PAGE_WRITECOPY`; `larp-game/hooks.rs` `audio_mix_unlock` (`0x526_7747`).
- **Mips Streaming & VRAM Pressure (`crates/larp-gpu`, `larp-formats/texture.rs`, `apps/larp/src/mips.rs`):**
  - Портированы `perf_flags.rs` + `pager.rs` (`nvidia_wine = false`) + `texture.rs` + `resource.rs::placed_desc_from` (`3D` depth halving).
  - `heaps.rs`: per-`Kind` lock `AlignedPool`, `CardTilesFixed` (`4 MiB`), `SMALL_CARD_HEAP=64 MiB` (`<10 GiB`), `LARP_CARD_HEAP_MB`, per-`Kind` `GROWTH` (`LARP_HEAP_GROW_ONE`), transient OOM trim-and-retry, `second()` -> `pager::reclaim_kept()` + `LARP_OVERBUDGET_TRIM=1|0` (без `UPLOAD_SPARES=8` и refill-потоков).
  - `poolheap.rs`: `incompatible_float_alias()` (shoreline R11G11B10 / R16G16B16A16), сохранён `RetireStage`.
  - `cardmem.rs` + `frame.rs` + `texheap.rs`: `pressure_tick()`, `band_drop()` с `LARP_BAND_DROP=auto|1|0` (`auto` активен только `<10 GiB` VRAM).
  - `mips.rs` + `apps/larp/src/mips.rs`: `Pool` (`LARP_MIPS_READ_POOL`), `Memory::for_read` outside `with_mips` cap `64/128 MiB`, `row_prefix` / `row_dimensions` / batched `sent(&[u64])` (без правки `texevents.rs` и `bcpack.rs`).
  - `pipeline/manifest.rs`: все 9 новых runtime-флагов зарегистрированы в `RUNTIME_ONLY`.

## Env toggles & A/B Batch Scripts (`builds\burmalda-m30g-hle-mips-vram\`)
- [play-m30g-all-on.bat](builds/burmalda-m30g-hle-mips-vram/play-m30g-all-on.bat) -> `logs\play-m30g-all-on.log` (`m30f` якоря + `INFLATE=96`, `MIPS_POOL=1`, `LOW4G=1`, `GROW_ONE=1`, `TRIM=1`, `BAND_DROP=auto`, `LARP_CARD_TIMES=1`).
- [play-m30g-baseline-off.bat](builds/burmalda-m30g-hle-mips-vram/play-m30g-baseline-off.bat) -> `logs\play-m30g-baseline-off.log` (`m30f` якоря ON, все новые `m30g` флаги = `0`, `LARP_CARD_TIMES=1`).
- [play-m30g-ab-inflate-192.bat](builds/burmalda-m30g-hle-mips-vram/play-m30g-ab-inflate-192.bat) -> `logs\play-m30g-ab-inflate-192.log` (`all-on` + `LARP_INFLATE_CACHE_MB=192`, `LARP_INFLATE_STATS=1`).
- [play-m30g.bat](builds/burmalda-m30g-hle-mips-vram/play-m30g.bat) -> `logs\play.log` (повседневный запуск без `LARP_CARD_TIMES`).

## Verification (`2026-12-15`)
- **Unit tests (7 crates, `RUSTUP_TOOLCHAIN=stable`):** `775 passed; 0 failed; 19 pre-existing ignored`:
  - `larp`: `18/18` (`1 ignored`) | `larp-core`: `12/12` | `larp-formats`: `53/53` (`2 ignored`) | `larp-game`: `71/71` | `larp-gpu`: `381/381` (`12 ignored`) | `larp-hle`: `227/227` (`4 ignored`; удалён тест `v0.7.2` `bcpack::legal_end` `#1855`/`#470`, не относящийся к сохранённому `v0.5.5` `bcpack.rs`) | `larp-loader`: `13/13`.
- **Cache & Packaging:** `SHADER_GUARD_CHECKED=256 SHADER_GUARD_DIFFS=0`; `larp-shader` (`63` файлов `diffs=0`), `shader_cache.rs` и `bcpack.rs` 100% идентичны `m30f`; `builds/.../shader-replace/191ecaed66eea3b1.compute.dxil` = `40,636` байт; `VERIFY_AND_PACKAGE_PASS` (`BURMALDA-BUILD-ID:burmalda-m30g-hle-mips-vram;`), CLI `--version`/`--help`/`config` exit `0`.
- **Live A/B Telemetry (`2026-12-15`, Rig C, `0 ERROR`, `0` new crashes, `0` dropped PSOs):**
  - `play-m30g-all-on` (`INFLATE=96`, `MIPS_POOL=1`, `LOW4G=1`, `GROW_ONE=1`, `TRIM=1`, `BAND_DROP=auto`, `LARP_CARD_TIMES=1`): `ALL_GP (>=4k, n=56)` **`32.78 avg / 32.65 med FPS`**, `Prep 6.98 ms` (`-1.55 ms` vs `m30f-all-on` `8.53 ms`), `7,594 draws`, `avgP95=34.50 ms`, `deltaMed=1.10 ms`, `copyWait=0.641 ms`; `BIN_6k_8k (n=34)` **`33.31 FPS`** (`+2.18 FPS` vs `m30f` `31.13`), `BIN_8k+ (n=20)` **`32.15 FPS`** (`Prep 6.95 ms`, **`+5.30 FPS`** vs `m30f` `26.85 FPS`). ETW (`35.67s`): `CS=18,646/s`, `emu/g=0.534`, `nv/g=0.151`, `d3d12core=0.40%`, `dxgmms2=0.06%`, `WR31=10.12%`, `mi_malloc_aligned=0.26%`, `decompress_fastloop_unchecked_bmi2` выбыл из Top-25. Тёплый DXIL shed сработал сразу после `startup queue drained` (`count=6749, freed_mb=347.2`); VRAM `8,463–8,511 / 11,316 MB` (`over_target=0, refused=0, min_headroom=2,593 MB`).
  - `play-m30g-baseline-off` (новые флаги `m30g = 0`): `ALL_GP (n=56)` `32.62 avg / 32.35 med FPS`, `Prep 6.88 ms`, `7,551 draws`, `BIN_6k_8k=32.56 FPS`, `BIN_8k+=31.62 FPS` (`Prep 7.46 ms`), `avgP95=33.77 ms`, `deltaMed=1.05 ms`, `copyWait=0.636 ms`; ETW (`35.44s`): `CS=18,276/s`, `emu/g=0.538`, `nv/g=0.162`, `d3d12core=0.41%`, `dxgmms2=0.07%`, `WR31=9.21%`, `decompress_fastloop_unchecked_bmi2=0.19%` (`520` samples).
  - `play-m30g-ab-inflate-192` (`LARP_INFLATE_CACHE_MB=192`, `LARP_INFLATE_STATS=1`): `ALL_GP (n=45)` `32.60 avg / 32.20 med FPS`, `Prep 6.91 ms`, `7,774 draws`, `BIN_6k_8k=33.35 FPS`, `BIN_8k+=31.37 FPS`, `avgP95=34.27 ms`, `maxLong=240.6 ms`, `deltaMed=1.00 ms`, `copyWait=0.612 ms`; `dstorage: zlib reuse requests=268288 hits=21918 reused_mb=1865`; ETW (`35.42s`): `CS=18,893/s`, `emu/g=0.532`, `nv/g=0.156`, `d3d12core=0.41%`, `dxgmms2=0.07%`, `WR31=11.95%`.
  - `play-m30g` (чистовой без `LARP_CARD_TIMES`): ETW (`35.43s`) `CS=19,692/s`, `emu/g=0.545`, `nv/g=0.167`, `d3d12core=0.42%`, `dxgmms2=0.07%`, `WR31=9.37%` (`logs\play-m30g.log` обрывается на 54-й строке после `^C` от повторного отменённого старта).
- **A/B Decisions & Verdict:** Зафиксировать дефолтом **`LARP_INFLATE_CACHE_MB=96`** + `LARP_MIPS_READ_POOL=1`, `LARP_LOW4G_CUSHION=1`, `LARP_HEAP_GROW_ONE=1`, `LARP_OVERBUDGET_TRIM=1`, `LARP_BAND_DROP=auto` (`96 MiB` не уступает/опережает `192 MiB` при меньших `CS`/`WR31` и экономии `96 MiB` RAM). **`TESTED_OK`** — новая активная база для ветвления `m30h`.
