// SPDX-License-Identifier: GPL-3.0-only
//! Multi-region text encoding utilities (Big5 / GBK / EUC-KR / Shift-JIS / UTF-8 / UTF-16LE),
//! Simplified-to-Traditional Chinese conversion (Win32 `LCMapStringEx`), and app config dir helper.

use std::path::PathBuf;

use encoding_rs::{BIG5, EUC_KR, Encoding, GBK, SHIFT_JIS, UTF_8, UTF_16LE};

#[cfg(any(not(windows), test))]
mod zh_table;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EncodingChoice {
    #[default]
    Auto,
    Fixed(TextEncoding),
}

impl EncodingChoice {
    /// Reject unknown user-specified encodings instead of silently selecting Big5.
    pub fn try_from_name(raw: &str) -> Result<Self, String> {
        match raw.to_ascii_uppercase().as_str() {
            "AUTO" | "TW" | "BIG5" | "950" | "CN" | "GBK" | "936" | "KR" | "CP949" | "EUC-KR"
            | "949" | "JP" | "SJIS" | "SHIFT-JIS" | "932" | "UTF8" | "UTF-8" | "65001"
            | "UNICODE" | "UTF16" | "UTF-16" | "1200" => Ok(EncodingChoice::from_name(raw)),
            _ => Err(format!(
                "未知编码 {raw:?}，支持 auto/TW/CN/KR/JP/UTF8/Unicode"
            )),
        }
    }

    pub fn from_name(s: &str) -> Self {
        let up = s.trim().to_ascii_uppercase();
        if up.is_empty() || up == "AUTO" {
            Self::Auto
        } else {
            Self::Fixed(TextEncoding::from_name(&up))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TextEncoding {
    #[default]
    TW,
    CN,
    KR,
    JP,
    UTF8,
    Unicode,
}

impl TextEncoding {
    pub const ALL: [(usize, &'static str); 5] = [
        (0, "TW · Big5 (繁体)"),
        (1, "CN · GBK (简体)"),
        (2, "KR · CP949 (韩文)"),
        (3, "JP · Shift-JIS (日文)"),
        (4, "UTF-8"),
    ];

    pub const fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::TW,
            1 => Self::CN,
            2 => Self::KR,
            3 => Self::JP,
            4 => Self::UTF8,
            _ => Self::Unicode,
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::TW => 0,
            Self::CN => 1,
            Self::KR => 2,
            Self::JP => 3,
            Self::UTF8 | Self::Unicode => 4,
        }
    }

    pub fn from_name(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "TW" | "BIG5" | "950" => Self::TW,
            "CN" | "GBK" | "936" => Self::CN,
            "KR" | "CP949" | "EUC-KR" | "949" => Self::KR,
            "JP" | "SJIS" | "SHIFT-JIS" | "932" => Self::JP,
            "UTF8" | "UTF-8" | "65001" => Self::UTF8,
            "UNICODE" | "UTF16" | "UTF-16" | "1200" => Self::Unicode,
            _ => Self::TW,
        }
    }

    pub const fn short_name(self) -> &'static str {
        match self {
            Self::TW => "TW",
            Self::CN => "CN",
            Self::KR => "KR",
            Self::JP => "JP",
            Self::UTF8 => "UTF8",
            Self::Unicode => "Unicode",
        }
    }

