//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers (uploads keep a bounded burst reserve): made and let go every frame, they would
//! otherwise make and release a heap at the boundary. When memory use
//! reaches the target on a tight-budget card, the sweep can release a card
//! spare that has stayed empty for several seconds. A heap's number stays
//! its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made outside the pool lock; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// Smaller heaps for `Kind::GpuUpload` so an idle spare costs at most 32 MiB VRAM.
const GPU_UPLOAD_HEAP: u64 = 32 << 20;
const GPU_UPLOAD_MOST: u64 = 16 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;
/// Let buffers made every frame keep reusing the spare under pressure.
const SPARE_IDLE_MS: u64 = 5_000;

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// CPU-mapped VRAM (`D3D12_HEAP_TYPE_GPU_UPLOAD`, ReBAR) for buffers rewritten every use.
    GpuUpload = 4,
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if matches!(self, Kind::Card | Kind::GpuUpload) {
            crate::hostmem::Place::Card
        } else {
            crate::hostmem::Place::Pc
        }
    }
}

fn heap_size(kind: Kind) -> u64 {
    if kind == Kind::GpuUpload { GPU_UPLOAD_HEAP } else { HEAP }
}

fn most_size(kind: Kind) -> u64 {
    if kind == Kind::GpuUpload { GPU_UPLOAD_MOST } else { MOST }
}

struct Heap {
    heap: ID3D12Heap,
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// When a card, GPU-upload, or upload heap became completely free, cleared on reuse.
    empty_since: Option<u64>,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    growth: Growth,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Growth {
    #[default]
    Ready,
    RetryAfter(u64),
    Unsupported,
}

impl Growth {
    fn allowed(self, now: u64) -> bool {
        match self {
            Self::Ready => true,
            Self::RetryAfter(deadline) => now >= deadline,
            Self::Unsupported => false,
        }
    }

    fn failed(self, error: Option<HRESULT>, now: u64) -> Self {
        if self != Self::Unsupported && error == Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
            Self::RetryAfter(now.saturating_add(1_000))
        } else {
            Self::Unsupported
        }
    }
}

#[repr(align(64))]
struct AlignedPool(Mutex<Pool>);
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for AlignedPool {}

static POOLS: [AlignedPool; 5] = [const { AlignedPool(Mutex::new(Pool { heaps: Vec::new(), growth: Growth::Ready })) }; 5];

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pool(kind: Kind) -> std::sync::MutexGuard<'static, Pool> {
    POOLS[kind as usize].0.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bounded upload heap growth gate: prevents driver re-entry or a stalled
/// `CreateHeap` from wedging foreground threads beyond `limit`.
struct UploadGate {
    owner: Mutex<Option<std::thread::ThreadId>>,
    done: std::sync::Condvar,
}

struct UploadPermit<'a>(&'a UploadGate);

impl Drop for UploadPermit<'_> {
    fn drop(&mut self) {
        *self.0.owner.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.0.done.notify_one();
    }
}

impl UploadGate {
    const fn new() -> Self {
        Self {
            owner: Mutex::new(None),
            done: std::sync::Condvar::new(),
        }
    }

    fn begin(&self, limit: std::time::Duration) -> Option<UploadPermit<'_>> {
        let me = std::thread::current().id();
        let owner = self.owner.lock().unwrap_or_else(|e| e.into_inner());
        if *owner == Some(me) {
            return None;
        }
        let (mut owner, _) = self
            .done
            .wait_timeout_while(owner, limit, |o| o.is_some())
            .unwrap_or_else(|e| e.into_inner());
        if owner.is_some() {
            return None;
        }
        *owner = Some(me);
        Some(UploadPermit(self))
    }

    fn get_or_grow<T>(
        &self,
        limit: std::time::Duration,
        mut take: impl FnMut() -> Option<Option<T>>,
        grow: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        if let Some(result) = take() {
            return result;
        }
        let permit = self.begin(limit);
        if let Some(result) = take() {
            return result;
        }
        let _owner = permit?;
        grow()
    }
}

// Adapted from iPixzl/larp's upload burst handling. Keep Burmalda's
// five independent cache-line-aligned heap kinds (including Kind::GpuUpload = 32 MiB).
static GROWTH: [Mutex<()>; 5] = [const { Mutex::new(()) }; 5];
static UPLOAD_GROWTH: UploadGate = UploadGate::new();
const UPLOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const UPLOAD_LIMIT: usize = 4;
const UPLOAD_IDLE_MS: u64 = 10_000;
static PRESSURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn needs_room(pool: &Pool) -> bool {
    pool.growth == Growth::Ready
        && !PRESSURE.load(Ordering::Relaxed)
        && pool
            .heaps
            .iter()
            .flatten()
            .flat_map(|h| h.free.values())
            .map(|n| n / MOST)
            .sum::<u64>()
            < 2
}

