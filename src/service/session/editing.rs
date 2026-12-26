// SPDX-License-Identifier: GPL-3.0-only
//! Script/text editing, history checkout, semantic-preserving formatting, syntax check, and raw import/export.

use std::path::Path;

use crate::core::archive::classic::compiler::{compile, compile_edit};
use crate::core::archive::classic::pack::PayloadState;
use crate::core::archive::nkpi::decompiler::{
    NkpiMutablePool, compile_compatible_nkpi_with_pool, compile_tokens_with_intern,
    split_token_stream,
};
use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::catalog::AnnotationProfile;
use crate::core::media::ani::{encode_binary_ani, read_ani_import, same_ani_text};
use crate::core::script::buffer::TextBuffer;
#[cfg(feature = "gui")]
use crate::core::script::sound::SoundReference;
#[cfg(feature = "gui")]
use crate::core::script::structure::DocStructure;
use crate::core::script::structure::{format_document, tokens_equal_ignoring_ws};

use super::super::history::{
    CheckoutAction, HistoryKind, RemovedRecord, WidePoolDelta, summarize_text_diff,
};
use super::WorkspaceSession;
use super::annotations::invalidate_file_names;
use super::nkpi_tree::{
    NkpiTreePack, has_nkpi_tokens_header, has_pvf_file_header, nkpi_affects_linked_names,
    nkpi_tree_mut,
};

/// Content prepared for the interactive code editor after refreshing/selecting a file.
pub struct LoadedDocument {
    pub text: String,
    pub read_only: bool,
    #[cfg(feature = "gui")]
    pub(crate) prepared: Option<PreparedText>,
}

#[cfg(feature = "gui")]
pub(crate) struct PreparedText {
    pub buffer: TextBuffer,
    pub states: Vec<bool>,
    pub sound_refs: Vec<SoundReference>,
    pub structure: DocStructure,
}

#[cfg(feature = "gui")]
impl PreparedText {
    pub fn new(text: &str) -> Self {
        Self::while_active(text, || true).expect("unconditional editor preparation")
    }

    pub(super) fn while_active(text: &str, active: impl Fn() -> bool) -> Option<Self> {
        use crate::core::script::sound::sound_references;
        use crate::core::script::structure::analyze;
        use crate::core::script::syntax::line_string_states;

        active().then_some(())?;
        let buffer = TextBuffer::from_text(text);
        active().then_some(())?;
        let states = line_string_states(buffer.lines());
        active().then_some(())?;
        let sound_refs = sound_references(buffer.lines());
        active().then_some(())?;
        let structure = analyze(buffer.lines(), &states);
        Some(Self {
            buffer,
            states,
            sound_refs,
            structure,
        })
    }
}

/// Result of applying an in-editor modification back to the in-memory archive session.
pub enum EditOutcome {
    NotEditable,
    Applied {
        toast: String,
        reloaded: Option<LoadedDocument>,
    },
    CompileFailed {
        toast: String,
        diagnostics: Vec<(usize, String)>,
    },
    EncodeFailed {
        toast: String,
    },
}

/// Result of running a non-destructive syntax / encoding validation check.
pub enum CheckOutcome {
    Passed {
        toast: String,
    },
    Failed {
        toast: String,
        diagnostics: Vec<(usize, String)>,
    },
    ReadOnly {
        toast: &'static str,
    },
}

fn map_compile_diagnostics(errs: &[(usize, String)]) -> Vec<(usize, String)> {
    errs.iter()
        .map(|(l, m)| (l.saturating_sub(1), format!("未能识别的数据：{m}")))
        .collect()
}

fn classic_payload(source: &Source, path: &str) -> Option<PayloadState> {
    let Source::Classic(pack) = source else {
        return None;
    };
    Some(pack.get_file(path)?.payload_state())
}

fn compile_nkpi_for_mode(
    mode: DecompileMode,
    text: &str,
    has_magic: bool,
    pool: &mut impl NkpiMutablePool,
) -> Result<Vec<u8>, (usize, String)> {
    if mode == DecompileMode::Compatible {
        compile_compatible_nkpi_with_pool(text, has_magic, pool)
    } else {
        compile_tokens_with_intern(text, pool)
    }
}

enum ScriptWrite {
    Unchanged,
    Saved(Vec<u8>, Option<WidePoolDelta>),
    CompileFailed(usize, String),
    WriteFailed(String),
}

// Both solid formats have the same pool transaction. Editing an existing
// script does not require the separate directory-editing capability.
fn write_nkpi_script(
    archive: &mut (impl NkpiTreePack + NkpiMutablePool),
    path: &str,
    before: &[u8],
    mode: DecompileMode,
    text: &str,
) -> ScriptWrite {
    let base = archive.pool_w_len();
    archive.prewarm_intern_from_script(before);
    let has_magic = split_token_stream(before).is_some_and(|(magic, _)| magic);
    let result = match compile_nkpi_for_mode(mode, text, has_magic, archive) {
        Err((line, message)) => ScriptWrite::CompileFailed(line, message),
        Ok(bytes) if bytes == before => ScriptWrite::Unchanged,
        Ok(bytes) => match archive.write_file_by_path(path, &bytes) {
            Err(message) => ScriptWrite::WriteFailed(message),
            Ok(()) => {
                let delta = (archive.pool_w_len() > base).then(|| WidePoolDelta {
                    base_len: base,
                    added_bytes: archive.pool_w_tail(base),
                });
                return ScriptWrite::Saved(bytes, delta);
            }
        },
    };
    archive.rollback_wide_pool(base);
    result
}

pub(super) fn encode_editor_text(
    source: &Source,
    path: &str,
    text: &str,
    original: &[u8],
) -> Result<Vec<u8>, String> {
    source.encode_entry_text(path, text, original)
}

