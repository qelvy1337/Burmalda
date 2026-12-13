//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono convolutions of 1024-frame blocks are computed on the CPU ([`conv`]):
//! the only streams the title activates (one wet-only convolution on each
//! channel of its two reverb submixes; four 256-frame mixer blocks make one
//! command, gains 1 and 1, input and output apart). The impulse response is
//! the title's wave asset as stored, in the coprocessor's own layout:
//! 2048-float partitions of interleaved complex bins (a last partition
//! starting with the word 0xFFFFACE1 is a marker, not response), convolved
//! with a ring of the input blocks' spectra. The title's code computes no
//! transform, so the layout is read off the assets, not off the code.
// shortcut: stereo and 512-frame convolutions, and the other block
// transforms, are not computed (the title activates none); their outputs
// are zeros. A command is computed where it is submitted, on the title's
// mixer thread.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

pub struct Dsp {
    max_streams: u32,
    active: Mutex<u32>,
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: u32,
    completed: u32,
    reserved: u32,
    result: HRESULT,
}

pub struct Stream {
    dsp: *mut Dsp,
    frames: u32,
    channels: u32,
    status: Box<UnsafeCell<Status>>,
    id: u32,
    asynchronous: bool,
    in_flight: AtomicU32,
    /// A mono convolution of 1024-frame blocks, computed here ([`conv`]);
    /// `None` for every other stream, whose output is silence.
    conv: Mutex<Option<conv::Convolver>>,
    spare: Mutex<Vec<Vec<f32>>>,
}

const MAX_IN_FLIGHT: u32 = 2;
const SPARE_KEPT: usize = 1;
static LATE: AtomicU64 = AtomicU64::new(0);
static FULL: AtomicU64 = AtomicU64::new(0);

fn wait_for_room(s: &Stream) {
    let mut spins = 0u32;
    while s.in_flight.load(Ordering::Acquire) >= MAX_IN_FLIGHT {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            std::thread::yield_now();
        }
    }
    if spins > 0 && FULL.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            "audio DSP: a block waited for room, {MAX_IN_FLIGHT} of its stream's blocks still in flight (said once)"
        );
    }
}

fn asynchronous() -> bool {
    super::apu::asynchronous()
}

fn threads() -> usize {
    super::apu::threads_for(std::thread::available_parallelism().map_or(2, |n| n.get()), 8, 2)
}

pub(crate) fn wait_until_none(count: &AtomicU32, what: &str) {
    let since = std::time::Instant::now();
    let mut said = false;
    while count.load(Ordering::Acquire) != 0 {
        if !said && since.elapsed() > std::time::Duration::from_secs(5) {
            said = true;
            tracing::error!(what, left = count.load(Ordering::Relaxed), "audio: still waiting after 5 s for worker threads to drain");
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

struct Job {
    stream: *const Stream,
    input: Option<Vec<f32>>,
    title_input: *const f32,
    gains: [f32; 2],
    output: *mut f32,
    ticket: u32,
}

// SAFETY: stream outlives its blocks (deactivation drains `in_flight`), and
// `output` is the title's buffer for this block.
unsafe impl Send for Job {}

struct DspQueueState {
    jobs: VecDeque<Job>,
    sleeping: bool,
}

struct DspWorkerQueue {
    state: Mutex<DspQueueState>,
    cv: Condvar,
}

impl DspWorkerQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(DspQueueState {
                jobs: VecDeque::with_capacity(8),
                sleeping: false,
            }),
            cv: Condvar::new(),
        }
    }

    #[inline]
    fn enqueue(&self, job: Job) {
        let wake = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.jobs.push_back(job);
            let wake = st.sleeping;
            if wake {
                st.sleeping = false;
            }
            wake
        };
        if wake {
            self.cv.notify_one();
        }
    }
}

#[cfg(target_arch = "x86_64")]
struct MxcsrFtzGuard(u32);

#[cfg(target_arch = "x86_64")]
impl MxcsrFtzGuard {
    #[inline]
    fn new() -> Self {
        // SAFETY: reading and setting thread-local MXCSR is always valid on x86_64.
        unsafe {
            let old = std::arch::x86_64::_mm_getcsr();
            std::arch::x86_64::_mm_setcsr(old | 0x8040);
            Self(old)
        }
    }
}

#[cfg(target_arch = "x86_64")]
impl Drop for MxcsrFtzGuard {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: restoring prior thread-local MXCSR on exit or unwind.
        unsafe { std::arch::x86_64::_mm_setcsr(self.0) };
    }
}

#[cfg(not(target_arch = "x86_64"))]
struct MxcsrFtzGuard;

#[cfg(not(target_arch = "x86_64"))]
impl MxcsrFtzGuard {
    #[inline]
    fn new() -> Self {
        Self
    }
}

