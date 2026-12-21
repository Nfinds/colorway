use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::OnceLock;

use windows::core::PCSTR;
use windows::Win32::System::LibraryLoader::GetProcAddress;

use crate::color_math::{build_lut_buffer, ColorAdjust, Mat3, LUT_SIZE};
use crate::winutil::load_system_dll;

const _: () = assert!(std::mem::size_of::<*const c_void>() == 8);

// Undocumented NVAPI interface IDs (same layout as novideo_srgb / NVIDIA display CSC)
const ID_INITIALIZE: u32 = 0x0150E828;
const ID_GET_DISPLAY_ID_BY_NAME: u32 = 0xAE457190;
const ID_GET_ERROR_MESSAGE: u32 = 0x6C2D048C;
const ID_GET_CSC: u32 = 0x8159E87A;
const ID_SET_CSC: u32 = 0xFCABD23A;
const ID_GET_GPU_AND_OUTPUT_ID: u32 = 0x112BA1A5;
const ID_GET_GPU_ID: u32 = 0x6533EA3E;
const ID_GET_DITHER: u32 = 0x932AC8FB;
const ID_SET_DITHER: u32 = 0xDF0DFCDD;

const CSC_V1: u32 = 0x1007C; // Matrix only (124 bytes)
const CSC_V2: u32 = 0x200A0; // Matrix + LUT pointers (160 bytes on x64)
const DITHER_V1: u32 = 0x10018;

pub const NVAPI_NOT_SUPPORTED: i32 = -104;

#[repr(C)]
#[derive(Clone)]
struct Csc {
    version: u32,
    content_color_space: u32,
    monitor_color_space: u32,
    unknown1: u32,
    unknown2: u32,
    use_matrix1: u32,
    matrix1: [f32; 12],
    use_matrix2: u32,
    matrix2: [f32; 12],
    // 4-byte natural padding on x64 before pointers (offset 124 -> 128)
    degamma: *const f32,
    regamma: *const f32,
    buffer: *const f32,
    buffer_size: i32,
    // 4-byte tail padding (total 160 bytes = 0xA0)
}

impl Csc {
    fn new(version: u32) -> Self {
        Self {
            version,
            content_color_space: 0,
            monitor_color_space: 0,
            unknown1: 0,
            unknown2: 0,
            use_matrix1: 0,
            matrix1: [0.0; 12],
            use_matrix2: 0,
            matrix2: [0.0; 12],
            degamma: std::ptr::null(),
            regamma: std::ptr::null(),
            buffer: std::ptr::null(),
            buffer_size: 0,
        }
    }
}

#[repr(C)]
#[derive(Default)]
struct Dither {
    version: u32,
    state: c_int,
    bits: c_int,
    mode: c_int,
    bits_caps: u32,
    mode_caps: u32,
}

type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *const c_void;
type InitializeFn = unsafe extern "C" fn() -> c_int;
type DisplayIdFn = unsafe extern "C" fn(*const c_char, *mut u32) -> c_int;
type ErrorMsgFn = unsafe extern "C" fn(c_int, *mut c_char) -> c_int;
type CscFn = unsafe extern "C" fn(u32, *mut Csc) -> c_int;
type GpuOutFn = unsafe extern "C" fn(u32, *mut *mut c_void, *mut u32) -> c_int;
type GpuIdFn = unsafe extern "C" fn(*mut c_void, *mut u32) -> c_int;
type GetDitherFn = unsafe extern "C" fn(u32, *mut Dither) -> c_int;
type SetDitherFn = unsafe extern "C" fn(u32, u32, c_int, c_int, c_int) -> c_int;

/// Cached NVAPI function table resolved once per process (eliminates repeated QueryInterface calls).
struct NvApi {
    display_id: DisplayIdFn,
    error_msg: Option<ErrorMsgFn>,
    get_csc: CscFn,
    set_csc: CscFn,
    get_gpu_out: Option<GpuOutFn>,
    get_gpu_id: Option<GpuIdFn>,
    get_dither: Option<GetDitherFn>,
    set_dither: Option<SetDitherFn>,
}

unsafe impl Send for NvApi {}
unsafe impl Sync for NvApi {}

static NVAPI: OnceLock<Option<NvApi>> = OnceLock::new();