impl WorkspaceSession {
    pub fn apply_visual_fields(
        &mut self,
        document: &crate::core::game_data::Document,
        fields: &[(&crate::core::game_data::NumberField, &str)],
        slot_change: Option<crate::core::game_data::ShopSlotChange>,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        let summary = if slot_change.is_some() {
            "编辑商店货架"
        } else {
            "应用可视化字段"
        };
        self.apply_visual_document(document, summary, |source| {
            document.encode(source, fields, slot_change)
        })
    }

    #[cfg(feature = "gui")]
    pub(crate) fn apply_cash_form(
        &mut self,
        document: &crate::core::game_data::Document,
        section: usize,
        row: usize,
        fields: &[(&crate::core::game_data::NumberField, &str)],
        rules: &[(crate::core::game_data::CashRuleKind, bool)],
    ) -> Result<(String, Option<LoadedDocument>), String> {
        self.apply_visual_document(document, "应用商城商品修改", |source| {
            document.encode_cash_form(source, section, row, fields, rules)
        })
    }

    pub fn apply_cash_edit(
        &mut self,
        document: &crate::core::game_data::Document,
        edit: &crate::core::game_data::CashEdit,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        use crate::core::game_data::CashEdit;
        let summary = match edit {
            CashEdit::Buttons(_) => "配置商城顶部按钮",
            CashEdit::Append {
                gift_boxes: true, ..
            } => "批量上架礼盒",
            CashEdit::Append { .. } => "商城商品上架",
            CashEdit::Listing {
                append_id: Some(_), ..
            } => "商城商品上架",
            CashEdit::Listing { .. } => "替换商城商品",
            CashEdit::Rule { .. } => "修改商城按钮规则",
        };
        self.apply_visual_document(document, summary, |source| {
            document.encode_cash(source, edit)
        })
    }

    pub fn apply_quest_edit(
        &mut self,
        document: &crate::core::game_data::Document,
        edit: &crate::core::game_data::QuestEdit,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        use crate::core::game_data::QuestEdit;
        let summary = match edit {
            QuestEdit::SetCondition { .. } => "修改任务完成条件",
            QuestEdit::SetRewards { .. } => "修改任务完成奖励",
            QuestEdit::SetDrops { .. } => "修改任务掉落",
            QuestEdit::SetAllDropRates(_) => "批量调整任务掉落概率",
            QuestEdit::SetPrerequisites(_) => "修改前置任务",
        };
        self.apply_visual_document(document, summary, |source| {
            document.encode_quest(source, edit)
        })
    }

    pub fn apply_drop_edit(
        &mut self,
        document: &crate::core::game_data::Document,
        edit: crate::core::game_data::DropEdit,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        use crate::core::game_data::DropEdit;
        let summary = match edit {
            DropEdit::InsertBand { .. } => "新增掉落档位",
            DropEdit::UpdateBand { .. } => "修改掉落档位",
            DropEdit::RemoveBand { .. } => "删除掉落档位",
            DropEdit::SetItem { item: Some(_), .. } => "修改掉落物品",
            DropEdit::SetItem { item: None, .. } => "新增掉落物品",
            DropEdit::RemoveItem { .. } => "删除掉落物品",
        };
        self.apply_visual_document(document, summary, |source| {
            document.encode_drop(source, edit)
        })
    }

    fn apply_visual_document(
        &mut self,
        document: &crate::core::game_data::Document,
        summary: &str,
        encode: impl FnOnce(&Source) -> Result<Vec<u8>, String>,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        let source = self.source.as_ref().ok_or("当前未打开 PVF")?;
        let mut guard = source.write().unwrap_or_else(|e| e.into_inner());
        let path = &document.path;
        let old = guard.read_file(path);
        if old != document.original() {
            return Err("条目已修改，请重新打开表单后再提交".into());
        }
        let new = encode(&guard)?;
        if new == old {
            return Ok(("没有修改".into(), None));
        }
        let kind = if guard.is_script_bytes(&old) {
            HistoryKind::ScriptEdit
        } else {
            HistoryKind::TextEdit
        };
        let affects_linked_names = guard.affects_script_names(path);
        let payload = classic_payload(&guard, path);
        guard.replace_entry(path, &new)?;
        drop(guard);
        self.history
            .push(path.clone(), kind, summary.into(), 0, old, new);
        self.history.record_payload(payload);
        invalidate_file_names(&mut self.file_name_cache, path, affects_linked_names);
        self.logs.push(format!("[编辑] {path} · {summary}"));
        let loaded = if self.selected_path.as_ref() == Some(path) {
            self.refresh_selected_file()
        } else {
            None
        };
        Ok((summary.into(), loaded))
    }

    fn current_rendered_text(&self) -> &str {
        match &self.rendered {
            Some(Rendered::Script { text, .. }) | Some(Rendered::Text { text, .. }) => text,
            _ => "",
        }
    }

    pub fn apply_edit(&mut self, current_text: &str) -> EditOutcome {
        self.apply_edit_in_mode(current_text, None)
    }

