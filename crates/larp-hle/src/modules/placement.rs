//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`larp_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// Win32 `PROCESSOR_NUMBER` for `SetThreadIdealProcessorEx`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessorNumber {
    pub group: u16,
    pub number: u8,
    pub reserved: u8,
}

/// Universal CPU-topology placement for background pipeline/cache workers
/// (`LARP_HYBRID_PLACEMENT`, default ON; set `=0` to skip CPU Set moves).
fn hybrid_placement_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_HYBRID_PLACEMENT")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

pub(crate) fn parse_bg_ecores_enabled(bg_ecores: Option<&str>, larp_cores: Option<&str>) -> bool {
    if larp_cores.is_some_and(|v| v.trim().eq_ignore_ascii_case("free")) {
        return false;
    }
    match bg_ecores.map(str::trim) {
        None | Some("") => true,
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => false,
            "1" | "on" | "true" | "yes" => true,
            _ => {
                tracing::warn!(
                    value = v,
                    "thread placement: unknown LARP_BG_ECORES value; defaulting to enabled"
                );
                true
            }
        },
    }
}

/// Whether dynamic background E-core pinning is active (`LARP_BG_ECORES`, default `true`;
/// `0`/`off`/`false`/`no` or `LARP_CORES=free` disables for A/B testing).
pub fn bg_ecores_enabled() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        let enabled = parse_bg_ecores_enabled(
            std::env::var("LARP_BG_ECORES").ok().as_deref(),
            std::env::var("LARP_CORES").ok().as_deref(),
        );
        if !enabled {
            tracing::info!(
                "thread placement: background E-core pinning disabled (LARP_BG_ECORES / LARP_CORES=free)"
            );
        }
        enabled
    });
    *ON
}

pub(crate) fn parse_process_priority_above_normal(priority: Option<&str>) -> bool {
    match priority.map(str::trim) {
        None | Some("") => true,
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "above_normal" | "1" | "on" | "true" | "yes" => true,
            "normal" | "0" | "off" | "false" | "no" => false,
            _ => {
                tracing::warn!(
                    value = v,
                    "thread placement: unknown LARP_PROCESS_PRIORITY value; defaulting to above_normal"
                );
                true
            }
        },
    }
}

/// Sets process priority class to `ABOVE_NORMAL_PRIORITY_CLASS` once per process
/// (`LARP_PROCESS_PRIORITY`, default `'above_normal'`; `'normal'`/`'0'`/`'off'`/`'false'`/`'no'` disables for A/B).
pub fn configure_process_priority() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !parse_process_priority_above_normal(std::env::var("LARP_PROCESS_PRIORITY").ok().as_deref()) {
            tracing::info!("thread placement: process priority class kept normal (LARP_PROCESS_PRIORITY)");
            return;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass,
            };
            // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle.
            let ok = unsafe { SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) };
            if ok != 0 {
                tracing::info!("thread placement: set process priority class to ABOVE_NORMAL_PRIORITY_CLASS");
            } else {
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "thread placement: failed to set ABOVE_NORMAL_PRIORITY_CLASS"
                );
            }
        }
    });
}

/// Disables Windows EcoQoS (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`) and timer
/// resolution throttling (`PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION`) once per process.
pub fn configure_process_power() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var("LARP_DISABLE_POWER_THROTTLING").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        }) {
            return;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
                PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
            };
            // Apply flags separately so Windows 10 (without IGNORE_TIMER_RESOLUTION)
            // still applies the EXECUTION_SPEED opt-out cleanly.
            let mut applied_exec = false;
            let mut applied_timer = false;
            for flag in [
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            ] {
                let state = PROCESS_POWER_THROTTLING_STATE {
                    Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: flag,
                    StateMask: 0,
                };
                // SAFETY: `state` matches `PROCESS_POWER_THROTTLING_STATE` layout and size.
                let ok = unsafe {
                    SetProcessInformation(
                        GetCurrentProcess(),
                        ProcessPowerThrottling,
                        (&raw const state).cast::<c_void>(),
                        std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                    )
                };
                if ok != 0 {
                    if flag == PROCESS_POWER_THROTTLING_EXECUTION_SPEED {
                        applied_exec = true;
                    } else {
                        applied_timer = true;
                    }
                }
            }
            if applied_exec || applied_timer {
                tracing::info!(
                    execution_speed_opt_out = applied_exec,
                    ignore_timer_resolution = applied_timer,
                    "thread placement: configured process power throttling opt-out"
                );
            }
        }
    });
}

/// Pure platform-independent snapshot of a logical CPU from `SYSTEM_CPU_SET_INFORMATION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuSetNode {
    pub id: u32,
    pub group: u16,
    pub logical_processor_index: u8,
    pub core_index: u8,
    pub last_level_cache_index: u8,
    pub numa_node_index: u8,
    pub efficiency_class: u8,
    pub parked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopologyKind {
    IntelHybrid,
    HomogeneousMultiCcd { ccd_count: usize },
    HomogeneousSingleCcd,
}

#[derive(Debug, Clone)]
pub struct PlacementPlan {
    pub kind: TopologyKind,
    pub fast_ids: Vec<u32>,
    pub background_ids: Option<Vec<u32>>,
    pub all_ids: Vec<u32>,
    pub fast_pass1: Vec<ProcessorNumber>,
    pub fast_pass2: Vec<ProcessorNumber>,
    pub bg_cluster_stride: Vec<ProcessorNumber>,
    pub fast_phys_cores: usize,
    pub fast_smt_threads: usize,
    pub bg_phys_cores: usize,
}

fn build_fast_passes(nodes: &[&CpuSetNode]) -> (Vec<ProcessorNumber>, Vec<ProcessorNumber>) {
    let mut by_core: BTreeMap<(u16, u8), Vec<u8>> = BTreeMap::new();
    for &n in nodes {
        by_core
            .entry((n.group, n.core_index))
            .or_default()
            .push(n.logical_processor_index);
    }
    let mut pass1 = Vec::with_capacity(by_core.len());
    let mut siblings: Vec<Vec<ProcessorNumber>> = Vec::new();
    let mut max_extra = 0usize;
    for ((group, _), mut lps) in by_core {
        lps.sort_unstable();
        lps.dedup();
        if let Some((&first, rest)) = lps.split_first() {
            pass1.push(ProcessorNumber {
                group,
                number: first,
                reserved: 0,
            });
            if !rest.is_empty() {
                max_extra = max_extra.max(rest.len());
                siblings.push(
                    rest.iter()
                        .map(|&lp| ProcessorNumber {
                            group,
                            number: lp,
                            reserved: 0,
                        })
                        .collect(),
                );
            }
        }
    }
    let mut pass2 = Vec::new();
    for layer in 0..max_extra {
        for s in &siblings {
            if let Some(&p) = s.get(layer) {
                pass2.push(p);
            }
        }
    }
    (pass1, pass2)
}

fn build_bg_cluster_stride(nodes: &[&CpuSetNode], is_hybrid: bool) -> (Vec<ProcessorNumber>, usize) {
    if nodes.is_empty() {
        return (Vec::new(), 0);
    }
    let mut phys_cores = BTreeSet::new();
    let min_core = nodes.iter().map(|n| n.core_index).min().unwrap_or(0);
    let mut clusters: BTreeMap<(u16, u8, u8), Vec<CpuSetNode>> = BTreeMap::new();
    for &n in nodes {
        phys_cores.insert((n.group, n.core_index));
        let sub_cluster = if is_hybrid {
            n.core_index.saturating_sub(min_core) / 4
        } else {
            0
        };
        clusters
            .entry((n.group, n.last_level_cache_index, sub_cluster))
            .or_default()
            .push(*n);
    }
    let mut queues: Vec<Vec<ProcessorNumber>> = clusters
        .into_values()
        .map(|mut group_nodes| {
            group_nodes.sort_unstable_by_key(|n| (n.core_index, n.logical_processor_index));
            group_nodes
                .into_iter()
                .map(|n| ProcessorNumber {
                    group: n.group,
                    number: n.logical_processor_index,
                    reserved: 0,
                })
                .collect()
        })
        .collect();
    let max_len = queues.iter().map(Vec::len).max().unwrap_or(0);
    let mut stride = Vec::with_capacity(nodes.len());
    for idx in 0..max_len {
        for q in &mut queues {
            if let Some(&p) = q.get(idx) {
                stride.push(p);
            }
        }
    }
    (stride, phys_cores.len())
}

