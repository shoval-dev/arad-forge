// SPDX-License-Identifier: GPL-3.0-only
//! Path-targeted headless PVF inspection, dry-run validation, transactional multi-file editing,
//! entry creation/cloning/deletion, atomic AI bookmark proofreading, and AI batch rollback.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::{Arc, RwLock, Weak};

use crate::core::archive::classic::compiler::{
    UNRECOGNIZED_TOKEN, compile, compile_converted_edit, compile_edit,
};
use crate::core::archive::classic::pack::PayloadState;
use crate::core::archive::classic::tables::{StringDelta, TableCheckpoint};
use crate::core::archive::nkpi::decompiler::{
    NkpiMutablePool, compile_compatible_nkpi_with_pool, compile_tokens, compile_tokens_with_intern,
    split_token_stream,
};
use crate::core::archive::render::{is_compiled_ani_candidate, is_text_like_ext};
use crate::core::archive::row_edit::NewEntrySpec;
use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::catalog::dict::is_plain_script_ext;
use crate::core::catalog::{AnnotationProfile, UserTagRule, normalize_rel_path};
use crate::core::text::mixed::TextCodec;

use super::super::history::{
    HistoryActor, HistoryKind, NewHistoryStep, RemovedRecord, StepMutation, WidePoolDelta,
    summarize_text_diff,
};
use super::annotations::invalidate_file_names;
use super::editing::encode_editor_text;
use super::nkpi_tree::{
    NkpiTreePack, has_nkpi_tokens_header, has_pvf_file_header, nkpi_affects_linked_names,
    nkpi_tree_mut,
};
use super::tree_ops::validate_archive_entry_path;
use super::{LoadedDocument, MAX_EDITOR_BYTES, WorkspaceSession};

/// One surgical search-and-replace patch against a PVF script/text file.
#[derive(Clone, Debug)]
pub struct TextPatch {
    pub old_text: String,
    pub new_text: String,
    pub replace_all: bool,
}

/// Operation kind for one file inside a transactional AI edit batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileOpKind {
    #[default]
    Edit,
    Create {
        clone_from: Option<String>,
    },
    Delete,
}

/// One file entry inside a transactional multi-file AI edit batch.
#[derive(Clone, Debug)]
pub struct BatchFileEdit {
    pub op: FileOpKind,
    pub path: String,
    pub content: Option<String>,
    pub edits: Vec<TextPatch>,
}

/// One bookmark/note/pin mutation inside an atomic, undoable AI bookmark batch.
#[derive(Clone, Debug)]
pub struct BookmarkOp {
    pub kind: String,
    pub action: String,
    pub tag: Option<String>,
    pub path: Option<String>,
    pub scope: Option<String>,
    pub file_type: Option<String>,
    pub comment: Option<String>,
}

/// Metadata returned after an AI-attributed edit or file creation is validated and recorded.
#[derive(Clone, Debug)]
pub struct AiEditSuccess {
    pub step_no: usize,
    pub path: String,
    pub kind: HistoryKind,
    pub summary: String,
    pub reason: String,
    pub line0: usize,
    pub byte_len: usize,
}

/// Non-destructive dry-run validation outcome for one file in `pvf_edit_file(dry_run=true)`.
#[derive(Clone, Debug)]
pub struct DryRunFileResult {
    pub path: String,
    pub kind: HistoryKind,
    pub summary: String,
    pub line0: usize,
    pub byte_len: usize,
    pub passed: bool,
    pub diagnostics: Vec<(usize, String)>,
}

struct PreparedOp {
    path: String,
    kind: HistoryKind,
    summary: String,
    line0: usize,
    before_bytes: Option<Vec<u8>>,
    before_payload: Option<PayloadState>,
    after_bytes: Option<Vec<u8>>,
    nkpi_data_type: Option<u32>,
    diagnostics: Vec<(usize, String)>,
}

// Only file imports accept the reversible #PVF_File dialect for existing
// NKPI scripts. Automation still requires an explicit token baseline.
pub(super) enum BatchInput {
    #[cfg(feature = "gui")]
    Import,
    Automation {
        auto_links: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NkpiScriptMode {
    Tokens,
    Compatible { has_magic: bool },
}

fn encode_new_utf16le(text: &str, with_bom: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 2 + if with_bom { 2 } else { 0 });
    if with_bom {
        out.extend_from_slice(&[0xFF, 0xFE]);
    }
    out.extend(crate::core::text::TextEncoding::Unicode.encode(text));
    out
}

fn compile_nkpi_script_with_mode(
    mode: NkpiScriptMode,
    text: &str,
    pool: &mut impl NkpiMutablePool,
) -> Result<Vec<u8>, (usize, String)> {
    match mode {
        NkpiScriptMode::Tokens => compile_tokens_with_intern(text, pool)
            .map_err(|(line, message)| (line + 1, format!("#NKPI_Tokens：{message}"))),
        NkpiScriptMode::Compatible { has_magic } => {
            compile_compatible_nkpi_with_pool(text, has_magic, pool)
                .map_err(|(line, message)| (line + 1, format!("#PVF_File：{message}")))
        }
    }
}

fn append_tail_wide_delta(
    additions: &mut Vec<(usize, WidePoolDelta)>,
    last_step: usize,
    base_len: usize,
    added_bytes: Vec<u8>,
) {
    if added_bytes.is_empty() {
        return;
    }
    if let Some((idx, delta)) = additions.last_mut()
        && *idx == last_step
        && delta.base_len + delta.added_bytes.len() == base_len
    {
        delta.added_bytes.extend_from_slice(&added_bytes);
    } else {
        additions.push((
            last_step,
            WidePoolDelta {
                base_len,
                added_bytes,
            },
        ));
    }
}

fn prepare_nkpi_batch_ops<P: NkpiMutablePool + NkpiTreePack>(
    archive: &mut P,
    prepared: &mut [PreparedOp],
    nkpi_scripts: &[(usize, NkpiScriptMode, String)],
    base_wide_len: usize,
    added_wide_bytes: &mut Vec<u8>,
    additions: &mut Vec<(usize, WidePoolDelta)>,
    check_cancel: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    // First pre-intern any non-ANSI path components for FileCreate ops into `str_w` and
    // attribute that delta to the earliest step so partial undo never truncates live name IDs.
    let names_base = archive.pool_w_len();
    let mut earliest_step: Option<usize> = nkpi_scripts.iter().map(|(i, _, _)| *i).min();
    for (idx, op) in prepared.iter_mut().enumerate() {
        if op.kind == HistoryKind::FileCreate {
            check_cancel()?;
            earliest_step = Some(earliest_step.map_or(idx, |m| m.min(idx)));
            if let Err(msg) = archive.intern_wide_path_components(&op.path) {
                op.diagnostics.push((1, msg));
            }
        }
    }
    if archive.pool_w_len() > names_base
        && let Some(s0) = earliest_step
    {
        let tail = archive.pool_w_tail(names_base);
        append_tail_wide_delta(additions, s0, names_base, tail);
    }

    for (index, script_mode, text) in nkpi_scripts {
        check_cancel()?;
        let op = &mut prepared[*index];
        let step_base = archive.pool_w_len();
        if let Some(raw) = op.before_bytes.as_deref() {
            archive.prewarm_intern_from_script(raw);
            match compile_nkpi_script_with_mode(*script_mode, text, archive) {
                Ok(bytes) if bytes == raw => {
                    archive.rollback_wide_pool(step_base);
                    op.diagnostics.push((1, "没有字节变更".into()));
                }
                Ok(bytes) => match archive.check_replacement(&op.path, &bytes) {
                    Ok(()) => {
                        if archive.pool_w_len() > step_base {
                            let tail = archive.pool_w_tail(step_base);
                            append_tail_wide_delta(additions, *index, step_base, tail);
                        }
                        op.after_bytes = Some(bytes);
                    }
                    Err(msg) => {
                        archive.rollback_wide_pool(step_base);
                        op.diagnostics.push((1, msg));
                    }
                },
                Err(diag) => {
                    archive.rollback_wide_pool(step_base);
                    op.diagnostics.push(diag);
                }
            }
        } else {
            match compile_nkpi_script_with_mode(*script_mode, text, archive) {
                Ok(bytes) => {
                    match archive.validate_new_entry(&op.path, &bytes, op.nkpi_data_type) {
                        Ok(dt) => {
                            op.nkpi_data_type = Some(dt);
                            if archive.pool_w_len() > step_base {
                                let tail = archive.pool_w_tail(step_base);
                                append_tail_wide_delta(additions, *index, step_base, tail);
                            }
                            op.after_bytes = Some(bytes);
                        }
                        Err(msg) => {
                            archive.rollback_wide_pool(step_base);
                            op.diagnostics.push((1, msg));
                        }
                    }
                }
                Err(diag) => {
                    archive.rollback_wide_pool(step_base);
                    op.diagnostics.push(diag);
                }
            }
        }
    }
    if archive.pool_w_len() > base_wide_len {
        *added_wide_bytes = archive.pool_w_tail(base_wide_len);
    }
    Ok(())
}

impl PreparedOp {
    fn dry_run_result(&self) -> DryRunFileResult {
        DryRunFileResult {
            path: self.path.clone(),
            kind: self.kind,
            summary: self.summary.clone(),
            line0: self.line0,
            byte_len: self.after_bytes.as_ref().map_or(0, Vec::len),
            passed: self.diagnostics.is_empty(),
            diagnostics: self.diagnostics.clone(),
        }
    }
}

fn wide_pool_tail_crc(pool_w: &crate::core::archive::nkpi::wide_pool::WideStringPool) -> u32 {
    pool_w.tail_crc32(4096)
}

enum BatchFormat {
    Classic {
        baseline: TableCheckpoint,
        additions: Vec<(usize, StringDelta)>,
    },
    Legacy,
    Nkpi {
        base_wide_len: usize,
        base_tail_crc: u32,
        added_wide_bytes: Vec<u8>,
        additions: Vec<(usize, WidePoolDelta)>,
    },
}

pub(crate) struct PreparedAiBatch {
    source: Weak<RwLock<Source>>,
    history_revision: u64,
    codec: TextCodec,
    encoding_auto: bool,
    format: BatchFormat,
    files: Vec<PreparedOp>,
}

impl PreparedAiBatch {
    pub(crate) fn preview(&self) -> Vec<DryRunFileResult> {
        self.files.iter().map(PreparedOp::dry_run_result).collect()
    }

