//! Puts `assets/icon.ico` into the executable as its file icon.
//!
//! The linker of the MSVC toolchain takes compiled resource files (`.res`) directly, so the
//! file is written here instead of with `rc.exe`. A check on another system only runs the
//! code below and never links.

use std::path::PathBuf;
use std::{env, fs};

const ICON: &str = "assets/icon.ico";
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const LANG_EN_US: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed=build.rs");
    let var = |name: &str| env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let ico = fs::read(ICON).expect("assets/icon.ico cannot be read");
    let res = resources(&ico).expect("assets/icon.ico is not an icon file");
    let out = PathBuf::from(var("OUT_DIR")).join("icon.res");
    fs::write(&out, res).expect("icon.res cannot be written");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// One icon resource per image of the file, and the group that names them.
fn resources(ico: &[u8]) -> Option<Vec<u8>> {
    let word = |at: usize| Some(u16::from_le_bytes(ico.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?));

    let count = word(4)?;
    // A `.res` file starts with an empty entry.
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, &[]);

    let mut group = Vec::new();
    for value in [0u16, 1, count] {
        group.extend_from_slice(&value.to_le_bytes());
    }
    for i in 0..count {
        let at = 6 + 16 * usize::from(i);
        let size = long(at + 8)? as usize;
        let offset = long(at + 12)? as usize;
        let id = i + 1;
        entry(
            &mut res,
            RT_ICON,
            id,
            0x1010,
            ico.get(offset..offset + size)?,
        );
        // The directory entry of the file, with the resource id in place of the offset.
        group.extend_from_slice(ico.get(at..at + 12)?);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);
    Some(res)
}

/// A resource with numeric type and name, padded to four bytes.
fn entry(res: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    let language = if kind == 0 { 0 } else { LANG_EN_US };
    res.extend_from_slice(&(data.len() as u32).to_le_bytes());
    res.extend_from_slice(&32u32.to_le_bytes());
    for value in [0xFFFF, kind, 0xFFFF, name] {
        res.extend_from_slice(&value.to_le_bytes());
    }
    res.extend_from_slice(&0u32.to_le_bytes()); // data version
    res.extend_from_slice(&flags.to_le_bytes());
    res.extend_from_slice(&language.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // version
    res.extend_from_slice(&0u32.to_le_bytes()); // characteristics
    res.extend_from_slice(data);
    res.resize(res.len().next_multiple_of(4), 0);
}
