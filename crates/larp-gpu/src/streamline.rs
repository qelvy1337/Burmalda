//! NVIDIA Streamline (`sl.interposer.dll` and its plugins): DLSS frame
//! generation, generated, presented and paced by Streamline itself, with
//! Reflex through Streamline as DLSS-G requires. It is how the layer does
//! DLSS frame generation ([`crate::dlssfg`]); pacing generated frames is
//! what Streamline is for, and the layer has no pacing of its own for them.
//!
//! Set up at the start of every run whose folder has the files, on a card
//! and driver that support DLSS frame generation: Streamline has to be
//! there before the swap chain is made, which is then made through
//! Streamline's factory and is Streamline's proxy (Present, GetBuffer,
//! ResizeBuffers and GetCurrentBackBufferIndex go through it), with frame
//! generation on or off. The integration is Streamline's "manual hooking":
//! the device and queues stay the system's; only the factory, and through
//! it the swap chain, are Streamline's. Where it is not set up (no files,
//! another card, an old driver) the swap chain is the system's, Reflex is
//! the driver's own ([`crate::reflex`]) and DLSS frame generation is not
//! offered.
//!
//! The files are looked for in `LARP_STREAMLINE_DIR`, else in the folder
//! `streamline` beside the program: `sl.interposer.dll` (its signature is
//! checked before it is loaded; it checks its plugins' itself), `sl.common`,
//! `sl.dlss_g`, `sl.reflex`, `sl.pcl` and the model `nvngx_dlssg.dll`.
//! Streamline sets NVIDIA's NGX up in the process with its plugin folders as
//! NGX's model folders, and the layer's own NGX set-up for DLSS upscaling
//! ([`crate::dlss`]) then finds its model only there: with Streamline up and
//! `nvngx_dlss.dll` in `LARP_DLSS_PATH` alone, NGX answers "feature not
//! found" (0xBAD00004). So `LARP_DLSS_PATH` is Streamline's second plugin
//! folder, after its own.
//!
//! Per frame of the title, at its present (`crate::dlssfg`): its camera as
//! Streamline's constants, its depth and motion vectors (the layer's copies
//! of them) and, where the title lays its interface over its picture as
//! planes of their own, its picture without them as the HUD-less colour,
//! tagged on a list of ours that runs before the present; then the present,
//! which Streamline turns into the title's frame and the generated ones,
//! each shown at its time. The frame's number is the one Reflex's markers
//! carry ([`crate::reflex`]), so the constants and the present match.

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

/// Streamline 2.14.16, the SDK these structures are from.
const SDK_VERSION: u64 = (2 << 48) | (14 << 32) | (16 << 16) | 0xfedc;

const FEATURE_REFLEX: u32 = 3;
const FEATURE_PCL: u32 = 4;
const FEATURE_DLSS_G: u32 = 1000;

/// `PreferenceFlags`.
const DISABLE_CL_STATE_TRACKING: u64 = 1 << 0;
const USE_MANUAL_HOOKING: u64 = 1 << 2;
/// Needed for slSetTagForFrame (tags by frame token); without it every tag is refused.
const USE_FRAME_BASED_RESOURCE_TAGGING: u64 = 1 << 7;
/// `PreferenceFlags::eDisableDebugText`: keep Streamline's on-screen debug text off.
const DISABLE_DEBUG_TEXT: u64 = 1 << 8;

const RESULT_OK: i32 = 0;
/// `sl::Result::eWarnOutOfVRAM` in Streamline v2.14.16 (`sl_result.h`: 39; 24 is `eErrorExceptionHandler`).
const RESULT_WARN_OUT_OF_VRAM: i32 = 39;

/// Both `slDLSSGSetOptions` and `slDLSSGGetState` still succeed and populate
/// state when returning `eWarnOutOfVRAM` (39) on tight-VRAM cards (e.g. 8 GB
/// GPUs past ~7 GB used). Treating 39 as a failure caused the stuck-FG watchdog
/// to kill working DLSS Frame Generation every 90 presents.
#[inline]
const fn dlssg_result_ok(result: i32) -> bool {
    result == RESULT_OK || result == RESULT_WARN_OUT_OF_VRAM
}

const BUFFER_DEPTH: u32 = 0;
const BUFFER_MOTION_VECTORS: u32 = 1;
const BUFFER_HUDLESS: u32 = 2;
const BUFFER_UI_COLOR_AND_ALPHA: u32 = 23;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DlssgFormats {
    pub hudless: u32,
    pub ui: u32,
    pub ui_recomp: bool,
}

/// `ResourceLifecycle::eOnlyValidNow`: Streamline copies the resource on
/// the list it is tagged with.
const ONLY_VALID_NOW: u32 = 0;

/// `DLSSGFlags::eRetainResourcesWhenOff`.
const RETAIN_RESOURCES_WHEN_OFF: u32 = 1 << 3;

const INVALID_FLOAT: f32 = f32::MAX;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);

/// `sl::BaseStructure`.
#[repr(C)]
struct Base {
    next: *mut c_void,
    kind: Guid,
    version: usize,
}

impl Base {
    const fn new(kind: Guid, version: usize) -> Self {
        Base { next: std::ptr::null_mut(), kind, version }
    }
}

#[repr(C)]
struct Preferences {
    base: Base,
    show_console: bool,
    log_level: u32,
    paths_to_plugins: *const *const u16,
    num_paths_to_plugins: u32,
    path_to_logs_and_data: *const u16,
    allocate_callback: *const c_void,
    release_callback: *const c_void,
    log_message_callback: Option<unsafe extern "C" fn(u32, *const c_char)>,
    flags: u64,
    features_to_load: *const u32,
    num_features_to_load: u32,
    application_id: u32,
    engine: u32,
    engine_version: *const c_char,
    project_id: *const c_char,
    render_api: u32,
}

/// `sl::AdapterInfo`.
#[repr(C)]
struct AdapterInfo {
    base: Base,
    device_luid: *mut u8,
    device_luid_size_in_bytes: u32,
    vk_physical_device: *mut c_void,
}

