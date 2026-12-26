// SPDX-License-Identifier: GPL-3.0-only
//! NKPI / Protected PVF 5-byte token decompiler and token-level search helpers
//! (`NkpiScriptDecompiler.cs` + `PvfSourceBase.SearchByTokens` port).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::core::archive::classic::compiler::format_float;
use crate::core::script::syntax::parse_string_link;
use crate::core::text::TextEncoding;
use crate::core::text::search::KeywordMatcher;

use super::text_repair::for_each_wide_pool_text;
use super::wide_pool::WideStringPool;

#[inline]
fn is_section(t: u8) -> bool {
    t == 3 || t == 4
}

#[inline]
pub fn is_known_type(t: u8) -> bool {
    matches!(t, 0..=10)
}

#[inline]
pub(crate) fn combine_i64(hi: i32, lo: i32) -> i64 {
    ((hi as i64) << 32) | ((lo as u32) as i64)
}

/// Checks whether `data` is an NKPI-dialect 5-byte token stream (optional `B0 D0` header +
/// 5-byte alignment + 64-token known-type sampling, including paired opcode 9).
pub fn is_nkpi_script(data: &[u8]) -> bool {
    if data.len() < 5 {
        return false;
    }
    let start = if data[0] == 0xB0 && data[1] == 0xD0 {
        2
    } else {
        0
    };
    if !(data.len() - start).is_multiple_of(5) {
        return false;
    }
    let end = (data.len().saturating_sub(4)).min(start + 64 * 5);
    let mut i = start;
    while i < end {
        let op = data[i];
        if !is_known_type(op) {
            return false;
        }
        if op == 9 {
            if i + 5 >= data.len() || data[i + 5] != 9 {
                return false;
            }
            i += 10;
            continue;
        }
        i += 5;
    }
    true
}

pub(crate) type LinkResolver<'a> = &'a dyn Fn(i32, &str) -> Option<String>;
pub(crate) type SyncLinkResolver<'a> = &'a (dyn Fn(i32, &str) -> Option<String> + Sync);

fn format_link_piece(
    raw: &str,
    auto_links: bool,
    resolve_link: Option<LinkResolver<'_>>,
) -> String {
    if let Some(resolver) = resolve_link
        && let Some((id, key)) = parse_string_link(raw)
        && let Some(resolved) = resolver(id, key)
    {
        let resolved = resolved.replace("\\n", "\n");
        if auto_links {
            return format!("`{resolved}`");
        }
        return format!("<{id}::{key}`{resolved}`>");
    }
    raw.to_owned()
}

fn piece_text<F: FnMut(i32) -> String>(
    t: u8,
    v: i32,
    resolve: &mut F,
    auto_links: bool,
    resolve_link: Option<LinkResolver<'_>>,
) -> String {
    match t {
        3 | 4 => resolve(v),
        5 | 6 => format!("`{}`", resolve(v)),
        7 => resolve(v),
        8 => {
            let raw = resolve(v);
            format_link_piece(&raw, auto_links, resolve_link)
        }
        10 => format!("{{{}}}", resolve(v)),
        0 | 1 => v.to_string(),
        2 => format_float(f32::from_bits(v as u32)),
        _ => format!("{{type{t}=`{v}`}}"),
    }
}

const TOKEN_HEADER: &str = "#NKPI_Tokens";
const MAGIC: [u8; 2] = [0xb0, 0xd0];

pub(crate) fn split_token_stream(data: &[u8]) -> Option<(bool, &[[u8; 5]])> {
    if data.len().is_multiple_of(5) {
        return Some((false, data.as_chunks::<5>().0));
    }
    let (tokens, tail) = data.strip_prefix(&MAGIC)?.as_chunks::<5>();
    tail.is_empty().then_some((true, tokens))
}

pub fn decompile_tokens(data: &[u8], resolve: impl Fn(i32) -> String) -> Option<String> {
    let (has_magic, tokens) = split_token_stream(data)?;
    let header = if has_magic { "B0D0" } else { "none" };
    let mut output = format!("{TOKEN_HEADER} {header}\n");
    let mut strings = HashMap::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let [op, value @ ..] = tokens[i];
        let value = i32::from_le_bytes(value);
        let _ = write!(output, "{op}\t{value}");
        match op {
            2 => {
                let _ = write!(output, "\t// {}", f32::from_bits(value as u32));
            }
            3..=8 | 10 => {
                let preview = strings
                    .entry(value)
                    .or_insert_with(|| crate::core::text::truncate_chars(&resolve(value), 80));
                let _ = write!(output, "\t// {preview:?}");
            }
            9 if i + 1 < tokens.len() && tokens[i + 1][0] == 9 => {
                let lo = i32::from_le_bytes(tokens[i + 1][1..5].try_into().unwrap());
                let _ = write!(output, "\t// i64={}", combine_i64(value, lo));
                output.push('\n');
                let _ = writeln!(output, "9\t{lo}");
                i += 2;
                continue;
            }
            _ => {}
        }
        output.push('\n');
        i += 1;
    }
    Some(output)
}

