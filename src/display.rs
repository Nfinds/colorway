use std::collections::BTreeMap;
use std::os::raw::c_void;
use std::sync::OnceLock;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
    GetDisplayConfigBufferSizes, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, QueryDisplayConfig,
    SetVCPFeature, DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, PHYSICAL_MONITOR, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{LocalFree, BOOL, HLOCAL, LPARAM, LUID, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW,
    DISPLAY_DEVICEW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_VALUE_TYPE,
};
use windows::Win32::UI::ColorSystem::GetICMProfileW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::color_math::Primaries;
use crate::config::{AppConfig, MonitorDef};
use crate::modesig::match_signature;
pub use crate::winutil::utf16_z;
use crate::winutil::{load_system_dll, reg_read_string, utf16_ptr_bounded, wide_z};

// DisplayConfig device info types (wingdi.h)
const DI_GET_SOURCE_NAME: i32 = 1;
const DI_GET_TARGET_NAME: i32 = 2;
const DI_GET_ADVANCED_COLOR_INFO: i32 = 9;
const DI_SET_ADVANCED_COLOR_STATE: i32 = 10;
const DI_GET_ADVANCED_COLOR_INFO_2: i32 = 15;
const DI_SET_HDR_STATE: i32 = 16;
const DI_SET_WCG_STATE: i32 = 17;

// Windows Color System constants
const SCOPE_USER: i32 = 1;
const CPT_ICC: i32 = 0;
const CPST_STANDARD_DISPLAY_COLOR_MODE: i32 = 7;
const CLASS_MONITOR: u32 = 0x6D6E7472; // 'mntr'

/// Safe VCP whitelist for DDC/CI writes (Brightness, Contrast, Color Preset, RGB Gain, 6-Axis Saturation).
/// Note: VCP `0x60` (Input Source) is NOT in this default whitelist; use `DdcSession::set_input_source`
/// which requires explicit per-monitor `AllowInputSwitch: true` opt-in.
pub const WRITABLE_VCP: &[u8] = &[
    0x10, 0x12, 0x14, 0x16, 0x18, 0x1A, 0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E,
];

/// Standard VESA MCCS 2.2a Input Source codes allowed when `AllowInputSwitch` is explicitly enabled.
pub const ALLOWED_INPUT_SOURCES: &[(u8, &str)] = &[
    (0x01, "VGA-1"),
    (0x03, "DVI-1"),
    (0x0F, "DisplayPort-1"),
    (0x10, "DisplayPort-2"),
    (0x11, "HDMI-1"),
    (0x12, "HDMI-2"),
    (0x13, "HDMI-3"),
    (0x1B, "USB-C / DP Alt"),
    (0x1C, "USB-C / Alt-2"),
];

pub fn input_source_label(code: u8) -> Option<&'static str> {
    ALLOWED_INPUT_SOURCES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, label)| *label)
}

/// Per-monitor exponential backoff (5 s -> 15 s -> 60 s -> 300 s) protecting OLED pixel-refresh cycles.
#[derive(Debug, Clone, Default)]
pub struct DdcBackoff {
    failures: u32,
    next_allowed: Option<std::time::Instant>,
}

impl DdcBackoff {
    const STEPS_SECS: [u64; 4] = [5, 15, 60, 300];

    pub fn allow(&self, now: std::time::Instant) -> bool {
        self.next_allowed.is_none_or(|until| now >= until)
    }

    pub fn remaining_secs(&self, now: std::time::Instant) -> u64 {
        self.next_allowed
            .and_then(|until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero())
            .map(|d| (d.as_millis() as u64).div_ceil(1000))
            .unwrap_or(0)
    }

    pub fn record_failure(&mut self, now: std::time::Instant) -> u64 {
        let idx = (self.failures as usize).min(Self::STEPS_SECS.len() - 1);
        let secs = Self::STEPS_SECS[idx];
        self.failures = self.failures.saturating_add(1);
        self.next_allowed = Some(now + std::time::Duration::from_secs(secs));
        secs
    }

    pub fn record_success(&mut self) {
        self.failures = 0;
        self.next_allowed = None;
    }
}

#[repr(C)]
struct TargetName {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    output_technology: i32,
    edid_manufacture_id: u16,
    edid_product_code_id: u16,
    connector_instance: u32,
    friendly_name: [u16; 64],
    device_path: [u16; 128],
}

#[repr(C)]
struct SourceName {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    view_gdi_device_name: [u16; 32],
}

#[repr(C)]
struct AdvColorInfo {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
    color_encoding: i32,
    bits_per_color_channel: u32,
}

#[repr(C)]
struct AdvColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
    color_encoding: i32,
    bits_per_color_channel: u32,
    active_color_mode: i32,
}

#[repr(C)]
struct SetFlag {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
}

/// Compiler-enforced display color state. `Unreadable` must never be treated as SDR, so GPU
/// color matrices/LUTs are never written blindly into an active HDR or switching pipeline.
///
/// NOTE: On Windows 11 24H2+/26H2 (`DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2`), `active_color_mode`
/// (`0`=SDR, `1`=WCG/ACM, `2`=HDR) is authoritative for the live pipeline mode, whereas bits `0x20`
/// (`highDynamicRangeUserEnabled`) and `0x80` (`wideColorUserEnabled`) reflect user preference only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayColorMode {
    Unreadable,
    Sdr {
        hdr_supported: bool,
        hdr_user_enabled: bool,
        wcg_supported: bool,
        wcg_user_enabled: bool,
        wcg_on: bool,
        policy_limited: bool,
        bits: u32,
    },
    Hdr {
        hdr_user_enabled: bool,
        wcg_supported: bool,
        wcg_user_enabled: bool,
        wcg_on: bool,
        policy_limited: bool,
        bits: u32,
    },
}

impl DisplayColorMode {
    pub fn is_readable(self) -> bool {
        !matches!(self, Self::Unreadable)
    }

    pub fn is_hdr(self) -> bool {
        matches!(self, Self::Hdr { .. })
    }

    pub fn is_hdr_or_unknown(self) -> bool {
        matches!(self, Self::Hdr { .. } | Self::Unreadable)
    }

    pub fn is_wcg_on(self) -> bool {
        match self {
            Self::Sdr { wcg_on, .. } | Self::Hdr { wcg_on, .. } => wcg_on,
            Self::Unreadable => false,
        }
    }

    pub fn hdr_supported(self) -> bool {
        match self {
            Self::Sdr { hdr_supported, .. } => hdr_supported,
            Self::Hdr { .. } => true,
            Self::Unreadable => false,
        }
    }

    pub fn wcg_supported(self) -> bool {
        match self {
            Self::Sdr { wcg_supported, .. } | Self::Hdr { wcg_supported, .. } => wcg_supported,
            Self::Unreadable => false,
        }
    }

    pub fn hdr_user_enabled(self) -> bool {
        match self {
            Self::Sdr {
                hdr_user_enabled, ..
            }
            | Self::Hdr {
                hdr_user_enabled, ..
            } => hdr_user_enabled,
            Self::Unreadable => false,
        }
    }

    pub fn wcg_user_enabled(self) -> bool {
        match self {
            Self::Sdr {
                wcg_user_enabled, ..
            }
            | Self::Hdr {
                wcg_user_enabled, ..
            } => wcg_user_enabled,
            Self::Unreadable => false,
        }
    }