    fn apply_edit_in_mode(
        &mut self,
        current_text: &str,
        import_mode: Option<DecompileMode>,
    ) -> EditOutcome {
        let mode = import_mode.unwrap_or(self.decompile_mode);
        let cross_mode = self.source_is_nkpi && mode != self.decompile_mode;
        if !self.is_editable_file() && !cross_mode {
            return EditOutcome::NotEditable;
        }
        let Some(path) = self.selected_path.clone() else {
            return EditOutcome::NotEditable;
        };
        let Some(src_arc) = self.source.as_ref() else {
            return EditOutcome::NotEditable;
        };

        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        if guard.read_file(&path) != self.selected_raw {
            return EditOutcome::EncodeFailed {
                toast: "条目已修改，请重新载入后再应用".into(),
            };
        }
        // Explicit imports can use another reversible dialect, even when the
        // current tab is a read-only preview. Never compile preview text.
        let baseline;
        let shown = if cross_mode {
            if !guard.can_edit() || guard.entry_nkpi_data_type(&path) != Some(1) {
                return EditOutcome::NotEditable;
            }
            let Rendered::Script { text, .. } =
                guard.render_bytes(&path, &self.selected_raw, mode, false)
            else {
                return EditOutcome::NotEditable;
            };
            if text.len() > super::MAX_EDITOR_BYTES {
                return EditOutcome::NotEditable;
            }
            baseline = text;
            baseline.as_str()
        } else {
            self.current_rendered_text()
        };
        if shown == current_text {
            drop(guard);
            self.compile_errors.clear();
            return EditOutcome::Applied {
                toast: "没有字节变更".into(),
                reloaded: self.refresh_selected_file(),
            };
        }
        let before_bytes = self.selected_raw.clone();
        let payload = classic_payload(&guard, &path);
        let (diff_summary, first_line) = summarize_text_diff(shown, current_text);
        if self.is_text_editable && !self.is_script_editable {
            match encode_editor_text(&guard, &path, current_text, &before_bytes) {
                Ok(encoded)
                    if crate::core::archive::render::is_compiled_ani_candidate(
                        &path,
                        &before_bytes,
                    ) && encoded == before_bytes =>
                {
                    drop(guard);
                    self.compile_errors.clear();
                    return EditOutcome::Applied {
                        toast: "没有字节变更".into(),
                        reloaded: self.refresh_selected_file(),
                    };
                }
                Ok(encoded) => {
                    let affects_linked_names = guard.affects_script_names(&path);
                    if let Err(toast) = guard.replace_entry(&path, &encoded) {
                        return EditOutcome::EncodeFailed { toast };
                    }
                    drop(guard);
                    self.history.push(
                        path.clone(),
                        HistoryKind::TextEdit,
                        diff_summary.clone(),
                        first_line,
                        before_bytes,
                        encoded,
                    );
                    self.history.record_payload(payload);
                    self.compile_errors.clear();
                    invalidate_file_names(&mut self.file_name_cache, &path, affects_linked_names);
                    self.logs.push(format!("[编辑] {path} · {diff_summary}"));
                    let reloaded = self.refresh_selected_file();
                    return EditOutcome::Applied {
                        toast: format!("已应用：{diff_summary}"),
                        reloaded,
                    };
                }
                Err(msg) => {
                    drop(guard);
                    self.logs.push(format!("[错误] {msg}"));
                    return EditOutcome::EncodeFailed { toast: msg };
                }
            }
        }

        if matches!(&*guard, Source::Nkpi(_) | Source::Protected(_)) {
            let result = match &mut *guard {
                Source::Nkpi(a) => write_nkpi_script(a, &path, &before_bytes, mode, current_text),
                Source::Protected(a) => {
                    write_nkpi_script(a, &path, &before_bytes, mode, current_text)
                }
                _ => unreachable!(),
            };
            drop(guard);
            let (compiled, wide_delta) = match result {
                ScriptWrite::Saved(bytes, delta) => (bytes, delta),
                ScriptWrite::Unchanged => {
                    self.compile_errors.clear();
                    return EditOutcome::Applied {
                        toast: "没有字节变更".into(),
                        reloaded: self.refresh_selected_file(),
                    };
                }
                ScriptWrite::WriteFailed(toast) => return EditOutcome::EncodeFailed { toast },
                ScriptWrite::CompileFailed(line, message) => {
                    self.compile_errors = vec![(line + 1, message.clone())];
                    return EditOutcome::CompileFailed {
                        toast: message.clone(),
                        diagnostics: vec![(line, message)],
                    };
                }
            };
            self.history.push(
                path.clone(),
                HistoryKind::ScriptEdit,
                diff_summary.clone(),
                first_line,
                before_bytes,
                compiled,
            );
            if let Some(delta) = wide_delta {
                let idx = self.history.cursor - 1;
                self.history.record_wide_pool(idx, delta);
            }
            self.compile_errors.clear();
            self.file_name_cache.remove(&path);
            self.logs.push(format!("[编辑] {path} · {diff_summary}"));
            return EditOutcome::Applied {
                toast: format!("已应用：{diff_summary}"),
                reloaded: self.refresh_selected_file(),
            };
        }

        let Source::Classic(pack) = &mut *guard else {
            return EditOutcome::NotEditable;
        };
        if pack.get_file_index("stringtable.bin").is_none() {
            return EditOutcome::EncodeFailed {
                toast: "封包缺少 stringtable.bin，无法保存编译脚本".into(),
            };
        }
        match compile_edit(
            &mut pack.strtable,
            &before_bytes,
            self.current_rendered_text(),
            current_text,
        ) {
            Ok(compiled) => {
                if compiled == before_bytes {
                    drop(guard);
                    self.compile_errors.clear();
                    return EditOutcome::Applied {
                        toast: "没有字节变更".into(),
                        reloaded: self.refresh_selected_file(),
                    };
                }
                let affects_linked_names = pack.affects_script_names(&path);
                pack.write_file_by_path(&path, &compiled);
                drop(guard);
                self.history.push(
                    path.clone(),
                    HistoryKind::ScriptEdit,
                    diff_summary.clone(),
                    first_line,
                    before_bytes,
                    compiled,
                );
                self.history.record_payload(payload);
                self.compile_errors.clear();
                invalidate_file_names(&mut self.file_name_cache, &path, affects_linked_names);
                self.logs.push(format!("[编辑] {path} · {diff_summary}"));
                let reloaded = self.refresh_selected_file();
                EditOutcome::Applied {
                    toast: format!("已应用：{diff_summary}"),
                    reloaded,
                }
            }
            Err(errs) => {
                let count = errs.len();
                self.compile_errors = errs.into_iter().take(50).collect();
                let diagnostics = map_compile_diagnostics(&self.compile_errors);
                self.logs
                    .push(format!("[错误] 编译失败 ({count} 处): {path}"));
                EditOutcome::CompileFailed {
                    toast: format!("编译失败：{count} 处语法错误"),
                    diagnostics,
                }
            }
        }
    }

