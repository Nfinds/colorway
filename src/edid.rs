//! Clean-room EDID 1.4 base block & CTA-861.3 HDR Static Metadata parser.
//!
//! Pure functional, zero `unsafe`. Intentionally omits manufacturer serial numbers so
//! outputs (including `--json` and MCP `get_display_info`) stay privacy-safe.

use serde::Serialize;

use crate::color_math::Primaries;

/// Standard EOTF flags from CTA-861.3 Section 7.5.13 (HDR Static Metadata Data Block).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HdrEotfs {
    pub sdr: bool,
    pub traditional_hdr: bool,
    pub st2084_pq: bool,
    pub hlg: bool,
}

/// Anonymized HDR static metadata (CTA-861.3 Type 1, cd/m²).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HdrMetadata {
    pub eotfs: HdrEotfs,
    pub max_luminance_nits: Option<f64>,
    pub max_frame_avg_nits: Option<f64>,
    pub min_luminance_nits: Option<f64>,
}

/// Result of parsing a display's raw EDID blob (no serial numbers).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EdidInfo {
    pub status: &'static str,
    pub blocks: usize,
    pub checksum_ok: bool,
    pub edid_version: Option<String>,
    pub primaries: Option<Primaries>,
    pub srgb_warning: Option<&'static str>,
    pub hdr: Option<HdrMetadata>,
}

fn verify_block_checksum(block: &[u8]) -> bool {
    block.len() == 128 && block.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)) == 0
}

/// Decodes 10-bit CIE 1931 xy chromaticity primaries + white point (EDID 1.x bytes 0x19..0x23).
pub fn parse_chromaticity(edid: &[u8]) -> Option<Primaries> {
    if edid.len() < 35 {
        return None;
    }
    let rg_low = u32::from(edid[25]);
    let bw_low = u32::from(edid[26]);
    let coord = |msb: u8, lsb_bits: u32| -> f64 {
        f64::from((u32::from(msb) << 2) | (lsb_bits & 0x3)) / 1024.0
    };
    let p = Primaries {
        rx: coord(edid[27], rg_low >> 6),
        ry: coord(edid[28], rg_low >> 4),
        gx: coord(edid[29], rg_low >> 2),
        gy: coord(edid[30], rg_low),
        bx: coord(edid[31], bw_low >> 6),
        by: coord(edid[32], bw_low >> 4),
        wx: coord(edid[33], bw_low >> 2),
        wy: coord(edid[34], bw_low),
    };
    p.is_valid().then_some(p)
}

/// Decodes CTA-861.3 Desired Content Max Luminance / Frame-average luminance (`50 * 2^(CV/32)`).
fn decode_max_nits(cv: u8) -> Option<f64> {
    if cv == 0 {
        return None;
    }
    Some(50.0 * (f64::from(cv) / 32.0).exp2())
}

/// Decodes CTA-861.3 Desired Content Min Luminance (`MaxLum * (CV / 255)^2 / 100`).
fn decode_min_nits(cv: u8, max_nits: Option<f64>) -> Option<f64> {
    if cv == 0 {
        return None;
    }
    let max = max_nits?;
    let ratio = f64::from(cv) / 255.0;
    Some(max * ratio * ratio / 100.0)
}

fn parse_cta_hdr_block(ext: &[u8]) -> Option<HdrMetadata> {
    if ext.len() < 128 || ext[0] != 0x02 || ext[1] < 3 {
        return None;
    }
    let dtd_offset = usize::from(ext[2]).clamp(4, 127);
    let mut i = 4usize;
    while i < dtd_offset {
        let header = ext[i];
        let tag = (header >> 5) & 0x07;
        let len = usize::from(header & 0x1F);
        let start = i + 1;
        let Some(end) = start.checked_add(len) else {
            break;
        };
        if end > dtd_offset {
            break;
        }
        // Tag 7 = Use Extended Tag, Ext Tag 6 = HDR Static Metadata Data Block.
        // Byte `start + 2` is Supported Static Metadata Descriptor bitmask (bit 0 = Type 1).
        if tag == 7 && len >= 3 && ext[start] == 0x06 {
            let eotf_byte = ext[start + 1];
            let supports_type1 = (ext[start + 2] & 0x01) != 0;
            let max_nits = if supports_type1 && len >= 4 {
                decode_max_nits(ext[start + 3])
            } else {
                None
            };
            let max_avg = if supports_type1 && len >= 5 {
                decode_max_nits(ext[start + 4])
            } else {
                None
            };
            let min_nits = if supports_type1 && len >= 6 {
                decode_min_nits(ext[start + 5], max_nits)
            } else {
                None
            };
            return Some(HdrMetadata {
                eotfs: HdrEotfs {
                    sdr: (eotf_byte & 0x01) != 0,
                    traditional_hdr: (eotf_byte & 0x02) != 0,
                    st2084_pq: (eotf_byte & 0x04) != 0,
                    hlg: (eotf_byte & 0x08) != 0,
                },
                max_luminance_nits: max_nits,
                max_frame_avg_nits: max_avg,
                min_luminance_nits: min_nits,
            });
        }
        i = end;
    }
    None
}