    pub fn policy_limited(self) -> bool {
        match self {
            Self::Sdr { policy_limited, .. } | Self::Hdr { policy_limited, .. } => policy_limited,
            Self::Unreadable => false,
        }
    }

    pub fn bits(self) -> u32 {
        match self {
            Self::Sdr { bits, .. } | Self::Hdr { bits, .. } => bits,
            Self::Unreadable => 0,
        }
    }
}

impl std::fmt::Display for DisplayColorMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Unreadable => write!(f, "Unknown (driver/mode switch)"),
            Self::Sdr {
                wcg_on,
                policy_limited,
                bits,
                ..
            } => {
                let mode = if wcg_on { "ACM/WCG" } else { "SDR" };
                let pol = if policy_limited {
                    ", policy-limited"
                } else {
                    ""
                };
                write!(
                    f,
                    "{mode} (HDR off, ACM {}, {bits} bit{pol})",
                    if wcg_on { "on" } else { "off" }
                )
            }
            Self::Hdr {
                wcg_on,
                policy_limited,
                bits,
                ..
            } => {
                let pol = if policy_limited {
                    ", policy-limited"
                } else {
                    ""
                };
                write!(
                    f,
                    "HDR (HDR on, ACM {}, {bits} bit{pol})",
                    if wcg_on { "on" } else { "off" }
                )
            }
        }
    }
}

fn decode_adv_color_v2(value: u32, active_color_mode: i32, bits: u32) -> DisplayColorMode {
    let policy_limited = (value & 0x08) != 0;
    let hdr_supported = (value & 0x10) != 0;
    let hdr_user_enabled = (value & 0x20) != 0;
    let wcg_supported = (value & 0x40) != 0;
    let wcg_user_enabled = (value & 0x80) != 0;
    // Authoritative active mode comes strictly from `active_color_mode` (0=SDR, 1=WCG/ACM, 2=HDR),
    // never from user-preference bits `0x20` / `0x80` which can linger during mode switches.
    match active_color_mode {
        2 => DisplayColorMode::Hdr {
            hdr_user_enabled,
            wcg_supported,
            wcg_user_enabled,
            wcg_on: false,
            policy_limited,
            bits,
        },
        1 => DisplayColorMode::Sdr {
            hdr_supported,
            hdr_user_enabled,
            wcg_supported,
            wcg_user_enabled,
            wcg_on: true,
            policy_limited,
            bits,
        },
        0 => DisplayColorMode::Sdr {
            hdr_supported,
            hdr_user_enabled,
            wcg_supported,
            wcg_user_enabled,
            wcg_on: false,
            policy_limited,
            bits,
        },
        _ => DisplayColorMode::Unreadable,
    }
}