fn workers() -> &'static [Arc<DspWorkerQueue>] {
    static WORKERS: OnceLock<Vec<Arc<DspWorkerQueue>>> = OnceLock::new();
    WORKERS.get_or_init(|| {
        (0..threads())
            .map(|i| {
                let q = Arc::new(DspWorkerQueue::new());
                let worker_q = Arc::clone(&q);
                std::thread::Builder::new()
                    .name(format!("larp-dsp-{i}"))
                    .spawn(move || {
                        crate::modules::placement::pin_background_worker(i);
                        crate::modules::placement::console_float_mode();
                        use windows_sys::Win32::System::Threading::{
                            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
                        };
                        // Keep FFT convolution reverb at HIGHEST on all CPUs so
                        // heavy render/thin threads never preempt audio DSP.
                        // SAFETY: this thread's own pseudo handle.
                        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                        let mut batch = Vec::with_capacity(8);
                        loop {
                            batch.clear();
                            {
                                let mut st = worker_q.state.lock().unwrap_or_else(|e| e.into_inner());
                                while st.jobs.is_empty() {
                                    st.sleeping = true;
                                    st = worker_q.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                                }
                                st.sleeping = false;
                                while let Some(job) = st.jobs.pop_front() {
                                    batch.push(job);
                                    if batch.len() >= 8 {
                                        break;
                                    }
                                }
                            }
                            for job in batch.drain(..) {
                                run(job);
                            }
                        }
                    })
                    .expect("audio DSP thread");
                q
            })
            .collect()
    })
}

/// CPU convolution of mono 1024-frame blocks with a partitioned
/// frequency-domain impulse response.
pub mod conv {
    use std::sync::OnceLock;

    /// Frames in one block.
    pub const BLOCK: usize = 1024;
    /// The title's impulse response partition length (bins 0..1024 interleaved
    /// re/im) and nominal transform size.
    const N: usize = 2 * BLOCK;
    /// Half-size complex FFT used for packed real-to-complex / complex-to-real
    /// convolution (`M = 1024`, halving butterfly stages and memory footprint).
    const M: usize = BLOCK;
    const HALF_M: usize = M / 2;
    /// The first word of a trailing partition that is not response.
    const MARKER: u32 = 0xFFFF_ACE1;

    const FFT_LOG2: u32 = M.trailing_zeros();
    const IFFT_SCALE: f32 = 2.0 / N as f32;

    struct FftPlan {
        bit_rev: [u16; M],
        fwd_re: Vec<f32>,
        fwd_im: Vec<f32>,
        inv_re: Vec<f32>,
        inv_im: Vec<f32>,
        r_cos: [f32; HALF_M],
        r_sin: [f32; HALF_M],
    }

    static FFT_PLAN: OnceLock<FftPlan> = OnceLock::new();

