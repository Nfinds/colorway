//! Windows Hardware Color Pipeline (MHC2) ICC v2.2 profile builder.
//!
//! Generates minimal, self-contained display ICC profiles carrying Microsoft's
//! documented `MHC2` tag (3×4 CIEXYZ matrix + 1DLUTs in `sf32` format). This runs
//! through Windows WCS/DWM hardware color management and does not depend on
//! undocumented NVAPI `SetColorSpaceConversion` calls.

use crate::color_math::{
    mul, regamma, srgb_to_linear, try_inverse, try_rgb_to_xyz, ColorAdjust, Mat3, Primaries,
    IDENTITY,
};

pub const MANAGED_PREFIX: &str = "Colorway-SDR-";
const LUT_ENTRIES: usize = 1024;
const MAX_KEY_LEN: usize = 32;

// ICC v2.2 standard D50-adapted sRGB primary columns (sum = D50 PCS illuminant).
const SRGB_D50_R: [f64; 3] = [0.4360747, 0.2225045, 0.0139322];
const SRGB_D50_G: [f64; 3] = [0.3850649, 0.7168786, 0.0971045];
const SRGB_D50_B: [f64; 3] = [0.1430804, 0.0606169, 0.7141733];
const D65_XYZ: [f64; 3] = [0.95047, 1.0, 1.08883];
const D50_XYZ: [f64; 3] = [0.9642, 1.0, 0.8249];

/// Sanitizes a monitor key into a safe bare filename fragment with an FNV-1a suffix
/// so distinct keys never collide on case-insensitive Windows spool paths.
pub fn safe_key(key: &str) -> String {
    let mut base: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .take(MAX_KEY_LEN)
        .collect();
    if base.is_empty() {
        base.push_str("display");
    }
    let mut hash: u32 = 0x811c_9dc5;
    for b in key.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{base}-{hash:08x}")
}

/// Returns the two alternating A/B slot profile filenames for `key`.
/// Alternating filenames ensures Windows DWM reloads the MHC2 pipeline instead of
/// serving a cached profile by name, while bounding disk usage to 2 files/monitor.
pub fn slot_names(key: &str) -> [String; 2] {
    let k = safe_key(key);
    [
        format!("{MANAGED_PREFIX}{k}-a.icm"),
        format!("{MANAGED_PREFIX}{k}-b.icm"),
    ]
}

/// Picks the inactive A/B slot name relative to `current`.
pub fn next_slot(key: &str, current: Option<&str>) -> String {
    let [a, b] = slot_names(key);
    if current.is_some_and(|cur| cur.eq_ignore_ascii_case(&a)) {
        b
    } else {
        a
    }
}

/// Strict bare-filename check for Colorway-managed MHC2 profiles.
pub fn is_managed_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(MANAGED_PREFIX) else {
        return false;
    };
    let Some(stem) = rest.strip_suffix(".icm") else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// True when `name` is one of the managed A/B slots belonging to `key`.
pub fn is_slot_for(key: &str, name: &str) -> bool {
    let [a, b] = slot_names(key);
    name.eq_ignore_ascii_case(&a) || name.eq_ignore_ascii_case(&b)
}

/// Converts a linear sRGB->panel-RGB matrix into the CIEXYZ space expected by `MHC2`.
///
/// Windows executes `XYZ_to_sRGB * M_mhc2 * sRGB_to_XYZ * linear_sRGB`, so
/// `M_mhc2 = S * M_rgb * S^-1` yields the exact same linear RGB transform on the wire.
pub fn rgb_matrix_to_xyz(m_rgb: &Mat3) -> Mat3 {
    if !m_rgb.iter().flatten().all(|v| v.is_finite()) {
        return IDENTITY;
    }
    let Some(srgb_to_xyz) = try_rgb_to_xyz(Primaries::SRGB) else {
        return IDENTITY;
    };
    let Some(xyz_to_srgb) = try_inverse(&srgb_to_xyz) else {
        return IDENTITY;
    };
    let m = mul(&mul(&srgb_to_xyz, m_rgb), &xyz_to_srgb);
    if m.iter().flatten().all(|v| v.is_finite()) {
        m
    } else {
        IDENTITY
    }
}

