// SPDX-License-Identifier: GPL-3.0-only
//! Archive rendering, Inspector metadata formatting, and parallel decompile benchmarks
//! for `Source`.

use std::collections::HashSet;
use std::time::Instant;

use rayon::prelude::*;

use crate::core::archive::classic::compiler::decompile_compat;
use crate::core::archive::classic::parser::decompile_structured;
use crate::core::archive::crypto::{CLASSIC_XOR_KEY, read_i32_le};
use crate::core::archive::nkpi::decompiler::{
    LinkResolver, decompile as nkpi_decompile, decompile_compatible_nkpi, decompile_tokens,
    decompile_with_links as nkpi_decompile_links, is_nkpi_script, split_token_stream,
};
use crate::core::archive::source::Source;
use crate::core::catalog::dict::{categorize_path, get_prase_dic, is_classic_script_magic};
use crate::core::media::ani::{decode_binary_ani, encode_binary_ani};
use crate::core::text::TextEncoding;
use crate::core::text::mixed::{DecodedText, TextCodec, decode_text_file_while};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum DecompileMode {
    Structured,
    Compatible,
    NkpiTokens,
}

#[derive(Clone, Debug)]
pub enum Rendered {
    Script {
        text: String,
        notes: Vec<(String, String)>,
    },
    Text {
        text: String,
        lossless: bool,
        note: Option<String>,
    },
    Hex,
    TooLarge(String),
    Empty,
}

impl Rendered {
    pub(crate) fn compiled_ani_text(&self) -> Option<&str> {
        match self {
            Self::Text {
                text,
                lossless: true,
                note,
            } if note.as_deref() == Some(COMPILED_ANI_NOTE) => Some(text),
            _ => None,
        }
    }
}

impl Source {
    pub fn summary(&self) -> String {
        match self {
            Self::Classic(p) => format!("经典 PVF · 文件数 {} · 版本 {}", p.files.len(), p.version),
            Self::Legacy(a) => format!("{} · 文件数 {}", a.format_name(), a.file_count),
            Self::Nkpi(a) => format!(
                "NKPI 容器 · 文件数 {} · 分组 {}{}",
                a.file_count,
                a.group_count,
                if a.layout_ok {
                    ""
                } else {
                    " · 布局校验不一致"
                }
            ),
            Self::Protected(a) => format!(
                "分段保护 PVF · 文件数 {} · 分组 {} · 分段 {}{}",
                a.records.len(),
                a.group_count,
                a.segment_count(),
                if a.layout_ok {
                    ""
                } else {
                    " · 布局校验不一致"
                }
            ),
            Self::Npk(a) => format!("NPK 封包 · 条目数 {}", a.entries.len()),
        }
    }