    /// Check under the same lock as the writes. Direct archive replacements
    /// bypass history, so a matching revision alone is not sufficient.
    fn check_current(&self, session: &WorkspaceSession, source: &Source) -> Result<(), String> {
        let same_format = match (&self.format, source) {
            (BatchFormat::Classic { baseline, .. }, Source::Classic(pack)) => {
                pack.strtable.at_checkpoint(baseline)
            }
            (BatchFormat::Legacy, Source::Legacy(_)) => true,
            (
                BatchFormat::Nkpi {
                    base_wide_len,
                    base_tail_crc,
                    ..
                },
                Source::Nkpi(pack),
            ) => {
                pack.pool_w().len() == *base_wide_len
                    && wide_pool_tail_crc(pack.pool_w()) == *base_tail_crc
            }
            (
                BatchFormat::Nkpi {
                    base_wide_len,
                    base_tail_crc,
                    ..
                },
                Source::Protected(pack),
            ) => {
                pack.pool_w().len() == *base_wide_len
                    && wide_pool_tail_crc(pack.pool_w()) == *base_tail_crc
            }
            _ => false,
        };
        if !same_format
            || !source.can_edit()
            || session.history.revision() != self.history_revision
            || session
                .source
                .as_ref()
                .is_none_or(|s| !self.source.ptr_eq(&Arc::downgrade(s)))
            || source.text_codec() != self.codec
            || source.is_encoding_auto() != self.encoding_auto
        {
            return Err("封包、编码或历史已变化，请重新校验（整批未写入）".into());
        }
        for file in &self.files {
            if source.entry_size(&file.path) != file.before_bytes.as_ref().map(Vec::len)
                || file
                    .before_bytes
                    .as_ref()
                    .is_some_and(|raw| source.read_file(&file.path) != *raw)
            {
                return Err(format!(
                    "条目 {} 已修改，请重新校验（整批未写入）",
                    file.path
                ));
            }
        }
        Ok(())
    }
}

/// Snapshot of an archive entry rendered for MCP inspection.
pub struct RenderedEntry {
    pub path: String,
    pub rendered: Rendered,
    pub raw: Vec<u8>,
    pub is_script_editable: bool,
    pub is_text_editable: bool,
}

const PVF_SYNTAX_HINT: &str = "提示：经典二进制 PVF 脚本须以 #PVF_File 开头，Token 之间只能用 Tab(\\t) 或换行分隔（禁止用空格分隔标签与数值），字符串须用反引号 `...` 包裹，浮点数须保留小数点（如 1.0），且不支持 // 注释。";

impl RenderedEntry {
    fn read_raw(source: &Source, path: &str) -> Result<Vec<u8>, String> {
        if path.is_empty() {
            return Err("文件路径不能为空".into());
        }
        let Some(expected) = source.entry_size(path) else {
            if let Some(cand) = source.find_path_by_suffix(path, None)
                && cand != path
            {
                return Err(format!("封包内不存在文件：{path}（你是否指：`{cand}`？）"));
            }
            return Err(format!("封包内不存在文件：{path}"));
        };
        let raw = source.read_file(path);
        if raw.len() != expected {
            return Err(format!(
                "条目读取不完整: {path}（{} / {expected} 字节）",
                raw.len()
            ));
        }
        Ok(raw)
    }