/// Pre-24H2 `DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO` (Type 9) fallback.
/// Microsoft Learn bitfields: bit0=advancedColorSupported, bit1=advancedColorEnabled,
/// bit2=wideColorEnforced, bit3=advancedColorForceDisabled.
fn decode_adv_color_v1(value: u32, bits: u32) -> DisplayColorMode {
    let supported = (value & 0x01) != 0;
    let enabled = (value & 0x02) != 0;
    let wide_enforced = (value & 0x04) != 0;
    let force_disabled = (value & 0x08) != 0;
    if supported && !force_disabled && enabled && !wide_enforced {
        DisplayColorMode::Hdr {
            hdr_user_enabled: true,
            wcg_supported: false,
            wcg_user_enabled: false,
            wcg_on: false,
            policy_limited: false,
            bits,
        }
    } else {
        DisplayColorMode::Sdr {
            hdr_supported: supported && !force_disabled,
            hdr_user_enabled: false,
            wcg_supported: wide_enforced,
            wcg_user_enabled: wide_enforced,
            wcg_on: wide_enforced,
            policy_limited: force_disabled,
            bits,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Display {
    pub target_id: u32,
    pub source_id: u32,
    pub adapter: LUID,
    pub friendly_name: String,
    pub device_path: String,
    pub gdi_name: String,
    pub def: Option<MonitorDef>,
    pub edid_primaries: Option<Primaries>,
}

impl Display {
    pub fn label(&self) -> &str {
        self.def
            .as_ref()
            .map(|d| d.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !self.friendly_name.is_empty() {
                    &self.friendly_name
                } else {
                    &self.gdi_name
                }
            })
    }

    pub fn effective_primaries(&self) -> Primaries {
        if let Some(p) = self.def.as_ref().and_then(|d| d.primaries) {
            if p.is_valid() {
                return p;
            }
        }
        if let Some(p) = self.edid_primaries {
            if p.is_valid() {
                return p;
            }
        }
        Primaries::SRGB
    }

    pub fn enumerate(cfg: Option<&AppConfig>) -> Vec<Display> {
        let mut np = 0u32;
        let mut nm = 0u32;
        let mut paths;
        let mut modes;
        unsafe {
            let mut ok = false;
            paths = Vec::new();
            modes = Vec::new();
            for _ in 0..3 {
                if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err()
                    || np == 0
                {
                    return Vec::new();
                }
                paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
                modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
                match QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut np,
                    paths.as_mut_ptr(),
                    &mut nm,
                    modes.as_mut_ptr(),
                    None,
                ) {
                    err if err == windows::Win32::Foundation::ERROR_SUCCESS => {
                        ok = true;
                        break;
                    }
                    err if err == windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER => {
                        continue;
                    }
                    _ => return Vec::new(),
                }
            }
            if !ok {
                return Vec::new();
            }
            let _ = &modes;

            let mut out = Vec::with_capacity(np as usize);
            for p in paths.iter().take(np as usize) {
                let mut t: TargetName = std::mem::zeroed();
                t.header = header(
                    DI_GET_TARGET_NAME,
                    std::mem::size_of::<TargetName>(),
                    p.targetInfo.adapterId,
                    p.targetInfo.id,
                );
                let _ = DisplayConfigGetDeviceInfo(&mut t.header);

                let mut s: SourceName = std::mem::zeroed();
                s.header = header(
                    DI_GET_SOURCE_NAME,
                    std::mem::size_of::<SourceName>(),
                    p.sourceInfo.adapterId,
                    p.sourceInfo.id,
                );
                let _ = DisplayConfigGetDeviceInfo(&mut s.header);

                let friendly_name = utf16_z(&t.friendly_name);
                let device_path = utf16_z(&t.device_path);
                let gdi_name = utf16_z(&s.view_gdi_device_name);
                let edid_primaries = read_edid_primaries(&device_path);
                let def = cfg.and_then(|c| {
                    let dp_low = device_path.to_lowercase();
                    c.monitors
                        .iter()
                        .find(|m| {
                            !m.match_str.is_empty() && dp_low.contains(&m.match_str.to_lowercase())
                        })
                        .cloned()
                });

                out.push(Display {
                    target_id: p.targetInfo.id,
                    source_id: p.sourceInfo.id,
                    adapter: p.targetInfo.adapterId,
                    friendly_name,
                    device_path,
                    gdi_name,
                    def,
                    edid_primaries,
                });
            }
            out
        }
    }

    /// Discovers currently connected displays as MonitorDef entries plus each display's
    /// live Windows HDR capability flag (for safe first-start defaults).
    pub fn discover_monitors_with_hdr() -> (Vec<MonitorDef>, Vec<bool>) {
        let displays = Display::enumerate(None);
        let mut defs = Vec::new();
        let mut hdr_caps = Vec::new();
        for (i, d) in displays.into_iter().enumerate() {
            let match_str =
                extract_edid_id(&d.device_path).unwrap_or_else(|| format!("DISPLAY{}", i + 1));
            let name = if !d.friendly_name.is_empty() {
                d.friendly_name.clone()
            } else {
                format!("Monitor {} ({})", i + 1, match_str)
            };
            let key = unique_monitor_key(&match_str, &defs);
            hdr_caps.push(d.read_color().hdr_supported());
            defs.push(MonitorDef {
                key,
                name,
                match_str,
                primaries: d.edid_primaries.or(Some(Primaries::SRGB)),
                six_axis: false,
                mode_signatures: Vec::new(),
                ddc_delay_ms: 50,
                brightness_min: 0,
                brightness_max: 100,
                allow_input_switch: false,
            });
        }
        (defs, hdr_caps)
    }

    pub fn read_color(&self) -> DisplayColorMode {
        unsafe {
            let mut a2: AdvColorInfo2 = std::mem::zeroed();
            a2.header = header(
                DI_GET_ADVANCED_COLOR_INFO_2,
                std::mem::size_of::<AdvColorInfo2>(),
                self.adapter,
                self.target_id,
            );
            if DisplayConfigGetDeviceInfo(&mut a2.header) == 0 {
                return decode_adv_color_v2(
                    a2.value,
                    a2.active_color_mode,
                    a2.bits_per_color_channel,
                );
            }
            // Fallback for Windows 11 23H2 / older builds without Type 15.
            let mut a1: AdvColorInfo = std::mem::zeroed();
            a1.header = header(
                DI_GET_ADVANCED_COLOR_INFO,
                std::mem::size_of::<AdvColorInfo>(),
                self.adapter,
                self.target_id,
            );
            if DisplayConfigGetDeviceInfo(&mut a1.header) == 0 {
                decode_adv_color_v1(a1.value, a1.bits_per_color_channel)
            } else {
                DisplayColorMode::Unreadable
            }
        }
    }

    // The binding takes `*const`, but the pointer stays derived from `&mut` on purpose:
    // the Windows SDK declares the packet parameter as non-const.
    #[allow(clippy::unnecessary_mut_passed)]
    fn set_flag(&self, info_type: i32, on: bool) -> i32 {
        unsafe {
            let mut s = SetFlag {
                header: header(
                    info_type,
                    std::mem::size_of::<SetFlag>(),
                    self.adapter,
                    self.target_id,
                ),
                value: if on { 1 } else { 0 },
            };
            DisplayConfigSetDeviceInfo(&mut s.header)
        }
    }

    pub fn set_hdr(&self, on: bool) -> i32 {
        let rc = self.set_flag(DI_SET_HDR_STATE, on);
        if rc != 0 {
            self.set_flag(DI_SET_ADVANCED_COLOR_STATE, on)
        } else {
            0
        }
    }

    pub fn set_wcg(&self, on: bool) -> i32 {
        self.set_flag(DI_SET_WCG_STATE, on)
    }

    // --- Windows Color System (ICC / WCS) ---

    pub fn read_sdr_profile(&self) -> Option<String> {
        self.read_sdr_profile_checked().ok().flatten()
    }

    /// Reads the default SDR ICC profile, distinguishing "no default profile assigned"
    /// (`Ok(None)`) from real MSCMS query errors (`Err`).
    pub fn read_sdr_profile_checked(&self) -> Result<Option<String>, String> {
        let m = mscms().ok_or_else(|| "mscms.dll not available".to_string())?;
        let mut scope: i32 = 0;
        unsafe {
            let s_hr = (m.get_user_scope)(self.adapter, self.source_id, &mut scope);
            if s_hr != 0 {
                return Err(format!(
                    "ColorProfileGetDisplayUserScope failed (hr=0x{:X})",
                    s_hr as u32
                ));
            }
            let mut ptr: *mut u16 = std::ptr::null_mut();
            let hr = (m.get_display_default)(
                scope,
                self.adapter,
                self.source_id,
                CPT_ICC,
                CPST_STANDARD_DISPLAY_COLOR_MODE,
                &mut ptr,
            );
            if hr == 0 && !ptr.is_null() {
                let s = utf16_ptr_bounded(ptr, 1024);
                // Microsoft docs: ColorProfileGetDisplayDefault allocates via LocalAlloc -> LocalFree
                let _ = LocalFree(HLOCAL(ptr as *mut c_void));
                Ok(Some(s))
            } else if hr == 0
                || hr == 2
                || hr == 1168
                || hr == 0x8007_0002_u32 as i32
                || hr == 0x8007_0490_u32 as i32
            {
                Ok(None)
            } else {
                Err(format!(
                    "ColorProfileGetDisplayDefault failed (hr=0x{:X})",
                    hr as u32
                ))
            }
        }
    }

    pub fn read_app_profile(&self) -> Option<String> {
        let dev = wide_z(&self.gdi_name);
        unsafe {
            let dc = CreateDCW(PCWSTR::null(), PCWSTR(dev.as_ptr()), PCWSTR::null(), None);
            if dc.is_invalid() {
                return None;
            }
            let mut size = 260u32;
            let mut buf = vec![0u16; size as usize];
            let mut ok =
                GetICMProfileW(dc, &mut size, windows::core::PWSTR(buf.as_mut_ptr())).as_bool();
            if !ok && size > buf.len() as u32 && size <= 32_768 {
                buf.resize(size as usize, 0);
                ok =
                    GetICMProfileW(dc, &mut size, windows::core::PWSTR(buf.as_mut_ptr())).as_bool();
            }
            let _ = DeleteDC(dc);
            if ok {
                let full = utf16_z(&buf);
                std::path::Path::new(&full)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(String::from)
            } else {
                None
            }
        }
    }

    pub fn wcs_device_id(&self) -> Option<String> {
        let match_str = self.def.as_ref()?.match_str.to_lowercase();
        let dev: Vec<u16> = self.gdi_name.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let mut i = 0u32;
            loop {
                let mut dd = DISPLAY_DEVICEW {
                    cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !EnumDisplayDevicesW(PCWSTR(dev.as_ptr()), i, &mut dd, 0).as_bool() {
                    break;
                }
                let id = utf16_z(&dd.DeviceID);
                if !match_str.is_empty() && id.to_lowercase().contains(&match_str) {
                    return Some(id);
                }
                i += 1;
            }
        }
        None
    }

    fn ensure_per_user_scope(&self, m: &MscmsApi) -> Result<(), String> {
        let mut scope = 0i32;
        unsafe {
            let hr = (m.get_user_scope)(self.adapter, self.source_id, &mut scope);
            if hr != 0 {
                return Err(format!(
                    "ColorProfileGetDisplayUserScope failed (hr=0x{hr:X})"
                ));
            }
            if scope != SCOPE_USER {
                let dev = self
                    .wcs_device_id()
                    .ok_or_else(|| "device name for the color profile not found".to_string())?;
                let dev_w = wide_z(&dev);
                let ok = (m.set_use_per_user)(dev_w.as_ptr(), CLASS_MONITOR, 1);
                if ok == 0 {
                    return Err("WcsSetUsePerUserProfiles failed".into());
                }
            }
        }
        Ok(())
    }

    pub fn set_sdr_profile(&self, profile: &str) -> Result<(), String> {
        let m = mscms().ok_or_else(|| "mscms.dll not available".to_string())?;
        self.ensure_per_user_scope(m)?;
        let prof_w = wide_z(profile);
        unsafe {
            let hr1 = (m.add_assoc)(
                SCOPE_USER,
                prof_w.as_ptr(),
                self.adapter,
                self.source_id,
                1,
                0,
            );
            let hr2 = (m.set_default_assoc)(
                SCOPE_USER,
                prof_w.as_ptr(),
                CPT_ICC,
                CPST_STANDARD_DISPLAY_COLOR_MODE,
                self.adapter,
                self.source_id,
            );
            if hr1 == 0 && hr2 == 0 {
                Ok(())
            } else {
                Err(format!("profile API hr=0x{:X}/0x{:X}", hr1, hr2))
            }
        }
    }

    /// Returns raw Windows `MHC2` hardware pipeline capabilities (LUT size & matrix shape).
    pub fn mhc2_caps(&self) -> Option<Mhc2CapsInfo> {
        let m = mscms()?;
        let get_caps = m.get_caps?;
        let mut scope = SCOPE_USER;
        unsafe {
            let _ = (m.get_user_scope)(self.adapter, self.source_id, &mut scope);
        }
        let mut caps = Mhc2Caps {
            size: std::mem::size_of::<Mhc2Caps>() as u32,
            supports_mhc2: 0,
            regamma_lut_entry_count: 0,
            csc_xyz_matrix_rows: 0,
            csc_xyz_matrix_columns: 0,
        };
        let hr = unsafe { get_caps(scope, self.adapter, self.source_id, WCS_CAP_MHC2, &mut caps) };
        if hr == 0 {
            let usable = caps.supports_mhc2 != 0
                && caps.csc_xyz_matrix_rows >= 3
                && caps.csc_xyz_matrix_columns >= 3
                && caps.regamma_lut_entry_count >= 2;
            Some(Mhc2CapsInfo {
                supported: usable,
                lut_entries: caps.regamma_lut_entry_count,
                matrix_rows: caps.csc_xyz_matrix_rows,
                matrix_cols: caps.csc_xyz_matrix_columns,
            })
        } else {
            None
        }
    }

    /// Queries whether Windows reports hardware color pipeline (`MHC2`) support for this display.
    pub fn mhc2_supported(&self) -> Option<bool> {
        self.mhc2_caps().map(|c| c.supported)
    }

    /// Installs a managed MHC2 `.icm` profile from an isolated temp directory and makes it
    /// this display's active SDR default profile. Refuses to overwrite the currently active
    /// filename, and rolls back the newly installed file on failure.
    pub fn install_and_set_mhc2(&self, filename: &str, bytes: &[u8]) -> Result<(), String> {
        if !crate::mhc2::is_managed_name(filename) {
            return Err("invalid managed MHC2 profile filename".into());
        }
        let m = mscms().ok_or_else(|| "mscms.dll not available".to_string())?;
        let install = m
            .install_profile
            .ok_or_else(|| "InstallColorProfileW unavailable".to_string())?;
        self.ensure_per_user_scope(m)?;

        let prev_live = self.read_sdr_profile();
        if prev_live
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(filename))
        {
            return Err(format!(
                "refusing to replace currently active MHC2 slot {filename}"
            ));
        }

        let dir = TempMhc2Dir::create()?;
        let path = dir.0.join(filename);
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| format!("create temp MHC2 profile: {e}"))?;
            f.write_all(bytes)
                .map_err(|e| format!("write temp MHC2 profile: {e}"))?;
        }

        // Clean any stale inactive copy of the target slot before installing updated bytes.
        let file_w = wide_z(filename);
        unsafe {
            if let Some(remove) = m.remove_assoc {
                let _ = remove(SCOPE_USER, file_w.as_ptr(), self.adapter, self.source_id, 0);
            }
            if let Some(uninstall) = m.uninstall_profile {
                let _ = uninstall(std::ptr::null(), file_w.as_ptr(), 1);
            }
        }
        let path_w = wide_z(&path.to_string_lossy());
        let ok = unsafe { install(std::ptr::null(), path_w.as_ptr()) };
        if ok == 0 {
            let err = unsafe { windows::Win32::Foundation::GetLastError().0 };
            return Err(format!("InstallColorProfileW failed (err={err})"));
        }

        if let Err(e) = self.set_sdr_profile(filename) {
            if let Some(prev) = prev_live.as_deref() {
                let _ = self.set_sdr_profile(prev);
            }
            self.uninstall_mhc2_slot(filename);
            return Err(e);
        }
        match self.read_sdr_profile() {
            Some(cur) if cur.eq_ignore_ascii_case(filename) => Ok(()),
            other => {
                if let Some(prev) = prev_live.as_deref() {
                    let _ = self.set_sdr_profile(prev);
                }
                self.uninstall_mhc2_slot(filename);
                Err(format!(
                    "MHC2 profile readback mismatch (expected {filename}, got {})",
                    other.as_deref().unwrap_or("-")
                ))
            }
        }
    }

    /// Uninstalls an obsolete managed MHC2 profile slot (best-effort cleanup).
    pub fn uninstall_mhc2_slot(&self, filename: &str) {
        if !crate::mhc2::is_managed_name(filename) {
            return;
        }
        let Some(m) = mscms() else { return };
        let file_w = wide_z(filename);
        unsafe {
            if let Some(remove) = m.remove_assoc {
                let _ = remove(SCOPE_USER, file_w.as_ptr(), self.adapter, self.source_id, 0);
            }
            if let Some(uninstall) = m.uninstall_profile {
                let _ = uninstall(std::ptr::null(), file_w.as_ptr(), 1);
            }
        }
    }

    /// Removes managed A/B MHC2 slots for `key` after restoring `restore_profile` when active.
    /// Never deletes the active SDR default profile if readback failed or restoration is missing;
    /// when Windows reports no default profile (`Ok(None)`), safely removes leftover managed slots.
    pub fn clear_mhc2_slots(&self, key: &str, restore_profile: Option<&str>) -> Result<(), String> {
        let cur = self.read_sdr_profile_checked()?;
        let cur_is_managed = cur
            .as_deref()
            .is_some_and(|name| crate::mhc2::is_slot_for(key, name));
        if cur_is_managed {
            let restore = restore_profile.filter(|s| !s.is_empty()).ok_or_else(|| {
                "no fallback SDR profile provided for active MHC2 slot".to_string()
            })?;
            self.set_sdr_profile(restore)?;
            match self.read_sdr_profile_checked()? {
                Some(after) if after.eq_ignore_ascii_case(restore) => {}
                other => {
                    return Err(format!(
                        "fallback SDR profile readback mismatch (expected {restore}, got {})",
                        other.as_deref().unwrap_or("-")
                    ));
                }
            }
        }
        for slot in crate::mhc2::slot_names(key) {
            self.uninstall_mhc2_slot(&slot);
        }
        Ok(())
    }

    // --- Batched DDC/CI ---

    pub fn open_ddc(&self) -> Option<DdcSession> {
        let delay_ms = self
            .def
            .as_ref()
            .map(|d| d.ddc_delay_ms.clamp(0, 250))
            .unwrap_or(50);
        DdcSession::open_with_delay(
            &self.gdi_name,
            std::time::Duration::from_millis(delay_ms.into()),
        )
    }

    pub fn scan_all_vcp(&self) -> BTreeMap<u8, (u32, u32)> {
        self.scan_all_vcp_cancelable(None)
    }

    pub fn scan_all_vcp_cancelable(
        &self,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> BTreeMap<u8, (u32, u32)> {
        let Some(sess) = self.open_ddc() else {
            return BTreeMap::new();
        };
        let mut res = BTreeMap::new();
        for c in 0u8..=255 {
            if cancel.is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed)) {
                break;
            }
            if let Some(v) = sess.read_vcp(c) {
                res.insert(c, v);
            }
            if c < 255 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        res
    }

    pub fn detect_osd_mode(&self) -> Option<String> {
        let sigs = &self.def.as_ref()?.mode_signatures;
        if sigs.is_empty() {
            return None;
        }
        let sess = self.open_ddc()?;
        Some(match_signature(sigs, |code| {
            sess.read_vcp(code).map(|(current, _)| current)
        }))
    }
}

