//! Reads of title memory in place, without a call into the system (x86_64
//! builds), where we know the pages are readable before touching them.
//!
//! A refresh reads title memory through the kernel
//! (`crate::host::copy_mapped`, `ReadProcessMemory` of our own process) so
//! that a page that is not there (the runtime remapping it, a streamed
//! texture's missing mips) makes the read fail instead of faulting. That is
//! a system call per range: 19,592 a frame in the refresh phase of one run,
//! 75.9 ms with their bytes, and under Wine each one also takes the lock
//! over the process's memory map.
//!
//! Here the bytes are copied by one `rep movsb`, only where the source is
//! known readable from our own notes, decided before the copy
//! (`crate::watch::read_only_why`): every 64 KiB block of the range is
//! view memory we made read-only ourselves and the runtime has not remapped
//! since, and the copy runs while the runtime cannot remap it
//! (`crate::watch::title_memory_reading_now`). Only into memory of ours
//! (`crate::host::read_to`). Anything else (write-watched heaps, whose
//! protection is the title's; blocks open for writing; memory that is no
//! title memory, such as the thread stack beside title memory that one run
//! read through its guard page) goes through the kernel, as before.
//!
//! Two kinds of memory are read in place with the guards not asked:
//! - a range that lies whole in one of the title's heaps committed at their
//!   reservation, the write-combined heap and the coherent heaps
//!   (`crate::regions::in_committed_heap`), with nothing asked at all: the
//!   title makes each with one call that reserves and commits it readable
//!   and writable, the runtime answers the call with plain committed memory
//!   and maps no view into it (`larp_hle`, `XMemVirtualAlloc`), the
//!   title has no call that changes a protection, and it frees them only as
//!   it ends. Buffer objects' and taken buffers' bytes are read from them
//!   at every close of a lock;
//! - a range that views the runtime mapped show whole
//!   (`crate::titleviews::shown`), asked while the mapping holds still, for
//!   every reader ([`read`] says why such a view is readable).
//!
//! A vectored handler stays as a backstop: an access violation or in-page
//! error at the routine's one copy instruction sends the thread to the
//! failure return, and the kernel then reads the range. The reads above
//! expect none; one reader relies on it ([`copy_known`] of memory that
//! may be gone). Guard pages and stack overflows are not taken.