    pub fn rs_encoding(self) -> &'static Encoding {
        match self {
            Self::TW => BIG5,
            Self::CN => GBK,
            Self::KR => EUC_KR,
            Self::JP => SHIFT_JIS,
            Self::UTF8 => UTF_8,
            Self::Unicode => UTF_16LE,
        }
    }

    /// Decodes bytes with this encoding and trims trailing `\0` characters.
    pub fn decode(self, bytes: &[u8]) -> String {
        if self == Self::UTF8 {
            return String::from_utf8_lossy(bytes)
                .trim_end_matches('\0')
                .to_owned();
        }
        let (cow, _, _) = self.rs_encoding().decode(bytes);
        cow.trim_end_matches('\0').to_owned()
    }

    /// Encodes a UTF-8 string into bytes using this encoding.
    pub fn encode(self, s: &str) -> Vec<u8> {
        if self == Self::UTF8 {
            return s.as_bytes().to_vec();
        }
        if self == Self::Unicode {
            let mut out = Vec::with_capacity(s.len() * 2);
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            return out;
        }
        let (cow, _, _) = self.rs_encoding().encode(s);
        cow.into_owned()
    }

    /// Returns `true` if `s` can be encoded without replacement characters.
    pub fn can_encode(self, s: &str) -> bool {
        if matches!(self, Self::UTF8 | Self::Unicode) {
            return true;
        }
        let (_, _, had_err) = self.rs_encoding().encode(s);
        !had_err
    }
}

/// PVF file names are always decoded/encoded with CP949 (EUC-KR superset).
pub fn decode_filename(bytes: &[u8]) -> String {
    TextEncoding::KR.decode(bytes)
}

pub fn encode_filename(name: &str) -> Vec<u8> {
    TextEncoding::KR.encode(name)
}

/// Only new directory names need to be encodable. Existing records keep their
/// original bytes, including spellings which the encoder cannot reconstruct.
pub(crate) fn encode_filename_lossless(name: &str) -> Result<Vec<u8>, String> {
    let (bytes, _, replaced) = EUC_KR.encode(name);
    if name.is_empty() || name.contains('\0') || replaced || decode_filename(&bytes) != name {
        return Err(format!("经典 PVF 文件路径无法用 CP949 无损保存: {name:?}"));
    }
    Ok(bytes.into_owned())
}

/// Returns `%APPDATA%\arad-forge` (or `$XDG_CONFIG_HOME/arad-forge` on non-Windows).
pub fn app_config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("arad-forge"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|dir| dir.join("arad-forge"))
    }
}

/// Maps Mainland-Traditional characters to common Taiwan DNF Big5 orthographic variants
/// (e.g. `項鏈` -> `項鍊`, `裡` -> `裏`, `台` -> `臺`).
pub fn to_taiwan_variants(source: &str) -> String {
    if source.is_ascii() {
        return source.to_owned();
    }
    let mut out = String::with_capacity(source.len());
    for ch in source.chars() {
        out.push(match ch {
            '鏈' => '鍊',
            '裡' => '裏',
            '台' => '臺',
            '钩' => '鉤',
            '后' => '後',
            other => other,
        });
    }
    out
}

#[cfg(windows)]
const LCMAP_TRADITIONAL_CHINESE: u32 = 0x0400_0000;
#[cfg(windows)]
const LCMAP_SIMPLIFIED_CHINESE: u32 = 0x0200_0000;