impl PlacementPlan {
    pub fn from_nodes(nodes: &[CpuSetNode]) -> Self {
        if nodes.is_empty() {
            return Self {
                kind: TopologyKind::HomogeneousSingleCcd,
                fast_ids: Vec::new(),
                background_ids: None,
                all_ids: Vec::new(),
                fast_pass1: Vec::new(),
                fast_pass2: Vec::new(),
                bg_cluster_stride: Vec::new(),
                fast_phys_cores: 0,
                fast_smt_threads: 0,
                bg_phys_cores: 0,
            };
        }
        let mut all_ids: Vec<u32> = nodes.iter().map(|n| n.id).collect();
        all_ids.sort_unstable();
        all_ids.dedup();
        let min_eff = nodes.iter().map(|n| n.efficiency_class).min().unwrap_or(0);
        let max_eff = nodes.iter().map(|n| n.efficiency_class).max().unwrap_or(0);

        if max_eff > min_eff {
            let fast_nodes: Vec<&CpuSetNode> = nodes.iter().filter(|n| n.efficiency_class == max_eff).collect();
            let bg_nodes: Vec<&CpuSetNode> = nodes.iter().filter(|n| n.efficiency_class < max_eff).collect();
            let mut fast_ids: Vec<u32> = fast_nodes.iter().map(|n| n.id).collect();
            fast_ids.sort_unstable();
            let mut e_ids: Vec<u32> = bg_nodes.iter().map(|n| n.id).collect();
            e_ids.sort_unstable();
            let (fast_pass1, fast_pass2) = build_fast_passes(&fast_nodes);
            let (bg_cluster_stride, bg_phys_cores) = build_bg_cluster_stride(&bg_nodes, true);
            let fast_phys_cores = fast_pass1.len();
            let fast_smt_threads = fast_pass2.len();
            return Self {
                kind: TopologyKind::IntelHybrid,
                fast_ids,
                background_ids: (!e_ids.is_empty()).then_some(e_ids),
                all_ids,
                fast_pass1,
                fast_pass2,
                bg_cluster_stride,
                fast_phys_cores,
                fast_smt_threads,
                bg_phys_cores,
            };
        }

        let mut ccds: BTreeMap<(u16, u8), Vec<&CpuSetNode>> = BTreeMap::new();
        for n in nodes {
            ccds.entry((n.group, n.last_level_cache_index)).or_default().push(n);
        }
        if ccds.len() <= 1 {
            let fast_nodes: Vec<&CpuSetNode> = nodes.iter().collect();
            let (fast_pass1, fast_pass2) = build_fast_passes(&fast_nodes);
            let fast_phys_cores = fast_pass1.len();
            let fast_smt_threads = fast_pass2.len();
            return Self {
                kind: TopologyKind::HomogeneousSingleCcd,
                fast_ids: all_ids.clone(),
                background_ids: None,
                all_ids,
                fast_pass1,
                fast_pass2,
                bg_cluster_stride: Vec::new(),
                fast_phys_cores,
                fast_smt_threads,
                bg_phys_cores: 0,
            };
        }

        let ccd_count = ccds.len();
        let primary_key = ccds
            .iter()
            .max_by(|(ka, va), (kb, vb)| {
                let ua = va.iter().filter(|n| !n.parked).count();
                let ub = vb.iter().filter(|n| !n.parked).count();
                ua.cmp(&ub).then_with(|| kb.cmp(ka))
            })
            .map(|(k, _)| *k)
            .unwrap();

        let mut fast_nodes = Vec::new();
        let mut bg_nodes = Vec::new();
        let mut fast_ids = Vec::new();
        let mut secondary_ids = Vec::new();
        for (key, group_nodes) in ccds {
            if key == primary_key {
                fast_ids.extend(group_nodes.iter().map(|n| n.id));
                fast_nodes.extend(group_nodes);
            } else {
                secondary_ids.extend(group_nodes.iter().map(|n| n.id));
                bg_nodes.extend(group_nodes);
            }
        }
        fast_ids.sort_unstable();
        secondary_ids.sort_unstable();
        let (fast_pass1, fast_pass2) = build_fast_passes(&fast_nodes);
        let (bg_cluster_stride, bg_phys_cores) = build_bg_cluster_stride(&bg_nodes, false);
        let fast_phys_cores = fast_pass1.len();
        let fast_smt_threads = fast_pass2.len();
        Self {
            kind: TopologyKind::HomogeneousMultiCcd { ccd_count },
            fast_ids,
            background_ids: (!secondary_ids.is_empty()).then_some(secondary_ids),
            all_ids,
            fast_pass1,
            fast_pass2,
            bg_cluster_stride,
            fast_phys_cores,
            fast_smt_threads,
            bg_phys_cores,
        }
    }

    pub fn has_disjoint_background(&self) -> bool {
        matches!(self.kind, TopologyKind::IntelHybrid | TopologyKind::HomogeneousMultiCcd { .. })
            && self.background_ids.as_ref().is_some_and(|v| !v.is_empty())
    }

    pub fn bg_ecore_ids(&self) -> &[u32] {
        if self.has_disjoint_background() {
            self.background_ids.as_deref().unwrap_or(&[])
        } else {
            &[]
        }
    }

    pub fn bg_ecore_count(&self) -> usize {
        if self.has_disjoint_background() {
            self.bg_phys_cores
        } else {
            0
        }
    }

    pub fn bg_cluster_stride(&self) -> &[ProcessorNumber] {
        if self.has_disjoint_background() {
            &self.bg_cluster_stride
        } else {
            &[]
        }
    }

    pub fn fast_strided(&self) -> Vec<ProcessorNumber> {
        let mut out = Vec::with_capacity(self.fast_pass1.len() + self.fast_pass2.len());
        out.extend_from_slice(&self.fast_pass1);
        out.extend_from_slice(&self.fast_pass2);
        out
    }

    /// Order for dynamic `CreateThread` workers: fills secondary physical cores (`2..`),
    /// then their SMT siblings, leaving `Main(0)` and `Relay(1)` free on the first sweep.
    pub fn title_worker_order(&self) -> Vec<ProcessorNumber> {
        let mut out = Vec::with_capacity(self.fast_pass1.len() + self.fast_pass2.len());
        let p_split = self.fast_pass1.len().min(2);
        let s_split = self.fast_pass2.len().min(2);
        out.extend_from_slice(&self.fast_pass1[p_split..]);
        out.extend_from_slice(&self.fast_pass2[s_split..]);
        out.extend_from_slice(&self.fast_pass1[..p_split]);
        out.extend_from_slice(&self.fast_pass2[..s_split]);
        out
    }
}