    pub fn source_info(&self) -> Vec<(String, String)> {
        match self {
            Self::Classic(p) => {
                let guid_hex: String = p.guid.iter().map(|b| format!("{b:02X}")).collect();
                let key_label = if p.xor_key == CLASSIC_XOR_KEY {
                    "0x81A79011（标准）"
                } else {
                    "0（早期变体）"
                };
                let enc_label = if p.encoding_auto {
                    if let Some(sec) = p.secondary_encoding {
                        format!(
                            "自动 {} + {}（混合解码）",
                            p.encoding.short_name(),
                            sec.short_name()
                        )
                    } else {
                        format!("自动 {}", p.encoding.short_name())
                    }
                } else {
                    format!("手动 {}", p.encoding.short_name())
                };
                vec![
                    ("格式".into(), "经典 PVF（GUID 头）".into()),
                    ("编码".into(), enc_label),
                    ("注释编码".into(), p.comment_encoding.short_name().into()),
                    ("加密常量".into(), key_label.into()),
                    ("版本号".into(), p.version.to_string()),
                    ("GUID".into(), guid_hex),
                ]
            }
            Self::Legacy(a) => {
                let enc_label = if a.encoding_auto {
                    format!("自动识别为 {}", a.encoding.short_name())
                } else {
                    format!("手动指定 {}", a.encoding.short_name())
                };
                vec![
                    ("格式".into(), a.format_name().into()),
                    ("编码".into(), enc_label),
                    ("注释编码".into(), a.comment_encoding.short_name().into()),
                    ("文件数".into(), a.file_count.to_string()),
                    ("树校验".into(), format!("{:08X}", a.tree_checksum)),
                    ("脚本形式".into(), "纯文本（按编码显示）".into()),
                ]
            }
            Self::Nkpi(a) => vec![
                ("格式".into(), "NKPI 容器（S4A21/17.x/18.x）".into()),
                (
                    "编码".into(),
                    if a.encoding_auto {
                        format!(
                            "自动 {}（封包 CP{}）",
                            a.ansi_encoding.short_name(),
                            a.codepage
                        )
                    } else {
                        format!(
                            "手动 {}（封包 CP{}）",
                            a.ansi_encoding.short_name(),
                            a.codepage
                        )
                    },
                ),
                ("文件数".into(), a.file_count.to_string()),
                ("分组数".into(), a.group_count.to_string()),
                ("guard".into(), if a.has_guard { "有" } else { "无" }.into()),
                (
                    "布局校验".into(),
                    if a.layout_ok { "通过" } else { "不一致" }.into(),
                ),
            ],
            Self::Protected(a) => {
                let cfg_hex: String = a.config_key.iter().map(|b| format!("{b:02X}")).collect();
                let enc_label = if a.encoding_auto {
                    format!(
                        "自动 {}（封包 CP{}）",
                        a.ansi_encoding.short_name(),
                        a.codepage
                    )
                } else {
                    format!(
                        "手动 {}（封包 CP{}）",
                        a.ansi_encoding.short_name(),
                        a.codepage
                    )
                };
                vec![
                    ("格式".into(), "分段保护 PVF（34.x/110）".into()),
                    ("编码".into(), enc_label),
                    ("文件数".into(), a.records.len().to_string()),
                    ("分组数".into(), a.group_count.to_string()),
                    ("分段数".into(), a.segment_count().to_string()),
                    (
                        "布局校验".into(),
                        if a.layout_ok { "通过" } else { "不一致" }.into(),
                    ),
                    ("密钥来源".into(), a.key_source.clone()),
                    ("CONFIG_KEY".into(), cfg_hex),
                ]
            }
            Self::Npk(a) => vec![
                ("格式".into(), "NeoplePack_Bill (NPK)".into()),
                ("条目数".into(), a.entries.len().to_string()),
            ],
        }
    }

    /// Renders already-read bytes `data` for display (avoids re-reading/decrypting the entry).
    pub fn render_bytes(
        &self,
        path_lower: &str,
        data: &[u8],
        mode: DecompileMode,
        auto_links: bool,
    ) -> Rendered {
        if data.is_empty() && !matches!(self, Self::Nkpi(_) | Self::Protected(_)) {
            return Rendered::Empty;
        }

        match self {
            Self::Classic(pack) => {
                if is_classic_script_magic(data) {
                    match mode {
                        DecompileMode::Compatible => {
                            let text = decompile_compat(
                                &pack.strtable,
                                &pack.strview,
                                data,
                                data.len(),
                                auto_links,
                            );
                            Rendered::Script {
                                text,
                                notes: Vec::new(),
                            }
                        }
                        DecompileMode::Structured | DecompileMode::NkpiTokens => {
                            let (text, notes) = decompile_structured(
                                path_lower,
                                &pack.strtable,
                                &pack.strview,
                                data,
                                data.len(),
                                auto_links,
                            );
                            Rendered::Script { text, notes }
                        }
                    }
                } else if self.is_compiled_ani_entry(path_lower, data) {
                    decode_binary_ani(data).map_or(Rendered::Hex, |text| Rendered::Text {
                        text,
                        lossless: true,
                        note: Some(COMPILED_ANI_NOTE.into()),
                    })
                } else if is_text_like_ext(path_lower) || looks_like_plain_text(data) {
                    render_plain_text(path_lower, data, self.text_codec())
                } else {
                    Rendered::Hex
                }
            }
            Self::Nkpi(arc) => render_nkpi_or_protected(
                path_lower,
                data,
                arc.find(path_lower).map(|entry| entry.data_type),
                mode,
                auto_links,
                |idx| arc.resolve_string(idx),
                || arc.has_string_links(),
                |id, key| arc.lookup_string_link(id, key),
                |path, plain| arc.repair_text_entry(path, plain),
                "已还原误转码的韩文。切换至手动编码可查看和编辑原文。",
            ),
            Self::Protected(arc) => render_nkpi_or_protected(
                path_lower,
                data,
                arc.find(path_lower).map(|r| r.data_type as i32),
                mode,
                auto_links,
                |idx| arc.resolve_string(idx),
                || arc.has_string_links(),
                |id, key| arc.lookup_string_link(id, key),
                |path, plain| arc.repair_text_entry(path, plain),
                "已还原误转码的韩文。切换至手动编码可查看和编辑原文。",
            ),
            Self::Legacy(_) => {
                if !is_text_like_ext(path_lower) && !looks_like_plain_text(data) {
                    return Rendered::Hex;
                }
                render_plain_text(path_lower, data, self.text_codec())
            }
            Self::Npk(_) => Rendered::Hex,
        }
    }