fn api() -> Option<&'static NvApi> {
    NVAPI
        .get_or_init(|| unsafe {
            let module = load_system_dll("nvapi64.dll")?;
            let qi_ptr = GetProcAddress(module, PCSTR(c"nvapi_QueryInterface".as_ptr().cast()))?;
            let qi: QueryInterfaceFn = std::mem::transmute(qi_ptr);

            macro_rules! resolve {
                ($id:expr, $ty:ty) => {{
                    let p = qi($id);
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*const c_void, $ty>(p))
                    }
                }};
            }

            let init = resolve!(ID_INITIALIZE, InitializeFn)?;
            if init() != 0 {
                return None;
            }

            Some(NvApi {
                display_id: resolve!(ID_GET_DISPLAY_ID_BY_NAME, DisplayIdFn)?,
                error_msg: resolve!(ID_GET_ERROR_MESSAGE, ErrorMsgFn),
                get_csc: resolve!(ID_GET_CSC, CscFn)?,
                set_csc: resolve!(ID_SET_CSC, CscFn)?,
                get_gpu_out: resolve!(ID_GET_GPU_AND_OUTPUT_ID, GpuOutFn),
                get_gpu_id: resolve!(ID_GET_GPU_ID, GpuIdFn),
                get_dither: resolve!(ID_GET_DITHER, GetDitherFn),
                set_dither: resolve!(ID_SET_DITHER, SetDitherFn),
            })
        })
        .as_ref()
}

pub fn is_available() -> bool {
    api().is_some()
}

pub fn error_text(status: i32) -> String {
    if let Some(a) = api() {
        if let Some(f) = a.error_msg {
            let mut buf = [0i8; 64];
            unsafe {
                if f(status, buf.as_mut_ptr()) == 0 {
                    let bytes: Vec<u8> = buf.iter().map(|&b| b as u8).collect();
                    if let Ok(cstr) = CStr::from_bytes_until_nul(&bytes) {
                        if let Ok(s) = cstr.to_str() {
                            return format!("{status} ({s})");
                        }
                    }
                }
            }
        }
    }
    status.to_string()
}

pub fn display_id(gdi_name: &str) -> Result<u32, String> {
    let a = api().ok_or_else(|| "NVAPI not available".to_string())?;
    let c_name = CString::new(gdi_name).map_err(|_| "invalid GDI name".to_string())?;
    let mut id = 0u32;
    let rc = unsafe { (a.display_id)(c_name.as_ptr(), &mut id) };
    if rc != 0 {
        return Err(format!("display ID for {gdi_name}: {}", error_text(rc)));
    }
    Ok(id)
}

/// Like `query_active`, with a read error counting as inactive.
pub fn is_active(display_id: u32) -> (bool, String) {
    query_active(display_id).unwrap_or_else(|e| (false, e))
}

/// Whether a CSC is active, plus details. `Err`: the driver could not be read.
pub fn query_active(display_id: u32) -> Result<(bool, String), String> {
    let Some(a) = api() else {
        return Err("NVAPI not available".into());
    };
    let mut c = Csc::new(CSC_V1);
    let rc = unsafe { (a.get_csc)(display_id, &mut c) };
    if rc != 0 {
        return Err(format!("Read: {}", error_text(rc)));
    }
    let detail = format!(
        "content={} monitor={} matrix={}/{}",
        c.content_color_space, c.monitor_color_space, c.use_matrix1, c.use_matrix2
    );
    if c.monitor_color_space == 0 {
        return Ok((false, detail));
    }
    if c.content_color_space == 12
        && c.monitor_color_space == 12
        && c.use_matrix1 == 0
        && c.use_matrix2 == 0
    {
        return Ok((false, detail));
    }
    Ok((true, detail))
}

pub fn read_matrix(display_id: u32) -> Option<[f32; 12]> {
    let a = api()?;
    let mut c = Csc::new(CSC_V1);
    let rc = unsafe { (a.get_csc)(display_id, &mut c) };
    if rc != 0 || c.monitor_color_space == 0 || c.use_matrix1 == 0 {
        return None;
    }
    if !c.matrix1.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(c.matrix1)
}

pub fn matrix_equals(current: Option<&[f32; 12]>, wanted: &Mat3) -> bool {
    let Some(cur) = current else { return false };
    for i in 0..3 {
        for j in 0..3 {
            let cv = cur[i * 4 + j] as f64;
            let wv = wanted[i][j];
            if !cv.is_finite() || !wv.is_finite() || (cv - wv).abs() > 1e-3 {
                return false;
            }
        }
    }
    true
}