#[cfg(windows)]
fn query_system_cpu_sets() -> Vec<CpuSetNode> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError};
    use windows_sys::Win32::System::SystemInformation::{
        CpuSetInformation, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
        SYSTEM_CPU_SET_INFORMATION_PARKED,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut required_bytes = 0u32;
    let process = unsafe { GetCurrentProcess() };
    let ok = unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut required_bytes, process, 0) };
    if ok == 0 && unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
        return Vec::new();
    }
    if required_bytes == 0 {
        return Vec::new();
    }
    let words = (required_bytes as usize).div_ceil(std::mem::size_of::<u64>());
    let mut storage = vec![0u64; words];
    let mut returned_bytes = 0u32;
    let ok = unsafe {
        GetSystemCpuSetInformation(
            storage.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>(),
            (storage.len() * std::mem::size_of::<u64>()) as u32,
            &mut returned_bytes,
            process,
            0,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let total = (returned_bytes as usize).min(storage.len() * std::mem::size_of::<u64>());
    let base = storage.as_ptr().cast::<u8>();
    let min_size = std::mem::size_of::<SYSTEM_CPU_SET_INFORMATION>();
    let mut offset = 0usize;
    let mut out = Vec::with_capacity(total / min_size.max(1));
    while offset + min_size <= total {
        let entry = unsafe { std::ptr::read_unaligned(base.add(offset).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        let step = entry.Size as usize;
        if step < min_size || offset + step > total {
            break;
        }
        if entry.Type == CpuSetInformation {
            let cs = unsafe { entry.Anonymous.CpuSet };
            let flags = unsafe { cs.Anonymous1.AllFlags };
            out.push(CpuSetNode {
                id: cs.Id,
                group: cs.Group,
                logical_processor_index: cs.LogicalProcessorIndex,
                core_index: cs.CoreIndex,
                last_level_cache_index: cs.LastLevelCacheIndex,
                numa_node_index: cs.NumaNodeIndex,
                efficiency_class: cs.EfficiencyClass,
                parked: (flags & (SYSTEM_CPU_SET_INFORMATION_PARKED as u8)) != 0,
            });
        }
        offset += step;
    }
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process.cast(), &mut allowed, &mut system) != 0 && allowed != 0 {
        let allowed = allowed as u64;
        let filtered: Vec<CpuSetNode> = out
            .iter()
            .copied()
            .filter(|n| n.group != 0 || (n.logical_processor_index < 64 && ((allowed >> n.logical_processor_index) & 1 != 0)))
            .collect();
        if !filtered.is_empty() {
            out = filtered;
        }
    }
    out
}

pub fn global_plan() -> &'static PlacementPlan {
    static PLAN: OnceLock<PlacementPlan> = OnceLock::new();
    PLAN.get_or_init(|| {
        #[cfg(windows)]
        {
            PlacementPlan::from_nodes(&query_system_cpu_sets())
        }
        #[cfg(not(windows))]
        {
            PlacementPlan::from_nodes(&[])
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CpuSetTarget {
    Unset,
    All,
    Background,
    Cleared,
    Skip,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum QosTarget {
    Unset,
    High,
    Eco,
    Default,
}

const PRIO_NORMAL: i32 = 0;
const PRIO_BELOW_NORMAL: i32 = -1;
const PRIO_LOWEST: i32 = -2;

fn resolve_worker_policy(
    disjoint_bg: bool,
    hybrid_enabled: bool,
    phase: larp_gpu::PipelineWorkerPhase,
) -> (CpuSetTarget, i32, QosTarget) {
    use larp_gpu::PipelineWorkerPhase;
    match (hybrid_enabled, disjoint_bg, phase) {
        (true, true, PipelineWorkerPhase::BulkAllCores) => (CpuSetTarget::All, PRIO_NORMAL, QosTarget::High),
        (true, true, PipelineWorkerPhase::InWorldRequested) => {
            (CpuSetTarget::Background, PRIO_NORMAL, QosTarget::High)
        }
        (true, true, PipelineWorkerPhase::InWorldQueued) => {
            (CpuSetTarget::Background, PRIO_BELOW_NORMAL, QosTarget::Eco)
        }
        (true, false, PipelineWorkerPhase::BulkAllCores) => (CpuSetTarget::All, PRIO_NORMAL, QosTarget::High),
        (true, false, PipelineWorkerPhase::InWorldRequested) => {
            (CpuSetTarget::Cleared, PRIO_BELOW_NORMAL, QosTarget::Default)
        }
        (true, false, PipelineWorkerPhase::InWorldQueued) => {
            (CpuSetTarget::Cleared, PRIO_LOWEST, QosTarget::Eco)
        }
        (false, _, PipelineWorkerPhase::BulkAllCores) => (CpuSetTarget::Skip, PRIO_NORMAL, QosTarget::High),
        (false, _, PipelineWorkerPhase::InWorldRequested) => {
            (CpuSetTarget::Skip, PRIO_BELOW_NORMAL, QosTarget::Default)
        }
        (false, _, PipelineWorkerPhase::InWorldQueued) => (CpuSetTarget::Skip, PRIO_LOWEST, QosTarget::Eco),
    }
}

pub fn set_pipeline_worker_phase(phase: larp_gpu::PipelineWorkerPhase) {
    #[cfg(windows)]
    {
        use std::cell::Cell;
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, SetThreadPriority, SetThreadSelectedCpuSets,
            THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
        };
        thread_local! {
            static WORKER_TLS: Cell<(CpuSetTarget, i32, QosTarget)> =
                const { Cell::new((CpuSetTarget::Unset, i32::MIN, QosTarget::Unset)) };
        }
        let plan = global_plan();
        let hybrid_enabled = mode() == Mode::Fast && hybrid_placement_on() && !plan.all_ids.is_empty();
        let disjoint_bg = hybrid_enabled && bg_ecores_enabled() && plan.has_disjoint_background();
        let (want_cpuset, want_prio, want_qos) = resolve_worker_policy(disjoint_bg, hybrid_enabled, phase);
        let thread = unsafe { GetCurrentThread() };

        WORKER_TLS.with(|cell| {
            let (prev_cpuset, prev_prio, prev_qos) = cell.get();
            if want_cpuset != prev_cpuset {
                unsafe {
                    match want_cpuset {
                        CpuSetTarget::All => {
                            if !plan.all_ids.is_empty() {
                                let _ = SetThreadSelectedCpuSets(
                                    thread,
                                    plan.all_ids.as_ptr(),
                                    plan.all_ids.len() as u32,
                                );
                            } else {
                                let _ = SetThreadSelectedCpuSets(thread, std::ptr::null(), 0);
                            }
                        }
                        CpuSetTarget::Background => {
                            if let Some(bg) = plan.background_ids.as_deref().filter(|ids| !ids.is_empty()) {
                                let _ = SetThreadSelectedCpuSets(thread, bg.as_ptr(), bg.len() as u32);
                            } else {
                                let _ = SetThreadSelectedCpuSets(thread, std::ptr::null(), 0);
                            }
                        }
                        CpuSetTarget::Cleared => {
                            let _ = SetThreadSelectedCpuSets(thread, std::ptr::null(), 0);
                        }
                        CpuSetTarget::Skip | CpuSetTarget::Unset => {}
                    }
                }
            }
            if want_prio != prev_prio {
                unsafe {
                    let _ = SetThreadPriority(thread, want_prio);
                }
            }
            if want_qos != prev_qos {
                let (ctrl, state_mask) = match want_qos {
                    QosTarget::High => (THREAD_POWER_THROTTLING_EXECUTION_SPEED, 0),
                    QosTarget::Eco => (
                        THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                        THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                    ),
                    QosTarget::Default | QosTarget::Unset => (0, 0),
                };
                let state = THREAD_POWER_THROTTLING_STATE {
                    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: ctrl,
                    StateMask: state_mask,
                };
                unsafe {
                    let _ = SetThreadInformation(
                        thread,
                        ThreadPowerThrottling,
                        (&raw const state).cast(),
                        std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
                    );
                }
            }
            cell.set((want_cpuset, want_prio, want_qos));
        });
    }
    #[cfg(not(windows))]
    {
        let _ = phase;
    }
}

/// Background E-core CPU Set IDs from [`PlacementPlan`], or empty when `LARP_BG_ECORES`
/// is disabled or the host has no disjoint background tier.
pub fn background_ecore_ids() -> &'static [u32] {
    if !bg_ecores_enabled() {
        return &[];
    }
    global_plan().bg_ecore_ids()
}

/// Physical background E-core count from [`PlacementPlan`] (`0` when disabled or homogeneous).
pub fn background_ecore_count() -> usize {
    if !bg_ecores_enabled() {
        return 0;
    }
    global_plan().bg_ecore_count()
}

/// Cluster-strided logical processor order across background E-cores from [`PlacementPlan`],
/// or empty when `LARP_BG_ECORES` is disabled or the host has no disjoint background tier.
pub fn background_cluster_stride() -> &'static [ProcessorNumber] {
    if !bg_ecores_enabled() {
        return &[];
    }
    global_plan().bg_cluster_stride()
}

/// Pins the calling background thread (audio/DSP/etc.) to dynamic background E-cores via
/// `SetThreadSelectedCpuSets` and sets a cluster-strided `SetThreadIdealProcessorEx` hint
/// when `LARP_BG_ECORES` is enabled, without altering the caller's thread priority.
pub fn pin_background_worker(worker: usize) {
    if mode() != Mode::Fast || !hybrid_placement_on() || !bg_ecores_enabled() {
        return;
    }
    let plan = global_plan();
    if !plan.has_disjoint_background() {
        return;
    }
    let thread = current_thread();
    if let Some(bg) = plan.background_ids.as_deref().filter(|ids| !ids.is_empty()) {
        set_thread_cpu_sets(thread, bg);
    }
    if !plan.bg_cluster_stride.is_empty() {
        let rev = plan.bg_cluster_stride.len() - 1 - (worker % plan.bg_cluster_stride.len());
        set_ideal_processor(thread, plan.bg_cluster_stride[rev]);
    }
}

/// Pins the calling background thread to dynamic background E-cores via `SetThreadSelectedCpuSets`
/// when `LARP_BG_ECORES` is enabled, without altering thread priority or QoS.
pub fn pin_background_thread() {
    if mode() != Mode::Fast || !hybrid_placement_on() || !bg_ecores_enabled() {
        return;
    }
    let bg = background_ecore_ids();
    if !bg.is_empty() {
        set_thread_cpu_sets(current_thread(), bg);
    }
}

/// Soft background placement for `blobs` / `drivercache` / `reaper` workers on disjoint E-cores/CCD1.
pub fn background_heavy_thread() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, SetThreadPriority, SetThreadSelectedCpuSets,
            THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_BELOW_NORMAL, ThreadPowerThrottling,
        };
        let thread = GetCurrentThread();
        if mode() == Mode::Fast && hybrid_placement_on() && bg_ecores_enabled() {
            let plan = global_plan();
            if plan.has_disjoint_background()
                && let Some(bg) = plan.background_ids.as_deref().filter(|ids| !ids.is_empty())
            {
                let _ = SetThreadSelectedCpuSets(thread, bg.as_ptr(), bg.len() as u32);
                let state = THREAD_POWER_THROTTLING_STATE {
                    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
                    StateMask: 0,
                };
                let _ = SetThreadInformation(
                    thread,
                    ThreadPowerThrottling,
                    (&raw const state).cast(),
                    std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
                );
            }
        }
        let _ = SetThreadPriority(thread, THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs, equally sized L3 domains would otherwise be
/// unioned and disable `fast` placement. Pick the lowest-numbered domain only
/// when it can provide all console processors; otherwise preserve the union.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where cache
/// sizes differ, or one sufficiently large domain when equal-sized L3 caches
/// span multiple CCDs; otherwise all of that class. `None` where the host
/// does not describe its cores or has several processor groups.
fn better() -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let under = largest_cache_mask(&caches, fast);
    Some(if under & fast != 0 { under & fast } else { fast })
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Fast,
    Title,
    Free,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlacementApi {
    CpuSets,
    Affinity,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ListDomain {
    Auto,
    Bg,
    Fast,
}

fn placement_api() -> PlacementApi {
    static API: OnceLock<PlacementApi> = OnceLock::new();
    *API.get_or_init(|| match std::env::var("LARP_PLACEMENT_API").ok().as_deref().map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("affinity") => PlacementApi::Affinity,
        Some(s) if s.eq_ignore_ascii_case("cpusets") => PlacementApi::CpuSets,
        Some(other) => {
            tracing::warn!("thread placement: unknown LARP_PLACEMENT_API={other}; using cpusets");
            PlacementApi::CpuSets
        }
        None => PlacementApi::CpuSets,
    })
}

fn list_domain() -> ListDomain {
    static DOMAIN: OnceLock<ListDomain> = OnceLock::new();
    *DOMAIN.get_or_init(|| match std::env::var("LARP_LIST_DOMAIN").ok().as_deref().map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("bg") => ListDomain::Bg,
        Some(s) if s.eq_ignore_ascii_case("fast") => ListDomain::Fast,
        Some(s) if s.eq_ignore_ascii_case("auto") => ListDomain::Auto,
        Some(other) => {
            tracing::warn!("thread placement: unknown LARP_LIST_DOMAIN={other}; using fast");
            ListDomain::Fast
        }
        None => ListDomain::Fast,
    })
}

fn cpusets_active() -> bool {
    mode() == Mode::Fast
        && placement_api() == PlacementApi::CpuSets
        && hybrid_placement_on()
        && !global_plan().fast_pass1.is_empty()
}

#[cfg(windows)]
fn set_thread_cpu_sets(thread: *mut c_void, ids: &[u32]) {
    use windows_sys::Win32::System::Threading::SetThreadSelectedCpuSets;
    unsafe {
        if ids.is_empty() {
            let _ = SetThreadSelectedCpuSets(thread.cast(), std::ptr::null(), 0);
        } else {
            let _ = SetThreadSelectedCpuSets(thread.cast(), ids.as_ptr(), ids.len() as u32);
        }
    }
}

#[cfg(not(windows))]
fn set_thread_cpu_sets(_thread: *mut c_void, _ids: &[u32]) {}

#[cfg(windows)]
fn set_ideal_processor(thread: *mut c_void, proc: ProcessorNumber) {
    let set = host!(
        "kernel32.dll",
        "SetThreadIdealProcessorEx": extern "system" fn(*mut c_void, *const ProcessorNumber, *mut ProcessorNumber) -> i32
    );
    let _ = set(thread, &proc, std::ptr::null_mut());
}

#[cfg(not(windows))]
fn set_ideal_processor(_thread: *mut c_void, _proc: ProcessorNumber) {}

#[cfg(windows)]
fn set_thread_priority(thread: *mut c_void, prio: i32) {
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    unsafe {
        let _ = SetThreadPriority(thread.cast(), prio);
    }
}

#[cfg(not(windows))]
fn set_thread_priority(_thread: *mut c_void, _prio: i32) {}

fn apply_fast_domain(thread: *mut c_void) {
    let plan = global_plan();
    if plan.has_disjoint_background() && !plan.fast_ids.is_empty() {
        set_thread_cpu_sets(thread, &plan.fast_ids);
    }
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LARP_CORES").as_deref().map(str::trim) {
            Ok("title") => Mode::Title,
            Ok("free") => Mode::Free,
            Ok("fast") | Err(_) => Mode::Fast,
            Ok(other) => {
                tracing::warn!("thread placement: LARP_CORES={other} is none of fast, title and free; fast is used");
                Mode::Fast
            }
        };
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode and, in [`Mode::Fast`], initializes CPU topology placement
/// (`CpuSets` + `IdealProcessorEx` by default, or legacy `SetThreadAffinityMask`
/// with `LARP_PLACEMENT_API=affinity`). Called once before any title code runs.
pub fn start() {
    configure_process_power();
    configure_process_priority();
    larp_gpu::on_pipeline_worker_phase(set_pipeline_worker_phase);
    larp_gpu::on_background_thread(background_heavy_thread);
    larp_gpu::on_frame_role(frame_role);
    larp_gpu::on_list_worker(list_worker);
    if cpusets_active() {
        let plan = global_plan();
        if !plan.fast_ids.is_empty() {
            larp_gpu::set_frame_threads(plan.fast_ids.len());
        }
        tracing::info!(
            api = "cpusets+ideal",
            list_domain = ?list_domain(),
            kind = ?plan.kind,
            fast_phys = plan.fast_phys_cores,
            fast_smt = plan.fast_smt_threads,
            bg_phys = plan.bg_phys_cores,
            bg_ecores = bg_ecores_enabled(),
            "thread placement: SetThreadSelectedCpuSets + SetThreadIdealProcessorEx active"
        );
        larp_gpu::on_frame_thread(frame_thread);
    } else if let Some(mask) = bound_to() {
        larp_gpu::set_frame_threads(mask.count_ones() as usize);
        larp_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(report);
    }
}

/// The processors the title's threads and the layer's frame threads are
/// hard-bound to when using legacy `LARP_PLACEMENT_API=affinity`.
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| {
        if mode() == Mode::Fast && !cpusets_active() {
            chosen()
        } else {
            None
        }
    })
}