/// RAII wrapper around a physical monitor handle so multiple DDC reads/writes share one handle.
pub struct DdcSession {
    monitors: Vec<PHYSICAL_MONITOR>,
    delay: std::time::Duration,
    max_cache: std::cell::RefCell<BTreeMap<u8, u32>>,
}

impl DdcSession {
    #[allow(dead_code)]
    pub fn open(gdi_name: &str) -> Option<Self> {
        Self::open_with_delay(gdi_name, std::time::Duration::from_millis(50))
    }

    pub fn open_with_delay(gdi_name: &str, delay: std::time::Duration) -> Option<Self> {
        let hmon = find_hmonitor(gdi_name)?;
        unsafe {
            let mut count = 0u32;
            GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).ok()?;
            if count == 0 {
                return None;
            }
            let mut monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
            GetPhysicalMonitorsFromHMONITOR(hmon, &mut monitors).ok()?;
            Some(Self {
                monitors,
                delay,
                max_cache: std::cell::RefCell::new(BTreeMap::new()),
            })
        }
    }

    pub fn read_vcp(&self, code: u8) -> Option<(u32, u32)> {
        let h = self.monitors.first()?.hPhysicalMonitor;
        let mut cur = 0u32;
        let mut max = 0u32;
        let ok =
            unsafe { GetVCPFeatureAndVCPFeatureReply(h, code, None, &mut cur, Some(&mut max)) };
        if ok != 0 {
            if max > 0 {
                self.max_cache.borrow_mut().insert(code, max);
            }
            Some((cur, max))
        } else {
            None
        }
    }

    /// Writes a whitelisted VCP code, clamping `value` to the monitor's reported max (if known).
    pub fn write_vcp(&self, code: u8, value: u32) -> Result<(), String> {
        if !WRITABLE_VCP.contains(&code) {
            return Err(format!("code 0x{:02X} is blocked", code));
        }
        let max_known = {
            let cached = self.max_cache.borrow().get(&code).copied();
            cached.or_else(|| self.read_vcp(code).map(|(_, m)| m))
        };
        let clamped = match max_known {
            Some(m) if m > 0 => value.min(m),
            _ => value,
        };
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let h = self
            .monitors
            .first()
            .ok_or_else(|| "no physical monitor".to_string())?
            .hPhysicalMonitor;
        let ok = unsafe { SetVCPFeature(h, code, clamped) };
        if ok != 0 {
            Ok(())
        } else {
            Err(format!("DDC 0x{:02X}={clamped} failed", code))
        }
    }

    /// Opt-in MCCS 2.2a Input Source switch (`0x60`). Refused unless `allow_input_switch` is `true`
    /// and `code` is in `ALLOWED_INPUT_SOURCES` (never writes `0xD6` power-off).
    pub fn set_input_source(&self, code: u8, allow_input_switch: bool) -> Result<(), String> {
        if !allow_input_switch {
            return Err("input switching (0x60) is disabled; enable AllowInputSwitch first".into());
        }
        if input_source_label(code).is_none() {
            return Err(format!("input source 0x{code:02X} is not in the allowlist"));
        }
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let h = self
            .monitors
            .first()
            .ok_or_else(|| "no physical monitor".to_string())?
            .hPhysicalMonitor;
        let ok = unsafe { SetVCPFeature(h, 0x60, u32::from(code)) };
        if ok != 0 {
            Ok(())
        } else {
            Err(format!("Input switch 0x60=0x{code:02X} failed"))
        }
    }
}