pub fn disable(display_id: u32) -> Result<(), (i32, String)> {
    let a = api().ok_or((-1, "NVAPI not available".to_string()))?;
    let mut c = Csc::new(CSC_V1);
    c.content_color_space = 2;
    let mut rc = unsafe { (a.set_csc)(display_id, &mut c) };
    // On R590+/R620 drivers, clearing via content=2/monitor=0 may return -104;
    // try the driver's canonical neutral/inactive tuple (12/12, matrices disabled).
    if rc == NVAPI_NOT_SUPPORTED {
        let mut c2 = Csc::new(CSC_V1);
        c2.content_color_space = 12;
        c2.monitor_color_space = 12;
        rc = unsafe { (a.set_csc)(display_id, &mut c2) };
    }
    if rc == 0 || (rc == NVAPI_NOT_SUPPORTED && matches!(query_active(display_id), Ok((false, _))))
    {
        Ok(())
    } else {
        Err((rc, format!("Turn off: {}", error_text(rc))))
    }
}

const CSC_BREAKER_LIMIT: u32 = 3;
static CSC_FAILURES: OnceLock<std::sync::Mutex<std::collections::HashMap<u32, u32>>> =
    OnceLock::new();

fn csc_map() -> &'static std::sync::Mutex<std::collections::HashMap<u32, u32>> {
    CSC_FAILURES.get_or_init(Default::default)
}

/// Returns `true` if the session circuit breaker disabled undocumented NVAPI CSC calls
/// for `display_id` after repeated unexpected driver errors.
pub fn circuit_tripped_for(display_id: u32) -> bool {
    csc_map()
        .lock()
        .ok()
        .and_then(|m| m.get(&display_id).copied())
        .is_some_and(|n| n >= CSC_BREAKER_LIMIT)
}

/// Returns `true` if any display's CSC circuit breaker is currently tripped.
pub fn circuit_tripped() -> bool {
    csc_map()
        .lock()
        .ok()
        .is_some_and(|m| m.values().any(|&n| n >= CSC_BREAKER_LIMIT))
}

/// Resets CSC circuit breakers (e.g. after config reload or driver update).
pub fn reset_circuit() {
    if let Ok(mut m) = csc_map().lock() {
        m.clear();
    }
}

fn record_csc_result(display_id: u32, rc: i32) {
    let Ok(mut m) = csc_map().lock() else {
        return;
    };
    if rc == 0 {
        m.remove(&display_id);
    } else if rc != NVAPI_NOT_SUPPORTED {
        let entry = m.entry(display_id).or_insert(0);
        *entry = entry.saturating_add(1);
    }
}

/// Applies CSC matrix (and optional V2 LUTs).
/// If the driver rejects an in-place update with -104 while CSC is already active,
/// retries once after disabling CSC first.
pub fn apply(
    display_id: u32,
    matrix: &Mat3,
    lut: Option<&ColorAdjust>,
) -> Result<(), (i32, String)> {
    if circuit_tripped_for(display_id) {
        return Err((
            -2,
            "NVAPI CSC paused for this display after repeated driver errors (reload config to retry)"
                .into(),
        ));
    }
    let a = api().ok_or((-1, "NVAPI not available".to_string()))?;
    let lut_buf = lut.filter(|x| x.needs_lut()).map(build_lut_buffer);
    let use_lut = lut_buf.is_some();

    let build_struct = || {
        let mut c = Csc::new(if use_lut { CSC_V2 } else { CSC_V1 });
        c.content_color_space = 2;
        c.monitor_color_space = 2;
        c.use_matrix1 = 1;
        for i in 0..3 {
            for j in 0..3 {
                c.matrix1[i * 4 + j] = matrix[i][j] as f32;
            }
        }
        if let Some(ref buf) = lut_buf {
            let ptr = buf.as_ptr();
            c.buffer = ptr;
            c.degamma = ptr;
            c.regamma = unsafe { ptr.add(LUT_SIZE * 3) };
            c.buffer_size = (buf.len() * std::mem::size_of::<f32>()) as i32;
        }
        c
    };

    let mut c = build_struct();
    let mut rc = unsafe { (a.set_csc)(display_id, &mut c) };
    let first_rc = rc;

    // On some newer NVIDIA drivers, overwriting an active CSC returns -104;
    // try disabling first once if CSC was active and re-apply.
    if rc == NVAPI_NOT_SUPPORTED && is_active(display_id).0 {
        match disable(display_id) {
            Ok(()) => {
                let mut c2 = build_struct();
                rc = unsafe { (a.set_csc)(display_id, &mut c2) };
            }
            Err((off_rc, off_err)) => {
                record_csc_result(display_id, off_rc);
                let out_rc = if off_rc != NVAPI_NOT_SUPPORTED {
                    off_rc
                } else {
                    first_rc
                };
                return Err((
                    out_rc,
                    format!(
                        "Set: {} (clear before retry failed: {off_err})",
                        error_text(first_rc)
                    ),
                ));
            }
        }
    }

    record_csc_result(display_id, rc);
    if rc == 0 {
        Ok(())
    } else {
        Err((rc, format!("Set: {}", error_text(rc))))
    }
}