    fn fft_plan() -> &'static FftPlan {
        FFT_PLAN.get_or_init(|| {
            let mut bit_rev = [0; M];
            let shift = u16::BITS - FFT_LOG2;
            for i in 0..M {
                bit_rev[i] = (i as u16).reverse_bits() >> shift;
            }
            let mut fwd_re = Vec::with_capacity(M - 1);
            let mut fwd_im = Vec::with_capacity(M - 1);
            let mut inv_re = Vec::with_capacity(M - 1);
            let mut inv_im = Vec::with_capacity(M - 1);
            for stage in 0..FFT_LOG2 {
                let half = 1usize << stage;
                let len = (half << 1) as f64;
                for k in 0..half {
                    let angle = 2.0 * std::f64::consts::PI * (k as f64) / len;
                    let (sin, cos) = angle.sin_cos();
                    let (c, s) = (cos as f32, sin as f32);
                    fwd_re.push(c);
                    fwd_im.push(-s);
                    inv_re.push(c);
                    inv_im.push(s);
                }
            }
            let mut r_cos = [0.0f32; HALF_M];
            let mut r_sin = [0.0f32; HALF_M];
            for k in 0..HALF_M {
                let angle = std::f64::consts::PI * (k as f64) / (M as f64);
                let (sin, cos) = angle.sin_cos();
                r_cos[k] = cos as f32;
                r_sin[k] = sin as f32;
            }
            FftPlan {
                bit_rev,
                fwd_re,
                fwd_im,
                inv_re,
                inv_im,
                r_cos,
                r_sin,
            }
        })
    }

    #[cfg(all(target_arch = "x86_64", test))]
    std::thread_local! {
        static FORCE_SCALAR_DSP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    fn use_avx2_fma() -> bool {
        #[cfg(test)]
        if FORCE_SCALAR_DSP.with(std::cell::Cell::get) {
            return false;
        }
        std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
    }

    #[inline(always)]
    fn fft_butterfly_block(
        are: &mut [f32],
        aim: &mut [f32],
        bre: &mut [f32],
        bim: &mut [f32],
        wr: &[f32],
        wi: &[f32],
    ) {
        let len = are
            .len()
            .min(aim.len())
            .min(bre.len())
            .min(bim.len())
            .min(wr.len())
            .min(wi.len());
        #[cfg(target_arch = "x86_64")]
        if len >= 8 && use_avx2_fma() {
            // SAFETY: runtime AVX2+FMA feature check succeeded and all slices cover `len`.
            unsafe {
                fft_butterfly_block_avx2_fma(
                    &mut are[..len],
                    &mut aim[..len],
                    &mut bre[..len],
                    &mut bim[..len],
                    &wr[..len],
                    &wi[..len],
                );
            }
            return;
        }
        fft_butterfly_block_scalar(
            &mut are[..len],
            &mut aim[..len],
            &mut bre[..len],
            &mut bim[..len],
            &wr[..len],
            &wi[..len],
        );
    }

    #[inline(always)]
    fn fft_butterfly_block_scalar(
        are: &mut [f32],
        aim: &mut [f32],
        bre: &mut [f32],
        bim: &mut [f32],
        wr: &[f32],
        wi: &[f32],
    ) {
        for k in 0..are.len() {
            let (ar, ai) = (are[k], aim[k]);
            let (br, bi) = (bre[k], bim[k]);
            let (cr, ci) = (wr[k], wi[k]);
            let tr = br * cr - bi * ci;
            let ti = br * ci + bi * cr;
            are[k] = ar + tr;
            aim[k] = ai + ti;
            bre[k] = ar - tr;
            bim[k] = ai - ti;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn fft_butterfly_block_avx2_fma(
        are: &mut [f32],
        aim: &mut [f32],
        bre: &mut [f32],
        bim: &mut [f32],
        wr: &[f32],
        wi: &[f32],
    ) {
        use std::arch::x86_64::{
            _mm256_add_ps, _mm256_fmadd_ps, _mm256_fmsub_ps, _mm256_loadu_ps, _mm256_mul_ps,
            _mm256_storeu_ps, _mm256_sub_ps,
        };
        let len = are.len();
        let mut k = 0usize;
        while k + 8 <= len {
            // SAFETY: `k + 8 <= len` for all six slices.
            unsafe {
                let ar = _mm256_loadu_ps(are.as_ptr().add(k));
                let ai = _mm256_loadu_ps(aim.as_ptr().add(k));
                let br = _mm256_loadu_ps(bre.as_ptr().add(k));
                let bi = _mm256_loadu_ps(bim.as_ptr().add(k));
                let cr = _mm256_loadu_ps(wr.as_ptr().add(k));
                let ci = _mm256_loadu_ps(wi.as_ptr().add(k));

                let tr = _mm256_fmsub_ps(br, cr, _mm256_mul_ps(bi, ci));
                let ti = _mm256_fmadd_ps(br, ci, _mm256_mul_ps(bi, cr));

                _mm256_storeu_ps(are.as_mut_ptr().add(k), _mm256_add_ps(ar, tr));
                _mm256_storeu_ps(aim.as_mut_ptr().add(k), _mm256_add_ps(ai, ti));
                _mm256_storeu_ps(bre.as_mut_ptr().add(k), _mm256_sub_ps(ar, tr));
                _mm256_storeu_ps(bim.as_mut_ptr().add(k), _mm256_sub_ps(ai, ti));
            }
            k += 8;
        }
        if k < len {
            fft_butterfly_block_scalar(
                &mut are[k..],
                &mut aim[k..],
                &mut bre[k..],
                &mut bim[k..],
                &wr[k..],
                &wi[k..],
            );
        }
    }

    #[inline]
    fn convolve_mul(
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        xr: &[f32],
        xi: &[f32],
        ir_p: &[f32],
        ii_p: &[f32],
    ) {
        let len = acc_re
            .len()
            .min(acc_im.len())
            .min(xr.len())
            .min(xi.len())
            .min(ir_p.len())
            .min(ii_p.len());
        #[cfg(target_arch = "x86_64")]
        if len >= 8 && use_avx2_fma() {
            // SAFETY: runtime AVX2+FMA feature check succeeded and all slices cover `len`.
            unsafe {
                convolve_mul_avx2_fma(
                    &mut acc_re[..len],
                    &mut acc_im[..len],
                    &xr[..len],
                    &xi[..len],
                    &ir_p[..len],
                    &ii_p[..len],
                );
            }
            return;
        }
        convolve_mul_scalar(
            &mut acc_re[..len],
            &mut acc_im[..len],
            &xr[..len],
            &xi[..len],
            &ir_p[..len],
            &ii_p[..len],
        );
    }

    fn convolve_mul_scalar(
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        xr: &[f32],
        xi: &[f32],
        ir_p: &[f32],
        ii_p: &[f32],
    ) {
        for b in 0..acc_re.len() {
            let (xr_v, xi_v, ir_v, ii_v) = (xr[b], xi[b], ir_p[b], ii_p[b]);
            acc_re[b] = xr_v * ir_v - xi_v * ii_v;
            acc_im[b] = xr_v * ii_v + xi_v * ir_v;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn convolve_mul_avx2_fma(
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        xr: &[f32],
        xi: &[f32],
        ir_p: &[f32],
        ii_p: &[f32],
    ) {
        use std::arch::x86_64::{
            _mm256_fmadd_ps, _mm256_fmsub_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_storeu_ps,
        };
        let len = acc_re.len();
        let mut b = 0usize;
        while b + 8 <= len {
            // SAFETY: `b + 8 <= len` for all six slices.
            unsafe {
                let x_re = _mm256_loadu_ps(xr.as_ptr().add(b));
                let x_im = _mm256_loadu_ps(xi.as_ptr().add(b));
                let h_re = _mm256_loadu_ps(ir_p.as_ptr().add(b));
                let h_im = _mm256_loadu_ps(ii_p.as_ptr().add(b));

                let next_re = _mm256_fmsub_ps(x_re, h_re, _mm256_mul_ps(x_im, h_im));
                let next_im = _mm256_fmadd_ps(x_re, h_im, _mm256_mul_ps(x_im, h_re));

                _mm256_storeu_ps(acc_re.as_mut_ptr().add(b), next_re);
                _mm256_storeu_ps(acc_im.as_mut_ptr().add(b), next_im);
            }
            b += 8;
        }
        if b < len {
            convolve_mul_scalar(
                &mut acc_re[b..],
                &mut acc_im[b..],
                &xr[b..],
                &xi[b..],
                &ir_p[b..],
                &ii_p[b..],
            );
        }
    }

    #[inline]
    fn convolve_accumulate(
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        xr: &[f32],
        xi: &[f32],
        ir_p: &[f32],
        ii_p: &[f32],
    ) {
        let len = acc_re
            .len()
            .min(acc_im.len())
            .min(xr.len())
            .min(xi.len())
            .min(ir_p.len())
            .min(ii_p.len());
        #[cfg(target_arch = "x86_64")]
        if len >= 8 && use_avx2_fma() {
            // SAFETY: runtime AVX2+FMA feature check succeeded and all slices cover `len`.
            unsafe {
                convolve_accumulate_avx2_fma(
                    &mut acc_re[..len],
                    &mut acc_im[..len],
                    &xr[..len],
                    &xi[..len],
                    &ir_p[..len],
                    &ii_p[..len],
                );
            }
            return;
        }
        convolve_accumulate_scalar(
            &mut acc_re[..len],
            &mut acc_im[..len],
            &xr[..len],
            &xi[..len],
            &ir_p[..len],
            &ii_p[..len],
        );
    }

    fn convolve_accumulate_scalar(
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        xr: &[f32],
        xi: &[f32],
        ir_p: &[f32],
        ii_p: &[f32],
    ) {
        for b in 0..acc_re.len() {
            let (xr_v, xi_v, ir_v, ii_v) = (xr[b], xi[b], ir_p[b], ii_p[b]);
            acc_re[b] += xr_v * ir_v - xi_v * ii_v;
            acc_im[b] += xr_v * ii_v + xi_v * ir_v;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn convolve_accumulate_avx2_fma(
        acc_re: &mut [f32],
        acc_im: &mut [f32],
        xr: &[f32],
        xi: &[f32],
        ir_p: &[f32],
        ii_p: &[f32],
    ) {
        use std::arch::x86_64::{
            _mm256_fmadd_ps, _mm256_fnmadd_ps, _mm256_loadu_ps, _mm256_storeu_ps,
        };
        let len = acc_re.len();
        let mut b = 0usize;
        while b + 8 <= len {
            // SAFETY: `b + 8 <= len` for all six slices.
            unsafe {
                let x_re = _mm256_loadu_ps(xr.as_ptr().add(b));
                let x_im = _mm256_loadu_ps(xi.as_ptr().add(b));
                let h_re = _mm256_loadu_ps(ir_p.as_ptr().add(b));
                let h_im = _mm256_loadu_ps(ii_p.as_ptr().add(b));
                let ar = _mm256_loadu_ps(acc_re.as_ptr().add(b));
                let ai = _mm256_loadu_ps(acc_im.as_ptr().add(b));

                let next_re = _mm256_fmadd_ps(x_re, h_re, _mm256_fnmadd_ps(x_im, h_im, ar));
                let next_im = _mm256_fmadd_ps(x_re, h_im, _mm256_fmadd_ps(x_im, h_re, ai));

                _mm256_storeu_ps(acc_re.as_mut_ptr().add(b), next_re);
                _mm256_storeu_ps(acc_im.as_mut_ptr().add(b), next_im);
            }
            b += 8;
        }
        if b < len {
            convolve_accumulate_scalar(
                &mut acc_re[b..],
                &mut acc_im[b..],
                &xr[b..],
                &xi[b..],
                &ir_p[b..],
                &ii_p[b..],
            );
        }
    }

    /// In-place radix-2 DIT FFT over split real/imaginary arrays of length `M = 1024`.
    fn fft(re: &mut [f32; M], im: &mut [f32; M], inverse: bool) {
        let plan = fft_plan();
        for i in 0..M {
            let j = plan.bit_rev[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let (tw_re, tw_im) = if inverse {
            (plan.inv_re.as_slice(), plan.inv_im.as_slice())
        } else {
            (plan.fwd_re.as_slice(), plan.fwd_im.as_slice())
        };
        // Stage 0 (half = 1): twiddle is (1.0, 0.0).
        for (rc, ic) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
            let (ar, br) = (rc[0], rc[1]);
            let (ai, bi) = (ic[0], ic[1]);
            rc[0] = ar + br;
            rc[1] = ar - br;
            ic[0] = ai + bi;
            ic[1] = ai - bi;
        }
        // Stage 1 (half = 2): two butterflies per 4-element block.
        let (c0r, c0i, c1r, c1i) = (tw_re[1], tw_im[1], tw_re[2], tw_im[2]);
        for (rc, ic) in re.chunks_exact_mut(4).zip(im.chunks_exact_mut(4)) {
            let (t0r, t0i) = (rc[2] * c0r - ic[2] * c0i, rc[2] * c0i + ic[2] * c0r);
            let (t1r, t1i) = (rc[3] * c1r - ic[3] * c1i, rc[3] * c1i + ic[3] * c1r);
            let (a0r, a0i, a1r, a1i) = (rc[0], ic[0], rc[1], ic[1]);
            rc[0] = a0r + t0r;
            ic[0] = a0i + t0i;
            rc[2] = a0r - t0r;
            ic[2] = a0i - t0i;
            rc[1] = a1r + t1r;
            ic[1] = a1i + t1i;
            rc[3] = a1r - t1r;
            ic[3] = a1i - t1i;
        }
        for stage in 2..FFT_LOG2 {
            let half = 1usize << stage;
            let step = half << 1;
            let wr = &tw_re[(half - 1)..(half - 1 + half)];
            let wi = &tw_im[(half - 1)..(half - 1 + half)];
            for (rc, ic) in re.chunks_exact_mut(step).zip(im.chunks_exact_mut(step)) {
                let (are, bre) = rc.split_at_mut(half);
                let (aim, bim) = ic.split_at_mut(half);
                fft_butterfly_block(are, aim, bre, bim, wr, wi);
            }
        }
    }

    pub struct Convolver {
        ir_re: Vec<f32>,
        ir_im: Vec<f32>,
        num_partitions: usize,
        ring_re: Vec<f32>,
        ring_im: Vec<f32>,
        ring_head: usize,
        fft_re: Box<[f32; M]>,
        fft_im: Box<[f32; M]>,
    }

    impl Convolver {
        /// From the title's impulse response, excluding its trailing marker.
        pub fn new(ir_slice: &[f32]) -> Option<Self> {
            let mut num_partitions = ir_slice.len() / N;
            if num_partitions > 0 && ir_slice[(num_partitions - 1) * N].to_bits() == MARKER {
                num_partitions -= 1;
            }
            if num_partitions == 0 {
                return None;
            }
            let mut ir_re = Vec::with_capacity(num_partitions * BLOCK);
            let mut ir_im = Vec::with_capacity(num_partitions * BLOCK);
            for p in 0..num_partitions {
                let part = &ir_slice[p * N..(p + 1) * N];
                for b in 0..BLOCK {
                    ir_re.push(part[2 * b]);
                    ir_im.push(part[2 * b + 1]);
                }
            }
            Some(Self {
                ir_re,
                ir_im,
                num_partitions,
                ring_re: vec![0.0; num_partitions * BLOCK],
                ring_im: vec![0.0; num_partitions * BLOCK],
                ring_head: 0,
                fft_re: Box::new([0.0; M]),
                fft_im: Box::new([0.0; M]),
            })
        }

        pub fn process(&mut self, input: &[f32; BLOCK], gains: [f32; 2], output: &mut [f32]) {
            let plan = fft_plan();
            // Pack 1024 real input samples as 512 complex pairs followed by 512 zero pairs (`#5132`).
            for j in 0..HALF_M {
                let s0 = input[2 * j];
                let s1 = input[2 * j + 1];
                self.fft_re[j] = if s0.is_finite() { s0 } else { 0.0 };
                self.fft_im[j] = if s1.is_finite() { s1 } else { 0.0 };
            }
            self.fft_re[HALF_M..].fill(0.0);
            self.fft_im[HALF_M..].fill(0.0);

            fft(&mut self.fft_re, &mut self.fft_im, false);

            let head = self.ring_head;
            let head_offset = head * BLOCK;
            {
                let dst_re = &mut self.ring_re[head_offset..head_offset + BLOCK];
                let dst_im = &mut self.ring_im[head_offset..head_offset + BLOCK];
                let z_re = &*self.fft_re;
                let z_im = &*self.fft_im;
                dst_re[0] = z_re[0] + z_im[0];
                dst_im[0] = 0.0;
                for k in 1..HALF_M {
                    let mk = M - k;
                    let er = 0.5 * (z_re[k] + z_re[mk]);
                    let ei = 0.5 * (z_im[k] - z_im[mk]);
                    let or = 0.5 * (z_im[k] + z_im[mk]);
                    let oi = 0.5 * (z_re[mk] - z_re[k]);
                    let c = plan.r_cos[k];
                    let s = plan.r_sin[k];
                    let tr = c * or + s * oi;
                    let ti = c * oi - s * or;
                    dst_re[k] = er + tr;
                    dst_im[k] = ei + ti;
                    dst_re[mk] = er - tr;
                    dst_im[mk] = -ei + ti;
                }
                dst_re[HALF_M] = z_re[HALF_M];
                dst_im[HALF_M] = -z_im[HALF_M];
            }

            let split = head_offset + BLOCK;
            let (ring_re_first, ring_re_second) = self.ring_re.split_at(split);
            let (ring_im_first, ring_im_second) = self.ring_im.split_at(split);
            let (ir_re_first, ir_re_second) = self.ir_re.split_at(split);
            let (ir_im_first, ir_im_second) = self.ir_im.split_at(split);

            let acc_re = &mut self.fft_re[..BLOCK];
            let acc_im = &mut self.fft_im[..BLOCK];
            let mut first = true;
            for (rr, ri, ir, ii) in [
                (ring_re_first, ring_im_first, ir_re_first, ir_im_first),
                (ring_re_second, ring_im_second, ir_re_second, ir_im_second),
            ] {
                for (((xr, xi), ir_p), ii_p) in rr
                    .chunks_exact(BLOCK)
                    .rev()
                    .zip(ri.chunks_exact(BLOCK).rev())
                    .zip(ir.chunks_exact(BLOCK))
                    .zip(ii.chunks_exact(BLOCK))
                {
                    if first {
                        convolve_mul(acc_re, acc_im, xr, xi, ir_p, ii_p);
                        first = false;
                    } else {
                        convolve_accumulate(acc_re, acc_im, xr, xi, ir_p, ii_p);
                    }
                }
            }

            self.ring_head = if head + 1 == self.num_partitions {
                0
            } else {
                head + 1
            };

            // Pack Hermitian spectrum back into M-point complex bins for inverse real-FFT.
            {
                let y_re = &mut *self.fft_re;
                let y_im = &mut *self.fft_im;
                let y0 = y_re[0];
                y_re[0] = y0;
                y_im[0] = y0;
                for k in 1..HALF_M {
                    let mk = M - k;
                    let (y1r, y1i) = (y_re[k], y_im[k]);
                    let (y2r, y2i) = (y_re[mk], y_im[mk]);
                    let er = y1r + y2r;
                    let ei = y1i - y2i;
                    let dr = y1r - y2r;
                    let di = y1i + y2i;
                    let c = plan.r_cos[k];
                    let s = plan.r_sin[k];
                    let or = c * dr - s * di;
                    let oi = s * dr + c * di;
                    y_re[k] = er - oi;
                    y_im[k] = ei + or;
                    y_re[mk] = er + oi;
                    y_im[mk] = -ei + or;
                }
                y_re[HALF_M] = 2.0 * y_re[HALF_M];
                y_im[HALF_M] = -2.0 * y_im[HALF_M];
            }

            fft(&mut self.fft_re, &mut self.fft_im, true);

            let gain_start = gains[0];
            let gain_step = (gains[1] - gains[0]) / (BLOCK as f32);
            for j in 0..HALF_M {
                let i0 = 2 * j;
                let i1 = i0 + 1;
                let g0 = gain_start + gain_step * (i0 as f32);
                let g1 = gain_start + gain_step * (i1 as f32);
                output[i0] = self.fft_re[HALF_M + j] * IFFT_SCALE * g0;
                output[i1] = self.fft_im[HALF_M + j] * IFFT_SCALE * g1;
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn convolution_keeps_partition_order_as_ring_wraps() {
        let weights = [0.5, 0.25, -0.125];
        let mut ir = vec![0.0; N * (weights.len() + 1)];
        for (i, &weight) in weights.iter().enumerate() {
            ir[i * N] = weight;
        }
        ir[weights.len() * N] = f32::from_bits(MARKER);
        let mut convolver = Convolver::new(&ir).unwrap();
        let inputs = [1.0, 3.0, -2.0, 0.0, 5.0, -4.0, 0.5, 1.0];
        let mut output = [0.0; BLOCK];
        for (i, &value) in inputs.iter().enumerate() {
            convolver.process(&[value; BLOCK], [0.5, 1.0], &mut output);
            let expected: f32 = weights
                .iter()
                .zip(inputs[..=i].iter().rev())
                .map(|(w, x)| w * x)
                .sum();
            for (j, &sample) in output.iter().enumerate() {
                let gain = 0.5 + 0.5 * j as f32 / BLOCK as f32;
                assert!(
                    (sample - expected * gain).abs() < 1e-5,
                    "block {i}, sample {j}"
                );
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn non_finite_input_is_silence() {
        let mut ir = vec![0.0; N * 2];
        ir[0] = 1.0;
        ir[N] = 0.5;
        let mut dirty = Convolver::new(&ir).unwrap();
        let mut clean = Convolver::new(&ir).unwrap();

        let mut input = [0.0f32; BLOCK];
        input[0] = 1.0;
        input[100] = 0.25;
        let mut bad = input;
        bad[7] = f32::NAN;
        bad[8] = f32::INFINITY;
        bad[9] = f32::NEG_INFINITY;
        let zeros = [0.0f32; BLOCK];
        let (mut a, mut b) = ([0.0f32; BLOCK], [0.0f32; BLOCK]);

        for (block, (d, c)) in [(&bad, &input), (&zeros, &zeros), (&zeros, &zeros), (&zeros, &zeros)]
            .into_iter()
            .enumerate()
        {
            dirty.process(d, [1.0, 1.0], &mut a);
            clean.process(c, [1.0, 1.0], &mut b);
            assert!(a.iter().all(|s| s.is_finite()), "block {block}: not finite");
            assert_eq!(a, b, "block {block}");
        }
    }

    #[cfg(test)]
    #[test]
    fn avx2_fma_matches_scalar_fft_and_convolution() {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma") {
            let mut seed = 0x9e37_79b9_7f4a_7c15u64;
            let mut next_f32 = || {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (((seed >> 33) as i32) as f32) / (i32::MAX as f32) * 0.5
            };

            let mut ir = vec![0.0f32; N * 4];
            for v in &mut ir {
                *v = next_f32();
            }
            let mut conv_s = Convolver::new(&ir).unwrap();
            let mut conv_v = Convolver::new(&ir).unwrap();
            let mut out_s = [0.0f32; BLOCK];
            let mut out_v = [0.0f32; BLOCK];

            for round in 0..6 {
                let mut inp = [0.0f32; BLOCK];
                for x in &mut inp {
                    *x = next_f32();
                }
                let gains = [0.6 + round as f32 * 0.05, 0.9];
                FORCE_SCALAR_DSP.with(|f| f.set(true));
                conv_s.process(&inp, gains, &mut out_s);
                FORCE_SCALAR_DSP.with(|f| f.set(false));
                conv_v.process(&inp, gains, &mut out_v);
                for j in 0..BLOCK {
                    let diff = (out_s[j] - out_v[j]).abs();
                    assert!(diff < 1e-5, "round {round} sample {j}: diff={diff}");
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn real_fft_matches_reference_2048_complex_fft() {
        fn ref_dft_2048(re: &mut [f32; N], im: &mut [f32; N], inverse: bool) {
            let mut out_re = [0.0f64; N];
            let mut out_im = [0.0f64; N];
            let sign = if inverse { 1.0 } else { -1.0 };
            for k in 0..N {
                let mut sr = 0.0f64;
                let mut si = 0.0f64;
                for n in 0..N {
                    let ang = sign * 2.0 * std::f64::consts::PI * ((k * n) as f64) / (N as f64);
                    let (s, c) = ang.sin_cos();
                    let xr = re[n] as f64;
                    let xi = im[n] as f64;
                    sr += xr * c - xi * s;
                    si += xr * s + xi * c;
                }
                out_re[k] = sr;
                out_im[k] = si;
            }
            for k in 0..N {
                re[k] = out_re[k] as f32;
                im[k] = out_im[k] as f32;
            }
        }

        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_f32 = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (((seed >> 33) as i32) as f32) / (i32::MAX as f32) * 0.5
        };

        let parts = 4;
        let mut ir = vec![0.0f32; N * parts];
        for v in &mut ir {
            *v = next_f32();
        }
        let mut conv = Convolver::new(&ir).unwrap();

        let mut ref_ring_re = vec![0.0f32; parts * BLOCK];
        let mut ref_ring_im = vec![0.0f32; parts * BLOCK];
        let mut ref_head = 0usize;
        let mut out_fast = [0.0f32; BLOCK];

        for round in 0..6 {
            let mut inp = [0.0f32; BLOCK];
            for x in &mut inp {
                *x = next_f32();
            }
            let gains = [0.4 + round as f32 * 0.08, 0.95];
            conv.process(&inp, gains, &mut out_fast);

            let mut f_re = [0.0f32; N];
            let mut f_im = [0.0f32; N];
            f_re[..BLOCK].copy_from_slice(&inp);
            ref_dft_2048(&mut f_re, &mut f_im, false);
            let ho = ref_head * BLOCK;
            ref_ring_re[ho..ho + BLOCK].copy_from_slice(&f_re[..BLOCK]);
            ref_ring_im[ho..ho + BLOCK].copy_from_slice(&f_im[..BLOCK]);

            let mut acc_re = [0.0f32; BLOCK];
            let mut acc_im = [0.0f32; BLOCK];
            for p in 0..parts {
                let r_idx = (ref_head + parts - p) % parts;
                let ro = r_idx * BLOCK;
                for b in 0..BLOCK {
                    let xr = ref_ring_re[ro + b];
                    let xi = ref_ring_im[ro + b];
                    let hr = ir[p * N + 2 * b];
                    let hi = ir[p * N + 2 * b + 1];
                    acc_re[b] += xr * hr - xi * hi;
                    acc_im[b] += xr * hi + xi * hr;
                }
            }
            ref_head = (ref_head + 1) % parts;

            let mut y_re = [0.0f32; N];
            let mut y_im = [0.0f32; N];
            y_re[..BLOCK].copy_from_slice(&acc_re);
            y_im[..BLOCK].copy_from_slice(&acc_im);
            for b in 1..BLOCK {
                y_re[N - b] = y_re[b];
                y_im[N - b] = -y_im[b];
            }
            ref_dft_2048(&mut y_re, &mut y_im, true);

            let gain_step = (gains[1] - gains[0]) / (BLOCK as f32);
            for j in 0..BLOCK {
                let ref_val = y_re[BLOCK + j] * IFFT_SCALE * (gains[0] + gain_step * (j as f32));
                let diff = (out_fast[j] - ref_val).abs();
                assert!(diff < 1e-4, "round {round} sample {j}: diff={diff} (fast={}, ref={ref_val})", out_fast[j]);
            }
        }
    }
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::debug!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Mutex::new(0),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XDspConnectWithMaximumStreamLimit`; disconnected once.
    let active = *unsafe { &*dsp }.active.lock().unwrap_or_else(|e| e.into_inner());
    if active != 0 {
        tracing::warn!(active, "audio DSP: disconnected with streams still active; keeping connection alive for them");
        return S_OK;
    }
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description.
    let desc = unsafe { &*desc };
    if !valid(desc) {
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    {
        // SAFETY: a connection from `XDspConnectWithMaximumStreamLimit`.
        let dsp = unsafe { &*dsp };
        let mut active = dsp.active.lock().unwrap_or_else(|e| e.into_inner());
        if *active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        *active += 1;
    }
    let conv = if kind == CONVOLUTION && channels == 1 && frames == conv::BLOCK as u32 {
        let (ir, ir_floats) = (desc.ir, desc.ir_floats);
        // SAFETY: the title's impulse response, `ir_floats` floats, read
        // (copied) here at activation as the hardware takes it.
        let ir = (!ir.is_null() && ir_floats != 0)
            .then(|| unsafe { std::slice::from_raw_parts(ir, ir_floats as usize) });
        ir.and_then(conv::Convolver::new)
    } else {
        None
    };
    static IDS: AtomicU32 = AtomicU32::new(0);
    let async_mode = conv.is_some() && asynchronous();
    let new = Box::new(Stream {
        dsp,
        frames: desc.frames,
        channels: desc.channels,
        status: Box::new(UnsafeCell::new(Status {
            submitted: 0,
            completed: 0,
            reserved: 0,
            result: S_OK,
        })),
        id: IDS.fetch_add(1, Ordering::Relaxed),
        asynchronous: async_mode,
        in_flight: AtomicU32::new(0),
        conv: Mutex::new(conv),
        spare: Mutex::new(Vec::new()),
    });
    // SAFETY: checked non-null.
    unsafe {
        status.write(new.status.get().cast_const());
        stream.write(Box::into_raw(new));
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    // Wait for any in-flight worker block before freeing the stream.
    // SAFETY: made by `XDspActivate`, not yet deactivated.
    wait_until_none(unsafe { &(*stream).in_flight }, "audio DSP: deactivate");
    // SAFETY: made by `XDspActivate`; deactivated once.
    let stream = unsafe { Box::from_raw(stream) };
    // SAFETY: the connection outlives its streams.
    let dsp = unsafe { &*stream.dsp };
    *dsp.active.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    S_OK
}

/// Submits one block: mono 1024-frame convolution runs asynchronously on
/// high-priority DSP workers (`LARP_AUDIO_ASYNC`, default on) off the title's
/// mixer thread; other modes write silence and complete at once.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a stream from `XDspActivate`, the title's command.
    let (s, command) = unsafe { (&*stream, &*command) };
    let status = s.status.get();
    // SAFETY: only the submitting thread writes `submitted`.
    let next = unsafe { std::ptr::read_volatile(&raw const (*status).submitted) }.wrapping_add(1);
    if s.asynchronous {
        wait_for_room(s);
    }
    let input = (s.asynchronous && !command.output.is_null() && !command.input.is_null()).then(|| {
        // SAFETY: mono 1024-frame convolution input block.
        let raw = unsafe { std::slice::from_raw_parts(command.input, conv::BLOCK) };
        let mut block = s.spare.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_default();
        block.clear();
        block.extend_from_slice(raw);
        block
    });
    let job = Job {
        stream: s,
        input,
        title_input: command.input,
        gains: command.gains,
        output: command.output,
        ticket: next,
    };
    // SAFETY: the status block is read by title code on other threads.
    unsafe { std::ptr::write_volatile(&raw mut (*status).submitted, next) };
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    if s.asynchronous {
        let before = s.in_flight.fetch_add(1, Ordering::AcqRel);
        if before != 0 && LATE.fetch_add(1, Ordering::Relaxed) < 5 {
            tracing::debug!(ticket = next, "audio DSP: block submitted while previous block still running");
        }
        let workers = workers();
        workers[s.id as usize % workers.len()].enqueue(job);
    } else {
        run(job);
    }
    S_OK
}

fn run(job: Job) {
    let _ftz = MxcsrFtzGuard::new();
    let Job { stream, input, title_input, gains, output, ticket } = job;
    // SAFETY: stream outlives its blocks (deactivation drains `in_flight`).
    let s = unsafe { &*stream };
    let mut result = S_OK;
    if !output.is_null() {
        let mut conv = s.conv.lock().unwrap_or_else(|e| e.into_inner());
        let given = match input.as_deref() {
            Some(copied) => Some(copied),
            // SAFETY: synchronous path on title's thread; input block is live.
            None if !title_input.is_null() && conv.is_some() => {
                Some(unsafe { std::slice::from_raw_parts(title_input, conv::BLOCK) })
            }
            None => None,
        };
        match (conv.as_mut(), given) {
            (Some(c), Some(in_slice)) => {
                // SAFETY: `in_slice` has `conv::BLOCK` floats, `output` holds one block.
                let (in_arr, out_slice) = unsafe {
                    (
                        &*in_slice.as_ptr().cast::<[f32; conv::BLOCK]>(),
                        std::slice::from_raw_parts_mut(output, conv::BLOCK),
                    )
                };
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    c.process(in_arr, gains, out_slice);
                }));
                if ran.is_err() {
                    tracing::error!("audio DSP: convolution panicked; outputting silence and disabling stream reverb");
                    out_slice.fill(0.0);
                    *conv = None;
                    result = E_FAIL;
                }
            }
            _ => {
                let samples = (s.frames * s.channels) as usize;
                // SAFETY: title's output buffer holds one block of the stream.
                unsafe { std::ptr::write_bytes(output, 0, samples) };
            }
        }
    }
    if let Some(block) = input {
        let mut spare = s.spare.lock().unwrap_or_else(|e| e.into_inner());
        if spare.len() < SPARE_KEPT {
            spare.push(block);
        }
    }
    let status = s.status.get();
    // SAFETY: release fence ensures output samples are visible before `completed`.
    unsafe {
        std::ptr::write_volatile(&raw mut (*status).result, result);
        fence(Ordering::Release);
        std::ptr::write_volatile(&raw mut (*status).completed, ticket);
    }
    if s.asynchronous {
        s.in_flight.fetch_sub(1, Ordering::Release);
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}