    pub(super) fn read(
        source: &Source,
        path_raw: &str,
        mode: DecompileMode,
        auto_links: bool,
    ) -> Result<Self, String> {
        let path = normalize_rel_path(path_raw);
        let raw = Self::read_raw(source, &path)?;
        let rendered = source.render_bytes(&path, &raw, mode, auto_links);
        // Keep Classic's headless size policy. Other formats follow the
        // editor's decoded size limit as well as its lossless/mode checks.
        let editable = |text: &str| {
            source.can_edit()
                && (matches!(source, Source::Classic(_)) || text.len() <= MAX_EDITOR_BYTES)
        };
        let is_script_editable = match (&rendered, source) {
            (Rendered::Script { .. }, Source::Classic(_)) => true,
            (Rendered::Script { text, .. }, Source::Nkpi(_) | Source::Protected(_)) => {
                // A non-script can have a script-like preview. Only type 1 is
                // reversible, including an empty stream after the last deletion.
                matches!(mode, DecompileMode::NkpiTokens | DecompileMode::Compatible)
                    && editable(text)
                    && source.entry_nkpi_data_type(&path) == Some(1)
            }
            _ => false,
        };
        let is_text_editable =
            matches!(&rendered, Rendered::Text { text, lossless: true, .. } if editable(text));
        Ok(Self {
            path,
            rendered,
            raw,
            is_script_editable,
            is_text_editable,
        })
    }
}

/// Compile only the reversible editor representation. The archive's own
/// replacement check also enforces layout constraints (notably channel.txt).
fn prepare_replacement(
    source: &Source,
    path: &str,
    script: bool,
    original: &[u8],
    text: &str,
) -> Result<Vec<u8>, (usize, String)> {
    let bytes = match source {
        Source::Nkpi(archive) if script => {
            compile_tokens(text, |id| archive.is_valid_string_id(id))
                .map_err(|(line, message)| (line + 1, format!("#NKPI_Tokens：{message}")))?
        }
        Source::Protected(archive) if script => {
            compile_tokens(text, |id| archive.is_valid_string_id(id))
                .map_err(|(line, message)| (line + 1, format!("#NKPI_Tokens：{message}")))?
        }
        _ => encode_editor_text(source, path, text, original).map_err(|msg| (1, msg))?,
    };
    if bytes == original {
        return Err((1, "没有字节变更".into()));
    }
    match source {
        Source::Legacy(pack) => pack.prepare_replacement(path, &bytes),
        Source::Nkpi(pack) => pack.prepare_replacement(path, &bytes),
        Source::Protected(pack) => pack.prepare_replacement(path, &bytes),
        _ => unreachable!("only Legacy, NKPI, and Protected replace existing entries"),
    }
    .map_err(|msg| (1, msg))?;
    Ok(bytes)
}

#[cfg(feature = "gui")]
pub(super) struct PreparedTextInput {
    pub path: String,
    pub before_bytes: Vec<u8>,
    pub before_text: String,
    pub after_text: String,
    pub is_script: bool,
}

#[cfg(feature = "gui")]
pub(super) struct PreparedRawInput {
    pub path: String,
    pub before_bytes: Vec<u8>,
    pub after_bytes: Vec<u8>,
    pub kind: HistoryKind,
    pub summary: String,
    pub line0: usize,
}

impl WorkspaceSession {
    /// Compiles and validates pre-read/pre-transformed batch edits without re-reading or
    /// re-decompiling every file a second time. Skips entries whose compiled bytes are unchanged.
    #[cfg(feature = "gui")]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_precomputed_batch(
        src_arc: &Arc<RwLock<Source>>,
        history_revision: u64,
        text_inputs: Vec<PreparedTextInput>,
        raw_inputs: Vec<PreparedRawInput>,
        check_cancel: impl Fn() -> Result<(), String>,
    ) -> Result<PreparedAiBatch, String> {
        use rayon::prelude::*;

        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        let (codec, encoding_auto) = (guard.text_codec(), guard.is_encoding_auto());
        if !guard.can_edit() {
            return Err("当前打开的封包格式仅支持只读预览".into());
        }
        let mut format = match &*guard {
            Source::Classic(pack) => BatchFormat::Classic {
                baseline: pack.strtable.checkpoint(),
                additions: Vec::new(),
            },
            Source::Legacy(_) => BatchFormat::Legacy,
            Source::Nkpi(archive) => BatchFormat::Nkpi {
                base_wide_len: archive.pool_w().len(),
                base_tail_crc: wide_pool_tail_crc(archive.pool_w()),
                added_wide_bytes: Vec::new(),
                additions: Vec::new(),
            },
            Source::Protected(archive) => BatchFormat::Nkpi {
                base_wide_len: archive.pool_w().len(),
                base_tail_crc: wide_pool_tail_crc(archive.pool_w()),
                added_wide_bytes: Vec::new(),
                additions: Vec::new(),
            },
            Source::Npk(_) => {
                return Err("当前打开的封包格式仅支持只读预览".into());
            }
        };

        let mut seen_paths = HashSet::with_capacity(text_inputs.len() + raw_inputs.len());
        let mut prepared: Vec<PreparedOp> =
            Vec::with_capacity(text_inputs.len() + raw_inputs.len());
        let mut classic_scripts: Vec<(usize, String, String)> = Vec::new();
        let mut nkpi_scripts: Vec<(usize, String)> = Vec::new();
        let mut non_classic_work: Vec<(usize, String, bool, Vec<u8>, String)> = Vec::new();

        for input in text_inputs {
            check_cancel()?;
            let path = normalize_rel_path(&input.path);
            if !seen_paths.insert(path.clone()) || path == "stringtable.bin" {
                return Err(format!("重复或保留条目：{path}"));
            }
            let (summary, line0) = summarize_text_diff(&input.before_text, &input.after_text);
            let kind = if input.is_script {
                HistoryKind::ScriptEdit
            } else {
                HistoryKind::TextEdit
            };
            let mut op = PreparedOp {
                path: path.clone(),
                kind,
                summary,
                line0,
                before_bytes: Some(input.before_bytes),
                before_payload: None,
                after_bytes: None,
                nkpi_data_type: None,
                diagnostics: Vec::new(),
            };
            let exists_after = |p: &str| guard.entry_size(p).is_some();
            if let Err(diag) = validate_lst_relative_paths(
                &op.path,
                &input.before_text,
                &input.after_text,
                exists_after,
            ) {
                op.diagnostics.push(diag);
            } else if matches!(format, BatchFormat::Classic { .. }) {
                if input.is_script {
                    classic_scripts.push((prepared.len(), input.before_text, input.after_text));
                } else {
                    match encode_editor_text(
                        &guard,
                        &op.path,
                        &input.after_text,
                        op.before_bytes.as_deref().unwrap_or(&[]),
                    ) {
                        Ok(bytes) => op.after_bytes = Some(bytes),
                        Err(msg) => op.diagnostics.push((1, msg)),
                    }
                }
            } else if input.is_script && matches!(format, BatchFormat::Nkpi { .. }) {
                nkpi_scripts.push((prepared.len(), input.after_text));
            } else {
                let idx = prepared.len();
                let raw_clone = op.before_bytes.as_ref().unwrap().clone();
                non_classic_work.push((idx, path, input.is_script, raw_clone, input.after_text));
            }
            prepared.push(op);
        }

        if !non_classic_work.is_empty() {
            let source_ref: &Source = &guard;
            let compiled_results: Vec<_> = non_classic_work
                .into_par_iter()
                .map(|(idx, path, is_script, raw, after_text)| {
                    let res = prepare_replacement(source_ref, &path, is_script, &raw, &after_text);
                    (idx, res)
                })
                .collect();
            for (idx, res) in compiled_results {
                match res {
                    Ok(bytes) => prepared[idx].after_bytes = Some(bytes),
                    Err(diag) => prepared[idx].diagnostics.push(diag),
                }
            }
        }

        for input in raw_inputs {
            check_cancel()?;
            let path = normalize_rel_path(&input.path);
            if !seen_paths.insert(path.clone()) || path == "stringtable.bin" {
                return Err(format!("不能覆盖保留条目或重复导入：{path}"));
            }
            if input.after_bytes == input.before_bytes {
                continue;
            }
            match &*guard {
                Source::Nkpi(pack) => {
                    pack.prepare_replacement(&path, &input.after_bytes)?;
                }
                Source::Protected(pack) => {
                    pack.prepare_replacement(&path, &input.after_bytes)?;
                }
                Source::Legacy(pack) => {
                    pack.prepare_replacement(&path, &input.after_bytes)?;
                }
                _ => {}
            }
            prepared.push(PreparedOp {
                path,
                kind: input.kind,
                summary: input.summary,
                line0: input.line0,
                before_bytes: Some(input.before_bytes),
                before_payload: None,
                after_bytes: Some(input.after_bytes),
                nkpi_data_type: None,
                diagnostics: Vec::new(),
            });
        }

        if let (Source::Classic(pack), BatchFormat::Classic { additions, .. }) =
            (&mut *guard, &mut format)
        {
            pack.strtable.without_changes(|table| {
                for (index, before_text, text) in classic_scripts {
                    check_cancel()?;
                    let op = &mut prepared[index];
                    let checkpoint = table.checkpoint();
                    let compiled = match op.before_bytes.as_deref() {
                        Some(raw) => compile_edit(table, raw, &before_text, &text),
                        None => compile(table, &text),
                    };
                    match compiled {
                        Ok(bytes) => {
                            op.after_bytes = Some(bytes);
                            if let Some(delta) = table.additions_since(checkpoint) {
                                additions.push((index, delta));
                            }
                        }
                        Err(errs) => {
                            op.diagnostics = errs
                                .into_iter()
                                .take(30)
                                .map(|(l, tok)| (l, format_compile_diag(&text, l, &tok)))
                                .collect();
                        }
                    }
                }
                Ok::<_, String>(())
            })?;
        }

        if !nkpi_scripts.is_empty()
            && let BatchFormat::Nkpi {
                base_wide_len,
                added_wide_bytes,
                additions,
                ..
            } = &mut format
        {
            match &mut *guard {
                Source::Nkpi(pack) => {
                    pack.without_pool_changes(|archive| {
                        for (index, text) in &nkpi_scripts {
                            check_cancel()?;
                            let op = &mut prepared[*index];
                            let raw = op.before_bytes.as_deref().unwrap_or(&[]);
                            let step_base = archive.pool_w().len();
                            archive.prewarm_intern_from_script(raw);
                            match compile_nkpi_script_with_mode(
                                NkpiScriptMode::Tokens,
                                text,
                                archive,
                            ) {
                                Ok(bytes) if bytes == raw => {
                                    archive.rollback_wide_pool(step_base);
                                    op.after_bytes = Some(bytes);
                                }
                                Ok(bytes) => match archive.prepare_replacement(&op.path, &bytes) {
                                    Ok(_) => {
                                        if archive.pool_w().len() > step_base {
                                            additions.push((
                                                *index,
                                                WidePoolDelta {
                                                    base_len: step_base,
                                                    added_bytes: archive
                                                        .pool_w()
                                                        .slice_tail_to_vec(step_base),
                                                },
                                            ));
                                        }
                                        op.after_bytes = Some(bytes);
                                    }
                                    Err(msg) => {
                                        archive.rollback_wide_pool(step_base);
                                        op.diagnostics.push((1, msg));
                                    }
                                },
                                Err(diag) => {
                                    archive.rollback_wide_pool(step_base);
                                    op.diagnostics.push(diag);
                                }
                            }
                        }
                        if archive.pool_w().len() > *base_wide_len {
                            *added_wide_bytes = archive.pool_w().slice_tail_to_vec(*base_wide_len);
                        }
                        Ok::<_, String>(())
                    })?;
                }
                Source::Protected(pack) => {
                    pack.without_pool_changes(|archive| {
                        for (index, text) in &nkpi_scripts {
                            check_cancel()?;
                            let op = &mut prepared[*index];
                            let raw = op.before_bytes.as_deref().unwrap_or(&[]);
                            let step_base = archive.pool_w().len();
                            archive.prewarm_intern_from_script(raw);
                            match compile_nkpi_script_with_mode(
                                NkpiScriptMode::Tokens,
                                text,
                                archive,
                            ) {
                                Ok(bytes) if bytes == raw => {
                                    archive.rollback_wide_pool(step_base);
                                    op.after_bytes = Some(bytes);
                                }
                                Ok(bytes) => match archive.prepare_replacement(&op.path, &bytes) {
                                    Ok(_) => {
                                        if archive.pool_w().len() > step_base {
                                            additions.push((
                                                *index,
                                                WidePoolDelta {
                                                    base_len: step_base,
                                                    added_bytes: archive
                                                        .pool_w()
                                                        .slice_tail_to_vec(step_base),
                                                },
                                            ));
                                        }
                                        op.after_bytes = Some(bytes);
                                    }
                                    Err(msg) => {
                                        archive.rollback_wide_pool(step_base);
                                        op.diagnostics.push((1, msg));
                                    }
                                },
                                Err(diag) => {
                                    archive.rollback_wide_pool(step_base);
                                    op.diagnostics.push(diag);
                                }
                            }
                        }
                        if archive.pool_w().len() > *base_wide_len {
                            *added_wide_bytes = archive.pool_w().slice_tail_to_vec(*base_wide_len);
                        }
                        Ok::<_, String>(())
                    })?;
                }
                _ => {}
            }
        }

        // Drop no-op compiled entries (e.g., whitespace/comment-only edits that produce identical bytes)
        // while keeping additions indices synchronized.
        let mut keep = Vec::with_capacity(prepared.len());
        let mut remap = vec![None; prepared.len()];
        for (old_idx, op) in prepared.into_iter().enumerate() {
            if op.diagnostics.is_empty() && op.before_bytes == op.after_bytes {
                continue;
            }
            remap[old_idx] = Some(keep.len());
            keep.push(op);
        }
        match &mut format {
            BatchFormat::Classic { additions, .. } => {
                additions.retain_mut(|(idx, _)| {
                    if let Some(next) = remap[*idx] {
                        *idx = next;
                        true
                    } else {
                        false
                    }
                });
            }
            BatchFormat::Nkpi { additions, .. } => {
                additions.retain_mut(|(idx, _)| {
                    if let Some(next) = remap[*idx] {
                        *idx = next;
                        true
                    } else {
                        false
                    }
                });
            }
            BatchFormat::Legacy => {}
        }
        for op in &mut keep {
            if op.diagnostics.is_empty() && op.after_bytes.is_none() {
                op.diagnostics.push((1, "缺少有效写入内容".into()));
            }
        }
        Ok(PreparedAiBatch {
            source: Arc::downgrade(src_arc),
            history_revision,
            codec,
            encoding_auto,
            format,
            files: keep,
        })
    }