#[repr(C)]
struct Viewport {
    base: Base,
    value: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Extent {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
struct Resource {
    base: Base,
    kind: u8,
    native: *mut c_void,
    memory: *mut c_void,
    view: *mut c_void,
    state: u32,
    width: u32,
    height: u32,
    native_format: u32,
    mip_levels: u32,
    array_layers: u32,
    gpu_virtual_address: u64,
    flags: u32,
    usage: u32,
    internal_flags: u16,
    reserved: u16,
}

#[repr(C)]
struct ResourceTag {
    base: Base,
    resource: *mut Resource,
    kind: u32,
    lifecycle: u32,
    extent: Extent,
}

/// `sl::Constants` (version 2). Matrices are row-major, without jitter.
#[repr(C)]
pub(crate) struct Constants {
    base: Base,
    pub view_to_clip: [[f32; 4]; 4],
    pub clip_to_view: [[f32; 4]; 4],
    pub clip_to_lens_clip: [[f32; 4]; 4],
    pub clip_to_prev_clip: [[f32; 4]; 4],
    pub prev_clip_to_clip: [[f32; 4]; 4],
    /// In render pixels.
    pub jitter: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub pinhole_offset: [f32; 2],
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub near: f32,
    pub far: f32,
    /// Vertical, radians.
    pub fov: f32,
    pub aspect: f32,
    motion_vectors_invalid_value: f32,
    pub depth_inverted: u8,
    pub camera_motion_included: u8,
    pub motion_vectors_3d: u8,
    pub reset: u8,
    pub orthographic: u8,
    pub motion_vectors_dilated: u8,
    pub motion_vectors_jittered: u8,
    pub min_relative_linear_depth_object_separation: f32,
}

impl Default for Constants {
    fn default() -> Self {
        let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        Constants {
            base: Base::new(Guid(0xdcd35ad7, 0x4e4a, 0x4bad, [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe]), 2),
            view_to_clip: identity,
            clip_to_view: identity,
            clip_to_lens_clip: identity,
            clip_to_prev_clip: identity,
            prev_clip_to_clip: identity,
            jitter: [0.0; 2],
            mvec_scale: [1.0; 2],
            pinhole_offset: [0.0; 2],
            position: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 0.0, 1.0],
            near: INVALID_FLOAT,
            far: INVALID_FLOAT,
            fov: INVALID_FLOAT,
            aspect: INVALID_FLOAT,
            motion_vectors_invalid_value: INVALID_FLOAT,
            depth_inverted: 0,
            camera_motion_included: 1,
            motion_vectors_3d: 0,
            reset: 0,
            orthographic: 0,
            motion_vectors_dilated: 0,
            motion_vectors_jittered: 0,
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

/// `sl::DLSSGOptions` (version 5).
#[repr(C)]
struct DlssgOptions {
    base: Base,
    mode: u32,
    num_frames_to_generate: u32,
    flags: u32,
    dynamic_res_width: u32,
    dynamic_res_height: u32,
    num_back_buffers: u32,
    mvec_depth_width: u32,
    mvec_depth_height: u32,
    color_width: u32,
    color_height: u32,
    color_buffer_format: u32,
    mvec_buffer_format: u32,
    depth_buffer_format: u32,
    hudless_buffer_format: u32,
    ui_buffer_format: u32,
    on_error_callback: *const c_void,
    reserved15: u8,
    queue_parallelism_mode: u32,
    enable_user_interface_recomposition: u8,
    dynamic_target_frame_rate: f32,
}

/// `sl::DLSSGState` (version 4).
#[repr(C)]
struct DlssgState {
    base: Base,
    estimated_vram_usage_in_bytes: u64,
    status: u32,
    min_width_or_height: u32,
    num_frames_actually_presented: u32,
    num_frames_to_generate_max: u32,
    reserved4: u8,
    is_vsync_support_available: u8,
    inputs_processing_completion_fence: *mut c_void,
    last_present_inputs_processing_completion_fence_value: u64,
    is_dynamic_mfg_supported: u8,
}

/// `sl::ReflexOptions`.
#[repr(C)]
struct ReflexOptions {
    base: Base,
    mode: u32,
    frame_limit_us: u32,
    use_markers_to_optimize: bool,
    virtual_key: u16,
    id_thread: u32,
}

const _: () = {
    assert!(size_of::<Base>() == 32);
    assert!(size_of::<Preferences>() == 144);
    assert!(size_of::<Viewport>() == 40);
    assert!(size_of::<AdapterInfo>() == 56);
    assert!(size_of::<Resource>() == 112);
    assert!(size_of::<ResourceTag>() == 64);
    assert!(size_of::<Constants>() == 456);
    assert!(size_of::<DlssgOptions>() == 120);
    assert!(size_of::<DlssgState>() == 88);
    assert!(size_of::<ReflexOptions>() == 48);
};

type Token = *const c_void;

struct Api {
    upgrade_interface: unsafe extern "C" fn(*mut *mut c_void) -> i32,
    new_frame_token: unsafe extern "C" fn(*mut Token, *const u32) -> i32,
    set_constants: unsafe extern "C" fn(*const Constants, Token, *const Viewport) -> i32,
    set_tag_for_frame: unsafe extern "C" fn(Token, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32,
    dlssg_set_options: unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32,
    dlssg_get_state: unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32,
    reflex_set_options: unsafe extern "C" fn(*const ReflexOptions) -> i32,
    reflex_sleep: unsafe extern "C" fn(Token) -> i32,
    pcl_set_marker: unsafe extern "C" fn(u32, Token) -> i32,
}

// SAFETY: function pointers into a library loaded for the whole run.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// Whether Streamline is set up: the swap chain is its proxy, Reflex goes
/// through it and DLSS frame generation is there.
pub fn active() -> bool {
    matches!(API.get(), Some(Ok(_)))
}

/// Swap-chain buffer count when Streamline owns the swap chain.
/// Defaults to 2 (proven to engage RTX 50 flip metering); `LARP_SL_BUFFERS`
/// overrides within `2..=8` for diagnostics.
pub(crate) fn buffers() -> u32 {
    static BUFFERS: OnceLock<u32> = OnceLock::new();
    *BUFFERS.get_or_init(|| {
        std::env::var("LARP_SL_BUFFERS")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|n| n.clamp(2, 8))
            .unwrap_or(2)
    })
}

fn api() -> Option<&'static Api> {
    API.get()?.as_ref().ok()
}

/// For the settings menu and the log: why Streamline is not set up, if it
/// is not.
pub fn status() -> Option<String> {
    match API.get() {
        Some(Err(why)) => Some(why.clone()),
        _ => None,
    }
}

/// Sets Streamline up for `device`: right after the host device is made,
/// before any swap chain.
pub(crate) fn init(device: &ID3D12Device) {
    load_mfg_unlocker();
    load_dlss_int8();
    let found = API.get_or_init(|| load(device));
    match found {
        Ok(_) => tracing::info!(
            "Streamline: on; DLSS frame generation and Reflex go through it, the swap chain is its proxy"
        ),
        Err(why) => tracing::info!(
            "Streamline: not set up ({why}); no DLSS frame generation, Reflex is the driver's own, the swap chain \
             the system's"
        ),
    }
}

/// Loads the DLL requested by the user for the life of the process. Title
/// startup calls this before creating the host device; `init` also calls it
/// before `slInit` for callers that create the host directly.
pub(crate) fn load_mfg_unlocker() {
    static LOAD: std::sync::Once = std::sync::Once::new();
    LOAD.call_once(|| {
        let Some(path) = std::env::var_os("LARP_MFG_UNLOCKER").filter(|p| !p.is_empty()) else { return };
        if dlss_int8_plan().is_some_and(|plan| plan.fg) {
            tracing::info!(
                "MFG Unlocker: not loaded; DLSS INT8 provides frame generation (the two crash together; LARP_DLSS_INT8_FG)"
            );
            return;
        }
        let path = match std::path::absolute(&path) {
            Ok(path) => path,
            Err(error) => {
                tracing::warn!(?path, %error, "MFG Unlocker: could not resolve LARP_MFG_UNLOCKER");
                return;
            }
        };
        let name = wide(path.as_os_str());
        // SAFETY: a terminated absolute DLL path explicitly provided by the user.
        let module = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            let error = std::io::Error::last_os_error();
            tracing::warn!(path = %path.display(), %error, "MFG Unlocker: could not load the DLL");
        } else {
            MFG_UNLOCKER_LOADED.store(true, Relaxed);
            tracing::info!(path = %path.display(), "MFG Unlocker: DLL loaded");
        }
    });
}

/// The MFG Unlocker's DLL is loaded ([`load_mfg_unlocker`]).
static MFG_UNLOCKER_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the MFG Unlocker is loaded: it changes the generated-frame count
/// inside DLSS-G, while Streamline still reports the card's own most (one on
/// RTX 20/30/40), so [`crate::dlssfg`] does not hold to that most. A count
/// Streamline refuses is still stepped down ([`stepped_down_max`]).
/// `LARP_MFG_STREAMLINE_MOST=1` holds to Streamline's most anyway (#198).
pub(crate) fn mfg_unlocker_loaded() -> bool {
    MFG_UNLOCKER_LOADED.load(Relaxed)
        && !matches!(std::env::var("LARP_MFG_STREAMLINE_MOST").as_deref().map(str::trim), Ok("1"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DlssInt8Mode {
    sr_mode: &'static str,
    rr_mode: &'static str,
    fg_default: bool,
}

struct DlssInt8Plan {
    dll: std::path::PathBuf,
    ini: std::path::PathBuf,
    mode: DlssInt8Mode,
    fg: bool,
}

fn dlss_int8_modes(value: &str) -> Result<Option<DlssInt8Mode>, ()> {
    let mode = match value.trim().to_ascii_lowercase().as_str() {
        "off" => return Ok(None),
        "fp16" | "fg-only" => DlssInt8Mode { sr_mode: "Off", rr_mode: "Off", fg_default: true },
        "auto-precision" | "auto-int8" => DlssInt8Mode { sr_mode: "Auto-INT8", rr_mode: "Mixed", fg_default: false },
        "auto-performance" | "auto-perf" => DlssInt8Mode { sr_mode: "Auto-PERF", rr_mode: "Performance", fg_default: false },
        "m-int8" | "preset-m-precision" => DlssInt8Mode { sr_mode: "M-INT8", rr_mode: "Mixed", fg_default: false },
        "m-perf" | "preset-m-performance" => DlssInt8Mode { sr_mode: "M-PERF", rr_mode: "Performance", fg_default: false },
        "l-int8" | "preset-l-precision" => DlssInt8Mode { sr_mode: "L-INT8", rr_mode: "Mixed", fg_default: false },
        "l-perf" | "preset-l-performance" => DlssInt8Mode { sr_mode: "L-PERF", rr_mode: "Performance", fg_default: false },
        _ => return Err(()),
    };
    Ok(Some(mode))
}

/// The INT8 package's own DLSS frame generation for RTX 20/30
/// (`[General] Enabled=1`), in place of the MFG Unlocker. The two both hook
/// NGX and cannot share a process. `LARP_DLSS_INT8_FG=1`/`0` overrides.
fn dlss_int8_fg(fg_default: bool) -> bool {
    match std::env::var("LARP_DLSS_INT8_FG").as_deref().map(str::trim) {
        Ok("1") => true,
        Ok("0") => false,
        _ => fg_default || std::env::var_os("LARP_MFG_UNLOCKER").is_some_and(|p| !p.is_empty()),
    }
}

/// Pure GPU classifier for the SM86 INT8 / RTX 20-30 FG bridge: allows only
/// NVIDIA Turing/Ampere GeForce RTX cards (`0x1E00..=0x1F7F` excl. `0x1F09/0x1F0A`,
/// `0x2200..=0x227F`, `0x2400..=0x25FF` excl. `0x25A6/0x25AA`) whose description
/// includes `RTX`, rejecting Ada/Blackwell, GTX/MX, Hopper, and non-NVIDIA GPUs.
fn classify_dlss_int8_gpu(vendor_id: u32, device_id: u32, desc: &str) -> bool {
    if vendor_id != 0x10DE {
        return false;
    }
    if !desc.to_ascii_lowercase().contains("rtx") {
        return false;
    }
    let turing = (0x1E00..=0x1F7F).contains(&device_id) && !matches!(device_id, 0x1F09 | 0x1F0A);
    let ampere = ((0x2200..=0x227F).contains(&device_id) || (0x2400..=0x25FF).contains(&device_id))
        && !matches!(device_id, 0x25A6 | 0x25AA);
    turing || ampere
}

fn probe_primary_dxgi_gpu() -> Option<(u32, u32, String)> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1,
        IDXGIFactory1, IDXGIFactory6,
    };

    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.ok()?;
    let decode = |desc: &DXGI_ADAPTER_DESC1| -> Option<(u32, u32, String)> {
        if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            return None;
        }
        let nul = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..nul]);
        Some((desc.VendorId, desc.DeviceId, name))
    };