fn chosen() -> Option<usize> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    Some(wanted as usize)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

static NEXT_TITLE_IDEAL: AtomicUsize = AtomicUsize::new(0);

/// Places the calling thread (title main / XAsync entry) and sets console float mode.
pub fn title_thread() {
    console_float_mode();
    let thread = current_thread();
    if cpusets_active() {
        let plan = global_plan();
        apply_fast_domain(thread);
        if let Some(&main_proc) = plan.fast_pass1.first() {
            set_ideal_processor(thread, main_proc);
        }
    } else {
        bind(thread, Side::Title);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkerPlacement {
    use_bg_set: bool,
    clear_set: bool,
    ideal: Option<ProcessorNumber>,
    priority: Option<i32>,
}

fn decide_list_placement(
    plan: &PlacementPlan,
    mode_val: Mode,
    api: PlacementApi,
    domain: ListDomain,
    index: usize,
) -> Option<WorkerPlacement> {
    if mode_val != Mode::Fast || api != PlacementApi::CpuSets || plan.fast_pass1.is_empty() {
        return None;
    }
    let use_bg = match domain {
        ListDomain::Bg => plan.has_disjoint_background() && !plan.bg_cluster_stride.is_empty(),
        ListDomain::Fast => false,
        ListDomain::Auto => plan.has_disjoint_background() && plan.bg_phys_cores >= 8 && !plan.bg_cluster_stride.is_empty(),
    };
    if use_bg {
        let ideal = plan.bg_cluster_stride[index % plan.bg_cluster_stride.len()];
        return Some(WorkerPlacement {
            use_bg_set: true,
            clear_set: false,
            ideal: Some(ideal),
            priority: Some(1), // THREAD_PRIORITY_ABOVE_NORMAL (above dstorage=NORMAL & pipelines=BELOW_NORMAL)
        });
    }
    if (domain == ListDomain::Fast || (domain == ListDomain::Auto && plan.fast_smt_threads >= 4))
        && !plan.fast_pass2.is_empty()
    {
        let len = plan.fast_pass2.len();
        let shift = 2.min(len);
        let slot = (index + shift) % len;
        return Some(WorkerPlacement {
            use_bg_set: false,
            clear_set: false,
            ideal: Some(plan.fast_pass2[slot]),
            priority: Some(PRIO_NORMAL),
        });
    }
    let fallback_ideal = if !plan.bg_cluster_stride.is_empty() {
        Some(plan.bg_cluster_stride[index % plan.bg_cluster_stride.len()])
    } else {
        Some(plan.fast_pass1[index % plan.fast_pass1.len()])
    };
    Some(WorkerPlacement {
        use_bg_set: false,
        clear_set: true,
        ideal: fallback_ideal,
        priority: Some(PRIO_NORMAL),
    })
}

fn frame_role(role: larp_gpu::FrameRole) {
    let thread = current_thread();
    if !cpusets_active() {
        bind(thread, Side::Layer);
        return;
    }
    let plan = global_plan();
    match role {
        larp_gpu::FrameRole::Relay => {
            apply_fast_domain(thread);
            if let Some(&p) = plan.fast_pass1.get(1).or_else(|| plan.fast_pass1.first()) {
                set_ideal_processor(thread, p);
            }
        }
        larp_gpu::FrameRole::Land => {
            apply_fast_domain(thread);
            let p = plan
                .fast_pass2
                .get(1)
                .or_else(|| plan.fast_pass1.get(1))
                .or_else(|| plan.fast_pass1.first())
                .copied();
            if let Some(p) = p {
                set_ideal_processor(thread, p);
            }
        }
        larp_gpu::FrameRole::Waiter => {
            apply_fast_domain(thread);
            let p = plan
                .fast_pass2
                .first()
                .or_else(|| plan.fast_pass1.last())
                .copied();
            if let Some(p) = p {
                set_ideal_processor(thread, p);
            }
        }
        larp_gpu::FrameRole::Helper(idx) => {
            if bg_ecores_enabled() && plan.has_disjoint_background() && plan.bg_phys_cores >= 4 && !plan.bg_cluster_stride.is_empty() {
                if let Some(bg) = plan.background_ids.as_deref() {
                    set_thread_cpu_sets(thread, bg);
                }
                set_ideal_processor(thread, plan.bg_cluster_stride[idx % plan.bg_cluster_stride.len()]);
            } else {
                apply_fast_domain(thread);
                let slice = if !plan.fast_pass2.is_empty() {
                    &plan.fast_pass2
                } else {
                    &plan.fast_pass1
                };
                if !slice.is_empty() {
                    let rev = slice.len() - 1 - (idx % slice.len());
                    set_ideal_processor(thread, slice[rev]);
                }
            }
        }
    }
}

fn list_worker(index: usize, _total: usize) {
    let plan = global_plan();
    let domain = if bg_ecores_enabled() { list_domain() } else { ListDomain::Fast };
    let Some(decision) = decide_list_placement(plan, mode(), placement_api(), domain, index) else {
        return;
    };
    let thread = current_thread();
    if decision.use_bg_set {
        if let Some(bg) = plan.background_ids.as_deref() {
            set_thread_cpu_sets(thread, bg);
        }
    } else if decision.clear_set {
        set_thread_cpu_sets(thread, &[]);
    } else {
        apply_fast_domain(thread);
    }
    if let Some(proc) = decision.ideal {
        set_ideal_processor(thread, proc);
    }
    if let Some(prio) = decision.priority {
        set_thread_priority(thread, prio);
    }
}

fn dstorage_worker_count_for(plan: &PlacementPlan, mode_val: Mode, ram_cap: usize, parallelism: usize) -> usize {
    let cap = ram_cap.min(parallelism.max(1));
    if mode_val != Mode::Free && plan.has_disjoint_background() && plan.bg_phys_cores >= 4 {
        cap.min(plan.bg_phys_cores.clamp(4, 6))
    } else if plan.fast_phys_cores >= 4 {
        cap.min((plan.fast_phys_cores / 2).clamp(4, 6))
    } else {
        cap
    }
}

pub(crate) fn dstorage_default_workers(ram_cap: usize, parallelism: usize) -> usize {
    dstorage_worker_count_for(global_plan(), mode(), ram_cap, parallelism)
}

pub(crate) fn dstorage_worker(index: usize) {
    if !cpusets_active() {
        return;
    }
    let plan = global_plan();
    let thread = current_thread();
    if bg_ecores_enabled() && plan.has_disjoint_background() && plan.bg_phys_cores >= 4 && !plan.bg_cluster_stride.is_empty() {
        if let Some(bg) = plan.background_ids.as_deref() {
            set_thread_cpu_sets(thread, bg);
        }
        let rev = plan.bg_cluster_stride.len() - 1 - (index % plan.bg_cluster_stride.len());
        set_ideal_processor(thread, plan.bg_cluster_stride[rev]);
    } else if !plan.fast_pass2.is_empty() {
        let rev = plan.fast_pass2.len() - 1 - (index % plan.fast_pass2.len());
        set_ideal_processor(thread, plan.fast_pass2[rev]);
    }
}

/// Sets a soft L1/L2 cache hint for audio decoder workers without restricting their CpuSet.
pub(crate) fn audio_worker_hint(worker: usize) {
    if !cpusets_active() {
        return;
    }
    let plan = global_plan();
    let thread = current_thread();
    if bg_ecores_enabled() && plan.has_disjoint_background() && plan.bg_phys_cores >= 8 && !plan.bg_cluster_stride.is_empty() {
        let rev = plan.bg_cluster_stride.len() - 1 - (worker % plan.bg_cluster_stride.len());
        set_ideal_processor(thread, plan.bg_cluster_stride[rev]);
    } else if !plan.fast_pass2.is_empty() {
        set_ideal_processor(thread, plan.fast_pass2[worker % plan.fast_pass2.len()]);
    }
}

/// Default recording thread count scaled to physical fast cores so 6C/12T and 6P+4E CPUs
/// match their physical cores without 8-on-6 thrashing while 8P/CCD CPUs keep 8 workers.
pub fn default_subrender_workers(most: usize) -> usize {
    let fast = global_plan().fast_phys_cores;
    if fast == 0 {
        most
    } else {
        fast.clamp(5, most)
    }
}

/// MXCSR's flush-to-zero (results) and denormals-are-zero (inputs) bits.
#[cfg(target_arch = "x86_64")]
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// Whether title threads get [`FTZ_DAZ`]: on unless `LARP_DENORMALS=keep`.
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let keep = std::env::var("LARP_DENORMALS").is_ok_and(|v| v.trim().eq_ignore_ascii_case("keep"));
        tracing::info!(
            flush = !keep,
            "title threads: denormal floats flushed to zero as on the console (LARP_DENORMALS=keep turns it off)"
        );
        !keep
    })
}