impl Drop for DdcSession {
    fn drop(&mut self) {
        if !self.monitors.is_empty() {
            unsafe {
                let _ = DestroyPhysicalMonitors(&self.monitors);
            }
        }
    }
}

pub fn find_hmonitor(gdi_name: &str) -> Option<HMONITOR> {
    struct Ctx<'a> {
        target: &'a str,
        found: Option<HMONITOR>,
    }
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let ctx = &mut *(data.0 as *mut Ctx<'_>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _).as_bool() {
            let dev = utf16_z(&mi.szDevice);
            if dev.eq_ignore_ascii_case(ctx.target) {
                ctx.found = Some(hmon);
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut ctx = Ctx {
        target: gdi_name,
        found: None,
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_proc),
            LPARAM(&mut ctx as *mut _ as isize),
        );
    }
    ctx.found
}

/// Returns `(x, y, width, height)` in logical points scaled for the monitor's effective DPI.
pub fn monitor_logical_bounds(gdi_name: &str) -> Option<(f32, f32, f32, f32)> {
    let hmon = find_hmonitor(gdi_name)?;
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _).as_bool() {
            return None;
        }
        let r = mi.monitorInfo.rcMonitor;
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 48
        {
            dpi_x as f32 / 96.0
        } else {
            1.0
        };
        Some((
            r.left as f32 / scale,
            r.top as f32 / scale,
            (r.right - r.left) as f32 / scale,
            (r.bottom - r.top) as f32 / scale,
        ))
    }
}

/// Parses hex VCP code like `"0x10"` or `"10"`. Rejects double prefixes and signs.
pub fn parse_hex_u8(s: &str) -> Result<u8, String> {
    let trimmed = s.trim();
    let clean = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if clean.is_empty() || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid VCP code: {s}"));
    }
    u8::from_str_radix(clean, 16).map_err(|_| format!("invalid VCP code: {s}"))
}

fn header(info_type: i32, size: usize, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(info_type),
        size: size as u32,
        adapterId: adapter,
        id,
    }
}

// --- Dynamic mscms.dll loader (Windows 11 WCS per-display API) ---

const WCS_CAP_MHC2: u32 = 2;

#[repr(C)]
struct Mhc2Caps {
    size: u32,
    supports_mhc2: i32,
    regamma_lut_entry_count: u32,
    csc_xyz_matrix_rows: u32,
    csc_xyz_matrix_columns: u32,
}

struct TempMhc2Dir(std::path::PathBuf);