/// Builds a complete ICC v2.2 display profile embedding an `MHC2` tag.
pub fn build_profile(
    description: &str,
    m_rgb: &Mat3,
    adjust: &ColorAdjust,
    min_nits: f64,
    peak_nits: f64,
    max_frame_avg_nits: f64,
) -> Vec<u8> {
    let safe_min = if min_nits.is_finite() {
        min_nits.clamp(0.0, 1000.0)
    } else {
        0.0
    };
    let safe_peak = if peak_nits.is_finite() && peak_nits >= 80.0 {
        peak_nits.clamp(80.0, 10_000.0)
    } else {
        100.0
    };
    let safe_min = safe_min.min(safe_peak - 1.0).max(0.0);
    let safe_lumi = if max_frame_avg_nits.is_finite() && max_frame_avg_nits >= 1.0 {
        max_frame_avg_nits.clamp(1.0, safe_peak)
    } else {
        safe_peak
    };

    let m_xyz = rgb_matrix_to_xyz(m_rgb);
    let trc = make_srgb_curv_tag();
    let desc_ascii: String = description
        .chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .take(64)
        .collect();
    let desc_label = if desc_ascii.is_empty() {
        "MHC2 for Colorway".to_string()
    } else {
        format!("MHC2 for {desc_ascii}")
    };

    let tags: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"desc", make_desc_tag(&desc_label)),
        (*b"cprt", make_text_tag("Created by Colorway (MIT)")),
        (*b"wtpt", make_xyz_tag(D65_XYZ)),
        (*b"lumi", make_xyz_tag([0.0, safe_lumi, 0.0])),
        (*b"rXYZ", make_xyz_tag(SRGB_D50_R)),
        (*b"gXYZ", make_xyz_tag(SRGB_D50_G)),
        (*b"bXYZ", make_xyz_tag(SRGB_D50_B)),
        (*b"rTRC", trc.clone()),
        (*b"gTRC", trc.clone()),
        (*b"bTRC", trc),
        (*b"MHC2", make_mhc2_tag(safe_min, safe_peak, &m_xyz, adjust)),
    ];

    let tag_count = tags.len();
    let tag_table_size = 4 + tag_count * 12;
    let mut offset = 128 + tag_table_size;

    let mut table = Vec::with_capacity(tag_table_size);
    table.extend_from_slice(&(tag_count as u32).to_be_bytes());
    let mut body = Vec::new();
    for (sig, mut data) in tags {
        let len = data.len();
        align4(&mut data);
        table.extend_from_slice(&sig);
        table.extend_from_slice(&(offset as u32).to_be_bytes());
        table.extend_from_slice(&(len as u32).to_be_bytes());
        offset += data.len();
        body.extend_from_slice(&data);
    }

    let mut header = [0u8; 128];
    header[0..4].copy_from_slice(&(offset as u32).to_be_bytes());
    header[8] = 0x02; // ICC v2.2.0
    header[9] = 0x20;
    header[12..16].copy_from_slice(b"mntr");
    header[16..20].copy_from_slice(b"RGB ");
    header[20..24].copy_from_slice(b"XYZ ");
    header[24..26].copy_from_slice(&2026u16.to_be_bytes());
    header[26..28].copy_from_slice(&1u16.to_be_bytes());
    header[28..30].copy_from_slice(&1u16.to_be_bytes());
    header[36..40].copy_from_slice(b"acsp");
    header[40..44].copy_from_slice(b"MSFT");
    header[64..68].copy_from_slice(&1u32.to_be_bytes()); // Relative colorimetric
    write_s15fixed16(&mut header[68..72], D50_XYZ[0]);
    write_s15fixed16(&mut header[72..76], D50_XYZ[1]);
    write_s15fixed16(&mut header[76..80], D50_XYZ[2]);
    header[80..84].copy_from_slice(b"CLWY");

    let mut out = Vec::with_capacity(offset);
    out.extend_from_slice(&header);
    out.extend_from_slice(&table);
    out.extend_from_slice(&body);
    out
}

fn align4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn to_s15fixed16(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    (v * 65536.0)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn write_s15fixed16(dst: &mut [u8], v: f64) {
    dst.copy_from_slice(&to_s15fixed16(v).to_be_bytes());
}

fn push_s15fixed16(buf: &mut Vec<u8>, v: f64) {
    buf.extend_from_slice(&to_s15fixed16(v).to_be_bytes());
}

fn make_xyz_tag(xyz: [f64; 3]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(20);
    buf.extend_from_slice(b"XYZ ");
    buf.extend_from_slice(&0u32.to_be_bytes());
    push_s15fixed16(&mut buf, xyz[0]);
    push_s15fixed16(&mut buf, xyz[1]);
    push_s15fixed16(&mut buf, xyz[2]);
    buf
}

fn make_text_tag(text: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + text.len() + 1);
    buf.extend_from_slice(b"text");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(text.as_bytes());
    buf.push(0);
    buf
}

fn make_desc_tag(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let count = (bytes.len() + 1) as u32;
    let mut buf = Vec::with_capacity(12 + bytes.len() + 1 + 78);
    buf.extend_from_slice(b"desc");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&count.to_be_bytes());
    buf.extend_from_slice(bytes);
    buf.push(0);
    // Unicode localization (language=0, count=0) + ScriptCode (code=0, count=0, 67 zero bytes)
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.push(0);
    buf.resize(buf.len() + 67, 0);
    buf
}

