// SPDX-License-Identifier: GPL-3.0-only
//! Explorer batch operations & file transfers. Prepare on a worker; only a confirmed,
//! fully validated plan may enter session history.

mod nkpi;
pub(crate) mod presets;
pub(crate) mod rule;
#[cfg(test)]
mod tests;
mod transfer;

pub(crate) use presets::BatchPreset;
pub(crate) use rule::{
    AddPolicy, ConditionKind, ExtFilterMode, InsertPos, MathOp, Operation, QuestBatchOp,
    RoundingMode, Rule, RuleCondition, SetMode,
};
#[cfg(all(feature = "gui", any(windows, target_os = "macos")))]
pub(crate) use transfer::validate_export_path;
pub(crate) use transfer::{DirImport, Transfer};

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use rayon::prelude::*;

use super::{
    BatchFileEdit, FileOpKind, MAX_EDITOR_BYTES, RenderedEntry, WorkspaceSession,
    ai::{BatchInput, PreparedAiBatch, PreparedRawInput, PreparedTextInput},
    editing::encode_editor_text,
};
use crate::core::{
    archive::{
        DecompileMode, Rendered, Source, classic::compiler::compile_edit,
        nkpi::decompiler::compile_tokens, search::bytes_match_tag_id,
    },
    catalog::dict::is_plain_script_ext,
    game_data::{
        ConditionKind as QuestConditionKind, Detail, Document, QuestConditionData, QuestEdit,
        RewardItem, ShopFormat, View,
    },
};
use crate::service::summarize_text_diff;

