// SPDX-License-Identifier: GPL-3.0-only
//! Headless `WorkspaceSession`: owns the opened archive, virtual tree, tag catalog,
//! multi-file open tabs, edit history with lossless rollback, active entry rendering/editing,
//! navigation history, and operation log.

mod ai;
mod annotations;
#[cfg(feature = "gui")]
pub(crate) mod batch;
mod editing;
mod navigation;
mod nkpi_tree;
mod tree_ops;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, TryLockError};
use std::time::{Duration, Instant};

use crate::core::archive::{
    DecompileMode, Rendered, SearchKind, SearchRequest, Source, TreeIndex, TreeRow,
};
use crate::core::catalog::{AnnotationProfile, ArchiveTagIndex, ResolvedTag, TagStore};
use crate::core::media::{AniData, FramePixels, ImgDocument, RenderedAnimation, encode_rgba_png};
use crate::core::text::{EncodingChoice, TextEncoding};

use super::history::EditHistory;
use super::jobs::{AppEvent, CompletedSearch, OpenProfile, OpenedArchive};
use super::media::{MediaPreview, MediaPreviewService};

pub use ai::{
    AiEditSuccess, BatchFileEdit, BookmarkOp, DryRunFileResult, FileOpKind, RenderedEntry,
    TextPatch,
};
pub use annotations::{HoverInfo, HoverTone, StudioBookmarkRow};
#[cfg(feature = "gui")]
pub(crate) use editing::PreparedText;
pub use editing::{CheckOutcome, EditOutcome, LoadedDocument};
pub use tree_ops::{
    CopyDirPreview, DeletePreview, RenamePreview, RenameSourceCache, TreeOpOutcome,
    default_new_file_bytes, validate_archive_entry_path,
};

/// Maximum decoded text size loaded directly into the interactive editor (16 MiB).
pub const MAX_EDITOR_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_OPEN_TABS: usize = 16;

pub const ENCODING_OPTIONS: [(usize, &str); 6] = [
    (0, "自动"),
    (1, "TW · Big5"),
    (2, "CN · GBK"),
    (3, "KR · CP949"),
    (4, "JP · Shift-JIS"),
    (5, "UTF-8"),
];

pub const SEARCH_KIND_OPTIONS: [(usize, &str); 6] = [
    (0, "文本"),
    (1, "数值"),
    (2, "名称"),
    (3, "路径"),
    (4, "脚本内容"),
    (5, "排除"),
];

pub fn encoding_choice_from_idx(idx: usize) -> EncodingChoice {
    if idx == 0 {
        EncodingChoice::Auto
    } else {
        EncodingChoice::Fixed(TextEncoding::from_index(idx - 1))
    }
}

fn format_archive_display_name(path: Option<&Path>, kind_label: &str) -> String {
    let Some(p) = path else {
        return kind_label.to_owned();
    };
    let file = p
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Script.pvf");
    if let Some(parent) = p
        .parent()
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
    {
        format!("{parent} / {file}")
    } else {
        file.to_owned()
    }
}

/// The host sets publication authority at startup, never from a tool argument.
pub(crate) enum WorkspaceHost {
    Gui,
    Cli,
    Standalone {
        output_dir: Option<PathBuf>,
        journal: Vec<ReplayTransaction>,
    },
}

/// Keep normalized input, not a lossy re-decompilation of committed bytes. Only
/// standalone MCP needs this extra data. A step ID disambiguates redo branches.
pub(crate) struct ReplayTransaction {
    pub start: usize,
    pub first_step_id: usize,
    pub id: u64,
    pub raw_links: bool,
    pub items: Vec<BatchFileEdit>,
}

/// Pure application-layer session state (zero GUI dependency).
pub struct WorkspaceSession {
    pub(crate) host: WorkspaceHost,
    pub source: Option<Arc<RwLock<Source>>>,
    #[cfg(feature = "gui")]
    pub(crate) source_revision: u64,
    pub tree: Option<TreeIndex>,
    pub open_profile: Option<OpenProfile>,
    pub source_info_cache: Vec<(String, String)>,
    pub source_summary: String,
    pub source_kind_label: String,
    cached_source_path: Option<PathBuf>,
    cached_display_name: String,
    pub source_can_edit: bool,
    pub source_can_edit_tree: bool,
    pub source_is_classic: bool,
    pub source_is_nkpi: bool,
    pub detected_encoding_label: String,