fn make_srgb_curv_tag() -> Vec<u8> {
    let mut buf = Vec::with_capacity(12 + LUT_ENTRIES * 2);
    buf.extend_from_slice(b"curv");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&(LUT_ENTRIES as u32).to_be_bytes());
    for i in 0..LUT_ENTRIES {
        let x = i as f64 / (LUT_ENTRIES - 1) as f64;
        let y = (srgb_to_linear(x) * 65535.0).round().clamp(0.0, 65535.0) as u16;
        buf.extend_from_slice(&y.to_be_bytes());
    }
    buf
}

fn make_sf32_lut(values: &[f64]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + values.len() * 4);
    buf.extend_from_slice(b"sf32");
    buf.extend_from_slice(&0u32.to_be_bytes());
    for &v in values {
        push_s15fixed16(&mut buf, v.clamp(0.0, 1.0));
    }
    buf
}

fn make_mhc2_tag(min_nits: f64, peak_nits: f64, m_xyz: &Mat3, adjust: &ColorAdjust) -> Vec<u8> {
    let lut_values: Vec<f64> = if adjust.needs_lut() {
        (0..LUT_ENTRIES)
            .map(|i| {
                let x = i as f64 / (LUT_ENTRIES - 1) as f64;
                regamma(adjust, srgb_to_linear(x))
            })
            .collect()
    } else {
        vec![0.0, 1.0]
    };
    let lut_bytes = make_sf32_lut(&lut_values);
    let header_size = 36u32;
    let matrix_size = 48u32; // 3x4 S15Fixed16Number
    let r_off = header_size + matrix_size;
    let g_off = r_off + lut_bytes.len() as u32;
    let b_off = g_off + lut_bytes.len() as u32;

    let mut buf = Vec::with_capacity((b_off as usize) + lut_bytes.len());
    buf.extend_from_slice(b"MHC2");
    buf.extend_from_slice(&0u32.to_be_bytes()); // reserved
    buf.extend_from_slice(&(lut_values.len() as u32).to_be_bytes());
    push_s15fixed16(&mut buf, min_nits);
    push_s15fixed16(&mut buf, peak_nits);
    buf.extend_from_slice(&header_size.to_be_bytes());
    buf.extend_from_slice(&r_off.to_be_bytes());
    buf.extend_from_slice(&g_off.to_be_bytes());
    buf.extend_from_slice(&b_off.to_be_bytes());

    for row in m_xyz {
        for &cell in row {
            push_s15fixed16(&mut buf, cell.clamp(-16.0, 16.0));
        }
        push_s15fixed16(&mut buf, 0.0); // 4th column (offset)
    }

    buf.extend_from_slice(&lut_bytes);
    buf.extend_from_slice(&lut_bytes);
    buf.extend_from_slice(&lut_bytes);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color_math::{build_matrix, mul_vec};

    #[test]
    fn managed_names_block_traversal_and_alternate_slots() {
        let [a, b] = slot_names("dell");
        assert!(is_managed_name(&a));
        assert!(is_managed_name(&b));
        assert_ne!(a, b);
        assert_eq!(next_slot("dell", None), a);
        assert_eq!(next_slot("dell", Some(&a)), b);
        assert_eq!(next_slot("dell", Some(&b)), a);
        assert!(is_slot_for("dell", &a));
        assert!(!is_slot_for("minifire", &a));
        assert_ne!(safe_key("a/b"), safe_key("ab"));
        assert!(!is_managed_name("../Colorway-SDR-dell-a.icm"));
        assert!(!is_managed_name("Colorway-SDR-../evil.icm"));
        assert!(!is_managed_name("Colorway-SDR-a\\b.icm"));
        assert!(!is_managed_name("Colorway-SDR-.icm"));
        assert!(!is_managed_name("sRGB Color Space Profile.icm"));
    }

    #[test]
    fn rgb_matrix_to_xyz_roundtrips_through_srgb() {
        let wide = Primaries::new(0.690, 0.303, 0.238, 0.718, 0.146, 0.056);
        let adj = ColorAdjust {
            gamut: 0.4,
            saturation: 1.2,
            ..Default::default()
        };
        let m_rgb = build_matrix(&adj, wide);
        let m_xyz = rgb_matrix_to_xyz(&m_rgb);
        let s = try_rgb_to_xyz(Primaries::SRGB).unwrap();
        let s_inv = try_inverse(&s).unwrap();
        let back = mul(&mul(&s_inv, &m_xyz), &s);
        for i in 0..3 {
            for j in 0..3 {
                assert!((back[i][j] - m_rgb[i][j]).abs() < 1e-12);
            }
        }
        let id = rgb_matrix_to_xyz(&IDENTITY);
        for (i, row) in id.iter().enumerate() {
            for (j, &val) in row.iter().enumerate() {
                let want = if i == j { 1.0 } else { 0.0 };
                assert!((val - want).abs() < 1e-12);
            }
        }
        let nan_mat = [[f64::NAN, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert_eq!(rgb_matrix_to_xyz(&nan_mat), IDENTITY);
        let white = mul_vec(&m_rgb, [1.0, 1.0, 1.0]);
        for c in white {
            assert!((c - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn generated_profile_has_valid_icc_and_mhc2_offsets() {
        let adj = ColorAdjust {
            gamut: 0.7,
            saturation: 1.05,
            gamma: 2.0,
            ..Default::default()
        };
        let bytes = build_profile(
            "Dell AW3423DW Vivid",
            &IDENTITY,
            &adj,
            f64::NAN,
            426.9,
            253.8,
        );
        let total = u32::from_be_bytes(bytes[0..4].try_into().unwrap()) as usize;
        assert_eq!(total, bytes.len());
        assert_eq!(&bytes[36..40], b"acsp");
        assert_eq!(&bytes[40..44], b"MSFT");

        let count = u32::from_be_bytes(bytes[128..132].try_into().unwrap()) as usize;
        assert_eq!(count, 11);
        let mut mhc2_slice = None;
        let mut lumi_slice = None;
        for i in 0..count {
            let base = 132 + i * 12;
            let sig = &bytes[base..base + 4];
            let off = u32::from_be_bytes(bytes[base + 4..base + 8].try_into().unwrap()) as usize;
            let len = u32::from_be_bytes(bytes[base + 8..base + 12].try_into().unwrap()) as usize;
            assert_eq!(off % 4, 0);
            assert!(off + len <= bytes.len());
            if sig == b"MHC2" {
                mhc2_slice = Some(&bytes[off..off + len]);
            } else if sig == b"lumi" {
                lumi_slice = Some(&bytes[off..off + len]);
            }
        }
        let lumi = lumi_slice.expect("lumi tag present");
        let lumi_y = i32::from_be_bytes(lumi[12..16].try_into().unwrap()) as f64 / 65536.0;
        assert!((lumi_y - 253.8).abs() < 0.01);
        let m = mhc2_slice.expect("MHC2 tag present");
        assert_eq!(&m[0..4], b"MHC2");
        assert_eq!(
            u32::from_be_bytes(m[8..12].try_into().unwrap()) as usize,
            LUT_ENTRIES
        );
        let mat_off = u32::from_be_bytes(m[20..24].try_into().unwrap()) as usize;
        let r_off = u32::from_be_bytes(m[24..28].try_into().unwrap()) as usize;
        let g_off = u32::from_be_bytes(m[28..32].try_into().unwrap()) as usize;
        let b_off = u32::from_be_bytes(m[32..36].try_into().unwrap()) as usize;
        assert_eq!(mat_off, 36);
        assert_eq!(r_off, 84);
        assert_eq!(&m[r_off..r_off + 4], b"sf32");
        assert_eq!(&m[g_off..g_off + 4], b"sf32");
        assert_eq!(&m[b_off..b_off + 4], b"sf32");
        assert_eq!(b_off + 8 + LUT_ENTRIES * 4, m.len());
        // Peak luminance roundtrip (~426.9 nits)
        let peak_fixed = i32::from_be_bytes(m[16..20].try_into().unwrap());
        assert!((peak_fixed as f64 / 65536.0 - 426.9).abs() < 0.01);
        // Identity diagonal in MHC2 matrix
        let m00 = i32::from_be_bytes(m[36..40].try_into().unwrap()) as f64 / 65536.0;
        let m11 = i32::from_be_bytes(m[56..60].try_into().unwrap()) as f64 / 65536.0;
        let m22 = i32::from_be_bytes(m[76..80].try_into().unwrap()) as f64 / 65536.0;
        assert!((m00 - 1.0).abs() < 1e-4);
        assert!((m11 - 1.0).abs() < 1e-4);
        assert!((m22 - 1.0).abs() < 1e-4);
    }

    #[test]
    fn non_lut_profile_uses_two_point_identity_ramp() {
        let bytes = build_profile(
            "Fast",
            &IDENTITY,
            &ColorAdjust::default(),
            0.0,
            200.0,
            200.0,
        );
        let count = u32::from_be_bytes(bytes[128..132].try_into().unwrap()) as usize;
        let last = 132 + (count - 1) * 12;
        assert_eq!(&bytes[last..last + 4], b"MHC2");
        let off = u32::from_be_bytes(bytes[last + 4..last + 8].try_into().unwrap()) as usize;
        assert_eq!(
            u32::from_be_bytes(bytes[off + 8..off + 12].try_into().unwrap()),
            2
        );
    }
}