#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    // Pure Win64 leaf routine (SSE2 fallback): zero push/pop, zero rep movs,
    // strictly monotonically forward non-overlapping stores (64B dst align +
    // 4x16B loop + 64->32->16->8->4->2->1 tail). Only touches volatile GPRs
    // (rax, rcx, rdx, r8, r9) and xmm0..xmm3.
    ".p2align 4",
    ".globl larp_read_in_place",
    ".def larp_read_in_place; .scl 2; .type 32; .endef",
    "larp_read_in_place:",
    ".globl larp_read_in_place_at",
    "larp_read_in_place_at:",
    "cmp r8, 16",
    "jb .Lsse2_tail_lt16",
    "cmp r8, 128",
    "jb .Lsse2_tail_127",
    "mov r9, rcx",
    "neg r9",
    "and r9, 63",
    "jz .Lsse2_aligned",
    "sub r8, r9",
    "test r9b, 1",
    "jz .Lsse2_a2",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    ".Lsse2_a2:",
    "test r9b, 2",
    "jz .Lsse2_a4",
    "mov ax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    ".Lsse2_a4:",
    "test r9b, 4",
    "jz .Lsse2_a8",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    ".Lsse2_a8:",
    "test r9b, 8",
    "jz .Lsse2_a16",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    ".Lsse2_a16:",
    "test r9b, 16",
    "jz .Lsse2_a32",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    ".Lsse2_a32:",
    "test r9b, 32",
    "jz .Lsse2_aligned",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "add rdx, 32",
    "add rcx, 32",
    ".Lsse2_aligned:",
    "mov r9, r8",
    "shr r9, 6",
    "jz .Lsse2_tail_63",
    "and r8, 63",
    ".p2align 4",
    ".Lsse2_loop64:",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmm2, xmmword ptr [rdx + 32]",
    "movdqu xmm3, xmmword ptr [rdx + 48]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "movdqu xmmword ptr [rcx + 32], xmm2",
    "movdqu xmmword ptr [rcx + 48], xmm3",
    "add rdx, 64",
    "add rcx, 64",
    "dec r9",
    "jnz .Lsse2_loop64",
    ".Lsse2_tail_127:",
    "test r8b, 64",
    "jz .Lsse2_tail_63",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmm2, xmmword ptr [rdx + 32]",
    "movdqu xmm3, xmmword ptr [rdx + 48]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "movdqu xmmword ptr [rcx + 32], xmm2",
    "movdqu xmmword ptr [rcx + 48], xmm3",
    "add rdx, 64",
    "add rcx, 64",
    ".Lsse2_tail_63:",
    "test r8b, 32",
    "jz .Lsse2_tail_31",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmm1, xmmword ptr [rdx + 16]",
    "movdqu xmmword ptr [rcx], xmm0",
    "movdqu xmmword ptr [rcx + 16], xmm1",
    "add rdx, 32",
    "add rcx, 32",
    ".Lsse2_tail_31:",
    "test r8b, 16",
    "jz .Lsse2_tail_lt16",
    "movdqu xmm0, xmmword ptr [rdx]",
    "movdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    ".Lsse2_tail_lt16:",
    "test r8b, 8",
    "jz .Lsse2_t4",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    ".Lsse2_t4:",
    "test r8b, 4",
    "jz .Lsse2_t2",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    ".Lsse2_t2:",
    "test r8b, 2",
    "jz .Lsse2_t1",
    "mov ax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    ".Lsse2_t1:",
    "test r8b, 1",
    "jz .Lsse2_done",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    ".Lsse2_done:",
    ".globl larp_read_in_place_end",
    "larp_read_in_place_end:",
    "xor eax, eax",
    "ret",
    ".globl larp_read_in_place_fault",
    "larp_read_in_place_fault:",
    "mov eax, 1",
    "ret",

    // Pure Win64 leaf routine (AVX2 + VEX-128): zero push/pop, zero rep movs,
    // scalar fast path for < 16B (0 VEX ops), strictly forward 64B dst align +
    // 4x32B YMM loop + non-overlapping 64->32->16->vzeroupper->8->4->2->1 tail.
    ".p2align 4",
    ".globl larp_read_in_place_avx2",
    ".def larp_read_in_place_avx2; .scl 2; .type 32; .endef",
    "larp_read_in_place_avx2:",
    ".globl larp_read_in_place_avx2_at",
    "larp_read_in_place_avx2_at:",
    "cmp r8, 16",
    "jb .Lavx2_tail_lt16",
    "cmp r8, 128",
    "jb .Lavx2_tail_127",
    "mov r9, rcx",
    "neg r9",
    "and r9, 63",
    "jz .Lavx2_aligned",
    "sub r8, r9",
    "test r9b, 1",
    "jz .Lavx2_a2",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    "inc rdx",
    "inc rcx",
    ".Lavx2_a2:",
    "test r9b, 2",
    "jz .Lavx2_a4",
    "mov ax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    ".Lavx2_a4:",
    "test r9b, 4",
    "jz .Lavx2_a8",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    ".Lavx2_a8:",
    "test r9b, 8",
    "jz .Lavx2_a16",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    ".Lavx2_a16:",
    "test r9b, 16",
    "jz .Lavx2_a32",
    "vmovdqu xmm0, xmmword ptr [rdx]",
    "vmovdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    ".Lavx2_a32:",
    "test r9b, 32",
    "jz .Lavx2_aligned",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    ".Lavx2_aligned:",
    "mov r9, r8",
    "shr r9, 7",
    "jz .Lavx2_tail_127",
    "and r8, 127",
    ".p2align 4",
    ".Lavx2_loop128:",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymm2, ymmword ptr [rdx + 64]",
    "vmovdqu ymm3, ymmword ptr [rdx + 96]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "vmovdqu ymmword ptr [rcx + 64], ymm2",
    "vmovdqu ymmword ptr [rcx + 96], ymm3",
    "add rdx, 128",
    "add rcx, 128",
    "dec r9",
    "jnz .Lavx2_loop128",
    ".Lavx2_tail_127:",
    "test r8b, 64",
    "jz .Lavx2_tail_63",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymm1, ymmword ptr [rdx + 32]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "vmovdqu ymmword ptr [rcx + 32], ymm1",
    "add rdx, 64",
    "add rcx, 64",
    ".Lavx2_tail_63:",
    "test r8b, 32",
    "jz .Lavx2_tail_31",
    "vmovdqu ymm0, ymmword ptr [rdx]",
    "vmovdqu ymmword ptr [rcx], ymm0",
    "add rdx, 32",
    "add rcx, 32",
    ".Lavx2_tail_31:",
    "test r8b, 16",
    "jz .Lavx2_vzero",
    "vmovdqu xmm0, xmmword ptr [rdx]",
    "vmovdqu xmmword ptr [rcx], xmm0",
    "add rdx, 16",
    "add rcx, 16",
    ".Lavx2_vzero:",
    "vzeroupper",
    ".Lavx2_tail_lt16:",
    "test r8b, 8",
    "jz .Lavx2_t4",
    "mov rax, qword ptr [rdx]",
    "mov qword ptr [rcx], rax",
    "add rdx, 8",
    "add rcx, 8",
    ".Lavx2_t4:",
    "test r8b, 4",
    "jz .Lavx2_t2",
    "mov eax, dword ptr [rdx]",
    "mov dword ptr [rcx], eax",
    "add rdx, 4",
    "add rcx, 4",
    ".Lavx2_t2:",
    "test r8b, 2",
    "jz .Lavx2_t1",
    "mov ax, word ptr [rdx]",
    "mov word ptr [rcx], ax",
    "add rdx, 2",
    "add rcx, 2",
    ".Lavx2_t1:",
    "test r8b, 1",
    "jz .Lavx2_done",
    "mov al, byte ptr [rdx]",
    "mov byte ptr [rcx], al",
    ".Lavx2_done:",
    ".globl larp_read_in_place_avx2_end",
    "larp_read_in_place_avx2_end:",
    "xor eax, eax",
    "ret",
    ".globl larp_read_in_place_avx2_fault",
    "larp_read_in_place_avx2_fault:",
    "vzeroupper",
    "mov eax, 1",
    "ret",
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// Copies `len` bytes from `src` to `dst`; 0 if done, 1 if a page
    /// faulted (part of `dst` may be written).
    fn larp_read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32;
    fn larp_read_in_place_avx2(dst: *mut u8, src: *const u8, len: usize) -> u32;
    /// The copy instruction range `[at, end)`, and where a fault in it goes on.
    static larp_read_in_place_at: u8;
    static larp_read_in_place_end: u8;
    static larp_read_in_place_fault: u8;
    static larp_read_in_place_avx2_at: u8;
    static larp_read_in_place_avx2_end: u8;
    static larp_read_in_place_avx2_fault: u8;
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn read_in_place(dst: *mut u8, src: *const u8, len: usize) -> u32 {
    static HAS_AVX2: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let avx2 = match HAS_AVX2.load(std::sync::atomic::Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let has = std::arch::is_x86_feature_detected!("avx2");
            HAS_AVX2.store(if has { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
            has
        }
    };
    // SAFETY: caller guarantees `dst` is writable for `len` bytes and VEH handler is installed.
    if avx2 {
        unsafe { larp_read_in_place_avx2(dst, src, len) }
    } else {
        unsafe { larp_read_in_place(dst, src, len) }
    }
}

#[cfg(target_arch = "x86_64")]
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched and the
        // faulting thread's context.
        unsafe {
            let r = &*(*info).ExceptionRecord;
            let code = r.ExceptionCode;
            let is_av = code == EXCEPTION_ACCESS_VIOLATION as NTSTATUS;
            let is_in_page = code == EXCEPTION_IN_PAGE_ERROR as NTSTATUS;
            if !is_av && !is_in_page {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            // Only catch canonical read-AVs (never write-AV bugs or non-canonical GP faults).
            if is_av
                && (r.NumberParameters < 2
                    || r.ExceptionInformation[0] != 0
                    || r.ExceptionInformation[1] == usize::MAX)
            {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            let rip = context.Rip as usize;
            let at = std::ptr::addr_of!(larp_read_in_place_at) as usize;
            let end = std::ptr::addr_of!(larp_read_in_place_end) as usize;
            let avx2_at = std::ptr::addr_of!(larp_read_in_place_avx2_at) as usize;
            let avx2_end = std::ptr::addr_of!(larp_read_in_place_avx2_end) as usize;
            if rip >= at && rip < end {
                context.Rip = std::ptr::addr_of!(larp_read_in_place_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            if rip >= avx2_at && rip < avx2_end {
                context.Rip = std::ptr::addr_of!(larp_read_in_place_avx2_fault) as u64;
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler reads the exception and moves only a thread that
    // faulted on our copy instruction to that routine's failure return.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_fault));
    });
}

/// Since the last frame-rate line, reads of title memory that went through
/// the kernel, by why, as (reads, bytes): 0 into title memory (a title
/// buffer copy), 1 unused, 2 the runtime was changing the
/// range's mapping, 3 the guards' lock was held, 4 view memory the guards
/// know but do not hold read-only now, 5 memory the guards do not keep.
pub(crate) static NOT_IN_PLACE: [[std::sync::atomic::AtomicU64; 2]; 6] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 6];

/// Counts a read the kernel does, `why` as in [`NOT_IN_PLACE`].
pub(crate) fn not_in_place(why: usize, len: usize) {
    NOT_IN_PLACE[why][0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    NOT_IN_PLACE[why][1].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
}

/// How a copy or fill step's first read of title memory went
/// ([`step`]); the index of a row of [`STEPS`].
pub(crate) mod how {
    /// In place: views the runtime mapped show every byte ([`super::read`]).
    pub(crate) const VIEWS: u8 = 0;
    /// In place by the guards' rule (blocks read-only by our hand).
    pub(crate) const GUARDS: u8 = 1;
    /// Done on the card (`host::copy_late`, `host::fill_late`): no
    /// read on the CPU.
    #[cfg(feature = "diagnostics")]
    pub(crate) const CARD: u8 = 2;
    /// Through the kernel: the destination is title memory (a title buffer
    /// copy on the CPU), which is only written through it.
    pub(crate) const TITLE_DST: u8 = 3;
    /// Through the kernel: views do not show every byte and the guards'
    /// rule says no.
    pub(crate) const NOT_SHOWN: u8 = 4;
    /// Through the kernel: the runtime was changing the range's mapping.
    pub(crate) const CHANGING: u8 = 5;
    /// Through the kernel: the copy in place faulted (expected never).
    pub(crate) const FAULTED: u8 = 6;
    /// In place: the source lies whole in a heap of the title's committed
    /// at its reservation, for the run ([`super::read`]).
    pub(crate) const HEAPS: u8 = 7;
    /// No read of title memory (nothing to copy, or a diagnostics copy
    /// mode).
    #[cfg(feature = "diagnostics")]
    pub(crate) const NONE: u8 = 8;
    #[cfg(feature = "diagnostics")]
    pub(crate) const N: usize = 9;
}

/// Outside a step.
#[cfg(feature = "diagnostics")]
const NOT_STEP: u8 = u8::MAX;

#[cfg(feature = "diagnostics")]
thread_local! {
    /// In a copy or fill step: [`how::NONE`] until its first read says how
    /// it went; [`NOT_STEP`] outside one.
    static STEP: std::cell::Cell<u8> = const { std::cell::Cell::new(NOT_STEP) };
}

/// While it lives, reads of title memory on this thread are a copy or
/// fill step's ([`step`]).
pub(crate) struct Step(());

impl Step {
    /// How the step's first read went ([`how`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn how(&self) -> u8 {
        STEP.with(|s| s.get())
    }
}

impl Drop for Step {
    #[inline]
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        STEP.with(|s| s.set(NOT_STEP));
    }
}

/// Reads of title memory on this thread are a copy or fill step's until
/// what it returns is dropped.
#[inline]
pub(crate) fn step() -> Step {
    #[cfg(feature = "diagnostics")]
    STEP.with(|s| s.set(how::NONE));
    Step(())
}

/// Notes how a read went, if it is a step's first.
#[inline]
pub(crate) fn step_read(how: u8) {
    #[cfg(feature = "diagnostics")]
    STEP.with(|s| {
        if s.get() == how::NONE {
            s.set(how);
        }
    });
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
}

/// Diagnostics: copy and fill steps since the last line, by producer
/// (`crate::host::StepFrom`) and [`how`] their first read went, as
/// (steps, bytes).
#[cfg(feature = "diagnostics")]
static STEPS: [[[std::sync::atomic::AtomicU64; 2]; how::N]; crate::host::StepFrom::N] =
    [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; how::N] }; crate::host::StepFrom::N];