    if let Ok(factory6) = factory.cast::<IDXGIFactory6>() {
        for i in 0.. {
            let Ok(adapter): Result<IDXGIAdapter1, _> =
                (unsafe { factory6.EnumAdapterByGpuPreference(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) })
            else {
                break;
            };
            if let Ok(desc) = unsafe { adapter.GetDesc1() }
                && let Some(found) = decode(&desc)
            {
                return Some(found);
            }
        }
    }

    let mut best: Option<(u64, (u32, u32, String))> = None;
    for i in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
            break;
        };
        if let Ok(desc) = unsafe { adapter.GetDesc1() }
            && let Some(found) = decode(&desc)
        {
            let vram = desc.DedicatedVideoMemory as u64;
            if best.as_ref().is_none_or(|(b, _)| vram > *b) {
                best = Some((vram, found));
            }
        }
    }
    best.map(|(_, found)| found)
}

fn dlss_int8_plan() -> Option<&'static DlssInt8Plan> {
    static PLAN: OnceLock<Option<DlssInt8Plan>> = OnceLock::new();
    PLAN.get_or_init(|| {
        let value = std::env::var_os("LARP_DLSS_INT8")?;
        let mode = match value.to_str().ok_or(()).and_then(dlss_int8_modes) {
            Ok(Some(mode)) => mode,
            Ok(None) => return None,
            Err(()) => {
                tracing::warn!(?value, "DLSS INT8: unrecognized LARP_DLSS_INT8 mode");
                return None;
            }
        };
        let force = matches!(std::env::var("LARP_DLSS_INT8_FORCE").as_deref().map(str::trim), Ok("1"));
        if !force
            && let Some((vendor_id, device_id, desc)) = probe_primary_dxgi_gpu()
            && !classify_dlss_int8_gpu(vendor_id, device_id, &desc)
        {
            tracing::info!(
                adapter = %desc,
                vendor = format_args!("{vendor_id:#06x}"),
                device = format_args!("{device_id:#06x}"),
                "DLSS INT8: skipped by DXGI gate (set LARP_DLSS_INT8_FORCE=1 to override)"
            );
            return None;
        }
        let dir = match std::env::var_os("LARP_DLSS_INT8_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => std::path::absolute(dir),
            None => std::env::current_exe().map(|exe| exe.with_file_name("dlss-int8")),
        };
        let dir = match dir {
            Ok(dir) => dir,
            Err(error) => {
                tracing::warn!(%error, "DLSS INT8: could not resolve the runtime directory");
                return None;
            }
        };
        let fg = dlss_int8_fg(mode.fg_default);
        let dll = dir.join("dlssg_sm86.dll");
        let backend = dir.join("dlssg_sm86").join("backend").join("sm86_backend.dll");
        let fg_kernels = dir.join("dlssg_sm86").join("kernels").join("fg_kernels.dll");
        let fg_runtime = dir.join("dlssg_sm86").join("runtime").join("nvngx_dlssg.dll");
        let mut required = vec![&dll, &backend];
        if fg {
            required.push(&fg_kernels);
            required.push(&fg_runtime);
        }
        if let Some(missing) = required.into_iter().find(|path| !path.is_file()) {
            tracing::warn!(
                missing = %missing.display(),
                directory = %dir.display(),
                "DLSS INT8: install the DLSS INT8 runtime package in this directory or point LARP_DLSS_INT8_DIR to it"
            );
            return None;
        }
        Some(DlssInt8Plan {
            dll,
            ini: dir.join("dlssg_sm86.ini"),
            mode,
            fg,
        })
    })
    .as_ref()
}