    pub tag_store: TagStore,
    pub annotations: AnnotationProfile,
    pub tag_index: ArchiveTagIndex,
    pub selected_tags: Vec<ResolvedTag>,

    pub expanded: HashSet<String>,
    pub rows: Vec<TreeRow>,
    /// Lazy per-file `[name]` annotation cache for the left explorer tree (populated on demand per visible viewport).
    pub file_name_cache: HashMap<String, Option<String>>,
    #[cfg(feature = "gui")]
    string_tables: navigation::StringTables,

    pub open_tabs: Vec<String>,
    pub selected_path: Option<String>,
    pub selected_raw: Vec<u8>,
    pub selected_info: Vec<(String, String)>,
    pub rendered: Option<Rendered>,
    pub nav_back: Vec<(String, usize)>,
    pub nav_fwd: Vec<(String, usize)>,
    pub compile_errors: Vec<(usize, String)>,
    pub is_script_editable: bool,
    pub is_text_editable: bool,
    pub is_text_lossy: bool,
    pub text_note: Option<String>,

    /// Parsed `.img` document when the currently selected entry is a Neople IMG image.
    pub selected_img: Option<ImgDocument>,
    pub selected_audio: Option<crate::core::media::audio::AudioFormat>,
    /// Changes even when two archives contain the same path and byte length.
    pub media_revision: u64,
    /// Parsed `.ani` animation when the currently selected entry is a text or binary `.ani`.
    pub selected_ani: Option<AniData>,
    /// Aligned, on-demand frames for the selected `.ani` with `ImagePacks2` mounted.
    pub selected_ani_rendered: Option<RenderedAnimation<FramePixels>>,
    /// Visual media preview service (`ImagePacks2` loader & bounded hover preview cache).
    pub media: MediaPreviewService,
    /// Optional persisted fallback `ImagePacks2` directory configured by the user.
    pub configured_image_packs: Option<PathBuf>,

    pub history: EditHistory,
    /// `(old_path, new_path)` pairs migrated by the most recent `checkout_history` call,
    /// consumed by the UI shell to keep split document groups in sync.
    pub(crate) last_checkout_renames: Vec<(String, String)>,

    pub decompile_mode: DecompileMode,
    pub auto_links: bool,
    pub encoding_idx: usize,
    pub encoding_revision: u64,

    pub search_kind_idx: usize,
    pub search_text: String,
    pub search_layers: Vec<(usize, String)>,
    pub search_result: Option<Arc<CompletedSearch>>,

    pub logs: RecentActivity,
}

/// Bounded, local-only display history for the inspector.
#[derive(Default)]
pub struct RecentActivity(std::collections::VecDeque<String>);