/// Ensures 8-bit temporal dithering is active (state=1, bits=1, mode=4).
/// Returns Ok(Some(msg)) if changed, Ok(None) if already active, Err(msg) on failure.
pub fn ensure_dither_8bit_temporal(display_id: u32) -> Result<Option<String>, String> {
    let a = api().ok_or_else(|| "NVAPI not available".to_string())?;
    let (Some(get_d), Some(set_d), Some(gpu_out), Some(gpu_id_fn)) =
        (a.get_dither, a.set_dither, a.get_gpu_out, a.get_gpu_id)
    else {
        return Ok(None);
    };

    let mut d = Dither {
        version: DITHER_V1,
        ..Default::default()
    };
    unsafe {
        if get_d(display_id, &mut d) == 0 {
            if d.state == 1 && d.bits == 1 && d.mode == 4 {
                return Ok(None);
            }
            if d.bits_caps != 0 && (d.bits_caps & (1 << 1)) == 0 {
                return Ok(None);
            }
            if d.mode_caps != 0 && (d.mode_caps & (1 << 4)) == 0 {
                return Ok(None);
            }
        }
        let mut gpu: *mut c_void = std::ptr::null_mut();
        let mut output_id: u32 = 0;
        let rc = gpu_out(display_id, &mut gpu, &mut output_id);
        if rc != 0 || gpu.is_null() {
            return Err(format!("Dithering (GPU/output): {}", error_text(rc)));
        }
        let mut gpu_id: u32 = 0;
        let rc = gpu_id_fn(gpu, &mut gpu_id);
        if rc != 0 {
            return Err(format!("Dithering (GPU ID): {}", error_text(rc)));
        }
        let rc = set_d(gpu_id, output_id, 1, 1, 4);
        if rc == 0 {
            Ok(Some("Dithering 8-bit temporal on".into()))
        } else {
            Err(format!("Dithering: {}", error_text(rc)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn matrix_equals_rejects_nan() {
        let mut cur = [0.0f32; 12];
        cur[0] = f32::NAN;
        cur[5] = 1.0;
        cur[10] = 1.0;
        assert!(!matrix_equals(Some(&cur), &crate::color_math::IDENTITY));
    }

    #[test]
    fn csc_struct_layout_matches_nvapi_abi() {
        assert_eq!(offset_of!(Csc, matrix1), 24);
        assert_eq!(offset_of!(Csc, use_matrix2), 72);
        assert_eq!(offset_of!(Csc, matrix2), 76);
        assert_eq!(offset_of!(Csc, degamma), 128);
        assert_eq!(size_of::<Csc>(), 0xA0); // 160 bytes = CSC_V2 low word
        assert_eq!(size_of::<Dither>(), 0x18); // 24 bytes = DITHER_V1 low word
    }

    #[test]
    fn csc_circuit_breaker_trips_only_on_unexpected_errors() {
        reset_circuit();
        let d1 = 0x1001;
        let d2 = 0x1002;
        record_csc_result(d1, NVAPI_NOT_SUPPORTED);
        record_csc_result(d1, NVAPI_NOT_SUPPORTED);
        record_csc_result(d1, NVAPI_NOT_SUPPORTED);
        assert!(!circuit_tripped_for(d1));
        record_csc_result(d1, -1);
        record_csc_result(d1, -1);
        assert!(!circuit_tripped_for(d1));
        record_csc_result(d1, 0);
        assert!(!circuit_tripped_for(d1));
        for _ in 0..CSC_BREAKER_LIMIT {
            record_csc_result(d1, -5);
        }
        assert!(circuit_tripped_for(d1));
        assert!(!circuit_tripped_for(d2));
        assert!(circuit_tripped());
        let err = apply(d1, &crate::color_math::IDENTITY, None).unwrap_err();
        assert_eq!(err.0, -2);
        reset_circuit();
        assert!(!circuit_tripped());
    }
}