impl TempMhc2Dir {
    fn create() -> Result<Self, String> {
        use std::hash::{BuildHasher, Hasher};
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir();
        for _ in 0..16 {
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u32(std::process::id());
            h.write_u64(n);
            let p = base.join(format!("colorway-mhc2-{:016x}", h.finish()));
            match std::fs::create_dir(&p) {
                Ok(()) => return Ok(Self(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("create temp MHC2 dir: {e}")),
            }
        }
        Err("could not allocate unique temp directory for MHC2 profile".into())
    }
}

impl Drop for TempMhc2Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type ColorProfileAddAssocFn =
    unsafe extern "system" fn(i32, *const u16, LUID, u32, i32, i32) -> i32;
type ColorProfileRemoveAssocFn = unsafe extern "system" fn(i32, *const u16, LUID, u32, i32) -> i32;
type ColorProfileSetDefaultFn =
    unsafe extern "system" fn(i32, *const u16, i32, i32, LUID, u32) -> i32;
type ColorProfileGetDefaultFn =
    unsafe extern "system" fn(i32, LUID, u32, i32, i32, *mut *mut u16) -> i32;
type ColorProfileGetUserScopeFn = unsafe extern "system" fn(LUID, u32, *mut i32) -> i32;
type ColorProfileGetCapsFn = unsafe extern "system" fn(i32, LUID, u32, u32, *mut Mhc2Caps) -> i32;
type WcsSetUsePerUserFn = unsafe extern "system" fn(*const u16, u32, i32) -> i32;
type InstallColorProfileFn = unsafe extern "system" fn(*const u16, *const u16) -> i32;
type UninstallColorProfileFn = unsafe extern "system" fn(*const u16, *const u16, i32) -> i32;

struct MscmsApi {
    add_assoc: ColorProfileAddAssocFn,
    remove_assoc: Option<ColorProfileRemoveAssocFn>,
    set_default_assoc: ColorProfileSetDefaultFn,
    get_display_default: ColorProfileGetDefaultFn,
    get_user_scope: ColorProfileGetUserScopeFn,
    get_caps: Option<ColorProfileGetCapsFn>,
    set_use_per_user: WcsSetUsePerUserFn,
    install_profile: Option<InstallColorProfileFn>,
    uninstall_profile: Option<UninstallColorProfileFn>,
}

unsafe impl Send for MscmsApi {}
unsafe impl Sync for MscmsApi {}

static MSCMS: OnceLock<Option<MscmsApi>> = OnceLock::new();

fn mscms() -> Option<&'static MscmsApi> {
    MSCMS
        .get_or_init(|| unsafe {
            let m = load_system_dll("mscms.dll")?;
            macro_rules! proc {
                ($name:literal, $ty:ty) => {{
                    let p = GetProcAddress(m, PCSTR($name.as_ptr()))?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(p)
                }};
            }
            macro_rules! proc_opt {
                ($name:literal, $ty:ty) => {
                    GetProcAddress(m, PCSTR($name.as_ptr())).map(|p| {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(p)
                    })
                };
            }
            Some(MscmsApi {
                add_assoc: proc!(
                    b"ColorProfileAddDisplayAssociation\0",
                    ColorProfileAddAssocFn
                ),
                remove_assoc: proc_opt!(
                    b"ColorProfileRemoveDisplayAssociation\0",
                    ColorProfileRemoveAssocFn
                ),
                set_default_assoc: proc!(
                    b"ColorProfileSetDisplayDefaultAssociation\0",
                    ColorProfileSetDefaultFn
                ),
                get_display_default: proc!(
                    b"ColorProfileGetDisplayDefault\0",
                    ColorProfileGetDefaultFn
                ),
                get_user_scope: proc!(
                    b"ColorProfileGetDisplayUserScope\0",
                    ColorProfileGetUserScopeFn
                ),
                get_caps: proc_opt!(
                    b"ColorProfileGetDeviceCapabilities\0",
                    ColorProfileGetCapsFn
                ),
                set_use_per_user: proc!(b"WcsSetUsePerUserProfiles\0", WcsSetUsePerUserFn),
                install_profile: proc_opt!(b"InstallColorProfileW\0", InstallColorProfileFn),
                uninstall_profile: proc_opt!(b"UninstallColorProfileW\0", UninstallColorProfileFn),
            })
        })
        .as_ref()
}

// --- EDID Primaries from Registry ---

/// Extracts the 7-char EDID ID (e.g. `ABC1234`) from `\\?\DISPLAY#ABC1234#5&...#{guid}`.
pub fn extract_edid_id(device_path: &str) -> Option<String> {
    let parts: Vec<&str> = device_path.split('#').collect();
    if parts.len() >= 2 && !parts[1].is_empty() {
        Some(parts[1].to_string())
    } else {
        None
    }
}

/// Reads the raw EDID binary blob from Windows Registry (`REG_BINARY` verified).
pub fn read_edid_raw(device_path: &str) -> Option<Vec<u8>> {
    let parts: Vec<&str> = device_path.split('#').collect();
    if parts.len() < 3 {
        return None;
    }
    let bad_seg = |s: &str| s.is_empty() || s.contains('\\') || s.contains('/') || s.contains("..");
    if bad_seg(parts[1]) || bad_seg(parts[2]) {
        return None;
    }
    let subkey = format!(
        "SYSTEM\\CurrentControlSet\\Enum\\DISPLAY\\{}\\{}\\Device Parameters",
        parts[1], parts[2]
    );
    let subkey_w = wide_z(&subkey);
    let val_w = wide_z("EDID");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut kind = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut len),
        )
        .is_ok();
        let read_ok = if ok
            && kind == windows::Win32::System::Registry::REG_BINARY
            && (35..=4096).contains(&len)
        {
            let mut alloc = vec![0u8; len as usize];
            let res = RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut kind),
                Some(alloc.as_mut_ptr()),
                Some(&mut len),
            )
            .is_ok()
                && kind == windows::Win32::System::Registry::REG_BINARY
                && (35..=4096).contains(&len)
                && (len as usize) <= alloc.len();
            if res {
                alloc.truncate(len as usize);
                Some(alloc)
            } else {
                None
            }
        } else {
            None
        };
        let _ = RegCloseKey(hkey);
        read_ok
    }
}

/// Reads the monitor's EDID chromaticity coordinates (bytes 25..34) from Windows Registry.
pub fn read_edid_primaries(device_path: &str) -> Option<Primaries> {
    let buf = read_edid_raw(device_path)?;
    crate::edid::parse_edid(&buf).primaries
}

/// Parses anonymized EDID 1.4 + CTA-861.3 HDR metadata (no serial numbers).
pub fn read_edid_info(device_path: &str) -> crate::edid::EdidInfo {
    match read_edid_raw(device_path) {
        Some(buf) => crate::edid::parse_edid(&buf),
        None => crate::edid::parse_edid(&[]),
    }
}

/// GPU adapter summary read from the Windows Display Adapters registry class.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct GpuInfo {
    pub vendor: String,
    pub name: String,
    pub driver_version: Option<String>,
    pub active: bool,
}

/// Windows Hardware Color Pipeline (`MHC2`) capability readout.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Mhc2CapsInfo {
    pub supported: bool,
    pub lut_entries: u32,
    pub matrix_rows: u32,
    pub matrix_cols: u32,
}