    /// Rolls back or replays session edits to `target_cursor` (`0` = original archive state),
    /// restoring exact file bytes, file creations/deletions, and annotation snapshots.
    pub fn checkout_history(
        &mut self,
        target_cursor: usize,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        if let Some(expected_json) = self.history.annotation_baseline(target_cursor)
            && let Ok((expected_prof, _)) = AnnotationProfile::from_json_str(expected_json)
            && annotation_data_json(&expected_prof) != annotation_data_json(&self.annotations)
        {
            return Err(
                "书签/译名/置顶在该步骤之后有手动修改，回滚会覆盖这些修改，已取消。请先手动还原或导出备份"
                    .into(),
            );
        }
        let Some(actions) = self.history.checkout_actions(target_cursor) else {
            return Err("已在目标步骤".into());
        };
        let has_file_ops = actions
            .iter()
            .any(|a| !matches!(a, CheckoutAction::RestoreAnnotations(_)));
        let mut tree_changed = false;
        let mut removed_paths = Vec::new();
        let mut annotations_restored = false;

        // Collect paired rename transitions crossed between `self.history.cursor` and `target_cursor`
        // so Undo/Redo migrates open tabs, selection, and search results smoothly instead of closing them.
        let mut rename_transitions: Vec<(String, String)> = Vec::new();
        if target_cursor < self.history.cursor {
            for step in self.history.steps[target_cursor..self.history.cursor]
                .iter()
                .rev()
            {
                if matches!(step.kind, HistoryKind::FileDelete)
                    && let Some(new_path) = step.summary.strip_prefix("重命名为 ")
                {
                    rename_transitions.push((new_path.to_owned(), step.path.clone()));
                }
            }
        } else if target_cursor > self.history.cursor {
            for step in &self.history.steps[self.history.cursor..target_cursor] {
                if matches!(step.kind, HistoryKind::FileDelete)
                    && let Some(new_path) = step.summary.strip_prefix("重命名为 ")
                {
                    rename_transitions.push((step.path.clone(), new_path.to_owned()));
                }
            }
        }
        let mut collapsed_renames: Vec<(String, String)> = Vec::new();
        for (from, to) in rename_transitions {
            let mut extended = false;
            for (_, dst) in &mut collapsed_renames {
                if *dst == from {
                    *dst = to.clone();
                    extended = true;
                }
            }
            if !extended {
                collapsed_renames.push((from, to));
            }
        }
        collapsed_renames.retain(|(from, to)| from != to);

        if has_file_ops {
            let src_arc = self.source.as_ref().ok_or("未打开封包")?;
            let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
            if let Source::Classic(pack) = &mut *guard {
                self.history
                    .checkout_strings(&mut pack.strtable, target_cursor)?;
                let mut touched_lsts: Vec<String> = Vec::new();
                // Coalesce only adjacent removals or restores. Writes can
                // recreate the same key, so they must remain in history order.
                for group in actions.chunk_by(|a, b| {
                    matches!(
                        (a, b),
                        (CheckoutAction::RemoveFile(_), CheckoutAction::RemoveFile(_))
                            | (
                                CheckoutAction::RestoreFile(_),
                                CheckoutAction::RestoreFile(_)
                            )
                    )
                }) {
                    let mut invalidate = |path: &str| {
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            path,
                            pack.affects_script_names(path),
                        );
                        if crate::core::archive::classic::tables::is_lst_file_path(path) {
                            touched_lsts.push(path.to_owned());
                        }
                    };
                    match &group[0] {
                        CheckoutAction::RestorePayload(path, bytes, state) => {
                            invalidate(path);
                            pack.restore_payload(path, bytes, *state)?;
                        }
                        CheckoutAction::WriteFile(path, bytes)
                        | CheckoutAction::WriteFileTyped(path, bytes, _) => {
                            invalidate(path);
                            tree_changed |= pack.try_upsert_file_by_path(path, bytes)?;
                        }
                        CheckoutAction::RemoveFile(_) => {
                            let start = removed_paths.len();
                            for action in group {
                                if let CheckoutAction::RemoveFile(path) = action {
                                    invalidate(path);
                                    removed_paths.push(path.clone());
                                }
                            }
                            pack.take_files(removed_paths[start..].iter().map(String::as_str));
                            tree_changed = true;
                        }
                        CheckoutAction::RestoreFile(_) => {
                            let mut records = Vec::new();
                            for action in group {
                                if let CheckoutAction::RestoreFile(record) = action {
                                    let RemovedRecord::Classic(classic) = record.as_ref() else {
                                        return Err("历史记录格式与当前经典 PVF 不匹配".into());
                                    };
                                    invalidate(&classic.file.normalized_key());
                                    records.push(classic);
                                }
                            }
                            pack.restore_files(records);
                            tree_changed = true;
                        }
                        CheckoutAction::RestoreAnnotations(_) => {}
                    }
                }
                if !touched_lsts.is_empty() {
                    pack.reload_lst_paths(touched_lsts.iter().map(String::as_str));
                }
                // Crossing a delete/recreate pair (or a shadowed duplicate)
                // must refresh the surviving tab rather than close it.
                removed_paths.retain(|path| pack.get_file_index(path).is_none());
                collapsed_renames.retain(|(from, to)| {
                    pack.get_file_index(from).is_none() && pack.get_file_index(to).is_some()
                });
            } else if let Source::Legacy(pack) = &mut *guard
                && pack.supports_tree_ops()
            {
                for group in actions.chunk_by(|a, b| {
                    matches!(
                        (a, b),
                        (CheckoutAction::RemoveFile(_), CheckoutAction::RemoveFile(_))
                            | (
                                CheckoutAction::RestoreFile(_),
                                CheckoutAction::RestoreFile(_)
                            )
                    )
                }) {
                    let mut invalidate = |path: &str| {
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            path,
                            pack.affects_script_names(path),
                        );
                    };
                    match &group[0] {
                        CheckoutAction::WriteFile(path, bytes)
                        | CheckoutAction::WriteFileTyped(path, bytes, _) => {
                            invalidate(path);
                            tree_changed |= pack.try_upsert_file_by_path(path, bytes)?;
                        }
                        CheckoutAction::RemoveFile(_) => {
                            let start = removed_paths.len();
                            for action in group {
                                if let CheckoutAction::RemoveFile(path) = action {
                                    invalidate(path);
                                    removed_paths.push(path.clone());
                                }
                            }
                            pack.take_files(removed_paths[start..].iter().map(String::as_str));
                            tree_changed = true;
                        }
                        CheckoutAction::RestoreFile(_) => {
                            let mut records = Vec::new();
                            for action in group {
                                if let CheckoutAction::RestoreFile(record) = action {
                                    let RemovedRecord::Legacy(legacy) = record.as_ref() else {
                                        return Err("历史记录格式与当前旧版 PVF 不匹配".into());
                                    };
                                    invalidate(&legacy.entry.path_lower);
                                    records.push(legacy);
                                }
                            }
                            pack.restore_files(records);
                            tree_changed = true;
                        }
                        CheckoutAction::RestorePayload(..) => {
                            return Err("当前格式不支持恢复经典 PVF 载荷状态".into());
                        }
                        CheckoutAction::RestoreAnnotations(_) => {}
                    }
                }
                removed_paths.retain(|path| pack.find(path).is_none());
                collapsed_renames
                    .retain(|(from, to)| pack.find(from).is_none() && pack.find(to).is_some());
            } else if (matches!(&*guard, Source::Nkpi(p) if p.supports_tree_ops())
                || matches!(&*guard, Source::Protected(p) if p.supports_tree_ops()))
                && actions.iter().any(|a| {
                    matches!(
                        a,
                        CheckoutAction::WriteFileTyped(..)
                            | CheckoutAction::RemoveFile(_)
                            | CheckoutAction::RestoreFile(_)
                    )
                })
            {
                let undo_pool_len = self
                    .history
                    .validate_wide_pool_undo(&guard, target_cursor)?;
                let redo_orig_pool = self
                    .history
                    .apply_wide_pool_redo(&mut guard, target_cursor)?;
                let pack = nkpi_tree_mut(&mut guard).expect("checked tree-editable NKPI/Protected");
                let mut mutated = false;
                let mut apply_res: Result<(), String> = Ok(());
                for group in actions.chunk_by(|a, b| {
                    matches!(
                        (a, b),
                        (CheckoutAction::RemoveFile(_), CheckoutAction::RemoveFile(_))
                            | (
                                CheckoutAction::RestoreFile(_),
                                CheckoutAction::RestoreFile(_)
                            )
                            | (
                                CheckoutAction::WriteFileTyped(..),
                                CheckoutAction::WriteFileTyped(..)
                            )
                    )
                }) {
                    let mut invalidate = |path: &str| {
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            path,
                            nkpi_affects_linked_names(path),
                        );
                    };
                    match &group[0] {
                        CheckoutAction::WriteFile(path, bytes) => {
                            invalidate(path);
                            if let Err(err) = pack.write_file_by_path(path, bytes) {
                                apply_res = Err(err);
                                break;
                            }
                            mutated = true;
                        }
                        CheckoutAction::WriteFileTyped(..) => {
                            // Only file creations carry NKPI data types in history.
                            let specs: Vec<_> = group
                                .iter()
                                .map(|action| {
                                    let CheckoutAction::WriteFileTyped(path, bytes, data_type) =
                                        action
                                    else {
                                        unreachable!("group contains only typed creations");
                                    };
                                    crate::core::archive::row_edit::NewEntrySpec {
                                        path,
                                        bytes,
                                        data_type: Some(*data_type),
                                    }
                                })
                                .collect();
                            if let Err(err) = pack.insert_new_files(&specs) {
                                apply_res = Err(err);
                                break;
                            }
                            for spec in specs {
                                invalidate(spec.path);
                            }
                            tree_changed = true;
                            mutated = true;
                        }
                        CheckoutAction::RemoveFile(_) => {
                            let start = removed_paths.len();
                            for action in group {
                                if let CheckoutAction::RemoveFile(path) = action {
                                    invalidate(path);
                                    removed_paths.push(path.clone());
                                }
                            }
                            let refs: Vec<&str> =
                                removed_paths[start..].iter().map(String::as_str).collect();
                            pack.take_records(&refs);
                            tree_changed = true;
                            mutated = true;
                        }
                        CheckoutAction::RestoreFile(_) => {
                            let records: Vec<&RemovedRecord> = group
                                .iter()
                                .filter_map(|action| match action {
                                    CheckoutAction::RestoreFile(record) => Some(record.as_ref()),
                                    _ => None,
                                })
                                .collect();
                            if let Err(err) = pack.restore_records(&records) {
                                apply_res = Err(err);
                                break;
                            }
                            self.file_name_cache.clear();
                            tree_changed = true;
                            mutated = true;
                        }
                        CheckoutAction::RestorePayload(..) => {
                            apply_res = Err("当前格式不支持恢复经典 PVF 载荷状态".into());
                            break;
                        }
                        CheckoutAction::RestoreAnnotations(_) => {}
                    }
                }
                match apply_res {
                    Ok(()) => {
                        if let Some(rollback_len) = undo_pool_len {
                            pack.rollback_wide_pool(rollback_len);
                        }
                        removed_paths.retain(|path| !pack.exists(path));
                        collapsed_renames
                            .retain(|(from, to)| !pack.exists(from) && pack.exists(to));
                    }
                    Err(err) => {
                        if !mutated {
                            if let Some(orig_len) = redo_orig_pool {
                                pack.rollback_wide_pool(orig_len);
                            }
                            return Err(err);
                        }
                        // Do not truncate the wide pool after partial mutations, which would
                        // leave newly inserted entries with dangling name/dir IDs.
                        return Err(format!(
                            "{err}（历史切换已部分生效，请重新打开封包以确保状态一致）"
                        ));
                    }
                }
            } else {
                let mut writes = Vec::new();
                for action in &actions {
                    match action {
                        CheckoutAction::WriteFile(path, bytes)
                        | CheckoutAction::WriteFileTyped(path, bytes, _) => {
                            writes.push((path.as_str(), bytes.as_slice()));
                        }
                        CheckoutAction::RestorePayload(..) => {
                            return Err("当前格式不支持恢复经典 PVF 条目".into());
                        }
                        CheckoutAction::RemoveFile(_) | CheckoutAction::RestoreFile(_) => {
                            return Err("当前格式不支持新增或删除条目".into());
                        }
                        CheckoutAction::RestoreAnnotations(_) => {}
                    }
                }
                let affects_linked_names = writes
                    .iter()
                    .any(|(path, _)| guard.affects_script_names(path));
                let undo_pool_len = self
                    .history
                    .validate_wide_pool_undo(&guard, target_cursor)?;
                let redo_orig_pool = self
                    .history
                    .apply_wide_pool_redo(&mut guard, target_cursor)?;
                if let Err(err) = guard.restore_entries(&writes) {
                    if let Some(orig_len) = redo_orig_pool {
                        match &mut *guard {
                            Source::Nkpi(pack) => pack.rollback_wide_pool(orig_len),
                            Source::Protected(pack) => pack.rollback_wide_pool(orig_len),
                            _ => {}
                        }
                    }
                    return Err(err);
                }
                if let Some(rollback_len) = undo_pool_len {
                    match &mut *guard {
                        Source::Nkpi(pack) => pack.rollback_wide_pool(rollback_len),
                        Source::Protected(pack) => pack.rollback_wide_pool(rollback_len),
                        _ => {}
                    }
                }
                if affects_linked_names {
                    self.file_name_cache.clear();
                } else {
                    for (path, _) in writes {
                        self.file_name_cache.remove(path);
                    }
                }
            }
            let new_tree = (tree_changed && self.tree.is_some()).then(|| guard.tree_index());
            drop(guard);

            if let Some(tree) = new_tree {
                self.tree = Some(tree);
                self.rebuild_tree_rows();
            }
        }

        if let Some(json_str) = actions.iter().rev().find_map(|action| match action {
            CheckoutAction::RestoreAnnotations(s) => Some(s.as_str()),
            _ => None,
        }) && let Ok((prof, _)) = AnnotationProfile::from_json_str(json_str)
        {
            self.annotations.tag_bookmarks = prof.tag_bookmarks;
            self.annotations.dir_notes = prof.dir_notes;
            self.annotations.file_notes = prof.file_notes;
            self.annotations.left.pinned_paths = prof.left.pinned_paths;
            self.tag_store
                .sync_user_rules(&self.annotations.tag_bookmarks);
            let _ = self.annotations.save_default();
            self.file_name_cache.clear();
            annotations_restored = true;
        }
        if annotations_restored && !tree_changed {
            self.rebuild_tree_rows();
        }

        if !collapsed_renames.is_empty() {
            let rename_map: std::collections::HashMap<&str, &str> = collapsed_renames
                .iter()
                .map(|(o, n)| (o.as_str(), n.as_str()))
                .collect();
            for tab in &mut self.open_tabs {
                if let Some(&next) = rename_map.get(tab.as_str()) {
                    *tab = next.to_owned();
                }
            }
            let mut seen_tabs = std::collections::HashSet::with_capacity(self.open_tabs.len());
            self.open_tabs.retain(|p| seen_tabs.insert(p.clone()));
            if let Some(sel) = &mut self.selected_path
                && let Some(&next) = rename_map.get(sel.as_str())
            {
                *sel = next.to_owned();
            }
            for (p, _) in &mut self.nav_back {
                if let Some(&next) = rename_map.get(p.as_str()) {
                    *p = next.to_owned();
                }
            }
            for (p, _) in &mut self.nav_fwd {
                if let Some(&next) = rename_map.get(p.as_str()) {
                    *p = next.to_owned();
                }
            }
            removed_paths.retain(|p| !rename_map.contains_key(p.as_str()));
        }
        self.sync_search_results_on_tree_op(&collapsed_renames, &removed_paths);
        self.last_checkout_renames = collapsed_renames;

        let mut reloaded = None;
        for rm in &removed_paths {
            if let Some(next) = self.close_tab(rm) {
                reloaded = Some(next);
            }
        }
        if reloaded.is_none() && (has_file_ops || annotations_restored) {
            reloaded = self.refresh_selected_file();
        }

        self.history.move_cursor(target_cursor);
        let msg = if target_cursor == 0 {
            "已还原至初始状态".to_owned()
        } else {
            format!("已切换至第 #{target_cursor} 步")
        };
        self.logs.push(format!("[历史] {msg}"));
        Ok((msg, reloaded))
    }

    /// Formats script lines and verifies lexical + Classic bytecode equivalence before returning.
    pub fn safe_format(
        &self,
        orig_lines: &[String],
        orig_states: &[bool],
        current_text: &str,
    ) -> Result<String, &'static str> {
        if !self.is_editable_file() {
            return Err("当前文件不可编辑");
        }
        let formatted_lines = format_document(orig_lines, orig_states);
        if !tokens_equal_ignoring_ws(orig_lines, &formatted_lines) {
            return Err("格式化会改变语义，已取消");
        }
        let buffer = TextBuffer::from_text(current_text);
        if buffer.line_count() != formatted_lines.len() {
            return Err("当前文本和行缓存不一致，请刷新后重试");
        }
        let formatted_text = buffer.join_lines(&formatted_lines);
        if self.is_script_editable
            && let Some(src_arc) = self.source.as_ref()
        {
            let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
            if let Source::Classic(pack) = &mut *guard {
                // Use the same temporary table so two different new strings cannot
                // compare equal merely because each was assigned the next ID.
                let same = pack.strtable.without_changes(|table| {
                    compile(table, current_text).is_ok_and(|original| {
                        compile(table, &formatted_text).is_ok_and(|updated| original == updated)
                    })
                });
                if !same {
                    return Err("格式化会改变语义，已取消");
                }
            } else if let Source::Nkpi(archive) = &mut *guard {
                let has_magic =
                    split_token_stream(&self.selected_raw).is_some_and(|(magic, _)| magic);
                let mode = self.decompile_mode;
                let same = archive.without_pool_changes(|a| {
                    let orig = compile_nkpi_for_mode(mode, current_text, has_magic, a);
                    let next = compile_nkpi_for_mode(mode, &formatted_text, has_magic, a);
                    orig.is_ok() && orig == next
                });
                if !same {
                    return Err("格式化会改变 NKPI token，已取消");
                }
            } else if let Source::Protected(archive) = &mut *guard {
                let has_magic =
                    split_token_stream(&self.selected_raw).is_some_and(|(magic, _)| magic);
                let mode = self.decompile_mode;
                let same = archive.without_pool_changes(|a| {
                    let orig = compile_nkpi_for_mode(mode, current_text, has_magic, a);
                    let next = compile_nkpi_for_mode(mode, &formatted_text, has_magic, a);
                    orig.is_ok() && orig == next
                });
                if !same {
                    return Err("格式化会改变 NKPI token，已取消");
                }
            }
        }
        Ok(formatted_text)
    }

    pub fn syntax_check(&mut self, text: &str) -> CheckOutcome {
        let Some(path) = self.selected_path.clone() else {
            return CheckOutcome::ReadOnly {
                toast: "未选择文件",
            };
        };
        let Some(src_arc) = self.source.as_ref() else {
            return CheckOutcome::ReadOnly {
                toast: "未打开封包",
            };
        };
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        if self.is_script_editable {
            if matches!(&*guard, Source::Nkpi(_) | Source::Protected(_)) {
                let has_magic =
                    split_token_stream(&self.selected_raw).is_some_and(|(magic, _)| magic);
                let mode = self.decompile_mode;
                let result = match &mut *guard {
                    Source::Nkpi(archive) => archive
                        .without_pool_changes(|a| compile_nkpi_for_mode(mode, text, has_magic, a)),
                    Source::Protected(archive) => archive
                        .without_pool_changes(|a| compile_nkpi_for_mode(mode, text, has_magic, a)),
                    _ => unreachable!(),
                };
                return match result {
                    Ok(_) => {
                        self.compile_errors.clear();
                        CheckOutcome::Passed {
                            toast: if mode == DecompileMode::Compatible {
                                "脚本语法检查通过".into()
                            } else {
                                "NKPI token 检查通过".into()
                            },
                        }
                    }
                    Err((line, message)) => {
                        self.compile_errors = vec![(line + 1, message.clone())];
                        CheckOutcome::Failed {
                            toast: message.clone(),
                            diagnostics: vec![(line, message)],
                        }
                    }
                };
            }
            if let Source::Classic(pack) = &mut *guard {
                let result = pack.strtable.without_changes(|table| {
                    compile_edit(
                        table,
                        &self.selected_raw,
                        self.current_rendered_text(),
                        text,
                    )
                });
                match result {
                    Ok(_) => {
                        self.compile_errors.clear();
                        return CheckOutcome::Passed {
                            toast: "语法检查通过".into(),
                        };
                    }
                    Err(errs) => {
                        let count = errs.len();
                        self.compile_errors = errs.into_iter().take(50).collect();
                        let diagnostics = map_compile_diagnostics(&self.compile_errors);
                        return CheckOutcome::Failed {
                            toast: format!("发现 {count} 处语法错误"),
                            diagnostics,
                        };
                    }
                }
            }
        } else if self.is_text_editable {
            match encode_editor_text(&guard, &path, text, &self.selected_raw) {
                Ok(_) => {
                    return CheckOutcome::Passed {
                        toast: "编码检查通过".into(),
                    };
                }
                Err(msg) => {
                    return CheckOutcome::Failed {
                        toast: msg.clone(),
                        diagnostics: vec![(0, msg)],
                    };
                }
            }
        }
        CheckOutcome::ReadOnly {
            toast: "当前文件为只读",
        }
    }

    /// Audits the currently selected `.lst` file lines against the opened archive's file tree.
    pub fn audit_lst_lines<S: AsRef<str>>(
        &self,
        lines: &[S],
    ) -> Option<crate::core::script::lst::LstAuditReport> {
        let path = self.selected_path.as_deref()?;
        if !crate::core::script::lst::is_lst_path(path) {
            return None;
        }
        if let Some(tree) = &self.tree {
            return Some(crate::core::script::lst::audit_lst_lines(
                path,
                lines,
                |cand| tree.contains_file_or_rooted(cand),
                |dir| tree.contains_dir(dir),
            ));
        }
        let src_arc = self.source.as_ref()?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        Some(crate::core::script::lst::audit_lst_lines(
            path,
            lines,
            |cand| {
                guard.entry_size(cand).is_some()
                    || (!cand.starts_with('/') && guard.entry_size(&format!("/{cand}")).is_some())
            },
            |_| true,
        ))
    }

    /// Audits the currently selected `.lst` text string against the opened archive.
    pub fn audit_lst(&self, text: &str) -> Option<crate::core::script::lst::LstAuditReport> {
        let path = self.selected_path.as_deref()?;
        if !crate::core::script::lst::is_lst_path(path) {
            return None;
        }
        if let Some(tree) = &self.tree {
            return Some(crate::core::script::lst::audit_lst_text(
                path,
                text,
                |cand| tree.contains_file_or_rooted(cand),
                |dir| tree.contains_dir(dir),
            ));
        }
        let src_arc = self.source.as_ref()?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        Some(crate::core::script::lst::audit_lst_text(
            path,
            text,
            |cand| {
                guard.entry_size(cand).is_some()
                    || (!cand.starts_with('/') && guard.entry_size(&format!("/{cand}")).is_some())
            },
            |_| true,
        ))
    }

    pub fn import_raw_bytes(
        &mut self,
        path_on_disk: &Path,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        let inner = self.selected_path.clone().ok_or("未选择目标文件")?;
        let src_arc = self.source.as_ref().ok_or("未打开封包")?;
        let script = matches!(self.rendered, Some(Rendered::Script { .. }));
        let bytes = if script {
            use std::io::Read;
            let mut bytes = Vec::new();
            std::fs::File::open(path_on_disk)
                .and_then(|f| {
                    f.take(super::MAX_EDITOR_BYTES as u64 + 1)
                        .read_to_end(&mut bytes)
                })
                .map(|_| bytes)
        } else {
            std::fs::read(path_on_disk)
        }
        .map_err(|e| {
            self.logs.push(format!("[错误] 读取导入文件失败: {e}"));
            format!("导入失败: {e}")
        })?;
        // UTF-8 script exports are not raw token bytes. Reuse the editor's
        // stale-selection check, pool rollback and history bookkeeping.
        if script && bytes.len() > super::MAX_EDITOR_BYTES {
            return Err("导入脚本超过 16 MiB".into());
        }
        if script && let Ok(text) = std::str::from_utf8(&bytes) {
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            let mode = if has_pvf_file_header(text) {
                Some(DecompileMode::Compatible)
            } else if self.source_is_nkpi && has_nkpi_tokens_header(text) {
                Some(DecompileMode::NkpiTokens)
            } else {
                None
            };
            if let Some(mode) = mode {
                let normalized;
                let text = if text.contains("\r\n") {
                    normalized = text.replace("\r\n", "\n");
                    normalized.as_str()
                } else {
                    text
                };
                return match self.apply_edit_in_mode(text, Some(mode)) {
                    EditOutcome::Applied { toast, reloaded } => Ok((toast, reloaded)),
                    EditOutcome::NotEditable => {
                        Err("脚本只读，请检查封包或切换至「编辑脚本」".into())
                    }
                    EditOutcome::CompileFailed { toast, .. }
                    | EditOutcome::EncodeFailed { toast } => Err(toast),
                };
            }
        }
        if script
            && self.source_is_classic
            && !crate::core::catalog::dict::is_classic_script_magic(&bytes)
        {
            return Err("编译脚本需要带 #PVF_File 文件头的 UTF-8 文本或原始编译脚本".into());
        }
        let compiled_ani = self.rendered.as_ref().and_then(Rendered::compiled_ani_text);
        let bytes = if let Some(before) = compiled_ani
            && bytes != self.selected_raw
            && let Some(text) = read_ani_import(&bytes)?
        {
            (!same_ani_text(before, &text))
                .then(|| encode_binary_ani(&self.selected_raw, &text))
                .transpose()?
        } else {
            Some(bytes)
        };
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        if inner.eq_ignore_ascii_case("stringtable.bin") && matches!(&*guard, Source::Classic(_)) {
            return Err("stringtable.bin 由脚本编译器维护，请修改引用它的脚本".into());
        }
        let before_bytes = guard.read_file(&inner);
        if before_bytes != self.selected_raw {
            return Err("条目已修改，请重新载入后再导入".into());
        }
        let Some(bytes) = bytes.filter(|bytes| bytes != &before_bytes) else {
            drop(guard);
            return Ok(("文件内容未变更".into(), self.refresh_selected_file()));
        };
        let len = bytes.len();
        let payload = classic_payload(&guard, &inner);
        let affects_linked_names = guard.affects_script_names(&inner);
        guard.replace_entry(&inner, &bytes)?;
        drop(guard);
        let summary = format!("导入原始字节（{} → {} B）", before_bytes.len(), len);
        self.history.push(
            inner.clone(),
            HistoryKind::RawImport,
            summary.clone(),
            0,
            before_bytes,
            bytes,
        );
        self.history.record_payload(payload);
        invalidate_file_names(&mut self.file_name_cache, &inner, affects_linked_names);
        self.logs.push(format!("[导入] {inner} · {summary}"));
        let reloaded = self.refresh_selected_file();
        Ok(("已导入原始字节".into(), reloaded))
    }

    pub fn export_selected(&mut self, dest: &Path) -> Result<String, String> {
        use std::borrow::Cow;

        let source = self.source_path();
        let text = match &self.rendered {
            Some(Rendered::Script { .. })
                if self.source_is_nkpi && self.decompile_mode == DecompileMode::Structured =>
            {
                // A structured preview can lose opcode types and resolve links.
                let guard = self
                    .source
                    .as_ref()
                    .ok_or("未打开封包")?
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                let path = self.selected_path.as_deref().ok_or("未选择目标文件")?;
                let Rendered::Script { text, .. } =
                    guard.render_bytes(path, &self.selected_raw, DecompileMode::Compatible, false)
                else {
                    return Err("无法导出可回编脚本".into());
                };
                Some(Cow::Owned(text.replace('\n', "\r\n")))
            }
            Some(Rendered::Script { text, .. }) => {
                Some(Cow::Owned(text.replace("\r\n", "\n").replace('\n', "\r\n")))
            }
            Some(rendered) => rendered.compiled_ani_text().map(Cow::Borrowed),
            None => None,
        };
        let bytes = text
            .as_deref()
            .map_or(self.selected_raw.as_slice(), str::as_bytes);
        let res = crate::core::archive::write_entry_copy(source.as_deref(), dest, bytes);
        match res {
            Ok(()) => {
                self.logs.push(format!("[导出] {}", dest.display()));
                Ok("已导出".into())
            }
            Err(e) => {
                self.logs.push(format!("[错误] 导出失败: {e}"));
                Err(format!("导出失败: {e}"))
            }
        }
    }
}

fn annotation_data_json(p: &AnnotationProfile) -> String {
    let mut d = AnnotationProfile {
        tag_bookmarks: p.tag_bookmarks.clone(),
        dir_notes: p.dir_notes.clone(),
        file_notes: p.file_notes.clone(),
        ..AnnotationProfile::default()
    };
    d.left.pinned_paths = p.left.pinned_paths.clone();
    d.to_json_string()
}