fn srgb_primaries_warning(p: Primaries) -> Option<&'static str> {
    let close = |a: f64, b: f64| (a - b).abs() < 0.005;
    if close(p.rx, Primaries::SRGB.rx)
        && close(p.ry, Primaries::SRGB.ry)
        && close(p.gx, Primaries::SRGB.gx)
        && close(p.gy, Primaries::SRGB.gy)
        && close(p.bx, Primaries::SRGB.bx)
        && close(p.by, Primaries::SRGB.by)
    {
        Some("EDID reports exact sRGB primaries (wide-gamut panels sometimes report fake sRGB).")
    } else {
        None
    }
}

const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// Parses a raw EDID buffer (128-byte blocks) safely without leaking serial numbers.
pub fn parse_edid(raw: &[u8]) -> EdidInfo {
    if raw.len() < 128 || !raw.len().is_multiple_of(128) {
        return EdidInfo {
            status: "missing or truncated",
            blocks: raw.len() / 128,
            checksum_ok: false,
            edid_version: None,
            primaries: None,
            srgb_warning: None,
            hdr: None,
        };
    }
    let blocks = raw.len() / 128;
    let base = &raw[..128];
    if base[..8] != EDID_HEADER {
        return EdidInfo {
            status: "invalid header",
            blocks,
            checksum_ok: false,
            edid_version: None,
            primaries: None,
            srgb_warning: None,
            hdr: None,
        };
    }
    if !verify_block_checksum(base) {
        return EdidInfo {
            status: "invalid checksum",
            blocks,
            checksum_ok: false,
            edid_version: None,
            primaries: None,
            srgb_warning: None,
            hdr: None,
        };
    }
    let edid_version = Some(format!("{}.{}", base[18], base[19]));
    let primaries = parse_chromaticity(base);
    let srgb_warning = primaries.and_then(srgb_primaries_warning);

    let declared_blocks = 1usize + usize::from(base[126]);
    let mut ext_ok = blocks >= declared_blocks;
    let mut status = if ext_ok { "ok" } else { "truncated extension" };
    let mut hdr = None;
    for b in 1..blocks {
        let ext = &raw[b * 128..(b + 1) * 128];
        if !verify_block_checksum(ext) {
            ext_ok = false;
            status = "invalid extension checksum";
            continue;
        }
        if hdr.is_none() {
            if let Some(meta) = parse_cta_hdr_block(ext) {
                hdr = Some(meta);
            }
        }
    }

    EdidInfo {
        status,
        blocks,
        checksum_ok: ext_ok,
        edid_version,
        primaries,
        srgb_warning,
        hdr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix_checksum(block: &mut [u8; 128]) {
        block[127] = 0;
        let sum = block.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        block[127] = 0u8.wrapping_sub(sum);
    }

    fn encode_xy(block: &mut [u8; 128], xy: [u16; 8]) {
        let [rx, ry, gx, gy, bx, by, wx, wy] = xy;
        block[25] = (((rx & 3) << 6) | ((ry & 3) << 4) | ((gx & 3) << 2) | (gy & 3)) as u8;
        block[26] = (((bx & 3) << 6) | ((by & 3) << 4) | ((wx & 3) << 2) | (wy & 3)) as u8;
        block[27] = (rx >> 2) as u8;
        block[28] = (ry >> 2) as u8;
        block[29] = (gx >> 2) as u8;
        block[30] = (gy >> 2) as u8;
        block[31] = (bx >> 2) as u8;
        block[32] = (by >> 2) as u8;
        block[33] = (wx >> 2) as u8;
        block[34] = (wy >> 2) as u8;
    }

    #[test]
    fn parses_valid_edid_with_cta861_hdr10_metadata() {
        let mut base = [0u8; 128];
        base[..8].copy_from_slice(&EDID_HEADER);
        base[18] = 1;
        base[19] = 4;
        base[126] = 1; // 1 extension block follows
                       // Embed a fake numeric serial + 0xFF text descriptor to prove redaction.
        base[12..16].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        base[54..72].copy_from_slice(&[
            0x00, 0x00, 0x00, 0xFF, 0x00, b'S', b'N', b'1', b'2', b'3', b'4', b'\n', b' ', b' ',
            b' ', b' ', b' ', b' ',
        ]);
        // Wide-gamut QD-OLED-like primaries (not sRGB)
        encode_xy(&mut base, [706, 310, 244, 735, 150, 57, 320, 337]);
        fix_checksum(&mut base);

        let mut ext = [0u8; 128];
        ext[0] = 0x02; // CTA-861
        ext[1] = 0x03; // rev 3
        ext[2] = 11; // DTD offset -> 7 data bytes (4..11)
        ext[4] = (7 << 5) | 6; // Extended tag, len 6
        ext[5] = 0x06; // HDR Static Metadata
        ext[6] = 0x05; // SDR + ST.2084 PQ
        ext[7] = 0x01; // Static Metadata Type 1
        ext[8] = 138; // ~997 nits
        ext[9] = 96; // 400 nits
        ext[10] = 10; // low black
        fix_checksum(&mut ext);

        let mut raw = Vec::with_capacity(256);
        raw.extend_from_slice(&base);
        raw.extend_from_slice(&ext);

        let info = parse_edid(&raw);
        assert_eq!(info.status, "ok");
        assert!(info.checksum_ok);
        assert_eq!(info.edid_version.as_deref(), Some("1.4"));
        assert!(info.srgb_warning.is_none());
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("SN1234"));
        assert!(!json.to_ascii_lowercase().contains("serial"));
        let hdr = info.hdr.unwrap();
        assert!(hdr.eotfs.sdr && hdr.eotfs.st2084_pq && !hdr.eotfs.hlg);
        assert!(hdr.max_luminance_nits.unwrap() > 990.0);
        assert!((hdr.max_frame_avg_nits.unwrap() - 400.0).abs() < 1.0);
        assert!(hdr.min_luminance_nits.unwrap() < 0.1);
    }

    #[test]
    fn flags_invalid_header_checksum_extensions_and_fake_srgb() {
        // All-zero block has checksum 0 but invalid magic header.
        let zeros = [0u8; 128];
        let z = parse_edid(&zeros);
        assert_eq!(z.status, "invalid header");
        assert!(!z.checksum_ok);
        assert!(z.primaries.is_none());

        // Non-multiple of 128 must fail cleanly.
        assert_eq!(parse_edid(&[0u8; 130]).status, "missing or truncated");

        // Invalid checksum with valid magic header.
        let mut bad = [0xFFu8; 128];
        bad[..8].copy_from_slice(&EDID_HEADER);
        let info = parse_edid(&bad);
        assert_eq!(info.status, "invalid checksum");
        assert!(!info.checksum_ok);
        assert!(info.primaries.is_none());

        // Valid base + corrupt extension block must set checksum_ok = false.
        let mut base = [0u8; 128];
        base[..8].copy_from_slice(&EDID_HEADER);
        base[18] = 1;
        base[19] = 4;
        base[126] = 1;
        fix_checksum(&mut base);
        let mut raw = Vec::from(base);
        raw.extend_from_slice(&[0x55u8; 128]);
        let bad_ext = parse_edid(&raw);
        assert_eq!(bad_ext.status, "invalid extension checksum");
        assert!(!bad_ext.checksum_ok);

        // Missing Type-1 descriptor bit skips luminance decoding.
        let mut ext = [0u8; 128];
        ext[0] = 0x02;
        ext[1] = 0x03;
        ext[2] = 11;
        ext[4] = (7 << 5) | 6;
        ext[5] = 0x06;
        ext[6] = 0x04; // PQ
        ext[7] = 0x00; // Type 1 NOT supported
        ext[8] = 138;
        fix_checksum(&mut ext);
        let mut raw2 = Vec::from(base);
        raw2.extend_from_slice(&ext);
        let no_t1 = parse_edid(&raw2);
        assert!(no_t1.hdr.unwrap().max_luminance_nits.is_none());

        let mut srgb = [0u8; 128];
        srgb[..8].copy_from_slice(&EDID_HEADER);
        srgb[18] = 1;
        srgb[19] = 3;
        encode_xy(&mut srgb, [655, 338, 307, 614, 154, 61, 320, 337]);
        fix_checksum(&mut srgb);
        let ok = parse_edid(&srgb);
        assert_eq!(ok.status, "ok");
        assert!(ok.srgb_warning.is_some());
    }
}