/// Enables the console's denormal handling to avoid slow subnormal arithmetic
/// in the title's mixer and the XMA decoder.
pub(crate) fn console_float_mode() {
    if !flush_denormals() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and writes this thread's SSE control word; only the
        // two denormal bits change.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

/// A title thread's start routine and its parameter, for [`title_start`].
struct Start {
    start: extern "system" fn(*mut c_void) -> u32,
    parameter: *mut c_void,
}

/// Where a title image's new thread starts: the console's floating point
/// mode first, then the title's own start routine.
extern "system" fn title_start(start: *mut c_void) -> u32 {
    // SAFETY: made by `CreateThread` below with `Box::into_raw`, for this
    // thread alone.
    let Start { start, parameter } = *unsafe { Box::from_raw(start.cast::<Start>()) };
    console_float_mode();
    start(parameter)
}

/// Places a layer frame thread via `CpuSets` when active or legacy `bind`.
fn frame_thread() {
    let thread = current_thread();
    if cpusets_active() {
        apply_fast_domain(thread);
    } else {
        bind(thread, Side::Layer);
    }
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    let (start, parameter, wrapped) = if !start.is_null() && flush_denormals() {
        // SAFETY: the title passes a thread start routine with this signature.
        let routine = unsafe { std::mem::transmute::<*const c_void, extern "system" fn(*mut c_void) -> u32>(start) };
        let wrapped = Box::into_raw(Box::new(Start { start: routine, parameter }));
        (title_start as *const c_void, wrapped.cast::<c_void>(), Some(wrapped))
    } else {
        (start, parameter, None)
    };
    let cpusets = cpusets_active();
    let bind_before_start = cpusets || bound_to().is_some();
    let host_flags = if bind_before_start { flags | CREATE_SUSPENDED } else { flags };
    let thread = create(attributes, stack, start, parameter, host_flags, id);
    if thread.is_null() {
        if let Some(wrapped) = wrapped {
            // SAFETY: Windows did not create a thread to take ownership.
            drop(unsafe { Box::from_raw(wrapped) });
        }
    } else if bind_before_start {
        if cpusets {
            let plan = global_plan();
            apply_fast_domain(thread);
            let order = plan.title_worker_order();
            if !order.is_empty() {
                let slot = NEXT_TITLE_IDEAL.fetch_add(1, Relaxed);
                set_ideal_processor(thread, order[slot % order.len()]);
            }
        } else {
            bind(thread, Side::Title);
        }
        if flags & CREATE_SUSPENDED == 0 {
            host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
        }
    }
    thread
}

/// What [`SetThreadAffinityMask`] does with a mask asked by a title image (`larp #4881` + `IdealProcessorEx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AffinityAction {
    /// Keep [`bound_to`]'s mask (`Mode::Fast` in legacy `affinity` mode) and report it as previous mask.
    KeepBound(usize),
    /// Drop the console mask without calling Win32 (`Mode::Free`, unbound `Mode::Fast`, or
    /// `Mode::Title` when host lacks 14 fast cores). Optionally apply soft `IdealProcessorEx` hint (`console_bit`).
    DropMask { title_mode: bool, ideal_hint: Option<usize> },
    /// Translate console processors to the host's mapped core mask (`Mode::Title`).
    Translate(u64),
    /// Pass through to `kernel32!SetThreadAffinityMask` (`mask == 0`, or non-console masks in `Mode::Title`).
    PassThrough,
}