/// Diagnostics: counts a step of `from` of `len` bytes that went `how`.
#[cfg(feature = "diagnostics")]
pub(crate) fn count_step(from: crate::host::StepFrom, how: u8, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let row = &STEPS[from as usize][usize::from(how).min(how::N - 1)];
    row[0].fetch_add(1, Relaxed);
    row[1].fetch_add(len as u64, Relaxed);
}

/// Diagnostics: the steps' lines, one per producer that made steps, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn steps_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    for from in crate::host::StepFrom::ALL {
        let r: Vec<[f64; 2]> = STEPS[from as usize]
            .iter()
            .map(|r| [r[0].swap(0, Relaxed) as f64 / frames, r[1].swap(0, Relaxed) as f64 / 1e6 / frames])
            .collect();
        let (steps, mb) = r.iter().fold((0.0, 0.0), |(n, b), r| (n + r[0], b + r[1]));
        if steps == 0.0 {
            continue;
        }
        let kernel: f64 = [how::TITLE_DST, how::NOT_SHOWN, how::CHANGING, how::FAULTED]
            .iter()
            .map(|&h| r[usize::from(h)][0])
            .sum();
        let f = |h: u8| {
            let r = r[usize::from(h)];
            format!("{:.0} ({:.2} MB)", r[0], r[1])
        };
        tracing::debug!(
            "  copy and fill steps per frame, {}: {steps:.0} steps, {mb:.2} MB; in place by the runtime's views {}, \
             by the guards' rule {}, in a heap committed at its reservation {}; on the card {}; through the kernel {kernel:.0}: the destination title memory {}, \
             views not showing every byte {}, the runtime changing the mapping {}, the copy in place faulted {}; \
             no read {}",
            from.name(),
            f(how::VIEWS),
            f(how::GUARDS),
            f(how::HEAPS),
            f(how::CARD),
            f(how::TITLE_DST),
            f(how::NOT_SHOWN),
            f(how::CHANGING),
            f(how::FAULTED),
            f(how::NONE),
        );
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` with the routine's
/// one instruction and nothing asked first: for a source the caller knows
/// committed (the fed heap's memory, `crate::heapfeed`, shown whole by the
/// runtime's views when its card buffer was made, and reserved for the
/// run), or for one that may be gone, where a failed read is the answer
/// (a piece's system copy in the streaming allocator's arena, read by the
/// rectangle expansion at submission: `crate::draw`). False if a page
/// faulted (the vectored handler's backstop; part of `dst` may be
/// written): the caller then reads through the kernel or gives up. `dst`
/// is mapped writable memory of ours of `len` bytes.
pub(crate) fn copy_known(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; a fault reading the source goes to the failure return.
        unsafe { read_in_place(dst, src, len) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

/// Copies `len` bytes of title memory at `src` to `dst` in place; false if
/// it did not (the source is not known readable, the runtime is changing
/// the range's mapping, or reads in place are off): the caller then reads
/// through the kernel. `dst` is mapped writable memory of ours of `len`
/// bytes.
///
/// A source that views the runtime mapped show whole is read in place,
/// whoever reads it. The guards' rule
/// ([`crate::watch::read_only_why`]) knows readable only what they made
/// read-only themselves; memory nothing guards would go to the kernel. A
/// view the runtime mapped and told of (`crate::titleviews::title_memory_view`) is
/// committed (`xmem` commits a reserved section's pages before it tells;
/// under Wine the section is committed whole) and read-write, or read-only
/// by the guards' hand; it stays so until the runtime changes the mapping,
/// which it does only under [`crate::watch::title_memory_remapping`] and
/// after taking the view out of the table
/// ([`crate::watch::title_memory_remapped`]). The read holds
/// [`crate::watch::title_memory_reading_now`] across the question and the
/// copy, so a view found there stays mapped until the bytes are read.
///
/// What it assumes, as the guards do: the title changes view memory's
/// mapping and protection only through the runtime. If not, the copy
/// faults, the vectored handler sends it to the failure return, and the
/// kernel reads the range (counted as "the copy faulted").
pub(crate) fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // A heap the title committed at its reservation: no view of the
        // runtime's, so nothing there is remapped or guarded and neither is
        // asked.
        if crate::regions::in_committed_heap(src as usize, len) {
            // SAFETY: `dst` is the caller's mapped writable memory of `len`
            // bytes; the source is committed readable memory of the
            // title's for the run (a fault goes to the failure return).
            let done = crate::vmcalls::timed(
                || unsafe { read_in_place(dst, src, len) } == 0,
                |_| crate::vmcalls::Vm::ReadInPlace,
            );
            step_read(if done { how::HEAPS } else { how::FAULTED });
            return done;
        }
        // While the runtime cannot change what the range shows; if it is
        // changing it now, the kernel reads it (and waits for it there).
        let Some(_held) = crate::watch::title_memory_reading_now(src as usize, len) else {
            not_in_place(2, len);
            step_read(how::CHANGING);
            return false;
        };
        // A source that views the runtime mapped show whole, asked while
        // the mapping holds still: a step's or any other reader's.
        let shown = crate::titleviews::shown(src as usize, len);
        let taken = if shown {
            how::VIEWS
        } else {
            // Known readable (0 = read-only by us, 4 = committed non-absent title view
            // memory open for writing; guaranteed never a thread stack guard page).
            let why = crate::watch::read_only_why(src as usize, len);
            if why != 0 && why != 4 {
                not_in_place(2 + usize::from(why), len);
                step_read(how::NOT_SHOWN);
                return false;
            }
            how::GUARDS
        };
        // SAFETY: `dst` is the caller's mapped writable memory of `len`
        // bytes; the source's pages are committed title view memory (never a stack
        // guard page), stay mapped while `_held` is held, and any unexpected page
        // fault is caught by the VEH backstop.
        let done = crate::vmcalls::timed(
            || unsafe { read_in_place(dst, src, len) } == 0,
            |_| crate::vmcalls::Vm::ReadInPlace,
        );
        step_read(if done { taken } else { how::FAULTED });
        done
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (src, dst, len);
        false
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    fn verify_routine_sweep(copy_fn: unsafe extern "C" fn(*mut u8, *const u8, usize) -> u32) {
        let mut src_buf = vec![0u8; 4096];
        for (i, b) in src_buf.iter_mut().enumerate() {
            *b = ((i * 131 + 17) & 0xff) as u8;
        }
        let mut dst_buf = vec![0xA5u8; 4096];
        let src_aligns = [0usize, 1, 2, 3, 7, 8, 15, 16, 31, 32, 63];
        let dst_aligns = [0usize, 1, 3, 7, 15, 31, 63];
        let lengths = [
            0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 47, 63, 64, 65, 95, 127, 128, 129, 191, 255, 256,
            257, 511, 512, 1023,
        ];

        for &sa in &src_aligns {
            for &da in &dst_aligns {
                for &len in &lengths {
                    dst_buf.fill(0xA5);
                    let res = unsafe { copy_fn(dst_buf.as_mut_ptr().add(da), src_buf.as_ptr().add(sa), len) };
                    assert_eq!(res, 0, "unexpected fault for sa={sa} da={da} len={len}");
                    assert_eq!(
                        &dst_buf[da..da + len],
                        &src_buf[sa..sa + len],
                        "data mismatch for sa={sa} da={da} len={len}"
                    );
                    assert!(
                        dst_buf[..da].iter().all(|&b| b == 0xA5),
                        "prefix overwrite for sa={sa} da={da} len={len}"
                    );
                    assert!(
                        dst_buf[da + len..].iter().all(|&b| b == 0xA5),
                        "suffix overwrite for sa={sa} da={da} len={len}"
                    );
                }
            }
        }
    }

    #[test]
    fn safecopy_alignment_and_length_sweep() {
        verify_routine_sweep(larp_read_in_place);
        if std::arch::is_x86_feature_detected!("avx2") {
            verify_routine_sweep(larp_read_in_place_avx2);
        }
    }

    #[test]
    fn safecopy_veh_catches_noaccess_page_boundary_faults() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualProtect,
        };

        install();
        let page = 4096usize;
        let mem = unsafe { VirtualAlloc(std::ptr::null(), page * 2, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!mem.is_null(), "VirtualAlloc failed");

        unsafe {
            std::ptr::write_bytes(mem.cast::<u8>(), 0x5A, page);
        }
        let mut old_prot = 0u32;
        let prot_ok = unsafe { VirtualProtect(mem.cast::<u8>().add(page).cast(), page, PAGE_NOACCESS, &mut old_prot) };
        assert_ne!(prot_ok, 0, "VirtualProtect PAGE_NOACCESS failed");

        let mut dst = [0u8; 512];
        // 1) Scalar < 16B tail crossing into PAGE_NOACCESS.
        let src_small = unsafe { mem.cast::<u8>().add(page - 5) };
        assert!(!copy_known(src_small, dst.as_mut_ptr(), 15));
        assert_eq!(unsafe { larp_read_in_place(dst.as_mut_ptr(), src_small, 15) }, 1);

        // 2) Align / loop >= 128B crossing into PAGE_NOACCESS.
        let src_large = unsafe { mem.cast::<u8>().add(page - 17) };
        assert!(!copy_known(src_large, dst.as_mut_ptr(), 256));
        assert_eq!(unsafe { larp_read_in_place(dst.as_mut_ptr(), src_large, 256) }, 1);
        if std::arch::is_x86_feature_detected!("avx2") {
            assert_eq!(unsafe { larp_read_in_place_avx2(dst.as_mut_ptr(), src_large, 256) }, 1);
        }

        // 3) Valid read strictly within page 0 succeeds.
        let src_ok = unsafe { mem.cast::<u8>().add(page - 64) };
        dst[..64].fill(0);
        assert!(copy_known(src_ok, dst.as_mut_ptr(), 64));
        assert!(dst[..64].iter().all(|&b| b == 0x5A));

        let freed = unsafe { VirtualFree(mem, 0, MEM_RELEASE) };
        assert_ne!(freed, 0, "VirtualFree failed");
    }
}