    pub(crate) fn encode_entry_text(
        &self,
        path: &str,
        text: &str,
        original: &[u8],
    ) -> Result<Vec<u8>, String> {
        let is_utf16_entry = matches!(
            self,
            Self::Nkpi(archive) if archive.find(path).is_some_and(|e| e.data_type == 3)
        ) || matches!(
            self,
            Self::Protected(archive) if archive.find(path).is_some_and(|r| r.data_type == 3)
        );
        if is_utf16_entry {
            let (original_text, invalid) = encoding_rs::UTF_16LE.decode_with_bom_removal(original);
            if invalid {
                return Err("当前文件包含无效的 UTF-16LE 字节".into());
            }
            let trimmed = original_text.trim_end_matches('\0');
            let repaired = match self {
                Self::Nkpi(archive) => archive.repair_text_entry(path, trimmed).is_some(),
                Self::Protected(archive) => archive.repair_text_entry(path, trimmed).is_some(),
                _ => false,
            };
            if repaired {
                return Err(
                    "当前文件处于韩文误转码自动修复模式，请先切换至手动编码后再编辑".into(),
                );
            }
            let suffix = original_text.len() - trimmed.len();
            let mut out = Vec::new();
            if original.starts_with(&[0xff, 0xfe]) {
                out.extend_from_slice(&[0xff, 0xfe]);
            }
            out.extend(crate::core::text::TextEncoding::Unicode.encode(text));
            out.resize(out.len() + 2 * suffix, 0);
            return Ok(out);
        }
        if self.is_compiled_ani_entry(path, original) {
            return encode_binary_ani(original, text);
        }
        crate::core::text::mixed::encode_text_file(path, text, self.text_codec(), original)
    }

    fn is_compiled_ani_entry(&self, path: &str, data: &[u8]) -> bool {
        matches!(self, Self::Classic(_)) && is_compiled_ani_candidate(path, data)
    }

    /// Reads and renders `path_lower` for display.
    pub fn render(&self, path_lower: &str, mode: DecompileMode, auto_links: bool) -> Rendered {
        let data = self.read_file(path_lower);
        self.render_bytes(path_lower, &data, mode, auto_links)
    }

    /// Parallel decompile throughput benchmark: returns `(decompiled_files, output_bytes, elapsed_ms)`.
    pub fn bench_decompile_all(&self) -> (usize, usize, f64) {
        let t0 = Instant::now();
        let (files, bytes) = match self {
            Self::Classic(pack) => (0..pack.files.len())
                .into_par_iter()
                .map_init(Vec::<u8>::new, |scratch, idx| {
                    if !pack.is_file_script(idx) {
                        return (0usize, 0usize);
                    }
                    pack.with_file_data(idx, scratch, |data| {
                        let s = decompile_compat(
                            &pack.strtable,
                            &pack.strview,
                            data,
                            data.len(),
                            false,
                        );
                        (1usize, s.len())
                    })
                })
                .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
            Self::Nkpi(arc) => {
                let mut by_group: Vec<Vec<usize>> = vec![Vec::new(); arc.groups.len()];
                for (ei, e) in arc.entries.iter().enumerate() {
                    if e.data_type == 1 && e.data_size > 0 && e.chunk_index < by_group.len() {
                        by_group[e.chunk_index].push(ei);
                    }
                }
                (0..arc.groups.len())
                    .into_par_iter()
                    .map(|gi| {
                        if by_group[gi].is_empty() {
                            return (0usize, 0usize);
                        }
                        let chunk = arc.decompress_chunk_uncached(gi);
                        let mut fcnt = 0usize;
                        let mut bcnt = 0usize;
                        for &ei in &by_group[gi] {
                            let e = &arc.entries[ei];
                            let slice = if let Some(edited) = arc.edits.get(&ei) {
                                Some(edited.as_slice())
                            } else {
                                let end = e.data_offset.saturating_add(e.data_size);
                                chunk.as_deref().and_then(|c| c.get(e.data_offset..end))
                            };
                            if let Some(bytes) = slice
                                && let Some(s) = nkpi_decompile(bytes, |id| arc.resolve_string(id))
                            {
                                fcnt += 1;
                                bcnt += s.len();
                            }
                        }
                        (fcnt, bcnt)
                    })
                    .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
            }
            Self::Protected(arc) => {
                let mut by_group: Vec<Vec<usize>> = vec![Vec::new(); arc.groups.len()];
                for (ei, r) in arc.records.iter().enumerate() {
                    let g = r.group_index as usize;
                    if r.data_type == 1
                        && (r.data_size > 0 || arc.edits.contains_key(&ei))
                        && g < by_group.len()
                    {
                        by_group[g].push(ei);
                    }
                }
                (0..arc.groups.len())
                    .into_par_iter()
                    .map(|gi| {
                        if by_group[gi].is_empty() {
                            return (0usize, 0usize);
                        }
                        let chunk = arc.read_body_uncached(gi).ok();
                        let mut fcnt = 0usize;
                        let mut bcnt = 0usize;
                        for &ei in &by_group[gi] {
                            let r = arc.records[ei];
                            let slice = if let Some(edited) = arc.edits.get(&ei) {
                                Some(edited.as_slice())
                            } else {
                                let start = r.data_offset as usize;
                                let end = start.saturating_add(r.data_size as usize);
                                chunk.as_deref().and_then(|c| c.get(start..end))
                            };
                            if let Some(bytes) = slice
                                && let Some(s) = nkpi_decompile(bytes, |id| arc.resolve_string(id))
                            {
                                fcnt += 1;
                                bcnt += s.len();
                            }
                        }
                        (fcnt, bcnt)
                    })
                    .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
            }
            _ => (0, 0),
        };
        (files, bytes, t0.elapsed().as_secs_f64() * 1000.0)
    }

