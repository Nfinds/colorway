use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const MAX_B64_BYTES: usize = 16 * 1024;

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    if s.len() > MAX_B64_BYTES {
        return Err("base64 input too large".into());
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let chunks = bytes.as_chunks::<4>().0;
    for (ci, chunk) in chunks.iter().enumerate() {
        let mut vals = [0u32; 4];
        let mut pad = 0usize;
        let mut saw_pad = false;
        for (idx, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                if idx < 2 || ci + 1 != chunks.len() {
                    return Err("invalid base64 padding".into());
                }
                saw_pad = true;
                pad += 1;
                vals[idx] = 0;
            } else if saw_pad {
                return Err("invalid base64 padding".into());
            } else if let Some(v) = b64_val(b) {
                vals[idx] = v as u32;
            } else {
                return Err("invalid base64 character".into());
            }
        }
        if pad > 2 {
            return Err("invalid base64 padding".into());
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push(((triple >> 16) & 0xFF) as u8);
        if pad < 2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Encrypts a UTF-8 string using Windows DPAPI (CurrentUser scope) and encodes as Base64.
/// Compatible with existing C# MonitorProfile `ApiKeyProtected` entries.
pub fn protect(text: &str) -> Result<String, String> {
    let mut bytes = text.as_bytes().to_vec();
    let cb_data = u32::try_from(bytes.len()).map_err(|_| "DPAPI input too large".to_string())?;
    // Description of the stored key; kept so entries of older versions stay alike.
    let desc: Vec<u16> = "MonitorProfile Jellyfin\0".encode_utf16().collect();
    let input = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let res = unsafe {
        match CryptProtectData(
            &input,
            PCWSTR(desc.as_ptr()),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        ) {
            Err(e) => Err(format!("DPAPI protect failed: {e}")),
            Ok(()) if output.pbData.is_null() => Err("DPAPI returned null buffer".into()),
            Ok(()) => {
                let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
                let encoded = base64_encode(slice);
                let _ = LocalFree(HLOCAL(output.pbData as _));
                Ok(encoded)
            }
        }
    };
    crate::winutil::zero_bytes(&mut bytes);
    res
}

/// Decrypts a Base64 DPAPI blob back into a UTF-8 string.
pub fn unprotect(b64: &str) -> Option<String> {
    let mut raw = base64_decode(b64).ok()?;
    let cb_data = u32::try_from(raw.len()).ok()?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: raw.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let res = unsafe {
        if CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .is_err()
            || output.pbData.is_null()
        {
            None
        } else {
            let slice = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let copy = slice.to_vec();
            crate::winutil::zero_bytes(slice);
            let _ = LocalFree(HLOCAL(output.pbData as _));
            match String::from_utf8(copy) {
                Ok(s) => Some(s),
                Err(e) => {
                    let mut bad = e.into_bytes();
                    crate::winutil::zero_bytes(&mut bad);
                    None
                }
            }
        }
    };
    crate::winutil::zero_bytes(&mut raw);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        for s in [
            "",
            "a",
            "ab",
            "abc",
            "MonitorProfile Jellyfin API Key 12345!",
        ] {
            let enc = base64_encode(s.as_bytes());
            let dec = base64_decode(&enc).unwrap();
            assert_eq!(dec, s.as_bytes());
        }
    }

    #[test]
    fn dpapi_roundtrip() {
        let secret = "test-jellyfin-token-abc123";
        let blob = protect(secret).unwrap();
        assert_eq!(unprotect(&blob).as_deref(), Some(secret));
    }

    #[test]
    fn base64_rejects_invalid_padding() {
        for bad in ["AB=C", "====", "=AAA", "AA=A", "AA==AAAA", "A==="] {
            assert!(base64_decode(bad).is_err(), "should reject {bad}");
        }
    }
}