/// Converts Simplified/Traditional Chinese characters via Win32 `LCMapStringEx`,
/// returning the input unchanged on error.
#[cfg(windows)]
fn lcmap_chinese(source: &str, flags: u32) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LCMapStringEx(
            lp_locale_name: *const u16,
            dw_map_flags: u32,
            lp_src_str: *const u16,
            cch_src: i32,
            lp_dest_str: *mut u16,
            cch_dest: i32,
            lp_version_information: *const core::ffi::c_void,
            lp_reserved: *const core::ffi::c_void,
            sort_handle: isize,
        ) -> i32;
    }

    const ZH_CN: [u16; 6] = [
        b'z' as u16,
        b'h' as u16,
        b'-' as u16,
        b'C' as u16,
        b'N' as u16,
        0,
    ];

    if source.is_empty() {
        return String::new();
    }
    let src_u16: Vec<u16> = source.encode_utf16().collect();
    let Ok(src_len) = i32::try_from(src_u16.len()) else {
        return source.to_owned();
    };
    let mut dst_u16 = vec![0u16; src_u16.len()];
    // SAFETY: valid UTF-16 buffers, NUL-terminated locale name, null version/reserved pointers.
    let written = unsafe {
        LCMapStringEx(
            ZH_CN.as_ptr(),
            flags,
            src_u16.as_ptr(),
            src_len,
            dst_u16.as_mut_ptr(),
            src_len,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if written <= 0 {
        return source.to_owned();
    }
    let out_len = (written as usize).min(dst_u16.len());
    // cchSrc is explicit: a trailing NUL belongs to the input.
    String::from_utf16_lossy(&dst_u16[..out_len])
}

/// Maps every character found in a sorted one-to-one table, mirroring the
/// per-character behaviour of `LCMapStringEx` on platforms without it.
#[cfg(any(not(windows), test))]
fn map_chars(source: &str, table: &[(char, char)]) -> String {
    source
        .chars()
        .map(|ch| {
            table
                .binary_search_by_key(&ch, |&(from, _)| from)
                .map_or(ch, |index| table[index].1)
        })
        .collect()
}

/// Converts Simplified Chinese characters to Traditional Chinese via Win32 `LCMapStringEx`,
/// or a built-in character table on other platforms.
pub fn to_traditional(source: &str) -> String {
    #[cfg(windows)]
    {
        lcmap_chinese(source, LCMAP_TRADITIONAL_CHINESE)
    }
    #[cfg(not(windows))]
    {
        map_chars(source, zh_table::SIMPLIFIED_TO_TRADITIONAL)
    }
}

/// Converts Traditional / Taiwan-variant Chinese characters to Simplified Chinese via
/// Win32 `LCMapStringEx` (a built-in table elsewhere), normalizing Taiwan orthographic variants (`鍊`/`裏`/`臺`) first.
pub fn to_simplified(source: &str) -> String {
    if source.is_ascii() {
        return source.to_owned();
    }
    let mut pre = String::with_capacity(source.len());
    for ch in source.chars() {
        pre.push(match ch {
            '鍊' => '鏈',
            '裏' => '裡',
            '臺' => '台',
            other => other,
        });
    }
    #[cfg(windows)]
    {
        lcmap_chinese(&pre, LCMAP_SIMPLIFIED_CHINESE)
    }
    #[cfg(not(windows))]
    {
        map_chars(&pre, zh_table::TRADITIONAL_TO_SIMPLIFIED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zh_table::{SIMPLIFIED_TO_TRADITIONAL, TRADITIONAL_TO_SIMPLIFIED};

    #[test]
    fn chinese_tables_are_sorted_and_preserve_unmapped_text() {
        for table in [SIMPLIFIED_TO_TRADITIONAL, TRADITIONAL_TO_SIMPLIFIED] {
            assert!(table.windows(2).all(|w| w[0].0 < w[1].0));
            assert!(table.iter().all(|&(from, to)| from != to));
            assert_eq!(map_chars("A한あ𠀀\0", table), "A한あ𠀀\0");
        }
        assert_eq!(to_traditional("为众签钟着里干\0"), "為眾簽鐘著里干\0");
        assert_eq!(to_simplified("鍊裏臺砲著"), "链里台炮着");
    }

    // Compare raw mappings, not Taiwan search aliases. Check unmapped inputs
    // too: iterating only the pairs would miss omissions in either table.
    #[cfg(windows)]
    #[test]
    fn chinese_table_matches_windows() {
        for (flags, table) in [
            (LCMAP_TRADITIONAL_CHINESE, SIMPLIFIED_TO_TRADITIONAL),
            (LCMAP_SIMPLIFIED_CHINESE, TRADITIONAL_TO_SIMPLIFIED),
        ] {
            for ch in char::MIN..=char::MAX {
                let mut buf = [0; 4];
                let source = ch.encode_utf8(&mut buf);
                assert_eq!(
                    map_chars(source, table),
                    lcmap_chinese(source, flags),
                    "U+{:04X}, flags={flags:#x}",
                    ch as u32
                );
            }
        }
    }
}
