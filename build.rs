//! Puts `assets/icon.ico` and `VS_VERSION_INFO` into the executable.
//!
//! The linker of the MSVC toolchain takes compiled resource files (`.res`) directly, so the
//! file is written here instead of with `rc.exe`. A check on another system only runs the
//! code below and never links.

use std::path::PathBuf;
use std::{env, fs};

const ICON: &str = "assets/icon.ico";
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const LANG_EN_US: u16 = 0x0409;

fn main() {
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let var = |name: &str| env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let ico = fs::read(ICON).expect("assets/icon.ico cannot be read");
    let version = var("CARGO_PKG_VERSION");
    let res = resources(&ico, &version).expect("assets/icon.ico is not a valid icon file");
    let out = PathBuf::from(var("OUT_DIR")).join("icon.res");
    fs::write(&out, res).expect("icon.res cannot be written");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

/// One icon resource per image of the file, the group that names them, and `VS_VERSION_INFO`.
fn resources(ico: &[u8], pkg_version: &str) -> Option<Vec<u8>> {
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
        let end = offset.checked_add(size)?;
        let id = i + 1;
        entry(&mut res, RT_ICON, id, 0x1010, ico.get(offset..end)?);
        // The directory entry of the file, with the resource id in place of the offset.
        group.extend_from_slice(ico.get(at..at + 12)?);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);

    let ver = version_info(pkg_version);
    entry(&mut res, RT_VERSION, 1, 0x0030, &ver);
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

fn push_utf16_z(out: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16().chain(Some(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

fn align4(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Encodes a standard `VS_VERSIONINFO` block (binary value + children, 4-byte aligned).
fn version_block(key: &str, value_bytes: &[u8], is_text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::new();
    let val_len = if is_text {
        (value_bytes.len() / 2) as u16
    } else {
        value_bytes.len() as u16
    };
    b.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    b.extend_from_slice(&val_len.to_le_bytes());
    b.extend_from_slice(&(if is_text { 1u16 } else { 0u16 }).to_le_bytes());
    push_utf16_z(&mut b, key);
    align4(&mut b);
    if !value_bytes.is_empty() {
        b.extend_from_slice(value_bytes);
        align4(&mut b);
    }
    for c in children {
        align4(&mut b);
        b.extend_from_slice(c);
    }
    let total = b.len() as u16;
    b[0..2].copy_from_slice(&total.to_le_bytes());
    b
}

fn parse_version_tuple(v: &str) -> (u16, u16, u16, u16) {
    let mut parts = v
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(1),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn version_info(pkg_version: &str) -> Vec<u8> {
    let (maj, min, pat, bld) = parse_version_tuple(pkg_version);
    let ver_str = format!("{maj}.{min}.{pat}.{bld}");
    let mut ffi = Vec::with_capacity(52);
    let push_u32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    push_u32(&mut ffi, 0xFEEF_04BD); // dwSignature
    push_u32(&mut ffi, 0x0001_0000); // dwStrucVersion
    push_u32(&mut ffi, (u32::from(maj) << 16) | u32::from(min)); // dwFileVersionMS
    push_u32(&mut ffi, (u32::from(pat) << 16) | u32::from(bld)); // dwFileVersionLS
    push_u32(&mut ffi, (u32::from(maj) << 16) | u32::from(min)); // dwProductVersionMS
    push_u32(&mut ffi, (u32::from(pat) << 16) | u32::from(bld)); // dwProductVersionLS
    push_u32(&mut ffi, 0x0000_003F); // dwFileFlagsMask
    push_u32(&mut ffi, 0); // dwFileFlags
    push_u32(&mut ffi, 0x0004_0004); // VOS_NT_WINDOWS32
    push_u32(&mut ffi, 0x0000_0001); // VFT_APP
    push_u32(&mut ffi, 0); // dwFileSubtype
    push_u32(&mut ffi, 0); // dwFileDateMS
    push_u32(&mut ffi, 0); // dwFileDateLS

    let str_entries: Vec<Vec<u8>> = [
        ("CompanyName", "Colorway"),
        (
            "FileDescription",
            "Colorway — HDR, GPU Color, ICC & Monitor Profile Manager",
        ),
        ("FileVersion", ver_str.as_str()),
        ("InternalName", "Colorway"),
        ("LegalCopyright", "MIT License — Colorway contributors"),
        ("OriginalFilename", "Colorway.exe"),
        ("ProductName", "Colorway"),
        ("ProductVersion", pkg_version),
    ]
    .into_iter()
    .map(|(k, v)| {
        let mut vb = Vec::new();
        push_utf16_z(&mut vb, v);
        version_block(k, &vb, true, &[])
    })
    .collect();

    let string_table = version_block("040904B0", &[], true, &str_entries);
    let string_file_info = version_block("StringFileInfo", &[], true, &[string_table]);

    let mut trans = Vec::with_capacity(4);
    trans.extend_from_slice(&LANG_EN_US.to_le_bytes());
    trans.extend_from_slice(&0x04B0u16.to_le_bytes()); // Unicode codepage
    let var_trans = version_block("Translation", &trans, false, &[]);
    let var_file_info = version_block("VarFileInfo", &[], true, &[var_trans]);

    version_block(
        "VS_VERSION_INFO",
        &ffi,
        false,
        &[string_file_info, var_file_info],
    )
}