impl RecentActivity {
    pub fn push(&mut self, entry: String) {
        const LIMIT: usize = 64;
        if self.0.len() == LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(entry);
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &String> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl Default for WorkspaceSession {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceSession {
    pub fn new() -> Self {
        let mut tag_store = TagStore::load();
        let annotations = AnnotationProfile::load_default(&tag_store.export_user_rules());
        tag_store.sync_user_rules(&annotations.tag_bookmarks);
        Self::with_store_and_annotations(tag_store, annotations)
    }

    /// Creates an isolated in-memory session that does not read or overwrite `%APPDATA%`
    /// annotation files (used by deterministic tests and offscreen snapshots).
    pub fn new_ephemeral() -> Self {
        let mut tag_store = TagStore::load();
        let annotations = AnnotationProfile::default();
        tag_store.sync_user_rules(&[]);
        Self::with_store_and_annotations(tag_store, annotations)
    }

    fn with_store_and_annotations(tag_store: TagStore, annotations: AnnotationProfile) -> Self {
        Self {
            host: WorkspaceHost::Gui,
            source: None,
            #[cfg(feature = "gui")]
            source_revision: 0,
            tree: None,
            open_profile: None,
            source_info_cache: Vec::new(),
            source_summary: String::new(),
            source_kind_label: String::new(),
            cached_source_path: None,
            cached_display_name: String::new(),
            source_can_edit: false,
            source_can_edit_tree: false,
            source_is_classic: false,
            source_is_nkpi: false,
            detected_encoding_label: String::new(),
            tag_store,
            annotations,
            tag_index: ArchiveTagIndex::default(),
            selected_tags: Vec::new(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            file_name_cache: HashMap::new(),
            #[cfg(feature = "gui")]
            string_tables: navigation::StringTables::default(),
            open_tabs: Vec::new(),
            selected_path: None,
            selected_raw: Vec::new(),
            selected_info: Vec::new(),
            rendered: None,
            nav_back: Vec::new(),
            nav_fwd: Vec::new(),
            compile_errors: Vec::new(),
            is_script_editable: false,
            is_text_editable: false,
            is_text_lossy: false,
            text_note: None,
            selected_img: None,
            selected_audio: None,
            media_revision: 0,
            selected_ani: None,
            selected_ani_rendered: None,
            media: MediaPreviewService::default(),
            configured_image_packs: None,
            history: EditHistory::default(),
            last_checkout_renames: Vec::new(),
            decompile_mode: DecompileMode::Structured,
            auto_links: false,
            encoding_idx: 0,
            encoding_revision: 0,
            search_kind_idx: 0,
            search_text: String::new(),
            search_layers: Vec::new(),
            search_result: None,
            logs: RecentActivity::default(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.source.is_some()
    }

    pub fn is_editable_file(&self) -> bool {
        self.is_script_editable || self.is_text_editable
    }

    pub fn source_clone(&self) -> Option<Arc<RwLock<Source>>> {
        self.source.as_ref().cloned()
    }

    pub(super) fn with_source<R>(&self, f: impl FnOnce(&Source) -> R) -> Option<R> {
        let src = self.source.as_ref()?;
        let guard = src.read().unwrap_or_else(|e| e.into_inner());
        Some(f(&guard))
    }

    pub(super) fn try_with_source<R>(&self, f: impl FnOnce(&Source) -> R) -> Result<Option<R>, ()> {
        let Some(src) = self.source.as_ref() else {
            return Ok(None);
        };
        let guard = match src.try_read() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(()),
        };
        Ok(Some(f(&guard)))
    }

    pub fn source_path(&self) -> Option<PathBuf> {
        self.cached_source_path.clone()
    }

    /// Short display title for the currently opened archive (e.g. `ARAD S2 / Script.pvf`).
    pub fn archive_display_name(&self) -> String {
        self.cached_display_name.clone()
    }

    pub fn encoding_choice(&self) -> EncodingChoice {
        encoding_choice_from_idx(self.encoding_idx)
    }

    /// Synchronously installs an already-opened `Source` (used by tests and CLI helpers).
    pub fn load_source_sync(&mut self, src: Source) {
        let _ = self.install_opened(OpenedArchive::index(
            src,
            Instant::now(),
            Duration::ZERO,
            None,
        ));
    }

    #[cfg(feature = "gui")]
    pub(crate) fn replay_recovery(
        source: Source,
        mut history: EditHistory,
    ) -> Result<(Source, EditHistory), String> {
        let target = history.prepare_recovery(&source)?;
        let mut staging = Self::new_ephemeral();
        staging.install_recovery_source(source);
        staging.history = history;
        if target > 0 {
            staging.checkout_history(target)?;
        }
        let source = staging.take_recovery_source()?;
        Ok((source, staging.history))
    }

    #[cfg(feature = "gui")]
    pub(crate) fn install_recovery_source(&mut self, source: Source) {
        self.set_source(source);
    }

    #[cfg(feature = "gui")]
    pub(crate) fn take_recovery_source(&mut self) -> Result<Source, String> {
        Arc::into_inner(self.source.take().ok_or("恢复封包不可用")?)
            .ok_or("恢复封包仍被占用")?
            .into_inner()
            .map_err(|_| "恢复封包不可用".into())
    }

    /// Builds a fresh command-line session without editor rows or media auto-mounting.
    /// Query commands only build the tag index when they return catalog data.
    pub fn for_cli(src: Source, index_tags: bool) -> Self {
        let mut session = Self::new();
        session.host = WorkspaceHost::Cli;
        session.tag_index = if index_tags {
            ArchiveTagIndex::build(&src)
        } else {
            ArchiveTagIndex {
                version_key: src.version_key(),
                ..Default::default()
            }
        };
        session.set_source(src);
        session
    }

    /// Publish a verified copy without advancing the history or changing the open source.
    pub fn save_verified_copy(&self, output: &Path) -> Result<String, String> {
        self.history.ensure_complete_transactions()?;
        let source = self.source.as_ref().ok_or("当前未打开封包")?;
        let mut guard = source.write().map_err(|_| "无法锁定封包")?;
        let deleted = self.deleted_paths(&guard);
        guard.save_verified_new(output, &deleted)
    }

    pub(crate) fn deleted_paths(&self, source: &Source) -> Vec<String> {
        let mut deleted = HashSet::new();
        for step in &self.history.steps[..self.history.cursor] {
            match step.kind {
                super::history::HistoryKind::FileDelete => {
                    deleted.insert(step.path.clone());
                }
                super::history::HistoryKind::FileCreate => {
                    deleted.remove(&step.path);
                }
                _ => {}
            }
        }
        // Removing a duplicate directory row can expose an older row at the
        // same key. Only verify absence when the effective path disappeared.
        deleted
            .into_iter()
            .filter(|path| source.entry_size(path).is_none())
            .collect()
    }

    /// Clears all per-selection cached state (called on archive switch, close, and last-tab close).
    pub(super) fn clear_active_selection(&mut self) {
        #[cfg(feature = "gui")]
        self.string_tables.clear_selection();
        self.selected_path = None;
        self.selected_raw.clear();
        self.selected_info.clear();
        self.selected_tags.clear();
        self.selected_img = None;
        self.selected_audio = None;
        self.media_revision = self.media_revision.wrapping_add(1);
        self.selected_ani = None;
        self.selected_ani_rendered = None;
        self.rendered = None;
        self.compile_errors.clear();
        self.is_script_editable = false;
        self.is_text_editable = false;
        self.is_text_lossy = false;
        self.text_note = None;
    }

    /// Installs a background-opened archive and returns a concise toast summary.
    pub fn install_opened(&mut self, res: OpenedArchive) -> String {
        let install = Instant::now();
        let mut profile = res.profile;
        profile.handoff = install
            .duration_since(profile.started)
            .saturating_sub(profile.queue + profile.read + profile.index_wall);
        #[cfg(feature = "gui")]
        self.string_tables.clear();
        let toast = format!(
            "已打开 {}（{} 文件）",
            res.source.kind_label(),
            res.source.file_count()
        );
        let eff_enc = res.source.effective_encoding();
        let summary = res.source.summary();

        if let Source::Classic(ref p) = res.source {
            for w in &p.warnings {
                self.logs.push(format!("[提示] {w}"));
            }
        }
        self.logs.push(format!(
            "[打开] {summary} · {} ms · 编码 {}",
            res.elapsed_ms,
            eff_enc.short_name()
        ));

        let archive_path = res.source.source_path().cloned();
        self.set_source(res.source);
        self.tree = Some(res.tree);
        self.tag_index = res.tag_index;
        self.expanded.clear();
        self.file_name_cache.clear();
        self.rebuild_tree_rows();
        self.open_tabs.clear();
        self.clear_active_selection();
        self.nav_back.clear();
        self.nav_fwd.clear();
        self.history.clear();
        self.search_result = None;
        let mount = Instant::now();
        if let Some(msg) = self.media.auto_mount(
            archive_path.as_deref(),
            self.configured_image_packs.as_deref(),
        ) {
            self.logs.push(format!("[贴图库] {msg}"));
        }
        profile.mount = mount.elapsed();
        profile.install = install.elapsed();
        self.open_profile = Some(profile);
        toast
    }

    fn set_source(&mut self, source: Source) {
        self.source_info_cache = source.source_info();
        self.source_summary = source.summary();
        self.source_kind_label = source.kind_label().to_owned();
        self.cached_source_path = source.source_path().cloned();
        self.cached_display_name = format_archive_display_name(
            self.cached_source_path.as_deref(),
            &self.source_kind_label,
        );
        self.source_can_edit = source.can_edit();
        self.source_can_edit_tree = source.can_edit_tree();
        self.source_is_classic = matches!(source, Source::Classic(_));
        let was_nkpi = self.source_is_nkpi;
        self.source_is_nkpi = matches!(source, Source::Nkpi(_) | Source::Protected(_));
        // Structured NKPI output is a preview, not a reversible script.
        if self.source_is_nkpi
            && self.source_can_edit
            && self.decompile_mode != DecompileMode::NkpiTokens
        {
            self.decompile_mode = DecompileMode::Compatible;
        } else if !self.source_is_nkpi
            && (was_nkpi || self.decompile_mode == DecompileMode::NkpiTokens)
        {
            self.decompile_mode = DecompileMode::Structured;
        }
        let encoding = source.effective_encoding().short_name();
        self.detected_encoding_label = if !source.is_encoding_auto() {
            encoding.to_owned()
        } else if let Some(secondary) = source.secondary_encoding() {
            format!("自动 {encoding}+{}", secondary.short_name())
        } else {
            format!("自动 {encoding}")
        };
        self.source = Some(Arc::new(RwLock::new(source)));
        #[cfg(feature = "gui")]
        {
            self.source_revision = self.source_revision.wrapping_add(1);
        }
    }

    #[cfg(test)]
    pub(crate) fn install_source_for_test(&mut self, source: Source) {
        let tree = source.tree_index();
        self.set_source(source);
        self.tree = Some(tree);
    }

    pub fn close(&mut self) {
        #[cfg(feature = "gui")]
        self.string_tables.clear();
        self.source = None;
        self.tree = None;
        self.open_profile = None;
        self.tag_index = ArchiveTagIndex::default();
        self.source_info_cache.clear();
        self.source_summary.clear();
        self.source_kind_label.clear();
        self.cached_source_path = None;
        self.cached_display_name.clear();
        self.detected_encoding_label.clear();
        self.source_can_edit = false;
        self.source_can_edit_tree = false;
        self.source_is_classic = false;
        if self.source_is_nkpi {
            self.decompile_mode = DecompileMode::Structured;
        }
        self.source_is_nkpi = false;
        self.expanded.clear();
        self.rows.clear();
        self.file_name_cache.clear();
        self.open_tabs.clear();
        self.clear_active_selection();
        self.media.clear_cache();
        self.nav_back.clear();
        self.nav_fwd.clear();
        self.history.clear();
        self.search_result = None;
    }

    /// Consumes a completed `AppEvent`, updates session state + logs, and returns an optional toast.
    pub fn apply_event(&mut self, event: AppEvent) -> Option<String> {
        match event {
            AppEvent::ArchiveOpened(Ok(opened)) => Some(self.install_opened(*opened)),
            AppEvent::ArchiveOpened(Err(err)) => {
                self.logs.push(format!("[错误] {err}"));
                Some(err)
            }
            AppEvent::SearchFinished(res) => {
                if !self
                    .source
                    .as_ref()
                    .is_some_and(|source| std::ptr::eq(Arc::as_ptr(source), res.source.as_ptr()))
                    || res
                        .encoding_revision
                        .is_some_and(|rev| rev != self.encoding_revision)
                {
                    return None;
                }
                self.logs.push(format!(
                    "[搜索] {} 条（{} ms）",
                    res.outcome.hits.len(),
                    res.outcome.elapsed_ms
                ));
                self.search_result = Some(Arc::new(res));
                None
            }
            AppEvent::SaveFinished(Ok(saved)) => {
                let mut message = format!("已保存 {}", saved.path.display());
                if saved.preserved_payload_issues > 0 {
                    message.push_str(&format!(
                        "。副本保留了源包已有的 {} 处异常，可通过完整性校验查看。",
                        saved.preserved_payload_issues
                    ));
                }
                self.logs.push(format!("[保存] {message}"));
                Some(message)
            }
            AppEvent::SaveFinished(Err(err)) => {
                self.logs.push(format!("[错误] 保存失败: {err}"));
                Some(format!("保存失败: {err}"))
            }
            AppEvent::VerifyFinished(rep) => {
                self.logs.push(format!("[校验] {}", rep.summary));
                Some(rep.summary)
            }
            AppEvent::DiagnosticsExported(result) => Some(match result {
                Ok(status) if status.has_gaps => {
                    "诊断日志已导出，部分记录可能缺失。详情见报告首行。".to_owned()
                }
                Ok(_) => "诊断日志已导出".to_owned(),
                Err(error) => format!("导出诊断日志失败：{error}"),
            }),
            AppEvent::BackgroundFailed { operation, message } => {
                let label = match operation {
                    "archive.open" => "打开封包",
                    "archive.save" => "保存封包",
                    "archive.search" => "搜索",
                    "archive.verify" => "完整性校验",
                    "diagnostics.export" => "导出诊断日志",
                    _ => "后台任务",
                };
                let msg = format!("{label}失败：{message}");
                self.logs.push(format!("[错误] {msg}"));
                Some(msg)
            }
        }
    }

    pub fn set_fixed_encoding(&mut self, new_enc: TextEncoding) -> Option<LoadedDocument> {
        if let Some(src_arc) = self.source.as_ref() {
            let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
            guard.set_encoding(new_enc);
            self.source_info_cache = guard.source_info();
            self.detected_encoding_label = new_enc.short_name().to_owned();
        }
        self.encoding_revision = self.encoding_revision.wrapping_add(1);
        self.search_result = None;
        self.file_name_cache.clear();
        self.logs
            .push(format!("[编码] 切换为 {}", new_enc.short_name()));
        self.refresh_selected_file()
    }

    pub fn build_search_request(&self) -> Option<SearchRequest> {
        Self::search_request(self.search_kind_idx, &self.search_text)
    }

    #[cfg(feature = "gui")]
    fn active_clauses(&self) -> impl Iterator<Item = (usize, &str)> {
        std::iter::once((self.search_kind_idx, &self.search_text))
            .chain(self.search_layers.iter().map(|(kind, text)| (*kind, text)))
            .map(|(kind, text)| (kind, text.trim()))
            .filter(|(_, text)| !text.is_empty())
    }

    /// Compare submitted conditions without allocating on every paint. An
    /// exclusion-only query uses a synthetic empty path as its initial set.
    #[cfg(feature = "gui")]
    pub(crate) fn explorer_result_current(&self) -> bool {
        let Some(result) = &self.search_result else {
            return false;
        };
        result.explorer_revision == Some(self.history.revision())
            && result
                .encoding_revision
                .is_none_or(|rev| rev == self.encoding_revision)
            && self
                .source
                .as_ref()
                .is_some_and(|src| std::ptr::eq(Arc::as_ptr(src), result.source.as_ptr()))
            && self
                .active_clauses()
                .filter(|(kind, _)| *kind != 5)
                .map(|(kind, text)| (Self::search_kind(kind), text))
                .eq(result
                    .queries
                    .iter()
                    .filter(|q| !q.keyword.is_empty())
                    .map(|q| (q.kind, q.keyword.as_str())))
            && self
                .active_clauses()
                .filter(|(kind, _)| *kind == 5)
                .map(|(_, text)| text)
                .eq(result.exclude.iter().map(String::as_str))
    }

    #[cfg(feature = "gui")]
    pub(crate) fn explorer_search(&self) -> Option<(Vec<SearchRequest>, Vec<String>)> {
        let mut queries = Vec::new();
        let mut exclude = Vec::new();
        for (kind, text) in self.active_clauses() {
            if kind == 5 {
                exclude.push(text.to_owned());
            } else if let Some(req) = Self::search_request(kind, text) {
                queries.push(req);
            }
        }
        if queries.is_empty() {
            if exclude.is_empty() {
                return None;
            }
            queries.push(SearchRequest {
                kind: SearchKind::Path,
                keyword: String::new(),
                start_match: false,
                use_like: false,
                max: 200,
            });
        }
        Some((queries, exclude))
    }

    fn search_kind(idx: usize) -> SearchKind {
        match idx {
            0 => SearchKind::String,
            1 => SearchKind::Number,
            2 => SearchKind::Name,
            4 => SearchKind::Script,
            _ => SearchKind::Path,
        }
    }

    fn search_request(idx: usize, text: &str) -> Option<SearchRequest> {
        let kw = text.trim().to_owned();
        if kw.is_empty() {
            return None;
        }
        let kind = Self::search_kind(idx);
        Some(SearchRequest {
            kind,
            keyword: kw,
            start_match: false,
            use_like: false,
            max: 200,
        })
    }

    /// Keep selection, dirty text, history and mount preferences intact on refresh.
    pub(crate) fn install_pack_update(&mut self, next: crate::core::media::ImagePackLibrary) {
        self.media.install_update(next);
        // Only the GUI needs a viewer layout. Its new watcher prepares it off
        // the UI thread; standalone media requests resolve their own preview.
        self.selected_ani_rendered = None;
    }

    /// Manually mounts an `ImagePacks2` directory and refreshes the active `.ani` preview if any.
    pub fn mount_image_packs(&mut self, dir: &Path) -> Result<(PathBuf, String), String> {
        let (resolved, msg) = self.media.mount_manual(dir)?;
        self.configured_image_packs = Some(resolved.clone());
        self.logs
            .push(format!("[贴图库] {msg}：{}", resolved.display()));
        if let Some(ref ani) = self.selected_ani {
            self.selected_ani_rendered = self.media.render_ani_for_viewer(ani);
        }
        Ok((resolved, msg))
    }

    pub(crate) fn animation_input(source: &Source, path: &str) -> (Vec<u8>, Option<String>) {
        let raw = source.read_file(path);
        // NKPI / Protected can store UTF-16 text or a headerless token stream.
        let text = if matches!(source, Source::Nkpi(_) | Source::Protected(_))
            || source.is_script_bytes(&raw)
        {
            match source.render_bytes(path, &raw, DecompileMode::Structured, false) {
                Rendered::Script { text, .. } | Rendered::Text { text, .. } => Some(text),
                _ => None,
            }
        } else {
            None
        };
        (raw, text)
    }

    /// Resolves a mouse-hover preview for an `.img` or `.ani` reference found inside a PVF script.
    pub fn resolve_media_hover(
        &mut self,
        raw_path: &str,
        frame_index: Option<usize>,
    ) -> Arc<MediaPreview> {
        let lower = raw_path.trim().to_ascii_lowercase();
        if lower.ends_with(".ani") {
            let resolved_pvf = self.resolve_ref_path(raw_path);
            let (raw_bytes, text_opt) =
                if let (Some(pvf_path), Some(src_arc)) = (&resolved_pvf, self.source.as_ref()) {
                    let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
                    let (raw, text) = Self::animation_input(&guard, pvf_path);
                    (Some(raw), text)
                } else {
                    (None, None)
                };
            self.media.preview_ani(
                raw_path,
                resolved_pvf,
                raw_bytes.as_deref(),
                text_opt.as_deref(),
            )
        } else {
            self.media.preview_img(raw_path, frame_index)
        }
    }

    /// Exports an 8-bit RGBA frame buffer as a `.png` file on disk.
    pub fn export_rgba_as_png(
        &mut self,
        dest: &Path,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<String, String> {
        let png = encode_rgba_png(width, height, rgba)?;
        std::fs::write(dest, png).map_err(|e| format!("写入 PNG 失败: {e}"))?;
        self.logs.push(format!("[导出PNG] {}", dest.display()));
        Ok(format!("已导出 PNG（{width}×{height}）"))
    }
}