const MAX_DIFF_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Default)]
pub(crate) struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn check(&self) -> Result<(), String> {
        if self.0.load(Ordering::Relaxed) {
            Err("操作已取消".into())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct BatchProgress {
    pub done: Arc<AtomicUsize>,
    pub total: Arc<AtomicUsize>,
}

impl BatchProgress {
    pub fn set_total(&self, total: usize) {
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn inc(&self) {
        self.done.fetch_add(1, Ordering::Relaxed);
    }

    pub fn counts(&self) -> (usize, usize) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

enum Content {
    Text {
        before: String,
        after: String,
    },
    CreateText(String),
    PrecomputedText {
        before_bytes: Vec<u8>,
        before: String,
        after: String,
        is_script: bool,
    },
    Raw(Vec<u8>),
    CreateRaw(Vec<u8>),
    RawWithDiff {
        before_bytes: Vec<u8>,
        raw: Vec<u8>,
        before: String,
        after: String,
        is_script: bool,
    },
}

/// Optional cached before/after texts for instant unified-diff preview in the UI.
pub(crate) struct DiffPair {
    pub before: String,
    pub after: String,
}

pub(crate) struct Plan {
    pub batch: Option<PreparedAiBatch>,
    pub rows: Vec<super::DryRunFileResult>,
    pub diffs: HashMap<String, DiffPair>,
    pub skipped: usize,
    pub failed: usize,
}

impl Plan {
    pub(crate) fn failed_paths(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|r| !r.passed)
            .map(|r| r.path.clone())
            .collect()
    }
}

#[derive(Default)]
struct Changes {
    text: Vec<BatchFileEdit>,
    precomputed_text: Vec<PreparedTextInput>,
    precomputed_raw: Vec<PreparedRawInput>,
    raw: Vec<(String, Vec<u8>)>,
    diffs: HashMap<String, DiffPair>,
    diff_bytes: usize,
    bytes: usize,
}

impl Changes {
    fn push(&mut self, path: &str, old_len: usize, data: Content) -> Result<(), String> {
        let len = match &data {
            Content::Text { after, .. }
            | Content::CreateText(after)
            | Content::PrecomputedText { after, .. } => after.len(),
            Content::Raw(raw) | Content::CreateRaw(raw) | Content::RawWithDiff { raw, .. } => {
                raw.len()
            }
        };
        self.bytes = self.bytes.saturating_add(len).saturating_add(old_len);
        if len > MAX_EDITOR_BYTES || self.bytes > 128 * 1024 * 1024 {
            return Err("变更量过大（单文件 16 MiB，整批新旧内容共 128 MiB），请缩小范围".into());
        }
        match data {
            Content::Text { before, after } => {
                let pair_bytes = before.len().saturating_add(after.len());
                if self.diff_bytes.saturating_add(pair_bytes) <= MAX_DIFF_CACHE_BYTES {
                    self.diff_bytes += pair_bytes;
                    self.diffs.insert(
                        path.to_owned(),
                        DiffPair {
                            before,
                            after: after.clone(),
                        },
                    );
                }
                self.text.push(BatchFileEdit {
                    op: FileOpKind::Edit,
                    path: path.to_owned(),
                    content: Some(after),
                    edits: vec![],
                });
            }
            Content::CreateText(after) => {
                let pair_bytes = after.len();
                if self.diff_bytes.saturating_add(pair_bytes) <= MAX_DIFF_CACHE_BYTES {
                    self.diff_bytes += pair_bytes;
                    self.diffs.insert(
                        path.to_owned(),
                        DiffPair {
                            before: String::new(),
                            after: after.clone(),
                        },
                    );
                }
                self.text.push(BatchFileEdit {
                    op: FileOpKind::Create { clone_from: None },
                    path: path.to_owned(),
                    content: Some(after),
                    edits: vec![],
                });
            }
            Content::PrecomputedText {
                before_bytes,
                before,
                after,
                is_script,
            } => {
                let pair_bytes = before.len().saturating_add(after.len());
                if self.diff_bytes.saturating_add(pair_bytes) <= MAX_DIFF_CACHE_BYTES {
                    self.diff_bytes += pair_bytes;
                    self.diffs.insert(
                        path.to_owned(),
                        DiffPair {
                            before: before.clone(),
                            after: after.clone(),
                        },
                    );
                }
                self.precomputed_text.push(PreparedTextInput {
                    path: path.to_owned(),
                    before_bytes,
                    before_text: before,
                    after_text: after,
                    is_script,
                });
            }
            Content::Raw(raw) | Content::CreateRaw(raw) => self.raw.push((path.to_owned(), raw)),
            Content::RawWithDiff {
                before_bytes,
                raw,
                before,
                after,
                is_script,
            } => {
                let (summary, line0) = summarize_text_diff(&before, &after);
                let kind = if is_script {
                    crate::service::HistoryKind::ScriptEdit
                } else {
                    crate::service::HistoryKind::TextEdit
                };
                let pair_bytes = before.len().saturating_add(after.len());
                if self.diff_bytes.saturating_add(pair_bytes) <= MAX_DIFF_CACHE_BYTES {
                    self.diff_bytes += pair_bytes;
                    self.diffs
                        .insert(path.to_owned(), DiffPair { before, after });
                }
                self.precomputed_raw.push(PreparedRawInput {
                    path: path.to_owned(),
                    before_bytes,
                    after_bytes: raw,
                    kind,
                    summary,
                    line0,
                });
            }
        }
        Ok(())
    }

    fn prepare(
        self,
        src: &Arc<RwLock<Source>>,
        revision: u64,
        total: usize,
        mut pre_failed: Vec<super::DryRunFileResult>,
        stop: &Cancellation,
    ) -> Result<Plan, String> {
        let has_precomputed = !self.precomputed_text.is_empty() || !self.precomputed_raw.is_empty();
        let has_legacy = !self.text.is_empty() || !self.raw.is_empty();
        if !has_precomputed && !has_legacy && pre_failed.is_empty() {
            return Err("没有可应用的变更，请检查范围和匹配条件".into());
        }
        let mut rows = Vec::new();
        let batch = if has_precomputed {
            let prepared = WorkspaceSession::prepare_precomputed_batch(
                src,
                revision,
                self.precomputed_text,
                self.precomputed_raw,
                || stop.check(),
            )?;
            rows = prepared.preview();
            if rows.is_empty() && pre_failed.is_empty() {
                return Err("没有可应用的变更，请检查范围和匹配条件".into());
            }
            Some(prepared)
        } else if has_legacy {
            let prepared = WorkspaceSession::prepare_batch(
                src,
                revision,
                None,
                &self.text,
                BatchInput::Import,
                self.raw,
                || stop.check(),
            )?;
            rows = prepared.preview();
            Some(prepared)
        } else {
            None
        };
        rows.append(&mut pre_failed);
        let failed = rows.iter().filter(|row| !row.passed).count();
        if failed != 0 {
            rows.sort_by_key(|r| r.passed);
        }
        let skipped = total.saturating_sub(rows.len());
        Ok(Plan {
            failed,
            skipped,
            rows,
            diffs: self.diffs,
            batch: if failed == 0 { batch } else { None },
        })
    }
}

fn read_entry(source: &Source, path: &str) -> Result<RenderedEntry, String> {
    read_entry_with_mode(source, path, DecompileMode::NkpiTokens)
}

fn read_entry_with_mode(
    source: &Source,
    path: &str,
    nkpi_mode: DecompileMode,
) -> Result<RenderedEntry, String> {
    // Explorer paths already identify exact entries. Never redirect them by trimming.
    if crate::core::catalog::normalize_rel_path(path) != path {
        return Err(format!("封包路径不规范，无法安全处理：{path}"));
    }
    if source
        .entry_size(path)
        .is_some_and(|n| n > MAX_EDITOR_BYTES)
    {
        return Err(format!("{path} 超出单文件 16 MiB 限制"));
    }
    let mode = if matches!(source, Source::Nkpi(_) | Source::Protected(_)) {
        nkpi_mode
    } else {
        DecompileMode::Structured
    };
    RenderedEntry::read(source, path, mode, false)
}

fn editable(entry: &RenderedEntry) -> Option<&str> {
    match &entry.rendered {
        Rendered::Script { text, .. } if entry.is_script_editable => Some(text),
        Rendered::Text { text, .. } if entry.is_text_editable => Some(text),
        _ => None,
    }
}

pub(crate) fn parse_extension_list(raw: &str) -> Vec<String> {
    raw.split([';', ',', ' ', '，', '；'])
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn path_matches_extensions(
    path: &str,
    extensions: &[String],
    mode: ExtFilterMode,
) -> bool {
    if extensions.is_empty() {
        return true;
    }
    let hit = path
        .rsplit_once('.')
        .is_some_and(|(_, ext)| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)));
    match mode {
        ExtFilterMode::Keep => hit,
        ExtFilterMode::Exclude => !hit,
    }
}

/// Multi-step batch execution configuration.
#[derive(Clone, Debug, Default)]
pub(crate) struct Pipeline {
    pub steps: Vec<Rule>,
    pub extensions: String,
    pub ext_mode: ExtFilterMode,
}

impl Pipeline {
    pub fn describe(&self) -> String {
        let active: Vec<_> = self.steps.iter().filter(|r| r.enabled).collect();
        match active.as_slice() {
            [] => "批处理".into(),
            [one] => one.describe(),
            many => format!("批处理 ({} 步)：{}", many.len(), many[0].describe()),
        }
    }

    pub fn prepare<'a>(
        &self,
        src: &Arc<RwLock<Source>>,
        revision: u64,
        paths: impl ExactSizeIterator<Item = &'a str>,
        stop: &Cancellation,
        progress: Option<&BatchProgress>,
    ) -> Result<Plan, String> {
        let active_rules: Vec<&Rule> = self.steps.iter().filter(|r| r.enabled).collect();
        if active_rules.is_empty() {
            return Err("请至少启用一条批处理规则".into());
        }
        let mut compiled = Vec::with_capacity(active_rules.len());
        for (i, rule) in active_rules.iter().enumerate() {
            let c = rule.compile().map_err(|msg| {
                if active_rules.len() > 1 {
                    format!("第 {} 步：{msg}", i + 1)
                } else {
                    msg
                }
            })?;
            compiled.push(c);
        }
        let all_replace = active_rules
            .iter()
            .all(|r| r.operation == Operation::Replace);
        let extensions = parse_extension_list(&self.extensions);
        let total = paths.len();
        if let Some(p) = progress {
            p.set_total(total);
        }

        let has_quest = compiled
            .iter()
            .any(|r| matches!(r, rule::CompiledRule::Quest(_)));
        let has_non_quest = compiled
            .iter()
            .any(|r| !matches!(r, rule::CompiledRule::Quest(_)));
        let mixed_text_and_quest = has_quest && has_non_quest;

        // Pre-resolve NKPI string pool IDs and Classic binary tag-ID prefilter once for the batch.
        let (nkpi_cache, classic_tag_filter, render_mode) = {
            let guard = src.read().map_err(|_| "封包不可用")?;
            let nkpi_cache = match &*guard {
                Source::Nkpi(arc) => Some(nkpi::NkpiLookup::prewarm(arc, &compiled)),
                Source::Protected(arc) => Some(nkpi::NkpiLookup::prewarm(arc, &compiled)),
                _ => None,
            };
            let classic_tag_filter = if let Source::Classic(pack) = &*guard {
                build_classic_tag_prefilter(pack, &compiled)
            } else {
                None
            };
            let render_mode = if matches!(&*guard, Source::Nkpi(_) | Source::Protected(_)) {
                DecompileMode::NkpiTokens
            } else {
                DecompileMode::Structured
            };
            (nkpi_cache, classic_tag_filter, render_mode)
        };

        let eligible_paths: Vec<&str> = paths
            .filter(|path| {
                let ext_ok = path_matches_extensions(path, &extensions, self.ext_mode);
                let kind_ok = all_replace || is_plain_script_ext(path) || *path == "channel.txt";
                if !(ext_ok && kind_ok) {
                    if let Some(p) = progress {
                        p.inc();
                    }
                    return false;
                }
                true
            })
            .collect();

        let mut changes = Changes::default();
        let mut pre_failed = Vec::new();

        if !mixed_text_and_quest {
            // Fast path: chunked parallel evaluation with read-only `&Source` lock per chunk.
            const CHUNK_SIZE: usize = 256;
            enum ItemOutcome {
                Skip,
                Changed(String, usize, Content),
                Failed(super::DryRunFileResult),
                Fatal(String),
            }
            for chunk in eligible_paths.chunks(CHUNK_SIZE) {
                stop.check()?;
                let outcomes: Vec<ItemOutcome> = {
                    let guard = src.read().map_err(|_| "封包不可用")?;
                    chunk
                        .par_iter()
                        .map(|&path| {
                            if stop.check().is_err() {
                                return ItemOutcome::Skip;
                            }
                            if let Some(p) = progress {
                                p.inc();
                            }
                            if let Some(wanted) = classic_tag_filter.as_ref()
                                && guard.entry_size(path).is_some()
                            {
                                let raw = guard.read_file(path);
                                if raw.starts_with(&[0xb0, 0xd0])
                                    && !bytes_match_tag_id(&raw, wanted)
                                {
                                    return ItemOutcome::Skip;
                                }
                            }
                            if has_quest && !has_non_quest && !path.ends_with(".qst") {
                                return ItemOutcome::Skip;
                            }
                            let entry = match read_entry(&guard, path) {
                                Ok(e) => e,
                                Err(err) => return ItemOutcome::Fatal(err),
                            };
                            let Some(original_text) = editable(&entry) else {
                                return ItemOutcome::Skip;
                            };
                            let is_nkpi_tokens = original_text.starts_with("#NKPI_Tokens");
                            let is_script = entry.is_script_editable;

                            if has_quest {
                                let mut cur_raw = Cow::Borrowed(entry.raw.as_slice());
                                let mut modified = false;
                                let mut fail_msg = None;
                                for (step_idx, step) in compiled.iter().enumerate() {
                                    let rule::CompiledRule::Quest(qrule) = step else {
                                        continue;
                                    };
                                    match apply_quest_batch_step(
                                        &guard,
                                        path,
                                        cur_raw.as_ref(),
                                        *qrule,
                                    ) {
                                        Ok(Some(next_raw)) => {
                                            cur_raw = Cow::Owned(next_raw);
                                            modified = true;
                                        }
                                        Ok(None) => {}
                                        Err(msg) => {
                                            fail_msg = Some(if compiled.len() > 1 {
                                                format!("步骤 {}：{msg}", step_idx + 1)
                                            } else {
                                                msg
                                            });
                                            break;
                                        }
                                    }
                                }
                                if let Some(msg) = fail_msg {
                                    return ItemOutcome::Failed(super::DryRunFileResult {
                                        path: path.to_owned(),
                                        kind: crate::service::HistoryKind::ScriptEdit,
                                        summary: "规则未能应用".into(),
                                        line0: 0,
                                        byte_len: entry.raw.len(),
                                        passed: false,
                                        diagnostics: vec![(1, msg)],
                                    });
                                }
                                if modified && cur_raw.as_ref() != entry.raw.as_slice() {
                                    let new_raw = cur_raw.into_owned();
                                    let after =
                                        render_text_for_diff(&guard, path, &new_raw, render_mode)
                                            .unwrap_or_else(|| original_text.to_owned());
                                    let before = original_text.to_owned();
                                    let old_len = entry.raw.len();
                                    return ItemOutcome::Changed(
                                        path.to_owned(),
                                        old_len,
                                        Content::RawWithDiff {
                                            before_bytes: entry.raw,
                                            raw: new_raw,
                                            before,
                                            after,
                                            is_script,
                                        },
                                    );
                                }
                                return ItemOutcome::Skip;
                            }

                            let mut current: Cow<'_, str> = Cow::Borrowed(original_text);
                            let mut modified = false;
                            let mut fail_msg = None;
                            let mut nkpi_lookup = if is_nkpi_tokens {
                                match (&*guard, &nkpi_cache) {
                                    (Source::Nkpi(arc), Some(cache)) => {
                                        Some(nkpi::NkpiLookup::new_shared(arc, cache))
                                    }
                                    (Source::Protected(arc), Some(cache)) => {
                                        Some(nkpi::NkpiLookup::new_shared(arc, cache))
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            };
                            for (step_idx, step) in compiled.iter().enumerate() {
                                let res = if is_nkpi_tokens {
                                    if let Some(lookup) = nkpi_lookup.as_mut() {
                                        nkpi::apply_nkpi_rule(step, &current, lookup)
                                    } else {
                                        Err("NKPI 令牌条目仅可在 NKPI 封包中编辑".into())
                                    }
                                } else {
                                    step.apply(&current)
                                };
                                match res {
                                    Ok(Some(next)) => {
                                        current = Cow::Owned(next);
                                        modified = true;
                                    }
                                    Ok(None) => {}
                                    Err(msg) => {
                                        fail_msg = Some(if compiled.len() > 1 {
                                            format!("步骤 {}：{msg}", step_idx + 1)
                                        } else {
                                            msg
                                        });
                                        break;
                                    }
                                }
                            }
                            if let Some(msg) = fail_msg {
                                return ItemOutcome::Failed(super::DryRunFileResult {
                                    path: path.to_owned(),
                                    kind: crate::service::HistoryKind::ScriptEdit,
                                    summary: "规则未能应用".into(),
                                    line0: 0,
                                    byte_len: entry.raw.len(),
                                    passed: false,
                                    diagnostics: vec![(1, msg)],
                                });
                            }
                            if modified && current.as_ref() != original_text {
                                let before = original_text.to_owned();
                                let after = current.into_owned();
                                let old_len = entry.raw.len();
                                return ItemOutcome::Changed(
                                    path.to_owned(),
                                    old_len,
                                    Content::PrecomputedText {
                                        before_bytes: entry.raw,
                                        before,
                                        after,
                                        is_script,
                                    },
                                );
                            }
                            ItemOutcome::Skip
                        })
                        .collect()
                };
                stop.check()?;
                for outcome in outcomes {
                    match outcome {
                        ItemOutcome::Skip => {}
                        ItemOutcome::Changed(path, old_len, content) => {
                            changes.push(&path, old_len, content)?;
                        }
                        ItemOutcome::Failed(row) => pre_failed.push(row),
                        ItemOutcome::Fatal(err) => return Err(err),
                    }
                }
            }
            return changes.prepare(src, revision, total, pre_failed, stop);
        }

        // Mixed Text + Quest pipeline: sequential path (needs `&mut Source` for intermediate Classic compile).
        for path in eligible_paths {
            stop.check()?;
            if let Some(p) = progress {
                p.inc();
            }
            let mut guard = src.write().map_err(|_| "封包不可用")?;
            let entry = read_entry(&guard, path)?;
            let Some(original_text) = editable(&entry) else {
                continue;
            };
            let is_nkpi_tokens = original_text.starts_with("#NKPI_Tokens");
            let is_script = entry.is_script_editable;
            let mut cur_raw = entry.raw.clone();
            let mut rendered_baseline = original_text.to_owned();
            let mut current = original_text.to_owned();
            let mut modified = false;
            let mut last_was_raw = false;
            let mut fail_msg: Option<String> = None;

            for (step_idx, step) in compiled.iter().enumerate() {
                let step_result: Result<Option<()>, String> = match step {
                    rule::CompiledRule::Quest(qrule) => {
                        if !path.ends_with(".qst") {
                            Ok(None)
                        } else {
                            let synced = if !last_was_raw && current != rendered_baseline {
                                compile_intermediate_bytes(
                                    &mut guard,
                                    path,
                                    is_script,
                                    &cur_raw,
                                    &rendered_baseline,
                                    &current,
                                )
                                .map(|bytes| {
                                    cur_raw = bytes;
                                    rendered_baseline.clone_from(&current);
                                })
                            } else {
                                Ok(())
                            };
                            synced.and_then(|()| {
                                match apply_quest_batch_step(&guard, path, &cur_raw, *qrule)? {
                                    Some(new_raw) => {
                                        let next_text = render_text_for_diff(
                                            &guard,
                                            path,
                                            &new_raw,
                                            render_mode,
                                        )
                                        .unwrap_or_else(|| current.clone());
                                        cur_raw = new_raw;
                                        rendered_baseline.clone_from(&next_text);
                                        current = next_text;
                                        last_was_raw = true;
                                        Ok(Some(()))
                                    }
                                    None => Ok(None),
                                }
                            })
                        }
                    }
                    other => {
                        if is_nkpi_tokens {
                            let lookup_opt = match (&*guard, &nkpi_cache) {
                                (Source::Nkpi(arc), Some(cache)) => {
                                    Some(nkpi::NkpiLookup::new_shared(arc, cache))
                                }
                                (Source::Protected(arc), Some(cache)) => {
                                    Some(nkpi::NkpiLookup::new_shared(arc, cache))
                                }
                                _ => None,
                            };
                            if let Some(mut lookup) = lookup_opt {
                                match nkpi::apply_nkpi_rule(other, &current, &mut lookup) {
                                    Ok(Some(next)) => {
                                        current = next;
                                        last_was_raw = false;
                                        Ok(Some(()))
                                    }
                                    Ok(None) => Ok(None),
                                    Err(msg) => Err(msg),
                                }
                            } else {
                                Err("NKPI 令牌条目仅可在 NKPI / 分段保护封包中编辑".into())
                            }
                        } else {
                            match other.apply(&current) {
                                Ok(Some(next)) => {
                                    current = next;
                                    last_was_raw = false;
                                    Ok(Some(()))
                                }
                                Ok(None) => Ok(None),
                                Err(msg) => Err(msg),
                            }
                        }
                    }
                };
                match step_result {
                    Ok(Some(())) => modified = true,
                    Ok(None) => {}
                    Err(msg) => {
                        fail_msg = Some(if compiled.len() > 1 {
                            format!("步骤 {}：{msg}", step_idx + 1)
                        } else {
                            msg
                        });
                        break;
                    }
                }
            }
            drop(guard);

            if let Some(msg) = fail_msg {
                pre_failed.push(super::DryRunFileResult {
                    path: path.to_owned(),
                    kind: crate::service::HistoryKind::ScriptEdit,
                    summary: "规则未能应用".into(),
                    line0: 0,
                    byte_len: entry.raw.len(),
                    passed: false,
                    diagnostics: vec![(1, msg)],
                });
            } else if modified && (last_was_raw && cur_raw != entry.raw || current != original_text)
            {
                let before = original_text.to_owned();
                let old_len = entry.raw.len();
                let content = if last_was_raw {
                    Content::RawWithDiff {
                        before_bytes: entry.raw,
                        raw: cur_raw,
                        before,
                        after: current,
                        is_script,
                    }
                } else {
                    Content::PrecomputedText {
                        before_bytes: entry.raw,
                        before,
                        after: current,
                        is_script,
                    }
                };
                changes.push(path, old_len, content)?;
            }
        }
        changes.prepare(src, revision, total, pre_failed, stop)
    }
}

#[cfg(test)]
impl Rule {
    pub fn prepare<'a>(
        &self,
        src: &Arc<RwLock<Source>>,
        revision: u64,
        paths: impl ExactSizeIterator<Item = &'a str>,
        stop: &Cancellation,
    ) -> Result<Plan, String> {
        let pipeline = Pipeline {
            steps: vec![self.clone()],
            extensions: self.extensions.clone(),
            ext_mode: self.ext_mode,
        };
        pipeline.prepare(src, revision, paths, stop, None)
    }
}

fn build_classic_tag_prefilter(
    pack: &crate::core::archive::classic::ClassicPack,
    compiled: &[rule::CompiledRule],
) -> Option<HashSet<i32>> {
    // Only prefilter when EVERY step requires an existing tag (`Set`, `Math`, `Delete`).
    let mut tags: Vec<&str> = Vec::new();
    for step in compiled {
        match step {
            rule::CompiledRule::Set(r) => {
                tags.push(&r.tag);
                tags.push(&r.close);
            }
            rule::CompiledRule::Math(r) => {
                tags.push(&r.tag);
                tags.push(&r.close);
            }
            rule::CompiledRule::Delete(r) => {
                for (t, c) in &r.tags {
                    tags.push(t);
                    tags.push(c);
                }
            }
            _ => return None,
        }
    }
    let mut wanted = HashSet::new();
    for idx in 0..pack.strtable.len() {
        let Some(s) = pack.strtable.get_str(idx as i32) else {
            continue;
        };
        if tags.iter().any(|t| s.eq_ignore_ascii_case(t)) {
            wanted.insert(idx as i32);
        }
    }
    Some(wanted)
}

fn render_text_for_diff(
    source: &Source,
    path: &str,
    raw: &[u8],
    mode: DecompileMode,
) -> Option<String> {
    match source.render_bytes(path, raw, mode, false) {
        Rendered::Script { text, .. } | Rendered::Text { text, .. } => Some(text),
        _ => None,
    }
}

fn compile_intermediate_bytes(
    source: &mut Source,
    path: &str,
    is_script: bool,
    base_raw: &[u8],
    base_text: &str,
    next_text: &str,
) -> Result<Vec<u8>, String> {
    match source {
        Source::Classic(pack) if is_script => pack.strtable.without_changes(|table| {
            let cp = table.checkpoint();
            let bytes = compile_edit(table, base_raw, base_text, next_text).map_err(|errs| {
                errs.first().map_or_else(
                    || "脚本编译失败".into(),
                    |(l, t)| format!("L{l} 无效语法：{t}"),
                )
            })?;
            if table.additions_since(cp).is_some() {
                return Err(
                    "前置文本步骤新增了字符串，无法直接串联任务结构化步骤；请将任务步骤置于前面"
                        .into(),
                );
            }
            Ok(bytes)
        }),
        Source::Nkpi(archive) if is_script => {
            compile_tokens(next_text, |id| archive.is_valid_string_id(id))
                .map_err(|(l, m)| format!("L{} #NKPI_Tokens：{m}", l + 1))
        }
        Source::Protected(archive) if is_script => {
            compile_tokens(next_text, |id| archive.is_valid_string_id(id))
                .map_err(|(l, m)| format!("L{} #NKPI_Tokens：{m}", l + 1))
        }
        _ => encode_editor_text(source, path, next_text, base_raw),
    }
}

fn apply_quest_batch_step(
    source: &Source,
    path: &str,
    raw: &[u8],
    rule: rule::QuestBatchRule,
) -> Result<Option<Vec<u8>>, String> {
    let doc = Document::load_from_bytes(source, path, raw.to_vec(), View::Quest, ShopFormat::Auto)?;
    if !doc.editable {
        return Ok(None);
    }
    let Detail::Quest(q) = &doc.detail else {
        return Ok(None);
    };
    let edit = match rule {
        rule::QuestBatchRule::DropRate(rate) => {
            if !q.can_edit_all_drops() || q.drops.iter().all(|d| d.rate == rate) {
                return Ok(None);
            }
            QuestEdit::SetAllDropRates(rate)
        }
        rule::QuestBatchRule::GoalCount(count) => {
            if !q.condition.editable {
                return Ok(None);
            }
            let next_data = match &q.condition.data {
                QuestConditionData::Seeking(goals) => {
                    if !goals.iter().any(|g| g.item_id > 0 && g.count != count) {
                        return Ok(None);
                    }
                    QuestConditionData::Seeking(
                        goals
                            .iter()
                            .map(|g| crate::core::game_data::SeekingGoal {
                                item_id: g.item_id,
                                count: if g.item_id > 0 { count } else { g.count },
                            })
                            .collect(),
                    )
                }
                QuestConditionData::HuntMonster(goals) => {
                    if !goals.iter().any(|g| g.count != count) {
                        return Ok(None);
                    }
                    QuestConditionData::HuntMonster(
                        goals
                            .iter()
                            .map(|g| crate::core::game_data::HuntMonsterGoal { count, ..*g })
                            .collect(),
                    )
                }
                QuestConditionData::HuntEnemy(goals) => {
                    if !goals.iter().any(|g| g.count != count) {
                        return Ok(None);
                    }
                    QuestConditionData::HuntEnemy(
                        goals
                            .iter()
                            .map(|g| crate::core::game_data::HuntEnemyGoal { count, ..*g })
                            .collect(),
                    )
                }
                _ => return Ok(None),
            };
            QuestEdit::SetCondition {
                kind: q.condition.kind,
                sub_type: q.condition.sub_type,
                data: next_data,
            }
        }
        rule::QuestBatchRule::ClearPrerequisites => {
            if q.prerequisites.is_empty() || !q.can_clear_prerequisites() {
                return Ok(None);
            }
            QuestEdit::SetPrerequisites(Vec::new())
        }
        rule::QuestBatchRule::ConvertToMeetNpc { npc_override } => {
            if !q.condition.editable || q.condition.kind == QuestConditionKind::MeetNpc {
                return Ok(None);
            }
            let Some(npc_id) = npc_override
                .or_else(|| q.npc.filter(|&id| id >= 0))
                .or_else(|| q.complete_npc.filter(|&id| id >= 0))
            else {
                return Ok(None);
            };
            QuestEdit::SetCondition {
                kind: QuestConditionKind::MeetNpc,
                sub_type: Some(-1),
                data: QuestConditionData::MeetNpc {
                    npc_id,
                    extra: None,
                },
            }
        }
        rule::QuestBatchRule::AddFixedReward {
            item_id,
            count,
            policy,
        } => {
            if !q.rewards.editable || !q.rewards.kind.uses_item_stream() {
                return Ok(None);
            }
            let mut fixed = q.rewards.fixed.clone();
            let existing = fixed
                .iter()
                .position(|r| matches!(r, RewardItem::Item { id, .. } if *id == item_id));
            match (existing, policy) {
                (Some(_), AddPolicy::SkipExisting) => return Ok(None),
                (Some(idx), AddPolicy::ReplaceExisting) => {
                    if let RewardItem::Item { count: cur, .. } = &mut fixed[idx] {
                        if *cur == count {
                            return Ok(None);
                        }
                        *cur = count;
                    }
                }
                _ => fixed.push(RewardItem::Item { id: item_id, count }),
            }
            QuestEdit::SetRewards {
                kind: q.rewards.kind,
                fixed,
                special_values: q.rewards.special_values.clone(),
                selection: q.rewards.selection.clone(),
            }
        }
    };
    let encoded = doc.encode_quest(source, &edit)?;
    if encoded == raw {
        Ok(None)
    } else {
        Ok(Some(encoded))
    }
}
