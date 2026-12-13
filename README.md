# Burmalda

Windows Direct3D 12 / HLE / DXIL compatibility layer (GPL-3.0-or-later) for running Xbox Series X|S titles on PC.

## Build

```powershell
cargo build --release -p larp
```

Or use `scripts/build-pgo.ps1` for reproducible 2-pass LLVM IR-PGO builds (`Generate` / `Merge` / `Use`).

## License & Lineage

Fork based on LarpCity / VODKA (`GPL-3.0-or-later`). See [LICENSE](LICENSE).