    /// Builds file metadata rows for the right-hand Inspector panel using already-read `raw`.
    pub fn file_info_rows_from_bytes(&self, path_lower: &str, raw: &[u8]) -> Vec<(String, String)> {
        let size = self.entry_size(path_lower).unwrap_or(raw.len());
        let data_type = match self {
            Self::Nkpi(a) => a.find(path_lower).map(|e| e.data_type),
            Self::Protected(a) => a.find(path_lower).map(|r| r.data_type as i32),
            _ => None,
        };
        let is_script =
            !raw.is_empty() && !matches!(data_type, Some(2..=4)) && self.is_script_bytes(raw);
        let type_str = if is_script {
            "脚本"
        } else if data_type == Some(3) {
            "UTF-16LE 文本"
        } else {
            guess_file_type(path_lower)
        };
        let modified = match self {
            Self::Classic(p) => p.get_file(path_lower).is_some_and(|f| f.modified),
            Self::Legacy(a) => a.is_modified(path_lower),
            Self::Nkpi(a) => a.is_modified(path_lower),
            Self::Protected(a) => a.is_modified(path_lower),
            _ => false,
        };

        let script_name = self.script_name_from_bytes_typed(path_lower, raw, data_type);
        let mut rows = vec![
            ("路径".into(), path_lower.to_owned()),
            ("分类".into(), categorize_path(path_lower).to_owned()),
            ("大小".into(), format!("{size} B")),
            ("类型".into(), type_str.to_owned()),
            (
                "脚本名称".into(),
                script_name.unwrap_or_else(|| "—".to_owned()),
            ),
            (
                "修改状态".into(),
                if modified {
                    "已修改（会话内）"
                } else {
                    "未修改"
                }
                .to_owned(),
            ),
        ];

        if let Self::Classic(pack) = self
            && let Some(file) = pack.get_file(path_lower)
        {
            rows.push(("数据校验".into(), format!("{:08X}", file.checksum)));
            rows.push(("文件名校验".into(), format!("{:08X}", file.name_hash)));
            rows.push(("数据偏移".into(), format!("0x{:08X}", file.offset)));
        }
        if !matches!(self, Self::Npk(_)) {
            let lst_display = match self.lookup_lst_code(path_lower) {
                Some(hit) => format!("{}（{}）", hit.formatted_codes(), hit.lst_path),
                None => "—".into(),
            };
            rows.push(("lst 代码".into(), lst_display));
        }
        rows
    }