fn request_growth(device: &ID3D12Device) {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let device = device.clone();
        let work = move || {
            crate::host::background_thread();
            while rx.recv().is_ok() {
                let Some(_growth) = UPLOAD_GROWTH.begin(UPLOAD_WAIT) else { continue };
                let needed = needs_room(&pool(Kind::Upload));
                if needed {
                    let _ = grow(&device, Kind::Upload, 0);
                }
            }
        };
        std::thread::Builder::new()
            .name("larp-upload-heaps".into())
            .spawn(work)
            .ok()
            .map(|_| tx)
    });
    if let Some(tx) = worker {
        let _ = tx.try_send(());
    }
}

fn trim_upload(empty: usize, since: Option<u64>, now: u64, pressure: bool) -> bool {
    pressure || (empty > 2 && since.is_some_and(|t| now.saturating_sub(t) >= UPLOAD_IDLE_MS))
}

/// Trim one cold spare per tick, or all empty uploads under memory pressure.
/// Freeing a heap can enter the driver, so release after unlocking the table.
pub(crate) fn second() {
    if !crate::perf_flags::upload_heap_retain() && !crate::perf_flags::heap_grow_one() {
        return;
    }
    let pressure = crate::host::host()
        .and_then(|h| h.video_memory())
        .is_some_and(|[_, _, budget, used]| budget > 0 && used > budget / 4 * 3);
    PRESSURE.store(pressure, Ordering::Relaxed);
    if !crate::perf_flags::upload_heap_retain() {
        return;
    }
    let now = crate::host::now_ms();
    let mut retired = Vec::new();
    {
        let mut pool = pool(Kind::Upload);
        let empty = pool.heaps.iter().flatten().filter(|h| h.empty()).count();
        for slot in &mut pool.heaps {
            if slot.as_ref().is_some_and(|h| h.empty() && trim_upload(empty, h.empty_since, now, pressure)) {
                retired.extend(slot.take());
                if !pressure {
                    break;
                }
            }
        }
    }
    if !retired.is_empty() {
        retire_uploads(retired);
    }
}

/// Releasing a 128 MiB heap may block in the driver. Keep the sweep off the
/// presentation thread, with a bounded backlog and a synchronous fallback.
fn retire_uploads(heaps: Vec<Heap>) {
    use std::sync::{OnceLock, mpsc};
    static REAPER: OnceLock<Option<mpsc::SyncSender<Vec<Heap>>>> = OnceLock::new();
    let release_all = |batch: Vec<Heap>| {
        for heap in batch {
            release(Kind::Upload, Some(heap));
        }
    };
    let worker = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("larp-upload-release".into())
            .spawn(move || {
                crate::host::background_thread();
                rx.into_iter().for_each(release_all);
            })
            .ok()
            .map(|_| tx)
    });
    match worker {
        Some(tx) => match tx.try_send(heaps) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(batch) | mpsc::TrySendError::Disconnected(batch)) => release_all(batch),
        },
        None => release_all(heaps),
    }
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects each kind's table independently: the heap is made outside
/// the pool lock, so that a creation (a driver call of 128 MiB) never holds up
/// the buffers the host gives back ([`put_back`]) or another take that finds
/// room. The made heap is then installed under the kind's lock, in a free
/// number looked for again (one may have been released meanwhile), with its
/// first piece cut from it. A heap is in `POOLS` only once installed, so
/// nothing cuts from it or releases it before. Only misses serialize, and only
/// within the same kind.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let one = crate::perf_flags::heap_grow_one();
    // Some(None) is a refusal, not a request for more space.
    let available = || {
        let mut pool = pool(kind);
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (&at, &n) = h.free.iter().find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            h.empty_since = None;
            let result = (h.heap.clone(), i, at);
            let ahead = one && kind == Kind::Upload && len >= MOST / 2 && needs_room(&pool);
            return Some(Some((result, ahead)));
        }
        (pool.growth != Growth::Ready && !pool.growth.allowed(crate::host::now_ms())).then_some(None)
    };
    let make = || {
        let made = grow(device, kind, len)?;
        let ahead = one && kind == Kind::Upload && len >= MOST / 2 && heap_size(kind) - len < 2 * MOST;
        Some((made, ahead))
    };
    let (piece, ahead) = take_or_grow(kind, one, available, make)?;
    if ahead {
        request_growth(device);
    }
    Some(piece)
}

fn take_or_grow<T>(
    kind: Kind,
    one: bool,
    available: impl Fn() -> Option<Option<T>>,
    make: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if !one {
        available().unwrap_or_else(make)
    } else if kind == Kind::Upload {
        UPLOAD_GROWTH.get_or_grow(UPLOAD_WAIT, available, make)
    } else {
        available().unwrap_or_else(|| {
            let _growth = GROWTH[kind as usize].lock().unwrap_or_else(|e| e.into_inner());
            available().unwrap_or_else(make)
        })
    }
}

