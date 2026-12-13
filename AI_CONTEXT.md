# Burmalda — AI Engineering Context

- **Project:** **Burmalda** (`burmalda.exe`, `BURMALDA_BUILD_ID`, `burmalda_pgo_flush`, GPL-3.0-or-later) — autonomous Windows D3D12/HLE/DXIL compatibility layer fork (from LarpCity/VODKA) for the target Xbox Series X title (v1.0.2.1).
- **Active Baseline:** `burmalda-m27-rebrand` (`TESTED_OK`, 0% shader cache rebuild vs `m26-pgo`, 2-pass LLVM IR-PGO Fat LTO `x86-64-v3`). Keep `crates/larp-shader`, `shaders/replace`, `shader_cache.rs`, and `#925` view-heap layout untouched whenever aiming for `0%` shader rebuild.
- **Universal Hardware Target:** CPUs from `Ryzen 5 8400F` / `i5-14400F` to `i7-14700KF` / `i9-13900KF`, `16–32 GB RAM`, NVIDIA `RTX 3060 8 GB` to `RTX 3080 Ti 12 GB` / `RTX 5060` / `RTX 5070` (Win11, D3D12 Agility SDK 1.620.2). No single-PC hacks or 8 GB VRAM / 16 GB RAM regressions.
- **Key Empirical Findings (pre-m29):**
  - Moving-scene shadow/AO noise around NPCs/cars/railings vanishes with `LARP_RT=off` -> root cause is **DXR RTGI/RTAO in motion** amplified by 720p DLSS `M-INT8` upscaling (`SSRO`, `DLSS_AUTO_EXPOSURE`, `Async Compute`, and `sendprep` ruled out by live A/B tests).
  - Live `When::Reset` setting toggles (`shadow_soft_shadows`, `upscaler_mode`) trigger a `0xc0000005` UAF in `resource::hosted` -> `formatviews::casts_for` (`crates/larp-gpu/src/formatviews.rs:62`).
- **2-Phase Roadmap:**
  1. **Phase 1 — Full Native 1080p & GPU FPS (`m29a`):** Clean native / DLAA FP16 path without `M-INT8` blur + GPU optimizations (`#5441` Wave32 mesh shaders, upstream GPU/RT PRs) + `When::Reset` UAF fix.
  2. **Phase 2 — Targeted RTGI/RTAO In-Motion Fix (`m29b`) & Final PGO:** Fix dynamic TLAS/BLAS + motion vectors sync (`rt.rs`/`bvh.rs`), `#3586` (`tmin >= 0`), `#5803` (NaN/Inf), `shaders/replace/` Wave32 denoiser audit; selectively cherry-pick 5 verified `m28` fixes (`#709` range allocator, BVH 4096+ & CPU triangle validator, `null_uav_format`+`#3196`, `DLSS_AUTO_EXPOSURE=0`/`rr/gbuffer.rs`/safe settings, RAM/NVAPI/DRED) + fresh 2-pass PGO (`scripts/build-pgo.ps1`).
