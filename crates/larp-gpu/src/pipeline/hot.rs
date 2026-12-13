//! Hot-Set MRU PSO prewarm tracker (`cache/pipelines/hot-pipelines.mru`).
//!
//! Tracks only graphics pipelines that are actually bound/drawn during gameplay
//! so the next startup pre-creates those live `ID3D12PipelineState` objects from
//! their cached blobs in memory, avoiding in-world `CreateGraphicsPipelineState` /
//! `nvwgf2umx` lock storms.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub(crate) type HotKey = [u8; 16];

const MAGIC: &[u8; 8] = b"VDKHOT01";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 28;
const DEFAULT_MAX_HOT_PSO: usize = 8000;
const MAX_CAP_CLAMP: usize = 20_000;
const DEFAULT_MIN_COMMIT_MB: u64 = 4096;
const EARLY_SAVE_HITS: usize = 256;

static STARTUP_HOT: OnceLock<HashMap<HotKey, u32>> = OnceLock::new();
static TRACKER: OnceLock<Mutex<HotTracker>> = OnceLock::new();
static HOT_EPOCH: AtomicU32 = AtomicU32::new(1);

fn parse_bool_flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
        Err(_) => default,
    }
}

/// Whether Hot-Set PSO prewarming (`hot-pipelines.mru`) is active (`LARP_HOT_PSO_PREWARM=0` disables).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_bool_flag("LARP_HOT_PSO_PREWARM", true) && max_hot_pso() > 0)
}

/// Maximum number of hot graphics PSOs tracked and prewarmed (`LARP_HOT_PSO_MAX`, default `8000`, `0..=20000`).
pub(crate) fn max_hot_pso() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LARP_HOT_PSO_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.min(MAX_CAP_CLAMP))
            .unwrap_or(DEFAULT_MAX_HOT_PSO)
    })
}

/// Minimum available `min(avail_pagefile, avail_phys)` headroom (bytes) required to continue hot prewarm (`LARP_HOT_PSO_MIN_COMMIT_MB`, default `4096`).
pub(crate) fn min_commit_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("LARP_HOT_PSO_MIN_COMMIT_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_MIN_COMMIT_MB);
        mb << 20
    })
}

/// Current draw-hit epoch (advanced every 60s so already-prewarmed PSOs stay at the MRU top without hot-path locks).
#[inline(always)]
pub(crate) fn current_epoch() -> u32 {
    HOT_EPOCH.load(Ordering::Relaxed)
}

/// Advances [`HOT_EPOCH`], skipping `0` (reserved for "not drawn this session").
pub(crate) fn advance_epoch() {
    let mut cur = HOT_EPOCH.load(Ordering::Relaxed);
    loop {
        let next = cur.wrapping_add(1).max(1);
        match HOT_EPOCH.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(obs) => cur = obs,
        }
    }
}