fn dlss_int8_ini_with_log_level(sr_mode: &str, rr_mode: &str, fg: bool, log_level: u8) -> String {
    if fg {
        format!(
            "; Generated by Burmalda from LARP_DLSS_INT8\n\
             [General]\nEnabled=1\n\n\
             [FrameGeneration]\nEngine=DLSS\nMaxGeneratedFrames=3\n\n\
             [DLSSG]\nOptimized=1\nPreset=A\n\n\
             [SuperResolution]\nMode={sr_mode}\n\n\
             [RayReconstruction]\nMode={rr_mode}\n\n\
             [Runtime]\nMode=Bundled\n\n\
             [Logging]\nLevel={log_level}\nDirectory=dlssg_sm86\\logs\n"
        )
    } else {
        format!(
            "; Generated by Burmalda from LARP_DLSS_INT8\n\
             [General]\nEnabled=0\n\n\
             [SuperResolution]\nMode={sr_mode}\n\n\
             [RayReconstruction]\nMode={rr_mode}\n\n\
             [Logging]\nLevel={log_level}\nDirectory=dlssg_sm86\\logs\n"
        )
    }
}

fn dlss_int8_ini(sr_mode: &str, rr_mode: &str, fg: bool) -> String {
    let log_level = if tracing::enabled!(tracing::Level::DEBUG) { 2 } else { 1 };
    dlss_int8_ini_with_log_level(sr_mode, rr_mode, fg, log_level)
}

/// The INT8 interposer must be loaded before Streamline or NGX initializes.
pub(crate) fn load_dlss_int8() {
    static LOAD: std::sync::Once = std::sync::Once::new();
    LOAD.call_once(|| {
        let Some(plan) = dlss_int8_plan() else { return };
        if let Err(error) = std::fs::write(&plan.ini, dlss_int8_ini(plan.mode.sr_mode, plan.mode.rr_mode, plan.fg)) {
            tracing::warn!(path = %plan.ini.display(), %error, "DLSS INT8: could not write the runtime configuration");
            return;
        }
        let name = wide(plan.dll.as_os_str());
        // SAFETY: a terminated, absolute path to the explicitly enabled runtime DLL.
        let module = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            let error = std::io::Error::last_os_error();
            tracing::warn!(path = %plan.dll.display(), %error, "DLSS INT8: could not load the DLL");
        } else {
            tracing::info!(
                path = %plan.dll.display(),
                sr_mode = plan.mode.sr_mode,
                rr_mode = plan.mode.rr_mode,
                frame_generation = plan.fg,
                "DLSS INT8: DLL loaded"
            );
        }
    });
}

/// The folder of Streamline's files.
fn folder() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("LARP_STREAMLINE_DIR").filter(|d| !d.is_empty()) {
        return Some(dir.into());
    }
    Some(std::env::current_exe().ok()?.parent()?.join("streamline"))
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: Streamline's terminated message, for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    match kind {
        2 => tracing::error!("Streamline: {text}"),
        1 => tracing::warn!("Streamline: {text}"),
        _ => tracing::debug!("Streamline: {text}"),
    }
}

fn load(device: &ID3D12Device) -> Result<Api, String> {
    if std::env::var("LARP_STREAMLINE").is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    }) {
        return Err("disabled by LARP_STREAMLINE=0".to_owned());
    }
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let dir = folder().ok_or("no folder for its files")?;
    let interposer = dir.join("sl.interposer.dll");
    if !interposer.is_file() {
        return Err(format!("no {}", interposer.display()));
    }
    verify_signature(&interposer)?;
    let path = wide(interposer.as_os_str());
    // SAFETY: a terminated full path to a signed library.
    let module = unsafe { LoadLibraryW(path.as_ptr()) };
    if module.is_null() {
        return Err(format!("{} would not load", interposer.display()));
    }
    let export = |name: &CStr| {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *mut c_void)
            .ok_or_else(|| format!("sl.interposer.dll has no {}", name.to_string_lossy()))
    };
    type Init = unsafe extern "C" fn(*const Preferences, u64) -> i32;
    type SetDevice = unsafe extern "C" fn(*mut c_void) -> i32;
    type FeatureFunction = unsafe extern "C" fn(u32, *const c_char, *mut *mut c_void) -> i32;
    type FeatureSupported = unsafe extern "C" fn(u32, *const AdapterInfo) -> i32;
    type Shutdown = unsafe extern "C" fn() -> i32;
    // SAFETY: each export is Streamline's function of that name, with its
    // signature from the SDK's `sl_core_api.h`.
    let (sl_init, shutdown, supported, set_device, feature_function, upgrade_interface, new_frame_token, set_constants, set_tag_for_frame) = unsafe {
        (
            std::mem::transmute::<*mut c_void, Init>(export(c"slInit")?),
            std::mem::transmute::<*mut c_void, Shutdown>(export(c"slShutdown")?),
            std::mem::transmute::<*mut c_void, FeatureSupported>(export(c"slIsFeatureSupported")?),
            std::mem::transmute::<*mut c_void, SetDevice>(export(c"slSetD3DDevice")?),
            std::mem::transmute::<*mut c_void, FeatureFunction>(export(c"slGetFeatureFunction")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut *mut c_void) -> i32>(export(c"slUpgradeInterface")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut Token, *const u32) -> i32>(export(c"slGetNewFrameToken")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Constants, Token, *const Viewport) -> i32>(export(
                c"slSetConstants",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Token, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32>(
                export(c"slSetTagForFrame")?,
            ),
        )
    };
    // Kept for the run: Streamline may read the preferences' strings later.
    // Its own folder first, then DLSS's (the module's comment).
    let dlss = std::env::var_os("LARP_DLSS_PATH").filter(|p| !p.is_empty());
    let paths: &'static [*const u16] = Box::leak(
        std::iter::once(dir.as_os_str())
            .chain(dlss.as_deref())
            .map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let features: &'static [u32; 3] = &[FEATURE_DLSS_G, FEATURE_REFLEX, FEATURE_PCL];
    let preferences = Preferences {
        base: Base::new(Guid(0x1ca10965, 0xbf8e, 0x432b, [0x8d, 0xa1, 0x67, 0x16, 0xd8, 0x79, 0xfb, 0x14]), 1),
        show_console: false,
        log_level: 1,
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: paths.len() as u32,
        path_to_logs_and_data: std::ptr::null(),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No over-the-air updates: only the signed files in the folder.
        flags: USE_MANUAL_HOOKING | DISABLE_CL_STATE_TRACKING | USE_FRAME_BASED_RESOURCE_TAGGING | DISABLE_DEBUG_TEXT,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: 0,
        engine_version: c"1.0".as_ptr(),
        project_id: c"6f1a7c9e-2b54-4d3f-9a1e-7c2d5b8e4f31".as_ptr(),
        render_api: 1,
    };
    // SAFETY: preferences of the SDK's layout, alive for the call (its
    // pointers for the run).
    let result = unsafe { sl_init(&preferences, SDK_VERSION) };
    if result != 0 {
        return Err(format!("slInit: result {result} (sl_result.h)"));
    }
    // From here Streamline is initialised: all of it is there, or it is
    // shut down again and the run goes on without it.
    let set_up = || -> Result<Api, String> {
        // Frame generation on this card, system and driver, before anything
        // is made for it: the card the host device is on.
        // SAFETY: the host device.
        let mut luid = unsafe { device.GetAdapterLuid() };
        let adapter = AdapterInfo {
            base: Base::new(Guid(0x0677315f, 0xa746, 0x4492, [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4]), 1),
            device_luid: std::ptr::from_mut(&mut luid).cast(),
            device_luid_size_in_bytes: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description of the SDK's layout, alive for the call.
        let result = unsafe { supported(FEATURE_DLSS_G, &adapter) };
        if result != 0 {
            return Err(format!(
                "DLSS frame generation is not supported here: slIsFeatureSupported result {result} (sl_result.h: 2 the \
                 driver is too old, 3 the system is, 4 hardware-accelerated GPU scheduling is off, 6 or 7 not on this \
                 card)"
            ));
        }
        // SAFETY: the host device, which lives as long as the process.
        let result = unsafe { set_device(device.as_raw()) };
        if result != 0 {
            return Err(format!("slSetD3DDevice: result {result}"));
        }
        let function = |feature: u32, name: &CStr| {
            let mut f = std::ptr::null_mut();
            // SAFETY: a feature number, a terminated name and the out pointer.
            let result = unsafe { feature_function(feature, name.as_ptr(), &mut f) };
            if result != 0 || f.is_null() {
                Err(format!("{}: result {result} (is its plugin in the folder?)", name.to_string_lossy()))
            } else {
                Ok(f)
            }
        };
        // SAFETY: each is the feature's function of that name, with its
        // signature from the SDK's `sl_dlss_g.h`, `sl_reflex.h` and `sl_pcl.h`.
        let api = unsafe {
            Api {
                upgrade_interface,
                new_frame_token,
                set_constants,
                set_tag_for_frame,
                dlssg_set_options: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32>(
                    function(FEATURE_DLSS_G, c"slDLSSGSetOptions")?,
                ),
                dlssg_get_state: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32,
                >(function(FEATURE_DLSS_G, c"slDLSSGGetState")?),
                reflex_set_options: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const ReflexOptions) -> i32>(function(
                    FEATURE_REFLEX,
                    c"slReflexSetOptions",
                )?),
                reflex_sleep: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Token) -> i32>(function(
                    FEATURE_REFLEX,
                    c"slReflexSleep",
                )?),
                pcl_set_marker: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, Token) -> i32>(function(
                    FEATURE_PCL,
                    c"slPCLSetMarker",
                )?),
            }
        };
        Ok(api)
    };
    let api = set_up();
    if api.is_err() {
        // SAFETY: Streamline's own shutdown, after its init; nothing of ours holds anything of it.
        unsafe { shutdown() };
    }
    api
}