    /// Reads and renders any existing entry in the opened archive without changing GUI selection.
    pub fn render_entry_for_mcp(
        &self,
        path_raw: &str,
        mode: DecompileMode,
        auto_links: bool,
    ) -> Result<RenderedEntry, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开任何 PVF/NPK 封包")?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        let mut entry = RenderedEntry::read(&guard, path_raw, mode, auto_links)?;
        // Automation patches always target the token representation, even
        // though interactive file imports can also compile compatible text.
        if matches!(&*guard, Source::Nkpi(_) | Source::Protected(_))
            && mode != DecompileMode::NkpiTokens
        {
            entry.is_script_editable = false;
        }
        Ok(entry)
    }

    /// Validate without modifying the archive, editor, tree, or history.
    /// Creation, cloning and deletion are supported only for Classic PVF.
    pub fn dry_run_ai_batch_edits(
        &self,
        items: &[BatchFileEdit],
        auto_links: bool,
    ) -> Result<Vec<DryRunFileResult>, String> {
        Ok(self.prepare_ai_batch_edits(items, auto_links)?.preview())
    }

    /// Single validation/compilation path shared by preview and commit. Only private
    /// copies of the string table and payloads are changed; no session state is written.
    pub(crate) fn prepare_ai_batch_edits(
        &self,
        items: &[BatchFileEdit],
        auto_links: bool,
    ) -> Result<PreparedAiBatch, String> {
        let src = self.source.as_ref().ok_or("当前未打开封包")?;
        Self::prepare_batch(
            src,
            self.history.revision(),
            self.selected_path
                .as_deref()
                .map(|p| (p, self.selected_raw.as_slice())),
            items,
            BatchInput::Automation { auto_links },
            Vec::new(),
            || Ok(()),
        )
    }

    pub(super) fn prepare_batch(
        src: &Arc<RwLock<Source>>,
        history_revision: u64,
        selected: Option<(&str, &[u8])>,
        items: &[BatchFileEdit],
        input: BatchInput,
        raw_imports: Vec<(String, Vec<u8>)>,
        check_cancel: impl Fn() -> Result<(), String>,
    ) -> Result<PreparedAiBatch, String> {
        let (auto_links, file_import) = match input {
            #[cfg(feature = "gui")]
            BatchInput::Import => (false, true),
            BatchInput::Automation { auto_links } => (auto_links, false),
        };
        if items.is_empty() && raw_imports.is_empty() {
            return Err("批量编辑列表不能为空".into());
        }
        // Render all baselines and compile against one consistent snapshot.
        let mut guard = src.write().unwrap_or_else(|e| e.into_inner());
        let source = &*guard;
        let mut seen_paths = HashSet::with_capacity(items.len());
        let mut created = HashSet::new();
        let mut deleted = HashSet::new();
        for item in items {
            check_cancel()?;
            let p = normalize_rel_path(&item.path);
            if p.is_empty() {
                return Err("文件路径不能为空".into());
            }
            // Removing a surrounding slash can expose whitespace. A second
            // normalization must never redirect a create to an existing row.
            if p.trim() != p {
                return Err(format!("封包路径规范化后首尾仍有空白: {:?}", item.path));
            }
            if p == "stringtable.bin" && matches!(source, Source::Classic(_)) {
                return Err("stringtable.bin 由脚本编译器维护，请编辑引用它的脚本条目".into());
            }
            if !seen_paths.insert(p.clone()) {
                return Err(format!("同一 batch 内重复出现路径：{p}"));
            }
            match item.op {
                FileOpKind::Edit => {}
                _ if !source.can_edit_tree() => {
                    return Err(format!(
                        "当前格式（{}）不支持新建、克隆或删除文件，只能编辑已有条目",
                        source.kind_label()
                    ));
                }
                FileOpKind::Create { .. } => {
                    let validated = validate_archive_entry_path(&item.path, source, false)?;
                    created.insert(validated);
                }
                FileOpKind::Delete => {
                    deleted.insert(p);
                }
            }
        }
        for (raw_path, _) in &raw_imports {
            let p = normalize_rel_path(raw_path);
            if !p.is_empty() && source.entry_size(&p).is_none() {
                created.insert(p);
            }
        }
        let mut format = match source {
            Source::Classic(pack) => BatchFormat::Classic {
                baseline: pack.strtable.checkpoint(),
                additions: Vec::new(),
            },
            Source::Legacy(_) => BatchFormat::Legacy,
            Source::Nkpi(archive) if archive.can_edit() => BatchFormat::Nkpi {
                base_wide_len: archive.pool_w().len(),
                base_tail_crc: wide_pool_tail_crc(archive.pool_w()),
                added_wide_bytes: Vec::new(),
                additions: Vec::new(),
            },
            Source::Protected(archive) if archive.can_edit() => BatchFormat::Nkpi {
                base_wide_len: archive.pool_w().len(),
                base_tail_crc: wide_pool_tail_crc(archive.pool_w()),
                added_wide_bytes: Vec::new(),
                additions: Vec::new(),
            },
            _ => return Err("当前封包为只读，无法在线编辑".into()),
        };
        // NKPI/Protected structured renderings are display prose, never edit input.
        let mode = if matches!(source, Source::Nkpi(_) | Source::Protected(_)) {
            DecompileMode::NkpiTokens
        } else {
            DecompileMode::Structured
        };
        let exists_after = |p: &str| {
            !deleted.contains(p) && (created.contains(p) || source.entry_size(p).is_some())
        };
        let mut prepared = Vec::with_capacity(items.len());
        let mut scripts = Vec::new();
        let mut nkpi_scripts: Vec<(usize, NkpiScriptMode, String)> = Vec::new();
        let is_nkpi_like = matches!(source, Source::Nkpi(_) | Source::Protected(_));
        for item in items {
            check_cancel()?;
            let path = normalize_rel_path(&item.path);
            let mut ani_template = None;
            let mut nkpi_mode: Option<NkpiScriptMode> = None;
            let mut nkpi_data_type: Option<u32> = None;
            let mut utf16_bom: Option<bool> = None;
            let (text, before_text, before_bytes, script, kind, summary, line0) = match &item.op {
                FileOpKind::Delete => {
                    let raw = RenderedEntry::read_raw(source, &path)?;
                    prepared.push(PreparedOp {
                        path,
                        kind: HistoryKind::FileDelete,
                        summary: format!("删除文件（原 {} B）", raw.len()),
                        line0: 0,
                        before_bytes: Some(raw),
                        before_payload: None,
                        after_bytes: None,
                        nkpi_data_type: None,
                        diagnostics: Vec::new(),
                    });
                    continue;
                }
                FileOpKind::Create { clone_from } => {
                    if source.entry_size(&path).is_some() {
                        return Err(format!("文件 {path} 已存在，请改用 op=\"edit\" 修改"));
                    }
                    let has_classic_stringtable = matches!(
                        source,
                        Source::Classic(pack) if pack.get_file_index("stringtable.bin").is_some()
                    );
                    let (text, script, summary) = if let Some(tpl) = clone_from {
                        let entry = RenderedEntry::read(source, tpl, mode, auto_links)?;
                        let original = match &entry.rendered {
                            Rendered::Script { text, .. } | Rendered::Text { text, .. } => text,
                            _ => return Err(format!("模板文件 {} 不是文本/脚本文件", entry.path)),
                        };
                        let text = if !item.edits.is_empty() {
                            apply_patches(original, &item.edits)
                                .map_err(|e| format!("{path}：{e}"))?
                        } else {
                            item.content.clone().unwrap_or_else(|| original.clone())
                        };
                        if is_compiled_ani_candidate(&entry.path, &entry.raw) {
                            if !path.ends_with(".ani") {
                                return Err("编译版 ANI 只能克隆为 .ani 文件".into());
                            }
                            ani_template = Some(entry.raw.clone());
                        }
                        let script = if is_nkpi_like {
                            let tpl_dt = source.entry_nkpi_data_type(&entry.path);
                            if entry.is_script_editable {
                                nkpi_data_type = Some(1);
                                nkpi_mode = Some(NkpiScriptMode::Tokens);
                                true
                            } else if tpl_dt == Some(3) {
                                nkpi_data_type = Some(3);
                                utf16_bom = Some(entry.raw.starts_with(&[0xFF, 0xFE]));
                                false
                            } else {
                                nkpi_data_type = tpl_dt;
                                false
                            }
                        } else {
                            has_classic_stringtable
                                && entry.is_script_editable
                                && (!is_text_like_ext(&path) || is_plain_script_ext(&path))
                        };
                        (text, script, format!("从 {} 克隆新建", entry.path))
                    } else {
                        let raw_text = item
                            .content
                            .as_ref()
                            .ok_or("未指定 clone_from 时必须提供 `content` 内容")?;
                        let trimmed = raw_text.trim_start_matches('\u{feff}');
                        let has_pvf_header = has_pvf_file_header(trimmed);
                        let has_nkpi_header = has_nkpi_tokens_header(trimmed);
                        let allow_script_ext =
                            !is_text_like_ext(&path) || is_plain_script_ext(&path);
                        let (text, script) = if is_nkpi_like {
                            if has_nkpi_header {
                                nkpi_data_type = Some(1);
                                nkpi_mode = Some(NkpiScriptMode::Tokens);
                                (trimmed.to_owned(), true)
                            } else if has_pvf_header && allow_script_ext {
                                nkpi_data_type = Some(1);
                                nkpi_mode = Some(NkpiScriptMode::Compatible {
                                    has_magic: source.scripts_use_magic(),
                                });
                                (trimmed.to_owned(), true)
                            } else {
                                nkpi_data_type = Some(3);
                                utf16_bom = Some(true);
                                (raw_text.clone(), false)
                            }
                        } else {
                            let script =
                                has_classic_stringtable && has_pvf_header && allow_script_ext;
                            let text = if script {
                                trimmed.to_owned()
                            } else {
                                raw_text.clone()
                            };
                            (text, script)
                        };
                        (text, script, "新建文件".to_owned())
                    };
                    (
                        text,
                        String::new(),
                        None,
                        script,
                        HistoryKind::FileCreate,
                        summary,
                        0,
                    )
                }
                FileOpKind::Edit => {
                    if item.content.is_some() && !item.edits.is_empty() {
                        return Err(format!(
                            "文件 {} 请二选一提供 `edits` 补丁数组或 `content` 全文，不要同时传入",
                            item.path
                        ));
                    }
                    if item.content.is_none() && item.edits.is_empty() {
                        return Err(format!(
                            "文件 {} 缺少修改内容：请提供 `edits` 补丁数组或 `content` 全文",
                            item.path
                        ));
                    }
                    // Validate .lst paths and record the history diff against the
                    // same dialect that the file importer showed in its preview.
                    let edit_mode = if file_import
                        && is_nkpi_like
                        && item.content.as_deref().is_some_and(has_pvf_file_header)
                    {
                        DecompileMode::Compatible
                    } else {
                        mode
                    };
                    let entry = RenderedEntry::read(source, &path, edit_mode, auto_links)?;
                    if is_nkpi_like && entry.is_script_editable {
                        nkpi_mode = Some(if edit_mode == DecompileMode::Compatible {
                            NkpiScriptMode::Compatible {
                                has_magic: split_token_stream(&entry.raw)
                                    .is_some_and(|(magic, _)| magic),
                            }
                        } else {
                            NkpiScriptMode::Tokens
                        });
                    }
                    if !entry.is_script_editable && !entry.is_text_editable {
                        return Err(format!("文件 {path} 不可编辑（需要可编译脚本或无损文本）"));
                    }
                    if !matches!(source, Source::Classic(_))
                        && selected.is_some_and(|(p, raw)| p == path && raw != entry.raw)
                    {
                        return Err(format!("条目 {path} 已修改，请重新载入后再应用"));
                    }
                    let before = match entry.rendered {
                        Rendered::Script { text, .. } | Rendered::Text { text, .. } => text,
                        _ => return Err(format!("文件 {path} 无法作为文本或脚本渲染")),
                    };
                    let text = if !item.edits.is_empty() {
                        apply_patches(&before, &item.edits).map_err(|e| format!("{path}：{e}"))?
                    } else {
                        item.content.clone().unwrap_or_default()
                    };
                    let (summary, line0) = summarize_text_diff(&before, &text);
                    let kind = if entry.is_script_editable {
                        HistoryKind::ScriptEdit
                    } else {
                        HistoryKind::TextEdit
                    };
                    (
                        text,
                        before,
                        Some(entry.raw),
                        entry.is_script_editable,
                        kind,
                        summary,
                        line0,
                    )
                }
            };
            let mut op = PreparedOp {
                path,
                kind,
                summary,
                line0,
                before_bytes,
                before_payload: None,
                after_bytes: None,
                nkpi_data_type,
                diagnostics: Vec::new(),
            };
            if matches!(format, BatchFormat::Classic { .. }) {
                if let Err(diag) =
                    validate_lst_relative_paths(&op.path, &before_text, &text, exists_after)
                {
                    if kind == HistoryKind::FileCreate {
                        op.line0 = diag.0.saturating_sub(1);
                    }
                    op.diagnostics.push(diag);
                } else if script {
                    scripts.push((prepared.len(), before_text, text));
                } else {
                    match encode_editor_text(
                        source,
                        &op.path,
                        &text,
                        op.before_bytes
                            .as_deref()
                            .or(ani_template.as_deref())
                            .unwrap_or(&[]),
                    ) {
                        Ok(bytes)
                            if op.before_bytes.as_ref() == Some(&bytes)
                                && is_compiled_ani_candidate(&op.path, &bytes) =>
                        {
                            op.diagnostics.push((1, "没有字节变更".into()));
                        }
                        Ok(bytes) => op.after_bytes = Some(bytes),
                        Err(msg) => op.diagnostics.push((1, msg)),
                    }
                }
            } else if let Some(raw) = op.before_bytes.as_deref() {
                if let Err(diag) =
                    validate_lst_relative_paths(&op.path, &before_text, &text, exists_after)
                {
                    op.diagnostics.push(diag);
                } else if script && matches!(format, BatchFormat::Nkpi { .. }) {
                    nkpi_scripts.push((
                        prepared.len(),
                        nkpi_mode.unwrap_or(NkpiScriptMode::Tokens),
                        text,
                    ));
                } else {
                    match prepare_replacement(source, &op.path, script, raw, &text) {
                        Ok(bytes) => op.after_bytes = Some(bytes),
                        Err(diag) => op.diagnostics.push(diag),
                    }
                }
            } else if let Err(diag) =
                validate_lst_relative_paths(&op.path, &before_text, &text, exists_after)
            {
                op.line0 = diag.0.saturating_sub(1);
                op.diagnostics.push(diag);
            } else if script && matches!(format, BatchFormat::Nkpi { .. }) {
                nkpi_scripts.push((
                    prepared.len(),
                    nkpi_mode.unwrap_or(NkpiScriptMode::Tokens),
                    text,
                ));
            } else if matches!(format, BatchFormat::Nkpi { .. }) && op.nkpi_data_type == Some(3) {
                op.after_bytes = Some(encode_new_utf16le(&text, utf16_bom.unwrap_or(true)));
            } else {
                match encode_editor_text(source, &op.path, &text, &[]) {
                    Ok(bytes) => op.after_bytes = Some(bytes),
                    Err(msg) => op.diagnostics.push((1, msg)),
                }
            }
            prepared.push(op);
        }
        for (raw_path, bytes) in raw_imports {
            check_cancel()?;
            let path = normalize_rel_path(&raw_path);
            if path.is_empty() || path.trim() != path {
                return Err(format!("封包路径无效: {:?}", raw_path));
            }
            if !seen_paths.insert(path.clone())
                || (path == "stringtable.bin" && matches!(source, Source::Classic(_)))
            {
                return Err(format!("不能覆盖保留条目或重复导入：{path}"));
            }
            if source.entry_size(&path).is_none() {
                if !source.can_edit_tree() {
                    return Err(format!(
                        "当前格式（{}）不支持导入新文件，只能更新已有条目",
                        source.kind_label()
                    ));
                }
                let path = validate_archive_entry_path(&raw_path, source, false)?;
                let nkpi_dt = match source {
                    Source::Nkpi(pack) => Some(pack.validate_new_entry(&path, &bytes, None)?),
                    Source::Protected(pack) => Some(pack.validate_new_entry(&path, &bytes, None)?),
                    _ => None,
                };
                prepared.push(PreparedOp {
                    summary: "新建文件".to_owned(),
                    path,
                    kind: HistoryKind::FileCreate,
                    line0: 0,
                    before_bytes: None,
                    before_payload: None,
                    after_bytes: Some(bytes),
                    nkpi_data_type: nkpi_dt,
                    diagnostics: Vec::new(),
                });
            } else {
                let before = RenderedEntry::read_raw(source, &path)?;
                match source {
                    Source::Nkpi(pack) => {
                        pack.prepare_replacement(&path, &bytes)?;
                    }
                    Source::Protected(pack) => {
                        pack.prepare_replacement(&path, &bytes)?;
                    }
                    Source::Legacy(pack) => {
                        pack.prepare_replacement(&path, &bytes)?;
                    }
                    _ => {}
                }
                prepared.push(PreparedOp {
                    summary: format!("导入原始字节（{} → {} B）", before.len(), bytes.len()),
                    path,
                    kind: HistoryKind::RawImport,
                    line0: 0,
                    before_bytes: Some(before),
                    before_payload: None,
                    after_bytes: Some(bytes),
                    nkpi_data_type: None,
                    diagnostics: Vec::new(),
                });
            }
        }
        // Render every baseline before borrowing the compiler table mutably.
        // The table is append-only: compile in order, save just the new suffix
        // per step, and roll back before the source lock is released.
        if let (Source::Classic(pack), BatchFormat::Classic { additions, .. }) =
            (&mut *guard, &mut format)
        {
            pack.strtable.without_changes(|table| {
                for (index, before_text, text) in scripts {
                    check_cancel()?;
                    let op = &mut prepared[index];
                    let checkpoint = table.checkpoint();
                    let compiled = match op.before_bytes.as_deref() {
                        Some(raw) if !auto_links => compile_edit(table, raw, &before_text, &text),
                        Some(raw) => compile_converted_edit(table, raw, &text),
                        None => compile(table, &text),
                    };
                    match compiled {
                        Ok(bytes) => {
                            op.after_bytes = Some(bytes);
                            if let Some(delta) = table.additions_since(checkpoint) {
                                additions.push((index, delta));
                            }
                        }
                        Err(errs) => {
                            op.diagnostics = errs
                                .into_iter()
                                .take(30)
                                .map(|(l, tok)| (l, format_compile_diag(&text, l, &tok)))
                                .collect();
                        }
                    }
                }
                Ok::<_, String>(())
            })?;
        }
        if (!nkpi_scripts.is_empty() || prepared.iter().any(|p| p.kind == HistoryKind::FileCreate))
            && let BatchFormat::Nkpi {
                base_wide_len,
                added_wide_bytes,
                additions,
                ..
            } = &mut format
        {
            match &mut *guard {
                Source::Nkpi(pack) => {
                    pack.without_pool_changes(|archive| {
                        prepare_nkpi_batch_ops(
                            archive,
                            &mut prepared,
                            &nkpi_scripts,
                            *base_wide_len,
                            added_wide_bytes,
                            additions,
                            &check_cancel,
                        )
                    })?;
                }
                Source::Protected(pack) => {
                    pack.without_pool_changes(|archive| {
                        prepare_nkpi_batch_ops(
                            archive,
                            &mut prepared,
                            &nkpi_scripts,
                            *base_wide_len,
                            added_wide_bytes,
                            additions,
                            &check_cancel,
                        )
                    })?;
                }
                _ => {}
            }
        }
        for op in &mut prepared {
            if op.kind == HistoryKind::FileCreate
                && let Some(bytes) = &op.after_bytes
            {
                op.summary = format!("{}（{} B）", op.summary, bytes.len());
            }
        }
        Ok(PreparedAiBatch {
            source: Arc::downgrade(src),
            history_revision,
            codec: guard.text_codec(),
            encoding_auto: guard.is_encoding_auto(),
            format,
            files: prepared,
        })
    }

    /// Validate all items before writing any entry or recording history.
    /// NKPI scripts always use `#NKPI_Tokens`, regardless of the editor's view mode.
    pub fn apply_ai_batch_edits(
        &mut self,
        items: &[BatchFileEdit],
        auto_links: bool,
        reason: &str,
    ) -> Result<(Vec<AiEditSuccess>, Option<LoadedDocument>), String> {
        if reason.trim().is_empty() {
            return Err("AI 修改必须提供非空的 reason 说明（用于编辑器历史审计与撤回提示）".into());
        }
        let prepared = self.prepare_ai_batch_edits(items, auto_links)?;
        self.commit_ai_batch_edits(prepared, reason)
    }

    pub(crate) fn commit_ai_batch_edits(
        &mut self,
        batch: PreparedAiBatch,
        reason: &str,
    ) -> Result<(Vec<AiEditSuccess>, Option<LoadedDocument>), String> {
        self.commit_batch(batch, reason, HistoryActor::Ai)
    }

    pub(crate) fn commit_batch(
        &mut self,
        batch: PreparedAiBatch,
        reason: &str,
        actor: HistoryActor,
    ) -> Result<(Vec<AiEditSuccess>, Option<LoadedDocument>), String> {
        let reason_trimmed = reason.trim();
        if reason_trimmed.is_empty() {
            return Err("AI 修改必须提供非空的 reason 说明（用于编辑器历史审计与撤回提示）".into());
        }
        if let Some(failed) = batch.files.iter().find(|p| !p.diagnostics.is_empty()) {
            let preview: Vec<String> = failed
                .diagnostics
                .iter()
                .take(8)
                .map(|(line, msg)| format!("L{line}: {msg}"))
                .collect();
            let mut message = format!(
                "文件 {} 校验失败（整批未写入）：{}",
                failed.path,
                preview.join(" ; ")
            );
            if matches!(batch.format, BatchFormat::Classic { .. })
                && !failed
                    .before_bytes
                    .as_deref()
                    .is_some_and(|raw| is_compiled_ani_candidate(&failed.path, raw))
            {
                message.push('\n');
                message.push_str(PVF_SYNTAX_HINT);
            }
            return Err(message);
        }
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?;

        let mut deleted_paths = Vec::new();
        let mut removed: Vec<RemovedRecord> = Vec::new();
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        batch.check_current(self, &guard)?;
        let mut prepared = batch.files;
        let mut batch_format = batch.format;
        let has_tree_ops = prepared
            .iter()
            .any(|p| p.before_bytes.is_none() || p.after_bytes.is_none());
        let refresh_tree = if let (Source::Classic(pack), BatchFormat::Classic { additions, .. }) =
            (&mut *guard, &batch_format)
        {
            let mut touched_lsts: Vec<String> = Vec::new();
            let mut tree_changed = false;
            pack.strtable
                .apply_deltas(additions.iter().map(|(_, delta)| delta), false)?;
            for p in &mut prepared {
                let affects_linked_names = pack.affects_script_names(&p.path);
                match (&p.before_bytes, &p.after_bytes) {
                    (Some(_), Some(after)) => {
                        let idx = pack.get_file_index(&p.path).expect("validated edit");
                        p.before_payload = Some(pack.files[idx].payload_state());
                        pack.write_file(idx, after);
                    }
                    (None, Some(after)) => {
                        pack.try_upsert_file_by_path(&p.path, after)?;
                        tree_changed = true;
                    }
                    (Some(_), None) => {
                        tree_changed = true;
                        deleted_paths.push(p.path.clone());
                    }
                    (None, None) => {}
                }
                invalidate_file_names(&mut self.file_name_cache, &p.path, affects_linked_names);
                if crate::core::archive::classic::tables::is_lst_file_path(&p.path) {
                    touched_lsts.push(p.path.clone());
                }
            }
            // Paths are unique within a validated batch. Creations append, so
            // deferring removals cannot change an old entry's step position.
            removed = pack
                .take_files(deleted_paths.iter().map(String::as_str))
                .into_iter()
                .map(RemovedRecord::Classic)
                .collect();
            if !touched_lsts.is_empty() {
                pack.reload_lst_paths(touched_lsts.iter().map(String::as_str));
            }
            // A duplicate directory key can still expose an older row.
            deleted_paths.retain(|path| pack.get_file_index(path).is_none());
            tree_changed
        } else if let Source::Legacy(pack) = &mut *guard
            && pack.supports_tree_ops()
            && has_tree_ops
        {
            let mut tree_changed = false;
            for p in &prepared {
                let affects_linked_names = pack.affects_script_names(&p.path);
                match (&p.before_bytes, &p.after_bytes) {
                    (Some(_), Some(after)) => {
                        pack.write_file_by_path(&p.path, after)?;
                    }
                    (None, Some(after)) => {
                        pack.try_upsert_file_by_path(&p.path, after)?;
                        tree_changed = true;
                    }
                    (Some(_), None) => {
                        tree_changed = true;
                        deleted_paths.push(p.path.clone());
                    }
                    (None, None) => {}
                }
                invalidate_file_names(&mut self.file_name_cache, &p.path, affects_linked_names);
            }
            removed = pack
                .take_files(deleted_paths.iter().map(String::as_str))
                .into_iter()
                .map(RemovedRecord::Legacy)
                .collect();
            deleted_paths.retain(|path| pack.find(path).is_none());
            tree_changed
        } else if has_tree_ops
            && let BatchFormat::Nkpi {
                base_wide_len,
                added_wide_bytes,
                additions,
                ..
            } = &mut batch_format
            && let Some(pack) = nkpi_tree_mut(&mut guard)
        {
            // (a) Append pre-validated wide-pool bytes from preparation.
            if !added_wide_bytes.is_empty() {
                pack.append_wide_pool_bytes(added_wide_bytes);
            }
            let after_scripts_len = pack.pool_w_len();
            // (b) Pre-validate every replacement before mutating any entry.
            for p in &prepared {
                if let (Some(_), Some(after)) = (&p.before_bytes, &p.after_bytes)
                    && let Err(err) = pack.check_replacement(&p.path, after)
                {
                    pack.rollback_wide_pool(*base_wide_len);
                    return Err(err);
                }
            }
            // (c) Bulk-insert all newly created files atomically (single path-index rebuild).
            let create_specs: Vec<NewEntrySpec<'_>> = prepared
                .iter()
                .filter_map(|p| match (&p.before_bytes, &p.after_bytes) {
                    (None, Some(after)) => Some(NewEntrySpec {
                        path: &p.path,
                        bytes: after,
                        data_type: p.nkpi_data_type,
                    }),
                    _ => None,
                })
                .collect();
            let created_paths: Vec<&str> = create_specs.iter().map(|s| s.path).collect();
            if !create_specs.is_empty()
                && let Err(err) = pack.insert_new_files(&create_specs)
            {
                pack.rollback_wide_pool(*base_wide_len);
                return Err(err);
            }
            debug_assert_eq!(pack.pool_w_len(), after_scripts_len);
            // Defensive fallback in release builds if any wide path component was unexpectedly
            // appended during insert despite pre-interning in `prepare_nkpi_batch_ops`.
            if pack.pool_w_len() > after_scripts_len && !prepared.is_empty() {
                let tail = pack.pool_w_tail(after_scripts_len);
                append_tail_wide_delta(additions, prepared.len() - 1, after_scripts_len, tail);
            }
            // (d) Write replacements, reverting created entries and earlier edits on error.
            let mut applied_edits: Vec<usize> = Vec::new();
            for (idx, p) in prepared.iter().enumerate() {
                if let (Some(_), Some(after)) = (&p.before_bytes, &p.after_bytes) {
                    if let Err(err) = pack.write_file_by_path(&p.path, after) {
                        if !created_paths.is_empty() {
                            let _ = pack.take_records(&created_paths);
                        }
                        for prev_idx in applied_edits {
                            let prev = &prepared[prev_idx];
                            if let Some(before) = prev.before_bytes.as_deref() {
                                let _ = pack.write_file_by_path(&prev.path, before);
                            }
                        }
                        pack.rollback_wide_pool(*base_wide_len);
                        return Err(err);
                    }
                    applied_edits.push(idx);
                }
            }
            // (e) Remove deleted entries and invalidate name caches.
            for p in &prepared {
                if matches!((&p.before_bytes, &p.after_bytes), (Some(_), None)) {
                    deleted_paths.push(p.path.clone());
                }
                invalidate_file_names(
                    &mut self.file_name_cache,
                    &p.path,
                    nkpi_affects_linked_names(&p.path),
                );
            }
            let has_deletes = !deleted_paths.is_empty();
            {
                let del_refs: Vec<&str> = deleted_paths.iter().map(String::as_str).collect();
                removed = pack.take_records(&del_refs);
            }
            deleted_paths.retain(|path| !pack.exists(path));
            !created_paths.is_empty() || has_deletes
        } else {
            let nkpi_rollback_len = if let BatchFormat::Nkpi {
                base_wide_len,
                added_wide_bytes,
                ..
            } = &batch_format
                && !added_wide_bytes.is_empty()
            {
                match &mut *guard {
                    Source::Nkpi(pack) => pack.append_wide_pool_bytes(added_wide_bytes),
                    Source::Protected(pack) => pack.append_wide_pool_bytes(added_wide_bytes),
                    _ => {}
                }
                Some(*base_wide_len)
            } else {
                None
            };
            let writes: Vec<_> = prepared
                .iter()
                .map(|p| {
                    (
                        p.path.as_str(),
                        p.after_bytes.as_deref().expect("validated replacement"),
                    )
                })
                .collect();
            // Legacy linked-name dependencies can be cleared by the first write.
            let linked_names = writes
                .iter()
                .any(|(path, _)| guard.affects_script_names(path));
            let write_res = if let &[(path, bytes)] = writes.as_slice() {
                guard.replace_entry(path, bytes)
            } else {
                // Like history checkout, validate every replacement before installing any.
                guard.restore_entries(&writes)
            };
            if let Err(err) = write_res {
                if let Some(len) = nkpi_rollback_len {
                    match &mut *guard {
                        Source::Nkpi(pack) => pack.rollback_wide_pool(len),
                        Source::Protected(pack) => pack.rollback_wide_pool(len),
                        _ => {}
                    }
                }
                return Err(err);
            }
            if linked_names {
                self.file_name_cache.clear();
            } else {
                for (path, _) in writes {
                    self.file_name_cache.remove(path);
                }
            }
            false
        };
        let new_tree = (refresh_tree && self.tree.is_some()).then(|| guard.tree_index());
        drop(guard);

        if let Some(tree) = new_tree {
            self.tree = Some(tree);
            self.rebuild_tree_rows();
        }

        let start_cursor = self.history.cursor;
        let mut results = Vec::with_capacity(prepared.len());
        let mut selected_touched = false;
        let mut removed = removed.into_iter();
        for p in prepared {
            let byte_len = p.after_bytes.as_ref().map(Vec::len).unwrap_or(0);
            self.history.push_entry(NewHistoryStep {
                path: p.path.clone(),
                kind: p.kind,
                actor,
                summary: p.summary.clone(),
                note: Some(reason_trimmed.to_owned()),
                line0: p.line0,
                mutation: StepMutation::FileBytes {
                    before: p.before_bytes,
                    after: p.after_bytes,
                },
            });
            let step_no = self.history.cursor;
            self.history.record_payload(p.before_payload);
            if p.kind == HistoryKind::FileCreate {
                self.history.record_nkpi_data_type(p.nkpi_data_type);
            }
            if p.kind == HistoryKind::FileDelete {
                self.history
                    .record_removal(step_no - 1, removed.next().expect("validated deletion"));
            }
            self.logs.push(format!(
                "[{}] {} · {}（{}）",
                actor.label(),
                p.path,
                p.summary,
                reason_trimmed
            ));
            if self.auto_links && p.path.ends_with(".str") {
                selected_touched = true;
            }
            if self.selected_path.as_deref() == Some(p.path.as_str()) {
                selected_touched = true;
            }
            results.push(AiEditSuccess {
                step_no,
                path: p.path,
                kind: p.kind,
                summary: p.summary,
                reason: reason_trimmed.to_owned(),
                line0: p.line0,
                byte_len,
            });
        }

        self.history.mark_actor_transaction(start_cursor, actor);
        // Automation has no other writers. GUI sessions can also interleave
        // manual/raw imports and saves, so retain Classic's stable, append-only IDs.
        match batch_format {
            BatchFormat::Classic { additions, .. }
                if !matches!(self.host, super::WorkspaceHost::Gui) =>
            {
                for (offset, delta) in additions {
                    self.history.record_strings(start_cursor + offset, delta);
                }
            }
            BatchFormat::Nkpi { additions, .. } => {
                for (offset, delta) in additions {
                    self.history.record_wide_pool(start_cursor + offset, delta);
                }
            }
            _ => {}
        }

        let mut reloaded = None;
        for rm in &deleted_paths {
            if let Some(next) = self.close_tab(rm) {
                reloaded = Some(next);
            }
        }
        if reloaded.is_none() && selected_touched {
            reloaded = self.refresh_selected_file();
        }
        Ok((results, reloaded))
    }

    /// Atomically applies a batch of bookmark / file-note / dir-note / pin mutations,
    /// recording a single lossless `HistoryKind::BookmarkEdit` step so AI proofreading
    /// can be undone in 1 click (even on read-only PVF formats!).
    pub fn apply_ai_bookmark_ops(
        &mut self,
        ops: &[BookmarkOp],
        reason: &str,
    ) -> Result<(usize, String), String> {
        if ops.is_empty() {
            return Err("书签操作列表不能为空".into());
        }
        if ops.len() > 200 {
            return Err("单次批量书签操作上限为 200 条，请分批提交".into());
        }
        let reason_trimmed = if reason.trim().is_empty() {
            "AI 校订 PVF 书签与译名"
        } else {
            reason.trim()
        };

        let before_json = self.annotations.to_json_string();
        let mut trial = self.annotations.clone();
        let vk = self.tag_index.version_key.clone();

        let mut tag_cnt = 0usize;
        let mut file_cnt = 0usize;
        let mut dir_cnt = 0usize;
        let mut pin_cnt = 0usize;

        for (i, op) in ops.iter().enumerate() {
            let kind = op.kind.trim().to_ascii_lowercase();
            let action = op.action.trim().to_ascii_lowercase();
            let action = if action.is_empty() {
                "upsert"
            } else {
                action.as_str()
            };
            match kind.as_str() {
                "tag" => {
                    let tag = op
                        .tag
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("第 {} 条操作缺少 `tag`", i + 1))?;
                    let raw_scope = op.scope.as_deref().unwrap_or("*").trim();
                    let scope = if raw_scope == "*" {
                        "*"
                    } else if raw_scope == "current" {
                        if vk.is_empty() { "*" } else { vk.as_str() }
                    } else if !vk.is_empty() && raw_scope == vk {
                        vk.as_str()
                    } else {
                        return Err(format!(
                            "第 {} 条操作 scope 无效：仅支持 \"*\" / \"current\"",
                            i + 1
                        ));
                    };
                    let ft = op
                        .file_type
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if matches!(action, "delete" | "remove" | "clear") {
                        trial.remove_tag_rule(tag, scope, ft);
                    } else {
                        let cmt = op
                            .comment
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| format!("第 {} 条标签操作缺少 `comment`", i + 1))?;
                        let rule = UserTagRule::normalized(tag, scope, ft, cmt)
                            .ok_or_else(|| format!("第 {} 条标签名或注释无效", i + 1))?;
                        trial.upsert_tag_rule(rule);
                    }
                    tag_cnt += 1;
                }
                "file_note" => {
                    let path = op
                        .path
                        .as_deref()
                        .map(normalize_rel_path)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("第 {} 条 file_note 操作缺少 `path`", i + 1))?;
                    if matches!(action, "delete" | "remove" | "clear") {
                        trial.set_file_note(&path, "");
                    } else {
                        let cmt = op
                            .comment
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| format!("第 {} 条 file_note 缺少 `comment`", i + 1))?;
                        trial.set_file_note(&path, cmt);
                    }
                    file_cnt += 1;
                }
                "dir_note" => {
                    let path = op
                        .path
                        .as_deref()
                        .map(normalize_rel_path)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("第 {} 条 dir_note 操作缺少 `path`", i + 1))?;
                    match action {
                        "reset" => trial.reset_dir_note_to_default(&path),
                        "delete" | "remove" | "clear" => trial.set_dir_note(&path, ""),
                        _ => {
                            let cmt = op
                                .comment
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| {
                                    format!("第 {} 条 dir_note 缺少 `comment`", i + 1)
                                })?;
                            trial.set_dir_note(&path, cmt);
                        }
                    }
                    dir_cnt += 1;
                }
                "pin" => {
                    let path = op
                        .path
                        .as_deref()
                        .map(normalize_rel_path)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| format!("第 {} 条 pin 操作缺少 `path`", i + 1))?;
                    let want_pin = !matches!(action, "unpin" | "delete" | "remove" | "clear");
                    let is_pinned = trial.is_pinned(&path);
                    if want_pin != is_pinned {
                        trial.toggle_pin(&path);
                    }
                    pin_cnt += 1;
                }
                other => {
                    return Err(format!(
                        "第 {} 条操作未知类型 `{other}`（支持 tag/file_note/dir_note/pin）",
                        i + 1
                    ));
                }
            }
        }

        let after_json = trial.to_json_string();
        // Verify round-trip parseability before committing.
        let _ = AnnotationProfile::from_json_str(&after_json)?;
        self.annotations = trial;
        self.tag_store
            .sync_user_rules(&self.annotations.tag_bookmarks);
        let _ = self.annotations.save_default();
        self.file_name_cache.clear();
        if file_cnt > 0 || dir_cnt > 0 || pin_cnt > 0 {
            self.rebuild_tree_rows();
        }

        let mut parts = Vec::new();
        if tag_cnt > 0 {
            parts.push(format!("{tag_cnt} 标签书签"));
        }
        if file_cnt > 0 {
            parts.push(format!("{file_cnt} 文件译名"));
        }
        if dir_cnt > 0 {
            parts.push(format!("{dir_cnt} 目录备注"));
        }
        if pin_cnt > 0 {
            parts.push(format!("{pin_cnt} 置顶"));
        }
        let summary = format!("校订 {}", parts.join(" · "));

        self.history.push_entry(NewHistoryStep {
            path: "annotations.json".into(),
            kind: HistoryKind::BookmarkEdit,
            actor: HistoryActor::Ai,
            summary: summary.clone(),
            note: Some(reason_trimmed.to_owned()),
            line0: 0,
            mutation: StepMutation::Annotations {
                before_json,
                after_json,
            },
        });
        let step_no = self.history.cursor;
        self.logs
            .push(format!("[AI] 书签 · {summary}（{reason_trimmed}）"));
        let _ = self.refresh_selected_file();
        Ok((step_no, summary))
    }

    /// Reverts the latest contiguous block of active AI edits in one lossless checkout.
    pub fn rollback_last_ai_batch(
        &mut self,
    ) -> Result<(String, usize, Option<LoadedDocument>), String> {
        let Some(target) = self.history.trailing_ai_rollback_target() else {
            return Err("当前最新步骤不是 AI 修改，无需批量撤回".into());
        };
        let reverted = self.history.cursor.saturating_sub(target);
        let (_, doc) = self.checkout_history(target)?;
        let msg = format!("已撤回最近 {reverted} 步 AI 修改");
        Ok((msg, reverted, doc))
    }
}