fn strip_token_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut in_backtick = false;
    let mut escape = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_double = false;
            }
        } else if in_backtick {
            if b == b'`' {
                in_backtick = false;
            }
        } else if b == b'"' {
            in_double = true;
        } else if b == b'`' {
            in_backtick = true;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn unescape_quoted_string(s: &str) -> Result<String, String> {
    let inner = s
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .ok_or_else(|| "未闭合的双引号字符串".to_owned())?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('0') => out.push('\0'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("字符串末尾存在不完整的转义符".into()),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

pub trait NkpiMutablePool {
    fn is_valid_string_id(&self, id: i32) -> bool;
    fn intern_string(&mut self, text: &str) -> Result<i32, String>;
    /// Batch-interns unique strings in a single pool scan when supported.
    /// On error, returns `(index_in_texts, message)`.
    fn intern_batch(&mut self, texts: &[&str]) -> Result<Vec<i32>, (usize, String)> {
        let mut out = Vec::with_capacity(texts.len());
        for (idx, text) in texts.iter().enumerate() {
            out.push(self.intern_string(text).map_err(|e| (idx, e))?);
        }
        Ok(out)
    }
}

struct ClosurePool<F>(F);

impl<F: FnMut(&str) -> Result<i32, String>> NkpiMutablePool for ClosurePool<F> {
    fn is_valid_string_id(&self, _id: i32) -> bool {
        true
    }

    fn intern_string(&mut self, text: &str) -> Result<i32, String> {
        (self.0)(text)
    }
}

enum CompiledItem {
    Raw(u8, i32),
    Interned(u8, usize),
}

// Borrow unescaped literals from the input. Slot order is first occurrence,
// never hash iteration order, so errors still point to the correct source line.
#[derive(Default)]
struct PendingInterns<'a> {
    first_line: Vec<usize>,
    map: HashMap<Cow<'a, str>, usize>,
}

impl<'a> PendingInterns<'a> {
    fn push(&mut self, text: impl Into<Cow<'a, str>>, line_no: usize) -> usize {
        *self.map.entry(text.into()).or_insert_with(|| {
            self.first_line.push(line_no);
            self.first_line.len() - 1
        })
    }

    fn resolve_all(&self, pool: &mut impl NkpiMutablePool) -> Result<Vec<i32>, (usize, String)> {
        if self.map.is_empty() {
            return Ok(Vec::new());
        }
        let mut refs = vec![""; self.map.len()];
        for (text, &slot) in &self.map {
            refs[slot] = text.as_ref();
        }
        pool.intern_batch(&refs)
            .map_err(|(idx, msg)| (self.first_line[idx], msg))
    }
}

struct ReadOnlyPool<F>(F);

impl<F: Fn(i32) -> bool> NkpiMutablePool for ReadOnlyPool<F> {
    fn is_valid_string_id(&self, id: i32) -> bool {
        (self.0)(id)
    }

    fn intern_string(&mut self, _text: &str) -> Result<i32, String> {
        Err("当前上下文不支持字符串字面量".into())
    }
}

pub fn compile_tokens(
    text: &str,
    valid_string_id: impl Fn(i32) -> bool,
) -> Result<Vec<u8>, (usize, String)> {
    let mut pool = ReadOnlyPool(valid_string_id);
    compile_tokens_with_intern(text, &mut pool)
}

pub fn compile_tokens_with_intern(
    text: &str,
    pool: &mut impl NkpiMutablePool,
) -> Result<Vec<u8>, (usize, String)> {
    let mut lines = text.lines().enumerate();
    let mut bytes = match lines.next().map(|(_, line)| line.trim()) {
        Some("#NKPI_Tokens none") => Vec::new(),
        Some("#NKPI_Tokens B0D0") => MAGIC.to_vec(),
        _ => return Err((0, "缺少 NKPI token 文件头".into())),
    };
    let mut items: Vec<CompiledItem> = Vec::new();
    let mut interns = PendingInterns::default();
    let mut pending_i64_line: Option<usize> = None;
    for (line_no, raw_line) in lines {
        let line = strip_token_line_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((op_str, rest)) = line.split_once(|c: char| c.is_whitespace()) else {
            return Err((line_no, "预计为操作码和值".into()));
        };
        let Ok(op) = op_str.parse::<u8>() else {
            return Err((line_no, "预计为两个整数（操作码和值）".into()));
        };
        let rest = rest.trim();
        if rest.is_empty() {
            return Err((line_no, "预计为操作码和值".into()));
        }

        if op == 9
            && let Some(i64_str) = rest.strip_prefix("i64=")
        {
            if let Some(prev) = pending_i64_line {
                return Err((prev, "64 位整数（操作码 9）必须成对出现".into()));
            }
            let val = i64_str
                .trim()
                .parse::<i64>()
                .map_err(|_| (line_no, format!("无效的 64 位整数: {rest}")))?;
            let hi = (val >> 32) as i32;
            let lo = val as i32;
            items.push(CompiledItem::Raw(9, hi));
            items.push(CompiledItem::Raw(9, lo));
            continue;
        }

        if op != 9
            && let Some(prev) = pending_i64_line
        {
            return Err((prev, "64 位整数（操作码 9）必须成对出现".into()));
        }

        if matches!(op, 3..=8 | 10) && rest.starts_with('"') {
            let s = unescape_quoted_string(rest).map_err(|e| (line_no, e))?;
            let slot = interns.push(s, line_no);
            items.push(CompiledItem::Interned(op, slot));
            continue;
        }
        if matches!(op, 3..=8 | 10) && rest.starts_with('`') {
            let inner = rest
                .strip_prefix('`')
                .and_then(|t| t.strip_suffix('`'))
                .ok_or_else(|| (line_no, "未闭合的反引号字符串".to_owned()))?;
            let slot = interns.push(inner, line_no);
            items.push(CompiledItem::Interned(op, slot));
            continue;
        }

        let value =
            if op == 2 && !rest.contains(char::is_whitespace) && rest.parse::<i32>().is_err() {
                let f = rest
                    .parse::<f32>()
                    .map_err(|_| (line_no, format!("无效的浮点数: {rest}")))?;
                f.to_bits() as i32
            } else {
                if rest.contains(char::is_whitespace) {
                    return Err((line_no, "预计为两个整数（操作码和值）".into()));
                }
                let v = rest
                    .parse::<i32>()
                    .map_err(|_| (line_no, "预计为两个整数（操作码和值）".into()))?;
                if matches!(op, 3..=8 | 10) && !pool.is_valid_string_id(v) {
                    return Err((line_no, format!("字符串引用 {v} 越界")));
                }
                v
            };

        if op == 9 {
            pending_i64_line = if pending_i64_line.is_some() {
                None
            } else {
                Some(line_no)
            };
        }

        items.push(CompiledItem::Raw(op, value));
    }
    if let Some(prev) = pending_i64_line {
        return Err((prev, "64 位整数（操作码 9）必须成对出现".into()));
    }
    let ids = interns.resolve_all(pool)?;
    bytes.reserve(items.len() * 5);
    for item in items {
        match item {
            CompiledItem::Raw(op, value) => {
                bytes.push(op);
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            CompiledItem::Interned(op, slot) => {
                bytes.push(op);
                bytes.extend_from_slice(&ids[slot].to_le_bytes());
            }
        }
    }
    Ok(bytes)
}

fn escape_typed_backtick(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\0' => out.push_str("\\0"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_typed_backtick(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('`') => out.push('`'),
                Some('r') => out.push('\r'),
                Some('n') => out.push('\n'),
                Some('0') => out.push('\0'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("字符串末尾存在未完成的转义符".into()),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn would_parse_as_nkpi_number(tok: &str) -> bool {
    if let Some(prefix) = tok.strip_suffix("i64").or_else(|| tok.strip_suffix("I64"))
        && prefix.parse::<i64>().is_ok()
    {
        return true;
    }
    if (tok.contains('.') || tok.contains('e') || tok.contains('E')) && tok.parse::<f32>().is_ok() {
        return true;
    }
    tok.parse::<i32>().is_ok() || tok.parse::<i64>().is_ok()
}

fn looks_like_typed_expr(expr: &str) -> bool {
    let Some((lhs, rhs)) = expr.split_once('=') else {
        return false;
    };
    lhs.parse::<u8>().is_ok() && (rhs.starts_with('`') || rhs.parse::<i32>().is_ok())
}

/// Decompiles an NKPI / Protected PVF 5-byte token stream into editable `#PVF_File` script text
/// that round-trips cleanly through `compile_compatible_nkpi`.
pub fn decompile_compatible_nkpi(data: &[u8], resolve: impl Fn(i32) -> String) -> Option<String> {
    let (_, raw_tokens) = split_token_stream(data)?;
    let mut resolve_cache: HashMap<i32, String> = HashMap::new();

    let mut out = String::from("#PVF_File\n");
    let mut i = 0usize;
    let mut at_line_start = true;
    while i < raw_tokens.len() {
        let [op, b0, b1, b2, b3] = raw_tokens[i];
        let val = i32::from_le_bytes([b0, b1, b2, b3]);
        let literal = match op {
            3..=8 | 10 => resolve_cache
                .entry(val)
                .or_insert_with(|| resolve(val))
                .as_str(),
            _ => "",
        };
        match op {
            3 | 4 => {
                let label = literal;
                if !at_line_start {
                    out.push('\n');
                }
                if !label.starts_with("[/") && out.len() > "#PVF_File\n".len() {
                    out.push('\n');
                }
                let raw_ok = op == 3
                    && label.starts_with('[')
                    && label.ends_with(']')
                    && !label.contains(['\r', '\n', '\0'])
                    && !label[1..label.len() - 1].contains(']');
                if raw_ok {
                    out.push_str(label);
                } else {
                    let _ = write!(out, "{{{op}=`{}`}}", escape_typed_backtick(label));
                }
                out.push('\n');
                at_line_start = true;
                i += 1;
            }
            0 => {
                out.push('\t');
                let _ = write!(out, "{val}");
                at_line_start = false;
                i += 1;
            }
            1 => {
                out.push('\t');
                let _ = write!(out, "{{1={val}}}");
                at_line_start = false;
                i += 1;
            }
            2 => {
                let f = f32::from_bits(val as u32);
                out.push('\t');
                if !f.is_finite() {
                    let _ = write!(out, "{{2={val}}}");
                } else {
                    out.push_str(&format_float(f));
                }
                at_line_start = false;
                i += 1;
            }
            5 => {
                if !at_line_start {
                    out.push('\n');
                }
                let s = literal;
                if s.contains(['`', '\r', '\0']) || (s.starts_with('[') && s.ends_with(']')) {
                    let _ = writeln!(out, "\t{{5=`{}`}}", escape_typed_backtick(s));
                } else {
                    let _ = writeln!(out, "\t`{s}`");
                }
                at_line_start = true;
                i += 1;
            }
            6 => {
                if !at_line_start {
                    out.push('\n');
                }
                let s = literal;
                if s.contains(['`', '\r', '\0']) || !(s.starts_with('[') && s.ends_with(']')) {
                    let _ = writeln!(out, "\t{{6=`{}`}}", escape_typed_backtick(s));
                } else {
                    let _ = writeln!(out, "\t`{s}`");
                }
                at_line_start = true;
                i += 1;
            }
            7 => {
                if !at_line_start {
                    out.push('\n');
                }
                let s = literal;
                let needs_wrap = s.is_empty()
                    || s.bytes().any(|b| {
                        b.is_ascii_whitespace() || matches!(b, b'[' | b'`' | b'{' | b'<' | b'\0')
                    })
                    || s.contains("//")
                    || would_parse_as_nkpi_number(s);
                if needs_wrap {
                    let _ = writeln!(out, "\t{{7=`{}`}}", escape_typed_backtick(s));
                } else {
                    let _ = writeln!(out, "\t{s}");
                }
                at_line_start = true;
                i += 1;
            }
            8 => {
                if !at_line_start {
                    out.push('\n');
                }
                let s = literal;
                let raw_ok = s.starts_with('<')
                    && s.ends_with('>')
                    && !s.contains(['\r', '\n', '\0'])
                    && !s[1..s.len() - 1].contains('>');
                if raw_ok {
                    let _ = writeln!(out, "\t{s}");
                } else {
                    let _ = writeln!(out, "\t{{8=`{}`}}", escape_typed_backtick(s));
                }
                at_line_start = true;
                i += 1;
            }
            9 if i + 1 < raw_tokens.len() && raw_tokens[i + 1][0] == 9 => {
                let lo = i32::from_le_bytes(raw_tokens[i + 1][1..5].try_into().unwrap());
                let combined = combine_i64(val, lo);
                out.push('\t');
                if i32::try_from(combined).is_ok() {
                    let _ = write!(out, "{combined}i64");
                } else {
                    let _ = write!(out, "{combined}");
                }
                at_line_start = false;
                i += 2;
            }
            10 => {
                if !at_line_start {
                    out.push('\n');
                }
                let s = literal;
                if s.contains(['{', '}', '\r', '\n', '\0']) || looks_like_typed_expr(s) {
                    let _ = writeln!(out, "\t{{10=`{}`}}", escape_typed_backtick(s));
                } else {
                    let _ = writeln!(out, "\t{{{s}}}");
                }
                at_line_start = true;
                i += 1;
            }
            _ => return None,
        }
    }
    if !at_line_start {
        out.push('\n');
    }
    Some(out)
}

/// Compiles `#PVF_File` script text into an NKPI / Protected PVF 5-byte token stream,
/// interning strings via `intern_string`.
pub fn compile_compatible_nkpi(
    text: &str,
    has_magic: bool,
    intern_string: impl FnMut(&str) -> Result<i32, String>,
) -> Result<Vec<u8>, (usize, String)> {
    let mut pool = ClosurePool(intern_string);
    compile_compatible_nkpi_with_pool(text, has_magic, &mut pool)
}

/// Compiles `#PVF_File` script text into an NKPI / Protected PVF 5-byte token stream,
/// batch-interning all string literals in at most one pool scan.
pub fn compile_compatible_nkpi_with_pool(
    text: &str,
    has_magic: bool,
    pool: &mut impl NkpiMutablePool,
) -> Result<Vec<u8>, (usize, String)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut header_checked = false;
    let mut header_end = 0usize;
    let mut line_no = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let trimmed = raw_line.trim();
        header_end += raw_line.len();
        line_no += 1;
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if trimmed == "#PVF_File" {
            header_checked = true;
            break;
        }
        return Err((line_no - 1, "脚本缺少 #PVF_File 文件头".into()));
    }
    if !header_checked {
        return Err((0, "脚本缺少 #PVF_File 文件头".into()));
    }

    let mut out = if has_magic {
        MAGIC.to_vec()
    } else {
        Vec::new()
    };
    let mut items: Vec<CompiledItem> = Vec::new();
    let mut interns = PendingInterns::default();
    let rest = &text[header_end..];
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start_line = line_no;
        match b {
            b'`' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'`' {
                    if bytes[i] == b'\n' {
                        line_no += 1;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err((start_line, "未闭合的反引号字符串".into()));
                }
                let content = &rest[start..i];
                i += 1;
                let op = if content.starts_with('[') && content.ends_with(']') {
                    6u8
                } else {
                    5u8
                };
                let slot = interns.push(content, start_line);
                items.push(CompiledItem::Interned(op, slot));
            }
            b'[' => {
                let start = i;
                while i < bytes.len() && bytes[i] != b']' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i >= bytes.len() || bytes[i] != b']' {
                    return Err((start_line, "未闭合的节标签 [...]".into()));
                }
                i += 1;
                let tag = &rest[start..i];
                let slot = interns.push(tag, start_line);
                items.push(CompiledItem::Interned(3, slot));
            }
            b'{' => {
                i += 1;
                let start = i;
                // Check for typed string escape `{<op>=`...`}` (op in 3..=8 | 10).
                let mut eq_pos = start;
                while eq_pos < bytes.len() && bytes[eq_pos].is_ascii_digit() {
                    eq_pos += 1;
                }
                if eq_pos > start
                    && eq_pos + 1 < bytes.len()
                    && bytes[eq_pos] == b'='
                    && bytes[eq_pos + 1] == b'`'
                    && let Ok(typed_op) = rest[start..eq_pos].parse::<u8>()
                    && matches!(typed_op, 3..=8 | 10)
                {
                    let str_start = eq_pos + 2;
                    let mut p = str_start;
                    let mut escaped = false;
                    while p < bytes.len() {
                        if escaped {
                            if bytes[p] == b'\n' {
                                line_no += 1;
                            }
                            escaped = false;
                            p += 1;
                            continue;
                        }
                        match bytes[p] {
                            b'\\' => {
                                escaped = true;
                                p += 1;
                            }
                            b'`' => break,
                            b'\n' => {
                                line_no += 1;
                                p += 1;
                            }
                            _ => p += 1,
                        }
                    }
                    if p + 1 >= bytes.len() || bytes[p] != b'`' || bytes[p + 1] != b'}' {
                        return Err((start_line, "未闭合的带类型字符串 {...}".into()));
                    }
                    let content = unescape_typed_backtick(&rest[str_start..p])
                        .map_err(|e| (start_line, e))?;
                    i = p + 2;
                    let slot = interns.push(content, start_line);
                    items.push(CompiledItem::Interned(typed_op, slot));
                } else {
                    let mut depth = 1usize;
                    while i < bytes.len() && depth > 0 {
                        match bytes[i] {
                            b'{' => depth += 1,
                            b'}' => depth -= 1,
                            b'\n' => line_no += 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    if depth != 0 {
                        return Err((start_line, "未闭合的表达式 {...}".into()));
                    }
                    let expr = &rest[start..i - 1];
                    if let Some((lhs, rhs)) = expr.split_once('=')
                        && let Ok(typed_op) = lhs.parse::<u8>()
                        && matches!(typed_op, 0..=2)
                        && let Ok(raw_val) = rhs.parse::<i32>()
                    {
                        items.push(CompiledItem::Raw(typed_op, raw_val));
                    } else {
                        let slot = interns.push(expr, start_line);
                        items.push(CompiledItem::Interned(10, slot));
                    }
                }
            }
            b'<' => {
                let start = i;
                while i < bytes.len() && bytes[i] != b'>' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i >= bytes.len() || bytes[i] != b'>' {
                    return Err((start_line, "未闭合的字符串链接 <...>".into()));
                }
                i += 1;
                let link = &rest[start..i];
                let slot = interns.push(link, start_line);
                items.push(CompiledItem::Interned(8, slot));
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'[' | b'`' | b'{' | b'<')
                {
                    if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        break;
                    }
                    i += 1;
                }
                let tok = &rest[start..i];
                if let Some(prefix) = tok.strip_suffix("i64").or_else(|| tok.strip_suffix("I64"))
                    && let Ok(v) = prefix.parse::<i64>()
                {
                    let hi = (v >> 32) as i32;
                    let lo = v as i32;
                    items.push(CompiledItem::Raw(9, hi));
                    items.push(CompiledItem::Raw(9, lo));
                } else if (tok.contains('.') || tok.contains('e') || tok.contains('E'))
                    && let Ok(f) = tok.parse::<f32>()
                {
                    items.push(CompiledItem::Raw(2, f.to_bits() as i32));
                } else if let Ok(v) = tok.parse::<i32>() {
                    items.push(CompiledItem::Raw(0, v));
                } else if let Ok(v) = tok.parse::<i64>() {
                    let hi = (v >> 32) as i32;
                    let lo = v as i32;
                    items.push(CompiledItem::Raw(9, hi));
                    items.push(CompiledItem::Raw(9, lo));
                } else {
                    let slot = interns.push(tok, start_line);
                    items.push(CompiledItem::Interned(7, slot));
                }
            }
        }
    }
    let ids = interns.resolve_all(pool)?;
    out.reserve(items.len() * 5);
    for item in items {
        match item {
            CompiledItem::Raw(op, val) => {
                out.push(op);
                out.extend_from_slice(&val.to_le_bytes());
            }
            CompiledItem::Interned(op, slot) => {
                out.push(op);
                out.extend_from_slice(&ids[slot].to_le_bytes());
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn render_range<F: FnMut(i32) -> String>(
    tokens: &[(u8, i32)],
    from: usize,
    to: usize,
    depth: usize,
    output: &mut Vec<String>,
    resolve: &mut F,
    pairs: &HashMap<usize, usize>,
    auto_links: bool,
    resolve_link: Option<LinkResolver<'_>>,
) {
    let mut i = from;
    let mut at_line_start = true;
    let indent = "\t".repeat(depth);

    while i < to {
        let (t, v) = tokens[i];
        if is_section(t) {
            let label = resolve(v);
            if label.starts_with("[/") {
                i += 1;
                continue;
            }
            if let Some(&found) = pairs.get(&i) {
                if output.last().is_some_and(|l| !l.trim().is_empty()) {
                    output.push(String::new());
                }
                output.push(format!("{indent}{label}"));
                render_range(
                    tokens,
                    i + 1,
                    found,
                    depth + 1,
                    output,
                    resolve,
                    pairs,
                    auto_links,
                    resolve_link,
                );
                let close = format!("[/{}", label.strip_prefix('[').unwrap_or(&label));
                output.push(format!("{indent}{close}"));
                i = found + 1;
            } else {
                if output.last().is_some_and(|l| !l.trim().is_empty()) {
                    output.push(String::new());
                }
                output.push(format!("{indent}{label}"));
                let mut k = i + 1;
                while k < to && !is_section(tokens[k].0) {
                    k += 1;
                }
                render_range(
                    tokens,
                    i + 1,
                    k,
                    depth + 1,
                    output,
                    resolve,
                    pairs,
                    auto_links,
                    resolve_link,
                );
                i = k;
            }
            at_line_start = true;
            continue;
        }

        let (txt, is_num, step) = if t == 9 && i + 1 < to && tokens[i + 1].0 == 9 {
            (combine_i64(v, tokens[i + 1].1).to_string(), true, 2)
        } else {
            (
                piece_text(t, v, resolve, auto_links, resolve_link),
                matches!(t, 0..=2),
                1,
            )
        };
        if is_num
            && !at_line_start
            && let Some(last) = output.last_mut()
        {
            last.push('\t');
            last.push_str(&txt);
        } else {
            output.push(format!("{indent}{txt}"));
        }
        at_line_start = false;
        i += step;
    }
}

/// A flat registry is a sequence of (ID, path) pairs. The general renderer
/// appends a number to the preceding string, off by one for these lists.
pub(crate) fn decompile_registry(data: &[u8], resolve: impl Fn(i32) -> String) -> Option<String> {
    let (_, tokens) = split_token_stream(data)?;
    let (pairs, tail) = tokens.as_chunks::<2>();
    if !tail.is_empty() || pairs.is_empty() {
        return None;
    }
    let mut text = String::from("#PVF_File\n");
    for &[[number, id @ ..], [string, key @ ..]] in pairs {
        if !matches!(number, 0 | 1) || !matches!(string, 5..=8) {
            return None;
        }
        let path = resolve(i32::from_le_bytes(key));
        if path.contains(['`', '\r', '\n']) {
            return None;
        }
        writeln!(&mut text, "{}\t`{path}`", i32::from_le_bytes(id)).ok()?;
    }
    Some(text)
}

/// Decompiles an NKPI-dialect script token stream into `#PVF_File` text.
pub fn decompile<F: Fn(i32) -> String>(data: &[u8], resolve: F) -> Option<String> {
    decompile_with_links(data, resolve, None, false)
}

/// Decompiles an NKPI-dialect script token stream into `#PVF_File` text, optionally resolving
/// opcode 8 (`<id::key>`) string links.
pub fn decompile_with_links<F: Fn(i32) -> String>(
    data: &[u8],
    resolve: F,
    resolve_link: Option<LinkResolver<'_>>,
    auto_links: bool,
) -> Option<String> {
    let (_, raw_tokens) = split_token_stream(data)?;
    let tokens: Vec<_> = raw_tokens
        .iter()
        .map(|&[op, value @ ..]| (op, i32::from_le_bytes(value)))
        .collect();
    if tokens.is_empty() {
        return None;
    }

    let mut resolve_cache: HashMap<i32, String> = HashMap::new();
    let mut cached_resolve =
        |k: i32| -> String { resolve_cache.entry(k).or_insert_with(|| resolve(k)).clone() };

    // Stack-based section pairing without O(N^2) pop/re-push allocations on unmatched tags.
    let mut pairs: HashMap<usize, usize> = HashMap::new();
    let mut stack: Vec<(String, usize)> = Vec::new();
    for (idx, &(t, v)) in tokens.iter().enumerate() {
        if !is_section(t) {
            continue;
        }
        let nm = cached_resolve(v);
        if nm.is_empty() {
            continue;
        }
        if let Some(rest) = nm.strip_prefix("[/") {
            let open_name = format!("[{rest}");
            if let Some(pos) = stack
                .iter()
                .rposition(|(name, _)| name.eq_ignore_ascii_case(&open_name))
            {
                let (_, open_idx) = stack.remove(pos);
                pairs.insert(open_idx, idx);
            }
        } else {
            stack.push((nm, idx));
        }
    }

    let mut output = vec!["#PVF_File".to_owned()];
    render_range(
        &tokens,
        0,
        tokens.len(),
        0,
        &mut output,
        &mut cached_resolve,
        &pairs,
        auto_links,
        resolve_link,
    );
    let mut text = output.join("\n");
    text.push('\n');
    Some(text)
}

/// Scans a NUL-terminated UTF-8 string pool (`sTrA`) and returns even-tagged offsets (`p * 2`).
pub fn scan_utf8_pool(pool: &[u8], keyword: &str, start_match: bool) -> HashSet<i32> {
    scan_ansi_pool(
        pool,
        &KeywordMatcher::new(keyword, start_match, false),
        TextEncoding::UTF8,
    )
}

pub(crate) fn scan_ansi_pool(
    pool: &[u8],
    matcher: &KeywordMatcher,
    encoding: TextEncoding,
) -> HashSet<i32> {
    pool.split_inclusive(|&byte| byte == 0)
        .scan(0usize, |offset, entry| {
            let id = i32::try_from(offset.saturating_mul(2)).ok()?;
            *offset += entry.len();
            Some((id, entry.strip_suffix(&[0]).unwrap_or(entry)))
        })
        .filter_map(|(id, entry)| {
            if entry.is_empty() {
                return None;
            }
            let text = if entry.is_ascii() {
                Cow::Borrowed(std::str::from_utf8(entry).unwrap())
            } else {
                Cow::Owned(encoding.decode(entry))
            };
            matcher.matches(&text).then_some(id)
        })
        .collect()
}

/// Decodes a NUL-terminated UTF-16LE C-string starting at `byte_offset` without intermediate `Vec<u16>`.
pub(crate) fn read_utf16le_cstr(pool: &[u8], byte_offset: usize, require_nul: bool) -> String {
    if pool.is_empty() || byte_offset + 2 > pool.len() {
        return String::new();
    }
    let mut end = byte_offset;
    let mut found = false;
    while end + 1 < pool.len() {
        if pool[end] == 0 && pool[end + 1] == 0 {
            found = true;
            break;
        }
        end += 2;
    }
    if require_nul && !found {
        return String::new();
    }
    let stop = if found {
        end
    } else {
        byte_offset + ((pool.len() - byte_offset) & !1)
    };
    let iter = pool[byte_offset..stop]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c));
    char::decode_utf16(iter)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Shared `0x30`-byte decrypted `'nkpi'` header layout used by both NKPI and Segmented Protected PVF.
pub(crate) struct NkpiHeaderLayout {
    pub timestamp: u32,
    pub file_count: usize,
    pub body_size: usize,
    pub group_count: usize,
    pub hash_size: usize,
    pub name_size: usize,
}

impl NkpiHeaderLayout {
    pub fn parse(head: &[u8]) -> Option<Self> {
        use crate::core::archive::crypto::{read_i32_le, read_u32_le};
        let size = |offset| usize::try_from(read_i32_le(head, offset)).ok();
        Some(Self {
            timestamp: read_u32_le(head, 4),
            file_count: size(24)?,
            body_size: size(32)?,
            group_count: size(36)?,
            hash_size: size(40)?,
            name_size: size(44)?,
        })
    }
}

/// Scans a NUL-terminated UTF-16LE string pool (`sTrW` / `stWs`) and returns odd-tagged offsets (`start + 1`).
pub fn scan_utf16_pool(pool: &[u8], keyword: &str, start_match: bool) -> HashSet<i32> {
    let matcher = KeywordMatcher::new(keyword, start_match, false);
    wide_strings(pool)
        .filter_map(|(id, units)| {
            if units.is_empty() {
                return None;
            }
            let text = encoding_rs::UTF_16LE
                .decode_without_bom_handling(units.as_flattened())
                .0;
            matcher.matches(&text).then_some(id)
        })
        .collect()
}

pub(super) fn wide_strings(pool: &[u8]) -> impl Iterator<Item = (i32, &[[u8; 2]])> {
    pool.as_chunks::<2>()
        .0
        .split_inclusive(|&unit| unit == [0, 0])
        .scan(1usize, |offset, entry| {
            let id = i32::try_from(*offset).ok()?;
            *offset += entry.len() * 2;
            Some((id, entry.strip_suffix(&[[0, 0]]).unwrap_or(entry)))
        })
}

pub(crate) fn scan_wide_pool(
    pool: &WideStringPool,
    matcher: &KeywordMatcher,
    repaired_ids: Option<&[u32]>,
) -> HashSet<i32> {
    let mut out = HashSet::new();
    for_each_wide_pool_text(pool, repaired_ids, true, |id, text| {
        if !text.is_empty() && matcher.matches(text) {
            out.insert(id);
        }
        true
    });
    out
}

/// Extracts `[name]` string from an NKPI 5-byte token stream if present.
pub fn extract_nkpi_name<F: Fn(i32) -> String>(data: &[u8], resolve: &F) -> Option<String> {
    extract_nkpi_name_with_links(data, resolve, None)
}

/// Extracts `[name]` string from an NKPI 5-byte token stream using pre-resolved `[name]` pool IDs,
/// avoiding string decoding and heap allocations for all non-`[name]` section tokens.
pub fn extract_nkpi_name_by_tag_ids<F: Fn(i32) -> String>(
    data: &[u8],
    name_tag_ids: &[i32],
    resolve: &F,
    resolve_link: Option<SyncLinkResolver<'_>>,
) -> Option<String> {
    if name_tag_ids.is_empty() {
        return None;
    }
    extract_nkpi_name_matching(name_tokens(data)?, resolve, resolve_link, true, |id| {
        name_tag_ids.contains(&id).then_some(true)
    })
}

/// Extracts `[name]` string from an NKPI 5-byte token stream, resolving opcode 8 string links when
/// a resolver is provided.
pub fn extract_nkpi_name_with_links<F: Fn(i32) -> String>(
    data: &[u8],
    resolve: &F,
    resolve_link: Option<SyncLinkResolver<'_>>,
) -> Option<String> {
    extract_nkpi_name_matching(name_tokens(data)?, resolve, resolve_link, true, |id| {
        resolve(id).eq_ignore_ascii_case("[name]").then_some(true)
    })
}

pub(super) fn name_tokens(data: &[u8]) -> Option<&[[u8; 5]]> {
    is_nkpi_script(data)
        .then(|| split_token_stream(data))
        .flatten()
        .map(|(_, tokens)| tokens)
}

pub(super) fn extract_nkpi_name_matching(
    tokens: &[[u8; 5]],
    resolve: impl Fn(i32) -> String,
    resolve_link: Option<SyncLinkResolver<'_>>,
    keep_unresolved: bool,
    classify: impl Fn(i32) -> Option<bool>,
) -> Option<String> {
    use crate::core::archive::script_name::clean_tree_name;

    let mut fallback = None;
    for pair in tokens.windows(2) {
        let [tag, value] = [pair[0], pair[1]];
        if !is_section(tag[0]) || !matches!(value[0], 5..=8) {
            continue;
        }
        let Some(preferred) = classify(i32::from_le_bytes(tag[1..].try_into().unwrap())) else {
            continue;
        };
        if !preferred && fallback.is_some() {
            continue;
        }
        let raw = resolve(i32::from_le_bytes(value[1..].try_into().unwrap()));
        let name = if value[0] == 8
            && let Some((id, key)) = parse_string_link(&raw)
        {
            resolve_link
                .and_then(|lookup| lookup(id, key))
                .and_then(|text| clean_tree_name(text.split("\\n").next().unwrap_or_default()))
                .or_else(|| keep_unresolved.then(|| clean_tree_name(&raw)).flatten())
        } else {
            clean_tree_name(&raw)
        };
        if name.is_some() {
            if preferred {
                return name;
            }
            fallback = name;
        }
    }
    fallback
}

/// Checks a single NKPI script slice against a token-level search query.
/// Returns `Some(optional_script_name)` on match.
pub fn match_nkpi_script_tokens<F: Fn(i32) -> String>(
    data: &[u8],
    search_type: crate::core::archive::search::SearchKind,
    wanted_strings: Option<&HashSet<i32>>,
    number_wanted: Option<i32>,
    matcher: &KeywordMatcher,
    resolve: &F,
) -> Option<Option<String>> {
    match_nkpi_script_tokens_with_links(
        data,
        search_type,
        wanted_strings,
        number_wanted.map(i64::from),
        matcher,
        resolve,
        None,
    )
}

/// Checks a single NKPI script slice against a token-level search query, supporting `i64`
/// (opcode 9 pairs), formula expressions (opcode 10), and resolved opcode 8 string links.
pub fn match_nkpi_script_tokens_with_links<F: Fn(i32) -> String>(
    data: &[u8],
    search_type: crate::core::archive::search::SearchKind,
    wanted_strings: Option<&HashSet<i32>>,
    number_wanted: Option<i64>,
    matcher: &KeywordMatcher,
    resolve: &F,
    resolve_link: Option<SyncLinkResolver<'_>>,
) -> Option<Option<String>> {
    use crate::core::archive::search::SearchKind;

    if search_type == SearchKind::Name {
        return extract_nkpi_name_with_links(data, resolve, resolve_link)
            .filter(|name| matcher.matches(name))
            .map(Some);
    }
    if !is_nkpi_script(data) {
        return None;
    }
    let start = if data[0] == 0xB0 && data[1] == 0xD0 {
        2
    } else {
        0
    };
    let mut i = start;
    while i + 4 < data.len() {
        let t = data[i];
        let v = i32::from_le_bytes(data[i + 1..i + 5].try_into().unwrap());
        match search_type {
            SearchKind::Script => {
                if matches!(t, 3 | 4) && wanted_strings.is_some_and(|w| w.contains(&v)) {
                    return Some(None);
                }
            }
            SearchKind::String => {
                if matches!(t, 3..=8 | 10) && wanted_strings.is_some_and(|w| w.contains(&v)) {
                    return Some(None);
                }
            }
            SearchKind::Number => {
                if matches!(t, 0 | 1) && number_wanted == Some(i64::from(v)) {
                    return Some(None);
                }
                if t == 9 && i + 9 < data.len() && data[i + 5] == 9 {
                    let lo = i32::from_le_bytes(data[i + 6..i + 10].try_into().unwrap());
                    if number_wanted == Some(combine_i64(v, lo)) {
                        return Some(None);
                    }
                    i += 10;
                    continue;
                }
            }
            SearchKind::Path | SearchKind::Name => return None,
        }
        i += 5;
    }
    None
}

#[cfg(test)]
mod token_editor_tests {
    use super::{
        compile_tokens, decompile_tokens, extract_nkpi_name, match_nkpi_script_tokens,
        scan_ansi_pool, scan_utf16_pool,
    };
    use crate::core::archive::search::SearchKind;
    use crate::core::text::TextEncoding;
    use crate::core::text::search::KeywordMatcher;

    #[test]
    fn registry_pairs_each_path_with_its_own_id_or_falls_back() {
        let raw = [1, 10, 0, 0, 0, 5, 1, 0, 0, 0, 0, 11, 0, 0, 0, 6, 2, 0, 0, 0];
        let resolve = |id| format!("{id}.equ");
        assert_eq!(
            super::decompile_registry(&raw, resolve).unwrap(),
            "#PVF_File\n10\t`1.equ`\n11\t`2.equ`\n"
        );
        assert!(super::decompile_registry(&raw[..15], resolve).is_none());
        assert!(super::decompile_registry(&raw[5..15], resolve).is_none());
    }

    #[test]
    fn name_search_uses_the_same_title_as_the_tree() {
        let bytes = [3, 1, 0, 0, 0, 5, 2, 0, 0, 0];
        let resolve = |id| match id {
            1 => "[NAME]".into(),
            2 => "  白色护腕\r第二行  ".into(),
            _ => String::new(),
        };
        let name = extract_nkpi_name(&bytes, &resolve);
        assert_eq!(name.as_deref(), Some("白色护腕"));
        for (key, prefix, like, matched) in [
            ("白色护腕", false, false, true),
            ("第二行", false, false, false),
            ("护腕", true, false, false),
            ("白*腕", false, true, true),
        ] {
            let matcher = KeywordMatcher::new(key, prefix, like);
            assert_eq!(
                match_nkpi_script_tokens(&bytes, SearchKind::Name, None, None, &matcher, &resolve),
                matched.then(|| name.clone()),
            );
        }
    }

    #[test]
    fn pool_search_honors_ansi_codepage_and_wide_offsets() {
        let mut ansi = b"tag\0\0".to_vec();
        ansi.extend(TextEncoding::KR.encode("검은 기사"));
        assert_eq!(
            scan_ansi_pool(
                &ansi,
                &KeywordMatcher::new("검은", true, false),
                TextEncoding::KR
            ),
            [10].into()
        );
        assert!(
            scan_ansi_pool(
                &ansi,
                &KeywordMatcher::new("기사", true, false),
                TextEncoding::KR
            )
            .is_empty()
        );
        assert_eq!(
            scan_ansi_pool(
                &ansi,
                &KeywordMatcher::new("검은*사", false, true),
                TextEncoding::KR
            ),
            [10].into()
        );

        let mut wide = TextEncoding::Unicode.encode("🧪\0\0검은 기사");
        wide.push(0xff); // Ignore an incomplete final code unit.
        assert_eq!(scan_utf16_pool(&wide, "검은", true), [9].into());
    }

    #[test]
    fn token_editor_preserves_header_and_payload_bits() {
        for (header, prefix) in [("none", &[][..]), ("B0D0", &[0xb0, 0xd0][..])] {
            let text = format!(
                "#NKPI_Tokens {header}\n176 208\n0 -2147483648\n2 2143289345\n3 12\n8 21\n255 7\n"
            );
            let data = compile_tokens(&text, |id| matches!(id, 12 | 21)).unwrap();
            assert_eq!(&data[..prefix.len()], prefix);
            let preview = decompile_tokens(&data, |_| "text//with delimiter".into()).unwrap();
            assert!(preview.starts_with(&format!("#NKPI_Tokens {header}\n")));
            assert_eq!(
                compile_tokens(&preview, |id| matches!(id, 12 | 21)).unwrap(),
                data
            );
            assert!(compile_tokens(&preview, |id| id == 12).is_err());
            assert!(decompile_tokens(&data[..data.len() - 1], |_| String::new()).is_none());
        }
    }

    #[test]
    fn opcodes_9_10_and_string_links_decompile_search_and_roundtrip() {
        use super::{
            combine_i64, decompile, decompile_with_links, extract_nkpi_name_with_links,
            is_nkpi_script, match_nkpi_script_tokens_with_links,
        };

        let val64: i64 = 5_000_000_123;
        let hi = (val64 >> 32) as i32;
        let lo = (val64 & 0xFFFF_FFFF) as u32 as i32;
        assert_eq!(combine_i64(hi, lo), val64);

        let mut data = Vec::new();
        let mut push_tok = |op: u8, v: i32| {
            data.push(op);
            data.extend_from_slice(&v.to_le_bytes());
        };
        push_tok(3, 1); // [name]
        push_tok(8, 2); // <3::name_100>
        push_tok(3, 3); // [damage]
        push_tok(9, hi);
        push_tok(9, lo);
        push_tok(10, 4); // {base+lv*2}

        assert!(is_nkpi_script(&data));
        // Unpaired trailing op 9 must be rejected.
        let mut bad = data.clone();
        bad.push(9);
        bad.extend_from_slice(&0i32.to_le_bytes());
        assert!(!is_nkpi_script(&bad));

        let resolve = |id: i32| match id {
            1 => "[name]".into(),
            2 => "<3::name_100>".into(),
            3 => "[damage]".into(),
            4 => "base+lv*2".into(),
            _ => String::new(),
        };
        let resolve_link = |id: i32, key: &str| {
            (id == 3 && key == "name_100").then(|| "测试装备\\n二行".to_owned())
        };

        // Default decompile without link resolver keeps raw link token.
        let raw_text = decompile(&data, resolve).unwrap();
        assert!(raw_text.contains("<3::name_100>"));
        assert!(raw_text.contains("5000000123"));
        assert!(raw_text.contains("{base+lv*2}"));

        // Inline preview vs auto-links expansion.
        let inline = decompile_with_links(&data, resolve, Some(&resolve_link), false).unwrap();
        assert!(inline.contains("<3::name_100`测试装备\n二行`>"));
        let expanded = decompile_with_links(&data, resolve, Some(&resolve_link), true).unwrap();
        assert!(expanded.contains("`测试装备\n二行`"));

        // Name extraction resolves opcode 8 links.
        assert_eq!(
            extract_nkpi_name_with_links(&data, &resolve, Some(&resolve_link)).as_deref(),
            Some("测试装备")
        );

        // Token editor roundtrip for op 9 + op 10.
        let tok_text = decompile_tokens(&data, resolve).unwrap();
        assert!(tok_text.contains("i64=5000000123"));
        assert!(tok_text.contains("\"base+lv*2\""));
        assert_eq!(
            compile_tokens(&tok_text, |id| (1..=4).contains(&id)).unwrap(),
            data
        );

        // 64-bit number search and op 10 string search.
        let matcher = KeywordMatcher::new("测试", false, false);
        assert_eq!(
            match_nkpi_script_tokens_with_links(
                &data,
                SearchKind::Name,
                None,
                None,
                &matcher,
                &resolve,
                Some(&resolve_link),
            ),
            Some(Some("测试装备".to_owned()))
        );
        assert!(
            match_nkpi_script_tokens_with_links(
                &data,
                SearchKind::Number,
                None,
                Some(val64),
                &matcher,
                &resolve,
                None,
            )
            .is_some()
        );
        assert!(
            match_nkpi_script_tokens_with_links(
                &data,
                SearchKind::String,
                Some(&[4].into()),
                None,
                &matcher,
                &resolve,
                None,
            )
            .is_some()
        );
    }

    #[test]
    fn compile_tokens_with_intern_handles_literals_and_validates_i64_pairs() {
        use super::{NkpiMutablePool, compile_tokens_with_intern};

        struct DummyPool(Vec<String>);
        impl NkpiMutablePool for DummyPool {
            fn is_valid_string_id(&self, id: i32) -> bool {
                id >= 1 && (id as usize) <= self.0.len()
            }
            fn intern_string(&mut self, text: &str) -> Result<i32, String> {
                if let Some(pos) = self.0.iter().position(|s| s == text) {
                    return Ok((pos + 1) as i32);
                }
                self.0.push(text.to_owned());
                Ok(self.0.len() as i32)
            }
        }

        let mut pool = DummyPool(vec!["[name]".into()]);
        let src = "\
#NKPI_Tokens B0D0
3\t1\t// existing id
5\t\"http://example.com//测试\" // trailing comment
6\t`[all]`
2\t1.5
9\ti64=5000000123
10\t\"base+lv*2\"
";
        let bytes = compile_tokens_with_intern(src, &mut pool).unwrap();
        assert_eq!(&bytes[..2], &[0xB0, 0xD0]);
        let tokens = super::split_token_stream(&bytes).unwrap().1;
        assert_eq!(tokens.len(), 7);
        assert_eq!(tokens[0][0], 3);
        assert_eq!(tokens[1][0], 5);
        assert_eq!(pool.0[1], "http://example.com//测试");
        assert_eq!(tokens[2][0], 6);
        assert_eq!(pool.0[2], "[all]");
        assert_eq!(tokens[3][0], 2);
        assert_eq!(
            f32::from_bits(u32::from_le_bytes(tokens[3][1..5].try_into().unwrap())),
            1.5f32
        );
        assert_eq!(tokens[4][0], 9);
        assert_eq!(tokens[5][0], 9);
        let hi = i32::from_le_bytes(tokens[4][1..5].try_into().unwrap());
        let lo = i32::from_le_bytes(tokens[5][1..5].try_into().unwrap());
        assert_eq!(super::combine_i64(hi, lo), 5_000_000_123);
        assert_eq!(tokens[6][0], 10);

        // Unpaired op 9 must fail.
        let bad = "#NKPI_Tokens none\n9\t1\n0\t2\n";
        assert!(compile_tokens_with_intern(bad, &mut pool).is_err());
    }

    #[test]
    fn compatible_nkpi_roundtrips_all_opcodes_and_interns_new_strings() {
        use super::{compile_compatible_nkpi, decompile_compatible_nkpi};

        let mut pool = vec![
            "[name]".to_owned(),
            "旧武器".to_owned(),
            "[usable job]".to_owned(),
            "[all]".to_owned(),
            "[/usable job]".to_owned(),
            "<3::key_1>".to_owned(),
            "base+lv*2".to_owned(),
            "sym_token".to_owned(),
        ];
        let mut raw = vec![0xB0, 0xD0];
        let push = |buf: &mut Vec<u8>, op: u8, v: i32| {
            buf.push(op);
            buf.extend_from_slice(&v.to_le_bytes());
        };
        push(&mut raw, 3, 1); // [name]
        push(&mut raw, 5, 2); // `旧武器`
        push(&mut raw, 0, 42);
        push(&mut raw, 2, 1.0f32.to_bits() as i32);
        push(&mut raw, 3, 3); // [usable job]
        push(&mut raw, 6, 4); // `[all]`
        push(&mut raw, 3, 5); // [/usable job]
        push(&mut raw, 8, 6); // <3::key_1>
        let big: i64 = 6_000_000_001;
        push(&mut raw, 9, (big >> 32) as i32);
        push(&mut raw, 9, big as i32);
        push(&mut raw, 10, 7); // {base+lv*2}
        push(&mut raw, 7, 8); // sym_token

        let text = decompile_compatible_nkpi(&raw, |id| pool[(id - 1) as usize].clone()).unwrap();
        let edited = text.replace("`旧武器`", "`测试太初武器`");
        let compiled = compile_compatible_nkpi(&edited, true, |s| {
            if let Some(pos) = pool.iter().position(|x| x == s) {
                Ok((pos + 1) as i32)
            } else {
                pool.push(s.to_owned());
                Ok(pool.len() as i32)
            }
        })
        .unwrap();
        let roundtripped =
            decompile_compatible_nkpi(&compiled, |id| pool[(id - 1) as usize].clone()).unwrap();
        assert_eq!(roundtripped, edited);
        assert!(pool.iter().any(|s| s == "测试太初武器"));
    }

    #[test]
    fn compatible_nkpi_lossless_roundtrip_edge_opcodes_and_non_finite_floats() {
        let mut pool = vec![
            "[section]".to_owned(),
            "[alt_sec]".to_owned(),
            "[literal_bracket]".to_owned(),
            "non_bracket_op6".to_owned(),
            "has `backtick`".to_owned(),
            "op7 with spaces // comment".to_owned(),
            "12345".to_owned(),
            "4=raw_expr".to_owned(),
        ];
        let mut raw = vec![0xB0, 0xD0];
        let push = |buf: &mut Vec<u8>, op: u8, v: i32| {
            buf.push(op);
            buf.extend_from_slice(&v.to_le_bytes());
        };
        push(&mut raw, 3, 1); // op 3 [section]
        push(&mut raw, 4, 2); // op 4 [alt_sec]
        push(&mut raw, 1, 77); // op 1 int variant
        push(&mut raw, 2, f32::NAN.to_bits() as i32); // op 2 NaN
        push(&mut raw, 2, f32::INFINITY.to_bits() as i32); // op 2 +Inf
        push(&mut raw, 5, 3); // op 5 with [...]
        push(&mut raw, 6, 4); // op 6 without [...]
        push(&mut raw, 5, 5); // op 5 with backticks
        push(&mut raw, 7, 6); // op 7 with spaces and //
        push(&mut raw, 7, 7); // op 7 numeric lookalike
        push(&mut raw, 10, 8); // op 10 colliding with typed syntax
        pool.push("a{b".to_owned());
        push(&mut raw, 10, 9); // op 10 containing '{'
        pool.push("line1\rline2".to_owned());
        push(&mut raw, 5, 10); // op 5 containing '\r'
        push(&mut raw, 6, 10); // op 6 containing '\r'

        let text =
            super::decompile_compatible_nkpi(&raw, |id| pool[(id - 1) as usize].clone()).unwrap();
        let compiled = super::compile_compatible_nkpi(&text, true, |s| {
            if let Some(pos) = pool.iter().position(|x| x == s) {
                Ok((pos + 1) as i32)
            } else {
                pool.push(s.to_owned());
                Ok(pool.len() as i32)
            }
        })
        .unwrap();
        assert_eq!(compiled, raw);
    }
}