/// Checks the Authenticode signature of `path` (`WinVerifyTrust`, no
/// prompt, no revocation lookup).
fn verify_signature(path: &std::path::Path) -> Result<(), String> {
    #[repr(C)]
    struct FileInfo {
        size: u32,
        path: *const u16,
        file: *mut c_void,
        subject: *const Guid,
    }
    #[repr(C)]
    struct TrustData {
        size: u32,
        policy_callback_data: *mut c_void,
        sip_client_data: *mut c_void,
        ui_choice: u32,
        revocation_checks: u32,
        union_choice: u32,
        file: *mut FileInfo,
        state_action: u32,
        state_data: *mut c_void,
        url_reference: *const u16,
        provider_flags: u32,
        ui_context: u32,
        signature_settings: *mut c_void,
    }
    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *const Guid, data: *mut TrustData) -> i32;
    }
    const GENERIC_VERIFY_V2: Guid = Guid(0x00aac56b, 0xcd44, 0x11d0, [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee]);
    let name = wide(path.as_os_str());
    let mut file = FileInfo { size: size_of::<FileInfo>() as u32, path: name.as_ptr(), file: std::ptr::null_mut(), subject: std::ptr::null() };
    let mut data = TrustData {
        size: size_of::<TrustData>() as u32,
        policy_callback_data: std::ptr::null_mut(),
        sip_client_data: std::ptr::null_mut(),
        ui_choice: 2,        // WTD_UI_NONE
        revocation_checks: 0, // WTD_REVOKE_NONE
        union_choice: 1,     // WTD_CHOICE_FILE
        file: &mut file,
        state_action: 1, // WTD_STATEACTION_VERIFY
        state_data: std::ptr::null_mut(),
        url_reference: std::ptr::null(),
        provider_flags: 0x10, // WTD_REVOCATION_CHECK_NONE
        ui_context: 0,
        signature_settings: std::ptr::null_mut(),
    };
    // SAFETY: structures of the layouts `wintrust.h` gives, alive for the
    // calls; the state is closed again.
    let status = unsafe {
        let status = WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        data.state_action = 2; // WTD_STATEACTION_CLOSE
        WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        status
    };
    if status != 0 {
        return Err(format!("{} is not validly signed (WinVerifyTrust {:#010x})", path.display(), status as u32));
    }
    Ok(())
}

/// `factory` as Streamline's proxy, through which the swap chain is made;
/// `None` without Streamline or if it refused.
pub(crate) fn upgrade_factory(factory: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    let api = api()?;
    // The proxy takes over this reference.
    let mut raw = factory.clone().into_raw();
    // SAFETY: a DXGI factory's pointer with a reference of its own.
    let result = unsafe { (api.upgrade_interface)(&mut raw) };
    // SAFETY: on success the proxy, else the factory, each with that reference.
    let upgraded = unsafe { IDXGIFactory2::from_raw(raw) };
    if result != 0 {
        tracing::error!(result, "Streamline: slUpgradeInterface refused the factory; the swap chain is the system's and DLSS frame generation shows no frames of its own");
        return None;
    }
    Some(upgraded)
}

fn token(api: &Api, frame: u64) -> Option<Token> {
    let index = (frame as u32).max(1);
    let mut token: Token = std::ptr::null();
    // SAFETY: the out pointer and the frame's number.
    let result = unsafe { (api.new_frame_token)(&mut token, &index) };
    (result == 0 && !token.is_null()).then_some(token)
}

fn viewport() -> Viewport {
    Viewport { base: Base::new(Guid(0x171b6435, 0x9b3c, 0x4fc8, [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4]), 1), value: 0 }
}

/// Results other than success, said once each per call.
fn said(call: &'static str, result: i32) {
    use std::sync::Mutex;
    static SAID: Mutex<Vec<(&str, i32)>> = Mutex::new(Vec::new());
    if result == 0 {
        return;
    }
    let mut seen = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(call, result)) {
        seen.push((call, result));
        tracing::warn!(result, "Streamline: {call} did not succeed (sl_result.h; said once per result)");
    }
}