fn format_compile_diag(target_text: &str, line_1based: usize, tok: &str) -> String {
    let Some(tok) = tok.strip_prefix(UNRECOGNIZED_TOKEN) else {
        return tok.to_owned();
    };
    let Some(line) = target_text.lines().nth(line_1based.saturating_sub(1)) else {
        return format!("未能识别的 Token：{tok}");
    };
    let trimmed = line.trim();
    if trimmed.contains("//") {
        return format!(
            "未能识别的 Token：{tok}（二进制 #PVF_File 不支持 // 注释，请删除或改用 pvf_upsert_bookmark）"
        );
    }
    if trimmed.starts_with('[')
        && let Some(close) = trimmed.find(']')
        && trimmed[close + 1..].starts_with(' ')
        && !trimmed[close + 1..].trim().is_empty()
    {
        return format!(
            "未能识别的 Token：{tok}（标签与数值间禁止用空格分隔，请改为换行+Tab `\\n\\t`）"
        );
    }
    if line.bytes().filter(|&b| b == b'`').count() % 2 == 1 {
        return format!("未能识别的 Token：{tok}（该行反引号字符串 ` 未闭合）");
    }
    format!("未能识别的 Token：{tok}")
}

/// Guards newly added/modified lines in `<top_dir>/<name>.lst` against duplicating `<top_dir>/`
/// in backtick-quoted relative paths (the #1 PVF `.lst` registration pitfall).
fn validate_lst_relative_paths(
    lst_path: &str,
    before_text: &str,
    target_text: &str,
    existing_check: impl Fn(&str) -> bool,
) -> Result<(), (usize, String)> {
    if !lst_path.ends_with(".lst") {
        return Ok(());
    }
    let Some((top_dir, _)) = lst_path.split_once('/') else {
        return Ok(());
    };
    if top_dir.is_empty() {
        return Ok(());
    }
    let dup_prefix = format!("{top_dir}/");
    let before_lines: HashSet<&str> = before_text.lines().map(str::trim).collect();

    for (idx, line) in target_text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("//")
            || before_lines.contains(trimmed)
        {
            continue;
        }
        let Some(start) = trimmed.find('`') else {
            continue;
        };
        let rest = &trimmed[start + 1..];
        let Some(end) = rest.find('`') else {
            continue;
        };
        let raw_rel = rest[..end].trim();
        let norm_rel = normalize_rel_path(raw_rel);
        if norm_rel.starts_with(&dup_prefix) {
            let double_prefixed = format!("{top_dir}/{norm_rel}");
            if !existing_check(&double_prefixed) {
                let suggested = norm_rel.trim_start_matches(&dup_prefix);
                return Err((
                    idx + 1,
                    format!(
                        ".lst 路径 `{raw_rel}` 重复包含了顶层目录 `{top_dir}/`（{lst_path} 内路径相对于 `{top_dir}/`，应写为 `{suggested}`）"
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn collapse_hws(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut prev_ws = false;
    for ch in line.chars() {
        if ch == ' ' || ch == '\t' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_owned()
}

fn apply_patches(source: &str, patches: &[TextPatch]) -> Result<String, String> {
    let mut current = source.to_owned();
    for (idx, patch) in patches.iter().enumerate() {
        if patch.old_text.is_empty() {
            return Err(format!("第 {} 条补丁的 old_text 不能为空", idx + 1));
        }
        let normalized = normalize_crlf(&current);
        let old_norm = normalize_crlf(&patch.old_text);
        let new_norm = normalize_crlf(&patch.new_text);

        let hits = normalized.match_indices(old_norm.as_ref());
        let matches = hits.clone().count();
        if matches == 0 {
            let src_lines: Vec<&str> = normalized.lines().collect();
            let old_lines: Vec<&str> = old_norm.lines().collect();

            // 1. Detect whitespace/Tab-vs-Space mismatch and echo the real lines for 1-shot recovery.
            if !old_lines.is_empty() && old_lines.len() <= src_lines.len() {
                let want: Vec<String> = old_lines.iter().map(|l| collapse_hws(l)).collect();
                let collapsed: Vec<_> = src_lines.iter().map(|line| collapse_hws(line)).collect();
                if let Some(start) = collapsed
                    .windows(want.len())
                    .position(|lines| lines == want)
                {
                    let end = (start + old_lines.len()).min(start + 5);
                    let snippet = patch_context(&src_lines, start, end);
                    return Err(format!(
                        "第 {} 条补丁未匹配：检测到缩进/空白不一致（PVF 脚本须用 Tab `\\t` 而非空格）。实际原文（L{}-L{}）：\n{}",
                        idx + 1,
                        start + 1,
                        end,
                        snippet
                    ));
                }
            }

            // 2. Otherwise locate the first anchor `[tag]` or non-empty line and echo nearby context.
            if let Some(anchor) = old_lines
                .iter()
                .map(|l| l.trim())
                .find(|l| l.starts_with('['))
                .or_else(|| old_lines.iter().map(|l| l.trim()).find(|l| !l.is_empty()))
                && let Some(pos) = src_lines.iter().position(|l| l.trim().contains(anchor))
            {
                let end = (pos + 5).min(src_lines.len());
                let snippet = patch_context(&src_lines, pos, end);
                return Err(format!(
                    "第 {} 条补丁未匹配到目标文本。附近原文（L{}-L{}）：\n{}",
                    idx + 1,
                    pos + 1,
                    end,
                    snippet
                ));
            }

            return Err(format!(
                "第 {} 条补丁未匹配到目标文本（请确认缩进 Tab(\\t) 和原始文本一致）",
                idx + 1
            ));
        }
        if !patch.replace_all && matches > 1 {
            let hit_lines: Vec<String> = hits
                .take(5)
                .map(|(byte_off, _)| {
                    let line_1 = normalized[..byte_off]
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count()
                        + 1;
                    format!("L{line_1}")
                })
                .collect();
            return Err(format!(
                "第 {} 条补丁命中了 {matches} 处相同文本（位于 {}），存在歧义；请补充上下文行区分或设 replace_all=true",
                idx + 1,
                hit_lines.join(", ")
            ));
        }
        if old_norm != new_norm {
            // Reject accidental many-to-many expansion before allocating the
            // result. Large existing Classic files may still be patched in place.
            let growth = new_norm
                .len()
                .saturating_sub(old_norm.len())
                .saturating_mul(matches);
            if normalized.len().saturating_add(growth)
                > source.len().saturating_add(MAX_EDITOR_BYTES)
            {
                return Err(format!(
                    "第 {} 条补丁的替换结果增长超过 16 MiB，请缩小替换范围",
                    idx + 1
                ));
            }
            // Each stored offset locates the LF in the normalized text. Convert both
            // match boundaries back to the original before replacing any bytes.
            let crlf: Vec<_> = current
                .match_indices("\r\n")
                .enumerate()
                .map(|(removed, (offset, _))| offset - removed)
                .collect();
            let eol_at = |lf: usize| {
                if current.as_bytes().get(lf.wrapping_sub(1)) == Some(&b'\r') {
                    "\r\n"
                } else {
                    "\n"
                }
            };
            let default_eol = current.find('\n').map_or("\n", eol_at);
            let original_offset = |offset| offset + crlf.partition_point(|&cr| cr < offset);
            let mut output = String::with_capacity(current.len());
            let mut cursor = 0;
            for (offset, matched) in hits {
                let start = original_offset(offset);
                let end = original_offset(offset + matched.len());
                output.push_str(&current[cursor..start]);
                let mut original_eols = current[start..end]
                    .match_indices('\n')
                    .map(|(lf, _)| eol_at(start + lf));
                let mut last_eol = default_eol;
                for (line, text) in new_norm.split('\n').enumerate() {
                    if line > 0 {
                        last_eol = original_eols.next().unwrap_or(last_eol);
                        output.push_str(last_eol);
                    }
                    output.push_str(text);
                }
                cursor = end;
            }
            output.push_str(&current[cursor..]);
            current = output;
        }
    }
    Ok(current)
}

fn normalize_crlf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

fn patch_context(lines: &[&str], start: usize, end: usize) -> String {
    lines[start..end]
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let kept = line
                .char_indices()
                .nth(160)
                .map_or(line.len(), |(end, _)| end);
            let text = line[..kept].replace('\t', "\\t");
            let suffix = if kept < line.len() { "…" } else { "" };
            format!("L{}: {text}{suffix}", start + index + 1)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod transaction_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_patches_preserves_crlf_line_endings() {
        let src = "[name]\r\n\t`old`\r\n[cool time]\r\n\t1000\r\n";
        let out = apply_patches(
            src,
            &[TextPatch {
                old_text: "[cool time]\n\t1000".into(),
                new_text: "[cool time]\n\t2000".into(),
                replace_all: false,
            }],
        )
        .expect("patch should succeed");
        assert_eq!(out, "[name]\r\n\t`old`\r\n[cool time]\r\n\t2000\r\n");
        assert!(!out.replace("\r\n", "").contains('\n'));
    }
}