/// Decodes a 32-hex-char `Pending::key` (base or quad-mask) into a compact 16-byte [`HotKey`].
pub(crate) fn parse_hex_key(hex: &str) -> Option<HotKey> {
    let bytes = hex.as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 16];
    for i in 0..16 {
        let hi = hex_val(bytes[i * 2])?;
        let lo = hex_val(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

struct HotTracker {
    entries: HashMap<HotKey, u64>,
    next_seq: u64,
    cap: usize,
    dirty: bool,
    new_hits_since_save: usize,
}

impl HotTracker {
    fn from_loaded(keys_mru: &[HotKey], cap: usize) -> Self {
        let count = keys_mru.len().min(cap);
        let mut entries = HashMap::with_capacity(count);
        for (idx, &key) in keys_mru.iter().take(count).enumerate() {
            // Index 0 = most recent -> highest seq.
            let seq = (count - idx) as u64;
            entries.insert(key, seq);
        }
        Self {
            entries,
            next_seq: count as u64,
            cap,
            dirty: false,
            new_hits_since_save: 0,
        }
    }

    fn record_draw(&mut self, key: HotKey) -> bool {
        if self.cap == 0 {
            return false;
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let is_new = self.entries.insert(key, self.next_seq).is_none();
        self.dirty = true;
        if is_new {
            self.new_hits_since_save += 1;
        }
        let high_water = self.cap + (self.cap / 4).max(256);
        if self.entries.len() > high_water {
            self.prune_to_cap();
        }
        self.new_hits_since_save >= EARLY_SAVE_HITS
    }

    fn prune_to_cap(&mut self) {
        if self.entries.len() <= self.cap {
            return;
        }
        let mut seqs: Vec<u64> = self.entries.values().copied().collect();
        let drop_count = seqs.len().saturating_sub(self.cap);
        if drop_count == 0 {
            return;
        }
        // `nth` index equals `drop_count`: elements >= cutoff stay (top `self.cap` newest seqs).
        let (_, cutoff, _) = seqs.select_nth_unstable(drop_count);
        let min_keep_seq = *cutoff;
        self.entries.retain(|_, seq| *seq >= min_keep_seq);
    }

    fn take_snapshot_if_dirty(&mut self) -> Option<(Vec<(HotKey, u64)>, usize)> {
        if !self.dirty || self.cap == 0 {
            return None;
        }
        let snapshot: Vec<(HotKey, u64)> = self.entries.iter().map(|(&k, &s)| (k, s)).collect();
        self.dirty = false;
        self.new_hits_since_save = 0;
        Some((snapshot, self.cap))
    }
}

fn fnv1a_64(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn hot_file_path() -> Option<PathBuf> {
    Some(super::blobs::dir()?.join("hot-pipelines.mru"))
}

fn parse_hot_file_bytes(bytes: &[u8], cap: usize) -> Result<Vec<HotKey>, &'static str> {
    if bytes.len() < HEADER_LEN {
        return Err("header truncated");
    }
    if &bytes[0..8] != MAGIC {
        return Err("invalid magic");
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if version != VERSION {
        return Err("unsupported version");
    }
    let key_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    if key_len != size_of::<HotKey>() {
        return Err("key_len mismatch");
    }
    let count = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    let stored_hash = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
    let payload = &bytes[HEADER_LEN..];
    let expected_bytes = count.checked_mul(key_len).ok_or("count overflow")?;
    if payload.len() != expected_bytes {
        return Err("payload length mismatch");
    }
    if fnv1a_64(payload) != stored_hash {
        return Err("checksum mismatch");
    }
    let take = count.min(cap);
    let mut keys = Vec::with_capacity(take);
    for chunk in payload.chunks_exact(key_len).take(take) {
        let mut key = [0u8; 16];
        key.copy_from_slice(chunk);
        keys.push(key);
    }
    Ok(keys)
}

fn load_from_path(path: &Path, cap: usize) -> Vec<HotKey> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    match parse_hot_file_bytes(&bytes, cap) {
        Ok(keys) => keys,
        Err(reason) => {
            tracing::warn!(reason, path = %path.display(), "hot_pso: ignoring damaged hot-pipelines.mru");
            Vec::new()
        }
    }
}

fn save_to_path(path: &Path, mut snapshot: Vec<(HotKey, u64)>, cap: usize) -> std::io::Result<usize> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Sort strictly newest-first (MRU index 0 = highest seq), tie-break by key for determinism.
    snapshot.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    snapshot.truncate(cap);
    let count = snapshot.len();
    let mut buf = Vec::with_capacity(HEADER_LEN + count * size_of::<HotKey>());
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&VERSION.to_le_bytes());
    buf.extend_from_slice(&(size_of::<HotKey>() as u32).to_le_bytes());
    buf.extend_from_slice(&(count as u32).to_le_bytes());
    buf.extend_from_slice(&0u64.to_le_bytes()); // hash placeholder
    for (key, _) in &snapshot {
        buf.extend_from_slice(key);
    }
    let hash = fnv1a_64(&buf[HEADER_LEN..]);
    buf[20..28].copy_from_slice(&hash.to_le_bytes());

    static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp_name = format!(
        "hot-pipelines.mru.tmp.{}.{}",
        std::process::id(),
        SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let tmp = path.with_file_name(tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&tmp)?;
        f.write_all(&buf)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(count)
}

fn tracker() -> &'static Mutex<HotTracker> {
    TRACKER.get_or_init(|| {
        let cap = if enabled() { max_hot_pso() } else { 0 };
        Mutex::new(HotTracker::from_loaded(&[], cap))
    })
}

/// Loads `hot-pipelines.mru` once before `listed()` queues startup pipelines.
pub(crate) fn load() {
    if !enabled() {
        return;
    }
    let cap = max_hot_pso();
    STARTUP_HOT.get_or_init(|| {
        let keys = hot_file_path().map(|p| load_from_path(&p, cap)).unwrap_or_default();
        let _ = TRACKER.set(Mutex::new(HotTracker::from_loaded(&keys, cap)));
        let mut map = HashMap::with_capacity(keys.len());
        for (rank, key) in keys.iter().enumerate() {
            map.entry(*key).or_insert(rank as u32);
        }
        tracing::info!(
            keys = map.len(),
            cap,
            min_commit_mb = min_commit_bytes() >> 20,
            "hot_pso: loaded startup hot-set"
        );
        map
    });
}

pub(crate) fn startup_rank(key: &HotKey) -> Option<u32> {
    STARTUP_HOT.get().and_then(|m| m.get(key).copied())
}

pub(crate) fn is_startup_hot(key: &HotKey) -> bool {
    startup_rank(key).is_some()
}

pub(crate) fn record_draw(key: HotKey) {
    if !enabled() {
        return;
    }
    let trigger_early = tracker().lock().unwrap_or_else(|e| e.into_inner()).record_draw(key);
    if trigger_early {
        super::blobs::request_hot_save();
    }
}

pub(crate) fn is_dirty() -> bool {
    TRACKER
        .get()
        .is_some_and(|t| t.lock().unwrap_or_else(|e| e.into_inner()).dirty)
}

/// Atomically persists updated MRU order if any draw hits happened since last save.
pub(crate) fn save_if_dirty() {
    if !enabled() {
        return;
    }
    let Some(path) = hot_file_path() else {
        return;
    };
    let Some(t) = TRACKER.get() else {
        return;
    };
    let taken = { t.lock().unwrap_or_else(|e| e.into_inner()).take_snapshot_if_dirty() };
    let Some((snapshot, cap)) = taken else {
        return;
    };
    match save_to_path(&path, snapshot, cap) {
        Ok(saved) => {
            let (prewarmed, hits, in_world_kept, inline_here) = super::make::hot_stats();
            let pct = if prewarmed > 0 { (hits as f64 / prewarmed as f64) * 100.0 } else { 0.0 };
            tracing::info!(
                saved,
                prewarmed_hot = prewarmed,
                prewarmed_hits = hits,
                hit_pct = format_args!("{pct:.1}%"),
                in_world_kept,
                inline_make_here = inline_here,
                "hot_pso: saved MRU index"
            );
        }
        Err(e) => {
            t.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
            tracing::warn!(error = %e, path = %path.display(), "hot_pso: failed to write hot-pipelines.mru");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key(id: u64) -> HotKey {
        let mut k = [0u8; 16];
        k[..8].copy_from_slice(&id.to_le_bytes());
        k[8..16].copy_from_slice(&(id.wrapping_mul(0x9E37_79B9_7F4A_7C15)).to_le_bytes());
        k
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("larp_hot_test_{}_{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("hot-pipelines.mru")
    }

    #[test]
    fn roundtrip_and_mru_order() {
        let path = temp_path("roundtrip");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        let mut tracker = HotTracker::from_loaded(&[], 200);
        // Simulate 99 keys + 1 distinct quad key (distinct 32-hex keys decode to distinct HotKeys).
        for i in 0..99u64 {
            tracker.record_draw(test_key(i));
        }
        let base_hex = "0123456789abcdef0123456789abcdef";
        let quad_hex = "fedcba9876543210fedcba9876543210";
        let base_key = parse_hex_key(base_hex).unwrap();
        let quad_key = parse_hex_key(quad_hex).unwrap();
        assert_ne!(base_key, quad_key);
        tracker.record_draw(quad_key);

        let (snap, cap) = tracker.take_snapshot_if_dirty().unwrap();
        let written = save_to_path(&path, snap, cap).unwrap();
        assert_eq!(written, 100);

        let loaded = load_from_path(&path, 200);
        assert_eq!(loaded.len(), 100);
        // Most recent (quad_key) is rank 0, oldest (test_key(0)) is rank 99.
        assert_eq!(loaded[0], quad_key);
        for rank in 1..100 {
            assert_eq!(loaded[rank], test_key((99 - rank) as u64));
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn eviction_keeps_refreshed_and_newest_under_cap() {
        let path = temp_path("eviction");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        let initial: Vec<HotKey> = (0..100u64).map(test_key).collect();
        let mut tracker = HotTracker::from_loaded(&initial, 100);

        // Keys 0..20 were freshest initially (rank 0..19 -> seq 100..81),
        // simulate run #2 touching them again, then driving into a new area (+50 keys: 100..150).
        for i in 0..20u64 {
            tracker.record_draw(test_key(i));
        }
        for i in 100..150u64 {
            tracker.record_draw(test_key(i));
        }
        let (snap, cap) = tracker.take_snapshot_if_dirty().unwrap();
        let written = save_to_path(&path, snap, cap).unwrap();
        assert_eq!(written, 100);

        let loaded = load_from_path(&path, 100);
        assert_eq!(loaded.len(), 100);
        for i in 0..20u64 {
            assert!(loaded.contains(&test_key(i)), "refreshed hot key {i} was evicted");
        }
        for i in 100..150u64 {
            assert!(loaded.contains(&test_key(i)), "new area key {i} missing");
        }
        // The untouched middle-old keys 50..100 (lowest initial seqs 50..1) were evicted!
        for i in 50..100u64 {
            assert!(!loaded.contains(&test_key(i)), "stale key {i} should have been evicted");
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn corrupt_or_truncated_file_recovers_cleanly() {
        let path = temp_path("corrupt");
        let dir = path.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);

        let mut tracker = HotTracker::from_loaded(&[], 16);
        tracker.record_draw(test_key(1));
        tracker.record_draw(test_key(2));
        let (snap, cap) = tracker.take_snapshot_if_dirty().unwrap();
        save_to_path(&path, snap, cap).unwrap();
        let valid = std::fs::read(&path).unwrap();

        // 1) Corrupt magic
        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        std::fs::write(&path, &bad_magic).unwrap();
        assert!(load_from_path(&path, 16).is_empty());

        // 2) Wrong key_len
        let mut bad_klen = valid.clone();
        bad_klen[12..16].copy_from_slice(&32u32.to_le_bytes());
        std::fs::write(&path, &bad_klen).unwrap();
        assert!(load_from_path(&path, 16).is_empty());

        // 3) Bad checksum
        let mut bad_hash = valid.clone();
        let last = bad_hash.len() - 1;
        bad_hash[last] ^= 0xFF;
        std::fs::write(&path, &bad_hash).unwrap();
        assert!(load_from_path(&path, 16).is_empty());

        // 4) Truncated payload
        std::fs::write(&path, &valid[..valid.len() - 5]).unwrap();
        assert!(load_from_path(&path, 16).is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_overwrite_leaves_no_tmp() {
        let path = temp_path("atomic");
        let dir = path.parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);

        let mut tracker = HotTracker::from_loaded(&[], 16);
        tracker.record_draw(test_key(10));
        let (snap1, cap) = tracker.take_snapshot_if_dirty().unwrap();
        save_to_path(&path, snap1, cap).unwrap();

        tracker.record_draw(test_key(20));
        let (snap2, cap) = tracker.take_snapshot_if_dirty().unwrap();
        save_to_path(&path, snap2, cap).unwrap();

        let loaded = load_from_path(&path, 16);
        assert_eq!(loaded, vec![test_key(20), test_key(10)]);
        let leftovers: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn defaults_preserve_cap_8000_and_commit_guard_4096_mb() {
        assert_eq!(DEFAULT_MAX_HOT_PSO, 8000);
        assert_eq!(DEFAULT_MIN_COMMIT_MB, 4096);
    }
}