/// Reflex's mode through Streamline: 0 off, 1 low latency, 2 with boost.
/// False if Streamline refused it.
pub(crate) fn reflex_mode(mode: u32) -> bool {
    let Some(api) = api() else { return false };
    let options = ReflexOptions {
        base: Base::new(Guid(0xf03af81a, 0x6d0b, 0x4902, [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34]), 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: true,
        virtual_key: 0,
        id_thread: 0,
    };
    // SAFETY: options of the SDK's layout, alive for the call.
    let result = unsafe { (api.reflex_set_options)(&options) };
    said("slReflexSetOptions", result);
    result == 0
}

/// Reflex's sleep before the simulation of frame `frame`.
pub(crate) fn reflex_sleep(frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    // SAFETY: a token Streamline gave.
    let result = unsafe { (api.reflex_sleep)(token) };
    said("slReflexSleep", result);
    result == 0
}

/// A latency marker (`PCLMarker`: 0 simulation start .. 5 present end) for
/// frame `frame`.
pub(crate) fn marker(kind: u32, frame: u64) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    // SAFETY: a marker of the enum and a token Streamline gave.
    let result = unsafe { (api.pcl_set_marker)(kind, token) };
    said("slPCLSetMarker", result);
    result == 0
}

/// The camera of frame `frame`.
pub(crate) fn set_constants(frame: u64, constants: &Constants) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    let viewport = viewport();
    // SAFETY: constants of the SDK's layout and a token Streamline gave.
    let result = unsafe { (api.set_constants)(constants, token, &viewport) };
    said("slSetConstants", result);
    result == 0
}

/// One of frame `frame`'s inputs: a texture of ours in legacy state
/// `state`, and the part of it the frame uses.
pub(crate) struct Tag<'a> {
    pub texture: &'a ID3D12Resource,
    pub state: u32,
    pub extent: Extent,
}

/// Tags frame `frame`'s depth, motion vectors and (if there is one) its
/// HUD-less picture on `list`, which runs before its present: Streamline
/// copies each there.
pub(crate) fn tag(
    frame: u64,
    list: &ID3D12GraphicsCommandList,
    depth: Tag,
    vectors: Tag,
    hudless: Option<Tag>,
    ui: Option<Tag>,
) -> bool {
    let Some(api) = api() else { return false };
    let Some(token) = token(api, frame) else { return false };
    let resource = |t: &Tag| {
        // SAFETY: a live texture of ours.
        let desc = unsafe { t.texture.GetDesc() };
        Resource {
            base: Base::new(Guid(0x3a9d70cf, 0x2418, 0x4b72, [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61]), 1),
            kind: 0,
            native: t.texture.as_raw(),
            memory: std::ptr::null_mut(),
            view: std::ptr::null_mut(),
            state: t.state,
            width: desc.Width as u32,
            height: desc.Height,
            native_format: desc.Format.0 as u32,
            mip_levels: u32::from(desc.MipLevels),
            array_layers: u32::from(desc.DepthOrArraySize),
            gpu_virtual_address: 0,
            flags: desc.Flags.0 as u32,
            usage: 0,
            internal_flags: 0,
            reserved: 0,
        }
    };
    let mut inputs = [
        Some((resource(&depth), BUFFER_DEPTH, depth.extent)),
        Some((resource(&vectors), BUFFER_MOTION_VECTORS, vectors.extent)),
        hudless.as_ref().map(|h| (resource(h), BUFFER_HUDLESS, h.extent)),
        ui.as_ref().map(|u| (resource(u), BUFFER_UI_COLOR_AND_ALPHA, u.extent)),
    ];
    let mut tags = std::array::from_fn::<ResourceTag, 4, _>(|_| ResourceTag {
        base: Base::new(Guid(0x4c6a5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]), 1),
        resource: std::ptr::null_mut(),
        kind: 0,
        lifecycle: ONLY_VALID_NOW,
        extent: Extent::default(),
    });
    let mut count = 0usize;
    for (r, kind, extent) in inputs.iter_mut().flatten() {
        tags[count] = ResourceTag {
            base: Base::new(Guid(0x4c6a5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]), 1),
            resource: r,
            kind: *kind,
            lifecycle: ONLY_VALID_NOW,
            extent: *extent,
        };
        count += 1;
    }
    let viewport = viewport();
    // SAFETY: tags of the SDK's layout over stack resources alive for the call;
    // an open list of ours.
    let result = unsafe { (api.set_tag_for_frame)(token, &viewport, tags.as_ptr(), count as u32, list.as_raw()) };
    said("slSetTagForFrame", result);
    result == 0
}

/// The DLSS-G options last given (`0`: none yet; bit-packed mode/count/retain/formats).
static GIVEN: AtomicU64 = AtomicU64::new(0);
/// If Streamline rejected a higher requested `num_frames_to_generate` (e.g.
/// 3x/4x on a card whose driver caps DLSS-G at 2x), remember the stepped-down
/// maximum so we don't churn `slDLSSGSetOptions` on every present.
static STEPPED_DOWN_MAX: AtomicU32 = AtomicU32::new(0);
/// Frames where `STEPPED_DOWN_MAX` latching is inhibited after reset/rearm (`C9`).
static STEPPED_DOWN_INHIBIT: AtomicU32 = AtomicU32::new(0);

/// Inhibits latching `STEPPED_DOWN_MAX` for `frames` frames after focus/reset recovery (`C9`).
pub(crate) fn inhibit_stepped_down(frames: u32) {
    STEPPED_DOWN_INHIBIT.fetch_max(frames, Relaxed);
}

/// Hard ceiling recorded if `slDLSSGSetOptions` explicitly refused a higher
/// requested frame count on this card/driver.
pub(crate) fn stepped_down_max() -> Option<u32> {
    let cap = STEPPED_DOWN_MAX.load(Relaxed);
    (cap > 0).then_some(cap)
}

fn dlssg_key(on: bool, count: u32, retain: bool, fmts: DlssgFormats) -> u64 {
    1u64
        | (u64::from(on) << 1)
        | (u64::from(retain) << 2)
        | (u64::from(fmts.ui_recomp) << 3)
        | (u64::from(count & 0xF) << 4)
        | (u64::from(fmts.hudless & 0xFFFF) << 8)
        | (u64::from(fmts.ui & 0xFFFF) << 24)
}

#[inline]
const fn effective_dlssg_count(count: u32) -> u32 {
    // Streamline rejects `numFramesToGenerate == 0` with `result = 25` even when `mode = eOff`.
    if count == 0 { 1 } else { count }
}