fn decide_affinity_mask(
    mode_val: Mode,
    bound: Option<usize>,
    cpusets: bool,
    mask: usize,
    place_title: impl FnOnce(u64) -> Placed,
) -> AffinityAction {
    if mask == 0 {
        return AffinityAction::PassThrough;
    }
    match mode_val {
        Mode::Title => match place_title(mask as u64) {
            Placed::AsItIs => AffinityAction::PassThrough,
            Placed::Host(host) => AffinityAction::Translate(host),
            Placed::Dropped => AffinityAction::DropMask { title_mode: true, ideal_hint: None },
        },
        Mode::Fast => {
            if cpusets {
                let m = mask as u64;
                let hint = (m < (1u64 << CONSOLE_PROCESSORS)).then(|| m.trailing_zeros() as usize);
                AffinityAction::DropMask { title_mode: false, ideal_hint: hint }
            } else {
                match bound {
                    Some(b) => AffinityAction::KeepBound(b),
                    None => AffinityAction::DropMask { title_mode: false, ideal_hint: None },
                }
            }
        }
        Mode::Free => AffinityAction::DropMask { title_mode: false, ideal_hint: None },
    }
}

/// The mask `thread` currently runs on (`0` if invalid handle).
fn current_thread_mask(thread: *mut c_void) -> usize {
    let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
    let mut previous = GroupAffinity { mask: 0, group: 0, reserved: [0; 3] };
    if get(thread, &mut previous) == 0 { 0 } else { previous.mask }
}

/// A title image's mask for a thread: in [`Mode::Fast`] and [`Mode::Free`] not passed
/// to Win32 `SetThreadAffinityMask` (`larp #4881`); in `cpusets` mode converts console
/// single-core hints into soft `SetThreadIdealProcessorEx`.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    let log_dropped = || {
        SAID.call_once(|| {
            tracing::debug!(
                asked = listed(mask as u64),
                "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
            )
        });
    };
    match decide_affinity_mask(mode(), bound_to(), cpusets_active(), mask, placed) {
        AffinityAction::KeepBound(bound) => {
            log_dropped();
            bound
        }
        AffinityAction::DropMask { title_mode, ideal_hint } => {
            if title_mode {
                said(mask as u64, None, true);
            } else {
                log_dropped();
            }
            if let Some(k) = ideal_hint {
                let strided = global_plan().fast_strided();
                if !strided.is_empty() {
                    set_ideal_processor(thread, strided[k % strided.len()]);
                }
            }
            current_thread_mask(thread)
        }
        AffinityAction::Translate(host_mask) => {
            let previous = set(thread, host_mask as usize);
            said(mask as u64, Some(host_mask), previous != 0);
            previous
        }
        AffinityAction::PassThrough => set(thread, mask),
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            if mode() == Mode::Fast && cpusets_active() && asked.mask != 0 && (asked.mask as u64) < (1u64 << CONSOLE_PROCESSORS) {
                let k = (asked.mask as u64).trailing_zeros() as usize;
                let strided = global_plan().fast_strided();
                if !strided.is_empty() {
                    set_ideal_processor(thread, strided[k % strided.len()]);
                }
            }
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

/// Caps title thread priority requests on 6-core/12-thread and smaller CPUs
/// (`LARP_TITLE_PRIORITY_MAX`, default `1` = `THREAD_PRIORITY_ABOVE_NORMAL` on
/// <=12 logical processors, unclamped on larger CPUs; MiniXS #501).
fn title_priority_max() -> Option<i32> {
    static MAX: OnceLock<Option<i32>> = OnceLock::new();
    *MAX.get_or_init(|| {
        if let Ok(raw) = std::env::var("LARP_TITLE_PRIORITY_MAX") {
            let s = raw.trim();
            if s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") {
                return None;
            }
            if let Ok(v) = s.parse::<i32>() {
                tracing::info!(max_priority = v, "title thread priority cap set via LARP_TITLE_PRIORITY_MAX");
                return Some(v.clamp(-2, 15));
            }
        }
        let logical = std::thread::available_parallelism().map_or(8, |n| n.get());
        if logical <= 12 {
            tracing::info!(
                max_priority = 1,
                logical,
                "title thread priority capped at ABOVE_NORMAL (+1) on <=12T CPU (MiniXS #501; LARP_TITLE_PRIORITY_MAX=off disables)"
            );
            Some(1)
        } else {
            None
        }
    })
}