/// Read-only DDC/CI capability probe results for one display.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DdcProbe {
    pub responded: bool,
    pub cooling_down_secs: u64,
    pub brightness: Option<(u32, u32)>,
    pub contrast: Option<(u32, u32)>,
    pub six_axis_codes: Vec<u8>,
}

/// Full anonymized read-only capability scan for one connected display (no serial numbers).
#[derive(Debug, Clone, serde::Serialize)]
pub struct DisplayProbe {
    #[serde(skip)]
    pub id: String,
    pub key: Option<String>,
    pub name: String,
    pub gdi_name: String,
    pub target_id: u32,
    pub match_id: String,
    pub mode: String,
    pub bits: u32,
    pub hdr_supported: bool,
    pub hdr_on: bool,
    pub wcg_supported: bool,
    pub wcg_on: bool,
    pub policy_limited: bool,
    pub nvapi_status: String,
    pub mhc2: Option<Mhc2CapsInfo>,
    pub edid: crate::edid::EdidInfo,
    pub ddc: DdcProbe,
    pub suggested_key: String,
    pub suggested_primaries: Primaries,
    pub suggested_six_axis: bool,
}

/// Builds a sanitized, collision-free monitor key against existing `MonitorDef` entries.
pub fn unique_monitor_key(raw: &str, existing: &[MonitorDef]) -> String {
    let mut base: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while base.contains("--") {
        base = base.replace("--", "-");
    }
    let base = base.trim_matches('-');
    let base = if base.is_empty() {
        "display"
    } else {
        let cut = base[..base.len().min(24)].trim_end_matches('-');
        if cut.is_empty() {
            "display"
        } else {
            cut
        }
    };
    let taken = |cand: &str| existing.iter().any(|m| m.key.eq_ignore_ascii_case(cand));
    if !taken(base) {
        return base.to_string();
    }
    let mut n = 2u32;
    loop {
        let cand = format!("{base}-{n}");
        if !taken(&cand) {
            return cand;
        }
        n = n.saturating_add(1);
    }
}

fn contains_ascii_word(haystack_upper: &str, needle_upper: &str) -> bool {
    haystack_upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == needle_upper)
}

fn match_vendor_field(field: &str) -> Option<&'static str> {
    let up = field.to_ascii_uppercase();
    if contains_ascii_word(&up, "NVIDIA") {
        Some("NVIDIA")
    } else if contains_ascii_word(&up, "AMD")
        || up.contains("ADVANCED MICRO DEVICES")
        || contains_ascii_word(&up, "RADEON")
        || contains_ascii_word(&up, "ATI")
    {
        Some("AMD")
    } else if contains_ascii_word(&up, "INTEL") {
        Some("Intel")
    } else {
        None
    }
}

fn classify_gpu_vendor(provider: &str, desc: &str) -> &'static str {
    match_vendor_field(provider)
        .or_else(|| match_vendor_field(desc))
        .unwrap_or("Other")
}

/// Validates a `DISPLAY_DEVICEW.DeviceKey` path and extracts its HKLM-relative `Control\Video` subkey.
fn hklm_video_subkey(device_key: &str) -> Option<&str> {
    const PREFIX: &str = r"\Registry\Machine\";
    let rest = device_key
        .get(..PREFIX.len())
        .filter(|head| head.eq_ignore_ascii_case(PREFIX))
        .map_or(device_key, |_| &device_key[PREFIX.len()..]);
    const VIDEO_ROOT: &str = r"System\CurrentControlSet\Control\Video\";
    let ok = rest
        .get(..VIDEO_ROOT.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(VIDEO_ROOT));
    (ok && !rest.contains('\0')).then_some(rest)
}

fn read_gpu_from_key(k: HKEY, active: bool) -> Option<GpuInfo> {
    let provider = reg_read_string(k, "ProviderName").unwrap_or_default();
    let desc = reg_read_string(k, "DriverDesc").unwrap_or_default();
    let version = reg_read_string(k, "DriverVersion").and_then(normalize_driver_version);
    if desc.is_empty() && provider.is_empty() {
        return None;
    }
    let vendor = classify_gpu_vendor(&provider, &desc).to_string();
    let name = if desc.is_empty() { provider } else { desc };
    Some(GpuInfo {
        vendor,
        name,
        driver_version: version,
        active,
    })
}

fn push_dedup_gpu(out: &mut Vec<GpuInfo>, info: GpuInfo) {
    if let Some(existing) = out.iter_mut().find(|g| {
        g.vendor == info.vendor && g.name == info.name && g.driver_version == info.driver_version
    }) {
        existing.active |= info.active;
    } else {
        out.push(info);
    }
}

fn gpu_adapters_from_display_devices() -> Vec<GpuInfo> {
    let mut out: Vec<GpuInfo> = Vec::new();
    unsafe {
        let mut i = 0u32;
        loop {
            let mut dd = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            if !EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0).as_bool() {
                break;
            }
            i += 1;
            let key = utf16_z(&dd.DeviceKey);
            let Some(rel) = hklm_video_subkey(&key) else {
                continue;
            };
            let active = (dd.StateFlags & 0x1) != 0;
            let rel_w = wide_z(rel);
            let mut k = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(rel_w.as_ptr()),
                0,
                KEY_READ,
                &mut k,
            )
            .is_ok()
            {
                let info = read_gpu_from_key(k, active);
                let _ = RegCloseKey(k);
                if let Some(info) = info {
                    push_dedup_gpu(&mut out, info);
                }
            }
        }
    }
    out
}

fn normalize_driver_version(raw: String) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "?" {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Lists present GPU display adapters (NVIDIA, AMD, Intel, other) with exact live driver versions.
/// Prefers `EnumDisplayDevicesW.DeviceKey` (`Control\Video\{GUID}\XXXX`) so stale same-model
/// driver subkeys under `Class\{4d36e968-...}` can never shadow the active driver version.
pub fn gpu_adapters() -> Vec<GpuInfo> {
    let mut out = gpu_adapters_from_display_devices();
    if out.is_empty() {
        let base: Vec<u16> =
            "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}\0"
                .encode_utf16()
                .collect();
        unsafe {
            let mut cls = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(base.as_ptr()),
                0,
                KEY_READ,
                &mut cls,
            )
            .is_ok()
            {
                let mut idx = 0u32;
                loop {
                    let mut name_buf = [0u16; 64];
                    let mut name_len = name_buf.len() as u32;
                    if RegEnumKeyExW(
                        cls,
                        idx,
                        windows::core::PWSTR(name_buf.as_mut_ptr()),
                        &mut name_len,
                        None,
                        windows::core::PWSTR::null(),
                        None,
                        None,
                    )
                    .is_err()
                    {
                        break;
                    }
                    idx += 1;
                    let sub = utf16_z(&name_buf[..name_len as usize]);
                    if sub.len() != 4 || !sub.bytes().all(|b| b.is_ascii_digit()) {
                        continue;
                    }
                    let sub_w = wide_z(&sub);
                    let mut k = HKEY::default();
                    if RegOpenKeyExW(cls, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut k).is_ok() {
                        let info = read_gpu_from_key(k, false);
                        let _ = RegCloseKey(k);
                        if let Some(info) = info {
                            push_dedup_gpu(&mut out, info);
                        }
                    }
                }
                let _ = RegCloseKey(cls);
            }
        }
    }
    out.sort_by_key(|g| {
        (
            !g.active,
            match g.vendor.as_str() {
                "NVIDIA" => 0,
                "AMD" => 1,
                "Intel" => 2,
                _ => 3,
            },
        )
    });
    out
}