    pub fn file_info_rows(&self, path_lower: &str) -> Vec<(String, String)> {
        let size = self.entry_size(path_lower).unwrap_or(0);
        let data = if size > 0 && size <= 1024 * 1024 {
            self.read_file(path_lower)
        } else {
            Vec::new()
        };
        self.file_info_rows_from_bytes(path_lower, &data)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_nkpi_or_protected(
    path_lower: &str,
    data: &[u8],
    data_type: Option<i32>,
    mode: DecompileMode,
    auto_links: bool,
    resolve: impl Fn(i32) -> String,
    has_links: impl FnOnce() -> bool,
    lookup_link: impl Fn(i32, &str) -> Option<String>,
    repair_text: impl Fn(&str, &str) -> Option<String>,
    repair_note: &str,
) -> Rendered {
    if matches!(data_type, Some(2 | 4)) {
        return Rendered::Hex;
    }
    if data_type == Some(3) {
        let (plain, invalid) = encoding_rs::UTF_16LE.decode_with_bom_removal(data);
        let plain = plain.trim_end_matches('\0');
        if !invalid && let Some(text) = repair_text(path_lower, plain) {
            return Rendered::Text {
                text,
                lossless: false,
                note: Some(repair_note.to_owned()),
            };
        }
        return Rendered::Text {
            text: plain.to_owned(),
            lossless: !invalid,
            note: None,
        };
    }
    let is_token_script = data_type == Some(1) || is_nkpi_script(data);
    if is_token_script && mode == DecompileMode::NkpiTokens {
        if let Some(limited) = nkpi_script_preview_limit(data) {
            return limited;
        }
        return decompile_tokens(data, resolve).map_or(Rendered::Hex, |text| Rendered::Script {
            text,
            notes: Vec::new(),
        });
    }
    // An empty type-1 stream has no structured preview. Keep its script
    // identity for export and explicit import after deleting the last tag.
    let empty_script = data_type == Some(1)
        && data.len() <= 2
        && split_token_stream(data).is_some_and(|(_, tokens)| tokens.is_empty());
    if is_token_script && (mode == DecompileMode::Compatible || empty_script) {
        if let Some(limited) = nkpi_script_preview_limit(data) {
            return limited;
        }
        return decompile_compatible_nkpi(data, resolve).map_or(Rendered::Hex, |text| {
            Rendered::Script {
                text,
                notes: Vec::new(),
            }
        });
    }
    if data.is_empty() {
        return Rendered::Empty;
    }
    let enable_links = auto_links && has_links();
    let link_opt = enable_links.then_some(&lookup_link as &dyn Fn(i32, &str) -> Option<String>);
    if data_type == Some(1) && !is_nkpi_script(data) && split_token_stream(data).is_some() {
        if let Some(limited) = nkpi_script_preview_limit(data) {
            return limited;
        }
        return nkpi_decompile_links(data, resolve, link_opt, auto_links).map_or(
            Rendered::Hex,
            |text| Rendered::Script {
                text,
                notes: Vec::new(),
            },
        );
    }
    render_nkpi_dialect(path_lower, data, resolve, link_opt, auto_links)
}

fn render_nkpi_dialect<F: Fn(i32) -> String>(
    path_lower: &str,
    data: &[u8],
    resolve: F,
    resolve_link: Option<LinkResolver<'_>>,
    auto_links: bool,
) -> Rendered {
    if is_nkpi_script(data) {
        if let Some(limited) = nkpi_script_preview_limit(data) {
            return limited;
        }
        if crate::core::archive::classic::tables::is_lst_file_path(path_lower)
            && !crate::core::archive::classic::tables::is_non_file_index_lst(path_lower)
            && let Some(text) = super::nkpi::decompiler::decompile_registry(data, &resolve)
        {
            return Rendered::Script {
                text,
                notes: Vec::new(),
            };
        }
        let Some(text) = nkpi_decompile_links(data, &resolve, resolve_link, auto_links) else {
            return Rendered::Hex;
        };

        let mut notes = Vec::new();
        if let Some(dic) = get_prase_dic(path_lower) {
            let mut seen = HashSet::new();
            let start = if is_classic_script_magic(data) { 2 } else { 0 };
            let mut i = start;
            while i + 4 < data.len() {
                if data[i] == 3 || data[i] == 4 {
                    let v = read_i32_le(data, i + 1);
                    let nm = resolve(v);
                    if !nm.is_empty()
                        && seen.insert(nm.clone())
                        && let Some(info) = dic.get(&nm)
                        && !info.description.is_empty()
                    {
                        notes.push((nm, info.description.clone()));
                    }
                }
                i += 5;
            }
        }
        Rendered::Script { text, notes }
    } else {
        Rendered::Hex
    }
}

fn nkpi_script_preview_limit(data: &[u8]) -> Option<Rendered> {
    (data.len() > 8 * 1024 * 1024).then(|| {
        Rendered::TooLarge(format!(
            "该文件为 {} MB 的脚本数据，预览反编译已跳过；请用「导出」下载反编译文本或原始字节",
            data.len() / 1024 / 1024
        ))
    })
}

pub(crate) fn is_compiled_ani_candidate(path: &str, data: &[u8]) -> bool {
    path.ends_with(".ani")
        && !data.is_empty()
        && !is_classic_script_magic(data)
        && !looks_like_plain_text(data)
}

pub fn looks_like_plain_text(data: &[u8]) -> bool {
    if data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]) {
        return true;
    }
    let sample = &data[..data.len().min(512)];
    if sample.is_empty() || sample.contains(&0) {
        return false;
    }
    let ok = sample
        .iter()
        .filter(|&&b| b >= 0x20 || matches!(b, b'\t' | b'\r' | b'\n'))
        .count();
    ok * 10 >= sample.len() * 9
}