/// Applies [`super::kernel::apply_thread_priority_floor`] (`LARP_OPT_KERNEL_PRIO_FLOOR`)
/// to elevate `IDLE`/`LOWEST` requests to `BELOW_NORMAL` (`-1`), and clamps non-realtime
/// title `SetThreadPriority` requests to [`title_priority_max`] so high-priority Xbox
/// worker threads cannot starve D3D12/submit threads on 6C/12T, while ALWAYS preserving
/// `THREAD_PRIORITY_TIME_CRITICAL` (`>= 15`) so the title's real-time audio mixer never
/// drops below audio priority (fixes v0.5.0 audio crackle).
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
    let floored = super::kernel::apply_thread_priority_floor(priority);
    let clamped = if floored >= THREAD_PRIORITY_TIME_CRITICAL {
        floored
    } else {
        match title_priority_max() {
            Some(max_p) if floored > max_p => max_p,
            _ => floored,
        }
    };
    host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32)(thread, clamped)
}

/// Keeps Windows wake boosts active when the title tries to disable them.
pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable: i32) -> i32 {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(|| {
        !std::env::var("LARP_PRIORITY_BOOST")
            .is_ok_and(|value| value.trim() == "0" || value.trim().eq_ignore_ascii_case("allow"))
    });
    if keep && disable != 0 {
        tracing::debug!("priority boost: kept Windows wake boosts enabled");
        return 1;
    }
    host!("kernel32.dll", "SetProcessPriorityBoost": extern "system" fn(*mut c_void, i32) -> i32)(process, disable)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
            hle_export!(CreateThread),
            hle_export!(SetThreadPriority),
            hle_export!(SetProcessPriorityBoost),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CONSOLE_PROCESSORS, CpuSetNode, PlacementPlan, TopologyKind, largest_cache_mask,
    };

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }

    fn mock_nodes(p_cores: u8, smt: u8, e_cores: u8, park_e_from: u8) -> Vec<CpuSetNode> {
        let mut nodes = Vec::new();
        let mut id = 0x100u32;
        for core in 0..p_cores {
            for t in 0..smt {
                nodes.push(CpuSetNode {
                    id,
                    group: 0,
                    logical_processor_index: core * smt + t,
                    core_index: core,
                    last_level_cache_index: 0,
                    numa_node_index: 0,
                    efficiency_class: 1,
                    parked: false,
                });
                id += 1;
            }
        }
        for e in 0..e_cores {
            nodes.push(CpuSetNode {
                id,
                group: 0,
                logical_processor_index: p_cores * smt + e,
                core_index: p_cores + e,
                last_level_cache_index: 0,
                numa_node_index: 0,
                efficiency_class: 0,
                parked: e >= park_e_from,
            });
            id += 1;
        }
        nodes
    }

    #[test]
    fn phase_policy_matrix() {
        use super::{CpuSetTarget, PRIO_BELOW_NORMAL, PRIO_LOWEST, PRIO_NORMAL, QosTarget, resolve_worker_policy};
        use larp_gpu::PipelineWorkerPhase;

        // Disjoint background: Intel Hybrid & Dual-CCD
        let intel = PlacementPlan::from_nodes(&mock_nodes(8, 1, 12, 12));
        assert_eq!(intel.kind, TopologyKind::IntelHybrid);
        assert!(intel.has_disjoint_background());
        assert_eq!(intel.all_ids.len(), 20);
        assert_eq!(intel.background_ids.as_ref().unwrap().len(), 12);
        assert_eq!(
            resolve_worker_policy(true, true, PipelineWorkerPhase::BulkAllCores),
            (CpuSetTarget::All, PRIO_NORMAL, QosTarget::High)
        );
        assert_eq!(
            resolve_worker_policy(true, true, PipelineWorkerPhase::InWorldRequested),
            (CpuSetTarget::Background, PRIO_NORMAL, QosTarget::High)
        );
        assert_eq!(
            resolve_worker_policy(true, true, PipelineWorkerPhase::InWorldQueued),
            (CpuSetTarget::Background, PRIO_BELOW_NORMAL, QosTarget::Eco)
        );

        // Single-CCD (Ryzen 8400F / 7800X3D)
        let single: Vec<CpuSetNode> = (0..12u8)
            .map(|lp| CpuSetNode {
                id: 0x100 + u32::from(lp),
                group: 0,
                logical_processor_index: lp,
                core_index: lp / 2,
                last_level_cache_index: 0,
                numa_node_index: 0,
                efficiency_class: 0,
                parked: false,
            })
            .collect();
        let p_single = PlacementPlan::from_nodes(&single);
        assert_eq!(p_single.kind, TopologyKind::HomogeneousSingleCcd);
        assert!(!p_single.has_disjoint_background());
        assert_eq!(
            resolve_worker_policy(false, true, PipelineWorkerPhase::InWorldRequested),
            (CpuSetTarget::Cleared, PRIO_BELOW_NORMAL, QosTarget::Default)
        );
        assert_eq!(
            resolve_worker_policy(false, false, PipelineWorkerPhase::InWorldQueued),
            (CpuSetTarget::Skip, PRIO_LOWEST, QosTarget::Eco)
        );
    }

    #[test]
    fn universal_scheduler_plans_14700k_14400f_and_8400f() {
        use super::{
            AffinityAction, CONSOLE_PROCESSORS, ListDomain, Mode, Placed, PlacementApi,
            ProcessorNumber, current_thread, current_thread_mask, decide_affinity_mask,
            decide_list_placement, dstorage_worker_count_for,
        };

        // Rig A: i7-14700K (8P HT-off + 12E in 3 clusters = 20T)
        let r14700k = PlacementPlan::from_nodes(&mock_nodes(8, 1, 12, 12));
        assert_eq!(r14700k.fast_phys_cores, 8);
        assert_eq!(r14700k.fast_smt_threads, 0);
        assert_eq!(r14700k.bg_phys_cores, 12);
        assert_eq!(r14700k.fast_pass1.len(), 8);
        assert!(r14700k.fast_pass2.is_empty());
        // E-cores interleave across the 3 4-core clusters: 8, 12, 16, 9, 13, 17, ...
        assert_eq!(
            &r14700k.bg_cluster_stride[..6],
            &[
                ProcessorNumber { group: 0, number: 8, reserved: 0 },
                ProcessorNumber { group: 0, number: 12, reserved: 0 },
                ProcessorNumber { group: 0, number: 16, reserved: 0 },
                ProcessorNumber { group: 0, number: 9, reserved: 0 },
                ProcessorNumber { group: 0, number: 13, reserved: 0 },
                ProcessorNumber { group: 0, number: 17, reserved: 0 },
            ]
        );
        let lp_a = decide_list_placement(&r14700k, Mode::Fast, PlacementApi::CpuSets, ListDomain::Auto, 1).unwrap();
        assert!(lp_a.use_bg_set);
        assert_eq!(lp_a.ideal, Some(ProcessorNumber { group: 0, number: 12, reserved: 0 }));
        assert_eq!(lp_a.priority, Some(1));
        assert_eq!(dstorage_worker_count_for(&r14700k, Mode::Fast, 12, 20), 6);

        // Rig B: i5-14400F (6P/12T + 4E = 16T)
        let r14400f = PlacementPlan::from_nodes(&mock_nodes(6, 2, 4, 4));
        assert_eq!(r14400f.fast_phys_cores, 6);
        assert_eq!(r14400f.fast_smt_threads, 6);
        assert_eq!(r14400f.bg_phys_cores, 4);
        assert_eq!(
            r14400f.fast_pass1.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![0, 2, 4, 6, 8, 10]
        );
        assert_eq!(
            r14400f.fast_pass2.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![1, 3, 5, 7, 9, 11]
        );
        // Only 4 E-cores -> larp-list stays on P-core SMT siblings skipping Main(0) & Relay(1) siblings first.
        let lp_b = decide_list_placement(&r14400f, Mode::Fast, PlacementApi::CpuSets, ListDomain::Auto, 0).unwrap();
        assert!(!lp_b.use_bg_set);
        assert_eq!(lp_b.ideal, Some(ProcessorNumber { group: 0, number: 5, reserved: 0 }));
        assert_eq!(lp_b.priority, Some(0));
        assert_eq!(dstorage_worker_count_for(&r14400f, Mode::Fast, 12, 16), 4);

        // Rig C: Ryzen 5 8400F (6C/12T single CCD)
        let r8400f_nodes: Vec<CpuSetNode> = (0..12u8)
            .map(|lp| CpuSetNode {
                id: 0x100 + u32::from(lp),
                group: 0,
                logical_processor_index: lp,
                core_index: lp / 2,
                last_level_cache_index: 0,
                numa_node_index: 0,
                efficiency_class: 0,
                parked: false,
            })
            .collect();
        let r8400f = PlacementPlan::from_nodes(&r8400f_nodes);
        assert_eq!(r8400f.fast_phys_cores, 6);
        assert_eq!(r8400f.fast_smt_threads, 6);
        assert_eq!(dstorage_worker_count_for(&r8400f, Mode::Fast, 12, 12), 4);
        // #4881 guard: never pass raw console bitmasks to Win32 SetThreadAffinityMask
        assert_eq!(
            decide_affinity_mask(Mode::Fast, None, true, 1 << 4, |_| unreachable!()),
            AffinityAction::DropMask { title_mode: false, ideal_hint: Some(4) }
        );
        assert_eq!(
            decide_affinity_mask(Mode::Fast, None, false, 1 << 4, |_| unreachable!()),
            AffinityAction::DropMask { title_mode: false, ideal_hint: None }
        );
        assert_eq!(
            decide_affinity_mask(Mode::Free, None, false, 1 << 4, |_| unreachable!()),
            AffinityAction::DropMask { title_mode: false, ideal_hint: None }
        );
        assert_eq!(
            decide_affinity_mask(Mode::Title, None, false, 1 << 2, |_| Placed::Host(0x30)),
            AffinityAction::Translate(0x30)
        );
        assert_eq!(
            decide_affinity_mask(Mode::Title, None, false, 1 << CONSOLE_PROCESSORS, |_| Placed::AsItIs),
            AffinityAction::PassThrough
        );
        assert_ne!(current_thread_mask(current_thread()), 0);
        assert_eq!(current_thread_mask(std::ptr::null_mut()), 0);
    }

    #[test]
    fn target_rigs_13900kf_and_14700kf_dynamic_ecores() {
        use super::{ProcessorNumber, dstorage_worker_count_for};

        // PC #1: i9-13900KF (8P/16T + 16E in 4 E-clusters = 32T)
        let r13900kf = PlacementPlan::from_nodes(&mock_nodes(8, 2, 16, 16));
        assert_eq!(r13900kf.kind, TopologyKind::IntelHybrid);
        assert!(r13900kf.has_disjoint_background());
        assert_eq!(r13900kf.fast_phys_cores, 8);
        assert_eq!(r13900kf.fast_smt_threads, 8);
        assert_eq!(r13900kf.bg_ecore_count(), 16);
        assert_eq!(r13900kf.bg_ecore_ids().len(), 16);
        assert_eq!(r13900kf.all_ids.len(), 32);
        assert!(r13900kf.fast_ids.iter().all(|id| !r13900kf.bg_ecore_ids().contains(id)));
        // 4 E-clusters of 4 cores each starting at LP 16: 16, 20, 24, 28, 17, 21, 25, 29...
        assert_eq!(r13900kf.bg_cluster_stride().len(), 16);
        assert_eq!(
            &r13900kf.bg_cluster_stride()[..8],
            &[
                ProcessorNumber { group: 0, number: 16, reserved: 0 },
                ProcessorNumber { group: 0, number: 20, reserved: 0 },
                ProcessorNumber { group: 0, number: 24, reserved: 0 },
                ProcessorNumber { group: 0, number: 28, reserved: 0 },
                ProcessorNumber { group: 0, number: 17, reserved: 0 },
                ProcessorNumber { group: 0, number: 21, reserved: 0 },
                ProcessorNumber { group: 0, number: 25, reserved: 0 },
                ProcessorNumber { group: 0, number: 29, reserved: 0 },
            ]
        );
        assert_eq!(dstorage_worker_count_for(&r13900kf, super::Mode::Fast, 12, 32), 6);

        // PC #2: i7-14700KF (8P/16T + 12E in 3 E-clusters = 28T)
        let r14700kf = PlacementPlan::from_nodes(&mock_nodes(8, 2, 12, 12));
        assert_eq!(r14700kf.kind, TopologyKind::IntelHybrid);
        assert!(r14700kf.has_disjoint_background());
        assert_eq!(r14700kf.fast_phys_cores, 8);
        assert_eq!(r14700kf.fast_smt_threads, 8);
        assert_eq!(r14700kf.bg_ecore_count(), 12);
        assert_eq!(r14700kf.bg_ecore_ids().len(), 12);
        assert_eq!(r14700kf.all_ids.len(), 28);
        assert!(r14700kf.fast_ids.iter().all(|id| !r14700kf.bg_ecore_ids().contains(id)));
        // 3 E-clusters of 4 cores each starting at LP 16: 16, 20, 24, 17, 21, 25...
        assert_eq!(r14700kf.bg_cluster_stride().len(), 12);
        assert_eq!(
            &r14700kf.bg_cluster_stride()[..6],
            &[
                ProcessorNumber { group: 0, number: 16, reserved: 0 },
                ProcessorNumber { group: 0, number: 20, reserved: 0 },
                ProcessorNumber { group: 0, number: 24, reserved: 0 },
                ProcessorNumber { group: 0, number: 17, reserved: 0 },
                ProcessorNumber { group: 0, number: 21, reserved: 0 },
                ProcessorNumber { group: 0, number: 25, reserved: 0 },
            ]
        );
        assert_eq!(dstorage_worker_count_for(&r14700kf, super::Mode::Fast, 12, 28), 6);
    }

    #[test]
    fn ab_env_flags_parse_explicit_toggles() {
        use super::{parse_bg_ecores_enabled, parse_process_priority_above_normal};

        // LARP_PROCESS_PRIORITY
        assert!(parse_process_priority_above_normal(None));
        assert!(parse_process_priority_above_normal(Some("")));
        assert!(parse_process_priority_above_normal(Some("above_normal")));
        assert!(parse_process_priority_above_normal(Some("1")));
        assert!(parse_process_priority_above_normal(Some("on")));
        assert!(parse_process_priority_above_normal(Some("true")));
        assert!(parse_process_priority_above_normal(Some("yes")));
        assert!(!parse_process_priority_above_normal(Some("normal")));
        assert!(!parse_process_priority_above_normal(Some(" NORMAL ")));
        assert!(!parse_process_priority_above_normal(Some("0")));
        assert!(!parse_process_priority_above_normal(Some("off")));
        assert!(!parse_process_priority_above_normal(Some("false")));
        assert!(!parse_process_priority_above_normal(Some("no")));

        // LARP_BG_ECORES
        assert!(parse_bg_ecores_enabled(None, None));
        assert!(parse_bg_ecores_enabled(Some("1"), None));
        assert!(parse_bg_ecores_enabled(Some("on"), None));
        assert!(parse_bg_ecores_enabled(Some("true"), None));
        assert!(parse_bg_ecores_enabled(Some("yes"), None));
        assert!(!parse_bg_ecores_enabled(Some("0"), None));
        assert!(!parse_bg_ecores_enabled(Some("off"), None));
        assert!(!parse_bg_ecores_enabled(Some("false"), None));
        assert!(!parse_bg_ecores_enabled(Some("no"), None));
        assert!(!parse_bg_ecores_enabled(None, Some("free")));
        assert!(!parse_bg_ecores_enabled(Some("1"), Some(" FREE ")));
        assert!(parse_bg_ecores_enabled(Some("1"), Some("fast")));
    }
}