fn dlssg_impl(on: bool, count: u32, retain: bool, fmts: DlssgFormats) -> Option<u32> {
    let api = api()?;
    let inhibited = if on {
        STEPPED_DOWN_INHIBIT.try_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok()
    } else {
        false
    };
    let requested = effective_dlssg_count(count);
    let effective = if on {
        let cap = STEPPED_DOWN_MAX.load(Relaxed);
        if cap > 0 { requested.min(cap) } else { requested }
    } else {
        requested
    };
    let key = dlssg_key(on, effective, retain, fmts);
    if GIVEN.load(Relaxed) == key {
        return Some(effective);
    }
    let viewport = viewport();
    let mut try_count = effective;
    loop {
        let options = DlssgOptions {
            base: Base::new(Guid(0xfac5f1cb, 0x2dfd, 0x4f36, [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5]), 5),
            mode: u32::from(on),
            num_frames_to_generate: try_count,
            flags: if retain { RETAIN_RESOURCES_WHEN_OFF } else { 0 },
            dynamic_res_width: 0,
            dynamic_res_height: 0,
            num_back_buffers: 0,
            mvec_depth_width: 0,
            mvec_depth_height: 0,
            color_width: 0,
            color_height: 0,
            color_buffer_format: 0,
            mvec_buffer_format: 0,
            depth_buffer_format: 0,
            hudless_buffer_format: fmts.hudless,
            ui_buffer_format: fmts.ui,
            on_error_callback: std::ptr::null(),
            reserved15: 2,
            queue_parallelism_mode: 0,
            enable_user_interface_recomposition: u8::from(fmts.ui_recomp),
            dynamic_target_frame_rate: 0.0,
        };
        // SAFETY: options of the SDK's layout, alive for the call.
        let result = unsafe { (api.dlssg_set_options)(&viewport, &options) };
        if dlssg_result_ok(result) {
            if on && try_count < requested && !inhibited {
                STEPPED_DOWN_MAX.store(try_count, Relaxed);
                tracing::info!(
                    requested,
                    active = try_count,
                    "Streamline: stepped DLSS-G generated frame count down to what this card supports"
                );
            }
            GIVEN.store(dlssg_key(on, try_count, retain, fmts), Relaxed);
            tracing::debug!(on, count = try_count, retain, result, "Streamline: DLSS-G options given");
            return Some(try_count);
        }
        if on && try_count > 1 {
            try_count -= 1;
            continue;
        }
        said("slDLSSGSetOptions", result);
        return None;
    }
}

/// DLSS-G on (`count` frames generated to each of the title's) or off,
/// for the presents after this; given only where it changes. Its resources
/// are kept while it is off, so it comes back without a stall.
/// Returns `Some(active_count)` on success (possibly stepped down to what the
/// card supports), or `None` if Streamline refused even 1 generated frame.
pub(crate) fn dlssg(on: bool, count: u32, fmts: DlssgFormats) -> Option<u32> {
    dlssg_impl(on, count, true, fmts)
}

/// Turns DLSS-G off without `RETAIN_RESOURCES_WHEN_OFF` so Streamline
/// immediately releases its internal GPU allocations and swap-chain holds.
pub(crate) fn dlssg_release() {
    if dlssg_impl(false, 1, false, DlssgFormats::default()).is_none()
        && dlssg_impl(false, 1, true, DlssgFormats::default()).is_none()
    {
        tracing::warn!("Streamline: failed to turn DLSS-G off cleanly on release");
    }
    GIVEN.store(0, Relaxed);
}

/// Schedules a clean two-frame off -> on `slDLSSGSetOptions` cycle regardless
/// of `GIVEN`, recovering DLSS-G after window focus loss (Alt-Tab) or stuck
/// retries without calling `slDLSSGSetOptions` twice on the same frame (#227).
///
/// This frame calls `slDLSSGSetOptions(Off)` once and leaves `GIVEN` in the off
/// state; the next present's `dlssg(true, count, fmts)` call sees `GIVEN != on` and
/// re-enables DLSS-G cleanly on frame N+1.
pub(crate) fn dlssg_rearm(count: u32) -> Option<u32> {
    let requested = count.clamp(1, 3);
    let cap = STEPPED_DOWN_MAX.load(Relaxed);
    let effective = if cap > 0 { requested.min(cap) } else { requested };
    GIVEN.store(0, Relaxed);
    let _ = dlssg(false, 1, DlssgFormats::default());
    Some(effective)
}

/// Turns DLSS-G off cleanly before `IDXGISwapChain::ResizeBuffers` so
/// Streamline releases its swap-chain references before resize, and resets
/// `GIVEN` so the next present re-applies options.
pub(crate) fn resizing() {
    if !active() {
        return;
    }
    dlssg_release();
    GIVEN.store(0, Relaxed);
}

/// Whether Streamline reported DLSS-G VSync support (`is_vsync_support_available`):
/// 0 unknown (not queried yet), 1 unsupported, 2 supported.
static VSYNC_SUPPORTED: AtomicU32 = AtomicU32::new(0);