// A zero reservation installs a whole spare. Failure to make a speculative
// heap must never blacklist normal allocations.
fn grow(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let heap_bytes = heap_size(kind);
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_bytes,
        Properties: match kind {
            Kind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Kind::GpuUpload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let error = made.as_ref().err().map(|e| e.code());
    let Some(heap) = made.ok().and(heap) else {
        if len == 0 {
            return None;
        }
        let mut pool = pool(kind);
        let previous = pool.growth;
        pool.growth = previous.failed(error, crate::host::now_ms());
        let state = pool.growth;
        drop(pool);
        if previous == Growth::Ready || (previous != state && state == Growth::Unsupported) {
            tracing::warn!(kind = kind as usize, ?error, ?state, "heap growth failed, falling back to committed buffers");
        }
        return None;
    };
    crate::made::at("heap of placed buffers", heap_bytes);
    crate::hostmem::heap_of_pieces(kind.place(), heap_bytes);
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let mut free = BTreeMap::new();
    if heap_bytes > len {
        free.insert(len, heap_bytes - len);
    }
    let made = Heap {
        heap: heap.clone(),
        size: heap_bytes,
        free,
        free_bytes: heap_bytes - len,
        empty_since: (len == 0).then(crate::host::now_ms),
    };
    let mut pool = pool(kind);
    if len != 0 && matches!(pool.growth, Growth::RetryAfter(_)) {
        pool.growth = Growth::Ready;
    }
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: Kind, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: Kind, heap: usize, mut at: u64, mut len: u64) {
    let retain = kind == Kind::Upload && crate::perf_flags::upload_heap_retain();
    let released = {
        let mut pool = pool(kind);
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        if !h.empty() {
            return;
        }
        if matches!(kind, Kind::Card | Kind::GpuUpload) || retain {
            h.empty_since = Some(crate::host::now_ms());
        }
        if retain && pool.heaps.iter().flatten().filter(|h| h.empty()).count() <= UPLOAD_LIMIT {
            return;
        }
        if pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty)) {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    // Dropped outside the lock: the host's release of the heap.
    release(kind, released);
}

fn release(kind: Kind, released: Option<Heap>) {
    if let Some(h) = released {
        crate::hostmem::heap_of_pieces_gone(kind.place(), h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
}

fn spare_idle(empty_since: Option<u64>, now: u64) -> bool {
    empty_since.is_some_and(|since| now.saturating_sub(since) >= SPARE_IDLE_MS)
}

/// Releases cold, fully empty card / GPU-upload spares under local memory pressure.
/// The pool lock covers the age check and removal, so a racing allocation
/// either gets the heap and clears its age or searches for another one.
pub(crate) fn trim_idle_card_spare() {
    if !crate::cardmem::tight_budget() || !crate::cardmem::figures().is_some_and(|f| f.used >= f.target()) {
        return;
    }
    let now = crate::host::now_ms();
    for kind in [Kind::Card, Kind::GpuUpload] {
        let released = {
            let mut pool = pool(kind);
            pool.heaps
                .iter_mut()
                .find(|h| h.as_ref().is_some_and(|h| spare_idle(h.empty_since, now)))
                .and_then(Option::take)
        };
        release(kind, released);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_growth_does_not_gate_other_heap_kinds_or_uncoordinated_requests() {
        let result = take_or_grow(Kind::Upload, true, || None, || {
            // Simulate a driver callback while the upload heap is being created.
            assert_eq!(take_or_grow(Kind::Upload, true, || None, || Some(0)), None);
            assert_eq!(take_or_grow(Kind::Upload, false, || None, || Some(1)), Some(1));
            for kind in [Kind::ReadBack, Kind::Card, Kind::Shared, Kind::GpuUpload] {
                assert_eq!(take_or_grow(kind, true, || None, || Some(2)), Some(2));
            }
            Some(3)
        });
        assert_eq!(result, Some(3));
    }

    #[test]
    fn transient_memory_pressure_does_not_disable_a_pool_for_the_session() {
        let oom = Some(HRESULT(crate::object::E_OUTOFMEMORY));
        let cooling = Growth::Ready.failed(oom, 100);
        assert!(!cooling.allowed(1099));
        assert!(cooling.allowed(1100));
        let unsupported = cooling.failed(None, 1100);
        assert!(!unsupported.allowed(u64::MAX));
        assert_eq!(unsupported.failed(oom, 1200), Growth::Unsupported);
    }

    #[test]
    fn upload_bursts_hold_spares_only_while_useful() {
        assert!(!trim_upload(3, Some(20), UPLOAD_IDLE_MS + 19, false));
        assert!(trim_upload(3, Some(20), UPLOAD_IDLE_MS + 20, false));
        assert!(!trim_upload(2, Some(20), UPLOAD_IDLE_MS + 20, false));
        assert!(trim_upload(1, Some(20), 20, true));
    }

    #[test]
    fn trim_requires_a_continuously_empty_spare() {
        assert!(!spare_idle(None, 20_000));
        assert!(!spare_idle(Some(1_000), 999));
        assert!(!spare_idle(Some(1_000), 1_000 + SPARE_IDLE_MS - 1));
        assert!(spare_idle(Some(1_000), 1_000 + SPARE_IDLE_MS));
        assert!(!spare_idle(Some(6_001), 6_001));
    }

    #[test]
    fn gpu_upload_placed_buffers_and_uav_aliases_on_hardware() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter; returns cleanly if unavailable.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            return;
        }
        let Some(device) = device else { return };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        // SAFETY: plain feature query into a zeroed struct of its own size.
        let asked = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        if asked.is_err() || !options.GPUUploadHeapSupported.as_bool() {
            return;
        }

        // 1. Sub-allocated placed GPU_UPLOAD scratch buffer -> Map -> verify heap type -> drop returns piece.
        let b1 = buffer(
            &device,
            Kind::GpuUpload,
            crate::hostmem::Pool::Bind,
            4 << 20,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_NONE,
        )
        .expect("placed Kind::GpuUpload buffer (NONE) failed");
        let mut heap_props = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: live placed resource.
        unsafe { b1.GetHeapProperties(Some(&mut heap_props), None) }.expect("GetHeapProperties failed");
        assert_eq!(heap_props.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
        let mut p1 = std::ptr::null_mut();
        // SAFETY: live GPU_UPLOAD placed buffer.
        unsafe {
            b1.Map(0, None, Some(&mut p1)).expect("Map on placed GPU_UPLOAD failed");
            std::ptr::write_bytes(p1.cast::<u8>(), 0xA5, 4096);
            b1.Unmap(0, None);
        }
        let before_given = COUNT[1].load(Ordering::Acquire);
        drop(b1);
        assert!(COUNT[1].load(Ordering::Acquire) > before_given, "dropping placed GPU_UPLOAD buffer must return piece");

        // 2. Placed GPU_UPLOAD buffer with ALLOW_UNORDERED_ACCESS -> Map -> write -> drop.
        let b2 = buffer(
            &device,
            Kind::GpuUpload,
            crate::hostmem::Pool::Copies,
            128 << 10,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
        .expect("placed Kind::GpuUpload buffer (ALLOW_UNORDERED_ACCESS) failed");
        let mut p2 = std::ptr::null_mut();
        // SAFETY: live GPU_UPLOAD UAV placed buffer.
        unsafe {
            b2.Map(0, None, Some(&mut p2)).expect("Map on placed GPU_UPLOAD UAV failed");
            std::ptr::write_bytes(p2.cast::<u8>(), 0x5A, 4096);
            b2.Unmap(0, None);
        }
        drop(b2);

        // 3. Dedicated GPU_UPLOAD heap with offset=0 and offset=65536 placed UAV aliases (`fed_copy` + `on_element` pattern).
        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: 256 << 10,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain heap creation.
        unsafe { device.CreateHeap(&heap_desc, &mut heap) }.expect("CreateHeap(GPU_UPLOAD) failed");
        let heap = heap.expect("GPU_UPLOAD heap missing");
        let uav_desc = |width: u64| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut base_res: Option<ID3D12Resource> = None;
        let mut alias_res: Option<ID3D12Resource> = None;
        let mut base_ptr = std::ptr::null_mut();
        // SAFETY: live heap, intentionally aliased subresource placements (offset 0 and 65536) and write-combined Map.
        unsafe {
            device
                .CreatePlacedResource(&heap, 0, &uav_desc(256 << 10), D3D12_RESOURCE_STATE_COMMON, None, &mut base_res)
                .expect("CreatePlacedResource at offset 0 on GPU_UPLOAD failed");
            let base_res = base_res.expect("base_res missing");
            base_res.Map(0, None, Some(&mut base_ptr)).expect("Map on fed_copy GPU_UPLOAD buffer failed");
            std::ptr::write_bytes(base_ptr.cast::<u8>(), 0x3C, 4096);
            device
                .CreatePlacedResource(
                    &heap,
                    65536,
                    &uav_desc(192 << 10),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut alias_res,
                )
                .expect("CreatePlacedResource at offset 65536 (on_element alias) on GPU_UPLOAD failed");
            base_res.Unmap(0, None);
        }
        drop(alias_res);
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > most_size(kind) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > most_size(kind) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps: u64 = POOLS
        .iter()
        .map(|p| p.0.lock().unwrap_or_else(|e| e.into_inner()).heaps.iter().flatten().count() as u64)
        .sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}