fn render_plain_text(path: &str, data: &[u8], codec: TextCodec) -> Rendered {
    render_plain_text_while(path, data, codec, || true).expect("unconditional render")
}

pub(crate) fn render_plain_text_while(
    path: &str,
    data: &[u8],
    codec: TextCodec,
    active: impl Fn() -> bool + Sync,
) -> Option<Rendered> {
    let decoded = decode_text_file_while(path, data, codec, &active)?;
    active().then_some(())?;
    let note = format_decoded_note(path, data, &decoded);
    Some(Rendered::Text {
        text: decoded.text,
        lossless: decoded.roundtrip_ok,
        note,
    })
}

pub(crate) const COMPILED_ANI_NOTE: &str = "编译版 ANI：支持增删帧和标签，保存时保留二进制格式。";

fn format_decoded_note(path_lower: &str, data: &[u8], dec: &DecodedText) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if dec.encodings_used.len() > 1 {
        let names: Vec<&str> = dec.encodings_used.iter().map(|e| e.short_name()).collect();
        parts.push(format!("混合编码：{}（已分段解码）", names.join("+")));
    }
    if dec.has_ambiguous_bytes {
        parts.push("含有显示相同的不同原始字节，编辑时按原文位置保留".into());
    }
    if dec.escaped_bytes > 0 {
        parts.push(format!(
            "含 {} 个无法识别字节（已用占位符保留，可安全编辑）",
            dec.escaped_bytes
        ));
    }
    if (path_lower.ends_with(".str") || path_lower.ends_with(".etc")) && dec.text.contains("???") {
        parts.push("原文含连续半角问号，切换编码会保留这些字符".into());
    }
    if dec.encodings_used.contains(&TextEncoding::UTF8)
        && dec.text.contains('\u{fffd}')
        && data.windows(3).any(|bytes| bytes == b"\xEF\xBF\xBD")
    {
        parts.push("原文已含 UTF-8 替换字符 �，切换编码会保留这些字符".into());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("；"))
    }
}

pub fn is_text_like_ext(path_lower: &str) -> bool {
    path_lower.ends_with(".str")
        || path_lower.ends_with(".nut")
        || path_lower.ends_with(".txt")
        || path_lower.ends_with(".xml")
        || path_lower.ends_with(".lua")
        || path_lower.ends_with(".als")
        || path_lower.ends_with(".ui")
}

fn guess_file_type(path_lower: &str) -> &'static str {
    if path_lower.ends_with(".ani") {
        "二进制 ANI"
    } else if path_lower.ends_with(".img") {
        "图像资源"
    } else if path_lower.ends_with(".twn") {
        "城镇"
    } else if path_lower.ends_with(".nut") {
        "Squirrel 脚本"
    } else if path_lower.ends_with(".lua") {
        "Lua 脚本"
    } else if path_lower.ends_with(".str") {
        "字符串表"
    } else if path_lower.ends_with(".xui") {
        "UI 布局"
    } else if path_lower.ends_with(".cos") {
        "配置脚本"
    } else if path_lower.ends_with(".atlas") {
        "图集描述"
    } else if path_lower.ends_with(".json") {
        "JSON"
    } else if path_lower.ends_with(".skel") {
        "Spine 骨骼"
    } else {
        "二进制"
    }
}