/// Whether Streamline's `slDLSSGGetState` reported `is_vsync_support_available`.
pub(crate) fn dlssg_vsync_supported() -> Option<bool> {
    match VSYNC_SUPPORTED.load(Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// DLSS-G's state: its status bits (`DLSSGStatus`, 0 fine), the frames it
/// presented to each of the title's since the last ask, and the most it
/// can generate to one.
pub(crate) fn dlssg_state() -> Option<(u32, u32, u32)> {
    let api = api()?;
    let mut state = DlssgState {
        base: Base::new(Guid(0xcc8ac8e1, 0xa179, 0x44f5, [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61]), 4),
        estimated_vram_usage_in_bytes: 0,
        status: 0,
        min_width_or_height: 0,
        num_frames_actually_presented: 0,
        num_frames_to_generate_max: 0,
        reserved4: 0,
        is_vsync_support_available: 0,
        inputs_processing_completion_fence: std::ptr::null_mut(),
        last_present_inputs_processing_completion_fence_value: 0,
        is_dynamic_mfg_supported: 0,
    };
    let viewport = viewport();
    // SAFETY: a state of the SDK's layout for it to write; no options.
    let result = unsafe { (api.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) };
    if dlssg_result_ok(result) {
        if result == RESULT_WARN_OUT_OF_VRAM {
            static WARNED_VRAM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED_VRAM.swap(true, Relaxed) {
                tracing::info!(
                    estimated_vram_mb = state.estimated_vram_usage_in_bytes >> 20,
                    status = format_args!("{:#x}", state.status),
                    presented = state.num_frames_actually_presented,
                    "Streamline: slDLSSGGetState returned eWarnOutOfVRAM (39); keeping DLSS-G active with reported state"
                );
            }
        }
        let vsync_ok = state.is_vsync_support_available != 0;
        let encoded = if vsync_ok { 2 } else { 1 };
        if VSYNC_SUPPORTED.swap(encoded, Relaxed) != encoded {
            tracing::info!(
                dlssg_vsync_supported = vsync_ok,
                vsync_requested = crate::host::vsync_requested(),
                "Streamline: DLSS-G VSync support reported"
            );
        }
        Some((state.status, state.num_frames_actually_presented, state.num_frames_to_generate_max))
    } else {
        said("slDLSSGGetState", result);
        None
    }
}

/// Queries Streamline's latest optical-flow inputs processing fence & value (`#6189`).
pub(crate) fn latest_inputs_fence() -> Option<(usize, u64)> {
    let api = api()?;
    let mut state = DlssgState {
        base: Base::new(Guid(0xcc8ac8e1, 0xa179, 0x44f5, [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61]), 4),
        estimated_vram_usage_in_bytes: 0,
        status: 0,
        min_width_or_height: 0,
        num_frames_actually_presented: 0,
        num_frames_to_generate_max: 0,
        reserved4: 0,
        is_vsync_support_available: 0,
        inputs_processing_completion_fence: std::ptr::null_mut(),
        last_present_inputs_processing_completion_fence_value: 0,
        is_dynamic_mfg_supported: 0,
    };
    let viewport = viewport();
    // SAFETY: SDK layout for `slDLSSGGetState`.
    let result = unsafe { (api.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) };
    if dlssg_result_ok(result)
        && !state.inputs_processing_completion_fence.is_null()
        && state.last_present_inputs_processing_completion_fence_value > 0
    {
        Some((
            state.inputs_processing_completion_fence as usize,
            state.last_present_inputs_processing_completion_fence_value,
        ))
    } else {
        None
    }
}

/// Waits up to `timeout` on Streamline's `inputs_processing_completion_fence` via borrowed COM (`C2`/`#6189`).
pub(crate) fn wait_inputs_fence(timeout: Duration) -> (usize, u64) {
    let Some((raw, val)) = latest_inputs_fence() else {
        return (0, 0);
    };
    let ptr = raw as *mut c_void;
    // SAFETY: `ptr` is non-null from live Streamline state; `from_raw_borrowed` never AddRefs/Releases.
    if let Some(fence) = unsafe { ID3D12Fence::from_raw_borrowed(&ptr) } {
        let until = Instant::now() + timeout;
        // SAFETY: borrowed live `ID3D12Fence`.
        while unsafe { fence.GetCompletedValue() } < val && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    (raw, val)
}

#[cfg(test)]
mod tests {
    use super::{
        DlssInt8Mode, classify_dlss_int8_gpu, dlss_int8_ini_with_log_level, dlss_int8_modes, dlssg_key,
    };

    #[test]
    fn dlss_int8_accepts_modes_and_aliases_case_insensitively() {
        for (names, expected) in [
            (["fp16", "fg-only"], DlssInt8Mode { sr_mode: "Off", rr_mode: "Off", fg_default: true }),
            (["auto-precision", "auto-int8"], DlssInt8Mode { sr_mode: "Auto-INT8", rr_mode: "Mixed", fg_default: false }),
            (["auto-performance", "auto-perf"], DlssInt8Mode { sr_mode: "Auto-PERF", rr_mode: "Performance", fg_default: false }),
            (["m-int8", "preset-m-precision"], DlssInt8Mode { sr_mode: "M-INT8", rr_mode: "Mixed", fg_default: false }),
            (["m-perf", "preset-m-performance"], DlssInt8Mode { sr_mode: "M-PERF", rr_mode: "Performance", fg_default: false }),
            (["l-int8", "preset-l-precision"], DlssInt8Mode { sr_mode: "L-INT8", rr_mode: "Mixed", fg_default: false }),
            (["l-perf", "preset-l-performance"], DlssInt8Mode { sr_mode: "L-PERF", rr_mode: "Performance", fg_default: false }),
        ] {
            for name in names {
                assert_eq!(dlss_int8_modes(&name.to_ascii_uppercase()), Ok(Some(expected)));
            }
        }
        assert_eq!(dlss_int8_modes(" Off "), Ok(None));
        assert_eq!(dlss_int8_modes("enable"), Err(()));
        assert_eq!(dlss_int8_modes(""), Err(()));
    }

    #[test]
    fn dlss_int8_ini_configures_sr_and_rr_with_frame_generation_disabled() {
        let mode = dlss_int8_modes("preset-l-performance").unwrap().unwrap();
        assert_eq!(
            dlss_int8_ini_with_log_level(mode.sr_mode, mode.rr_mode, false, 1),
            concat!(
                "; Generated by Burmalda from LARP_DLSS_INT8\n",
                "[General]\nEnabled=0\n\n",
                "[SuperResolution]\nMode=L-PERF\n\n",
                "[RayReconstruction]\nMode=Performance\n\n",
                "[Logging]\nLevel=1\nDirectory=dlssg_sm86\\logs\n",
            )
        );
    }

    #[test]
    fn dlss_int8_ini_enables_tier1_fg_for_fp16_mode() {
        let mode = dlss_int8_modes("fp16").unwrap().unwrap();
        let ini = dlss_int8_ini_with_log_level(mode.sr_mode, mode.rr_mode, mode.fg_default, 1);
        assert!(ini.contains("[General]\nEnabled=1\n"), "{ini}");
        assert!(ini.contains("[FrameGeneration]\nEngine=DLSS\nMaxGeneratedFrames=3\n"), "{ini}");
        assert!(ini.contains("[DLSSG]\nOptimized=1\nPreset=A\n"), "{ini}");
        assert!(ini.contains("[SuperResolution]\nMode=Off\n"), "{ini}");
        assert!(ini.contains("[Runtime]\nMode=Bundled\n"), "{ini}");
        assert!(ini.contains("[Logging]\nLevel=1\nDirectory=dlssg_sm86\\logs\n"), "{ini}");
    }

    #[test]
    fn dxgi_gate_classifies_turing_and_ampere_rtx_only() {
        // Allowed: Turing & Ampere RTX
        assert!(classify_dlss_int8_gpu(0x10DE, 0x1F08, "NVIDIA GeForce RTX 2060"));
        assert!(classify_dlss_int8_gpu(0x10DE, 0x2489, "NVIDIA GeForce RTX 3060 Ti"));
        assert!(classify_dlss_int8_gpu(0x10DE, 0x2208, "NVIDIA GeForce RTX 3080 Ti"));
        // Rejected: Ada & Blackwell, GTX, MX, Hopper, AMD
        assert!(!classify_dlss_int8_gpu(0x10DE, 0x2684, "NVIDIA GeForce RTX 4090"));
        assert!(!classify_dlss_int8_gpu(0x10DE, 0x2F04, "NVIDIA GeForce RTX 5070"));
        assert!(!classify_dlss_int8_gpu(0x10DE, 0x1F82, "NVIDIA GeForce GTX 1650"));
        assert!(!classify_dlss_int8_gpu(0x10DE, 0x1F09, "NVIDIA GeForce GTX 1660"));
        assert!(!classify_dlss_int8_gpu(0x10DE, 0x25A6, "NVIDIA GeForce MX570 A"));
        assert!(!classify_dlss_int8_gpu(0x1002, 0x744C, "AMD Radeon RX 7900 XTX"));
    }

    #[test]
    fn dlssg_key_distinguishes_retain_and_release() {
        use super::DlssgFormats;
        let base = DlssgFormats::default();
        let hdr_ui = DlssgFormats { hudless: 24, ui: 10, ui_recomp: true };
        let off_retain = dlssg_key(false, 0, true, base);
        let off_release = dlssg_key(false, 0, false, base);
        let off_retain_1 = dlssg_key(false, 1, true, base);
        let on_1 = dlssg_key(true, 1, true, base);
        let on_ui = dlssg_key(true, 1, true, hdr_ui);
        assert_ne!(off_retain, off_release);
        assert_ne!(off_retain_1, off_release);
        assert_ne!(on_1, off_retain_1);
        assert_ne!(on_1, on_ui);
    }

    #[test]
    fn dlssg_result_accepts_ok_and_out_of_vram_warning() {
        use super::{RESULT_OK, RESULT_WARN_OUT_OF_VRAM, dlssg_result_ok};
        assert!(dlssg_result_ok(RESULT_OK));
        assert!(dlssg_result_ok(RESULT_WARN_OUT_OF_VRAM));
        assert!(!dlssg_result_ok(24)); // eErrorExceptionHandler
        assert!(!dlssg_result_ok(1));
    }

    #[test]
    fn dlssg_off_clamps_generated_count_to_at_least_one() {
        use super::effective_dlssg_count;
        assert_eq!(effective_dlssg_count(0), 1);
        assert_eq!(effective_dlssg_count(1), 1);
        assert_eq!(effective_dlssg_count(3), 3);
    }
}