/// Reads the installed NVIDIA display driver version from the active/present adapter.
pub fn nvidia_driver_version() -> Option<String> {
    gpu_adapters()
        .into_iter()
        .find_map(|g| (g.vendor == "NVIDIA").then_some(g.driver_version).flatten())
}

#[cfg(test)]
mod color_mode_tests {
    use super::*;

    #[test]
    fn type_9_fallback_checks_supported_and_force_disabled() {
        // supported=1, enabled=1, wide_enforced=0, force_disabled=0 -> HDR
        assert!(decode_adv_color_v1(0b0011, 10).is_hdr());
        // supported=1, enabled=1, wide_enforced=1 -> WCG/SDR, NOT HDR
        assert!(!decode_adv_color_v1(0b0111, 8).is_hdr());
        assert!(decode_adv_color_v1(0b0111, 8).is_wcg_on());
        // force_disabled=1 -> NOT HDR even if enabled bit is set
        assert!(!decode_adv_color_v1(0b1011, 8).is_hdr());
        // supported=0 -> NOT HDR
        assert!(!decode_adv_color_v1(0b0010, 8).is_hdr());
        // Unreadable must report hdr_or_unknown = true
        assert!(DisplayColorMode::Unreadable.is_hdr_or_unknown());
    }

    #[test]
    fn type_15_uses_active_color_mode_not_user_preference_bits() {
        // hdrUserEnabled (0x20) is set, but active_color_mode is 0 (SDR) -> MUST report SDR, not HDR!
        let m = decode_adv_color_v2(0x10 | 0x20 | 0x40 | 0x80, 0, 10);
        assert!(!m.is_hdr());
        assert!(!m.is_wcg_on());
        assert!(m.hdr_supported());
        assert!(m.hdr_user_enabled());
        assert!(m.wcg_supported());
        assert!(m.wcg_user_enabled());
        // active_color_mode == 1 -> ACM/WCG (not HDR)
        let w = decode_adv_color_v2(0x10 | 0x40 | 0x80, 1, 8);
        assert!(!w.is_hdr());
        assert!(w.is_wcg_on());
        // active_color_mode == 2 -> HDR
        let h = decode_adv_color_v2(0x10 | 0x20, 2, 10);
        assert!(h.is_hdr());
        assert_eq!(h.bits(), 10);
        // policy bit (0x08) surfaced cleanly
        let p = decode_adv_color_v2(0x08 | 0x10, 0, 8);
        assert!(p.policy_limited());
        // unknown active_color_mode -> Unreadable
        assert_eq!(
            decode_adv_color_v2(0x20, 99, 10),
            DisplayColorMode::Unreadable
        );
    }

    #[test]
    fn ddc_backoff_escalates_and_resets() {
        let mut b = DdcBackoff::default();
        let t0 = std::time::Instant::now();
        assert!(b.allow(t0));
        assert_eq!(b.record_failure(t0), 5);
        assert!(!b.allow(t0 + std::time::Duration::from_secs(4)));
        assert!(b.allow(t0 + std::time::Duration::from_secs(5)));
        assert_eq!(b.record_failure(t0), 15);
        assert_eq!(b.record_failure(t0), 60);
        assert_eq!(b.record_failure(t0), 300);
        assert_eq!(b.record_failure(t0), 300);
        b.record_success();
        assert!(b.allow(t0));
        assert_eq!(b.remaining_secs(t0), 0);
    }

    #[test]
    fn input_source_allowlist_blocks_power_off_and_unknown_codes() {
        assert!(!WRITABLE_VCP.contains(&0x60));
        assert!(!WRITABLE_VCP.contains(&0xD6));
        assert_eq!(input_source_label(0x0F), Some("DisplayPort-1"));
        assert_eq!(input_source_label(0x11), Some("HDMI-1"));
        assert_eq!(input_source_label(0x1B), Some("USB-C / DP Alt"));
        assert_eq!(input_source_label(0xD6), None);
        assert_eq!(input_source_label(0x00), None);
    }

    #[test]
    fn parse_hex_u8_rejects_double_prefix_and_signs() {
        assert_eq!(parse_hex_u8("0x10"), Ok(0x10));
        assert_eq!(parse_hex_u8("0X1B"), Ok(0x1B));
        assert_eq!(parse_hex_u8("0f"), Ok(0x0F));
        assert!(parse_hex_u8("0x0x10").is_err());
        assert!(parse_hex_u8("+10").is_err());
        assert!(parse_hex_u8("-10").is_err());
        assert!(parse_hex_u8("").is_err());
    }

    #[test]
    fn unique_monitor_key_and_gpu_vendor_classify_cleanly() {
        let existing = vec![MonitorDef {
            key: "dell-aw3423dw".into(),
            name: "Dell".into(),
            match_str: "DELA1E4".into(),
            primaries: None,
            six_axis: false,
            mode_signatures: Vec::new(),
            ddc_delay_ms: 50,
            brightness_min: 0,
            brightness_max: 100,
            allow_input_switch: false,
        }];
        assert_eq!(
            unique_monitor_key("Dell AW3423DW", &existing),
            "dell-aw3423dw-2"
        );
        assert_eq!(unique_monitor_key("   ///  ", &[]), "display");
        assert_eq!(
            unique_monitor_key("abcdefghijklmnopqrstuvw-xyz", &[]),
            "abcdefghijklmnopqrstuvw"
        );
        assert_eq!(classify_gpu_vendor("NVIDIA", "GeForce RTX"), "NVIDIA");
        assert_eq!(
            classify_gpu_vendor("Advanced Micro Devices, Inc.", "RX 9070"),
            "AMD"
        );
        assert_eq!(
            classify_gpu_vendor("Intel Corporation", "Arc B580"),
            "Intel"
        );
        assert_eq!(classify_gpu_vendor("Microsoft", "Basic Display"), "Other");
        assert_eq!(
            classify_gpu_vendor("StreamDaemon", "Virtual Display"),
            "Other"
        );
        assert_eq!(
            classify_gpu_vendor("Acme", "Intelligent Display Adapter"),
            "Other"
        );
        assert_eq!(normalize_driver_version("".into()), None);
        assert_eq!(normalize_driver_version("?".into()), None);
        assert_eq!(
            normalize_driver_version("32.0.16.2147".into()),
            Some("32.0.16.2147".into())
        );
        assert_eq!(
            hklm_video_subkey(
                r"\Registry\Machine\System\CurrentControlSet\Control\Video\{ABC}\0000"
            ),
            Some(r"System\CurrentControlSet\Control\Video\{ABC}\0000")
        );
        assert_eq!(hklm_video_subkey(r"\Registry\Machine\SOFTWARE\Evil"), None);
        assert_eq!(hklm_video_subkey(""), None);
    }

    #[test]
    fn ddc_backoff_remaining_secs_is_zero_at_boundary() {
        let mut b = DdcBackoff::default();
        let t0 = std::time::Instant::now();
        b.record_failure(t0);
        assert_eq!(b.remaining_secs(t0 + std::time::Duration::from_secs(5)), 0);
        assert_eq!(
            b.remaining_secs(t0 + std::time::Duration::from_millis(4500)),
            1
        );
    }
}
