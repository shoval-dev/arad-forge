// SPDX-License-Identifier: GPL-3.0-only
//! Tree traversal, open tabs, navigation history, reference resolution, and single-read file refresh.

#[cfg(feature = "gui")]
use std::sync::Arc;
#[cfg(feature = "gui")]
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[cfg(feature = "gui")]
use crate::core::archive::render_plain_text_while;
use crate::core::archive::{
    DecompileMode, Rendered, RowKind, Source, TreeRow, npk::normalize_img_path,
};
#[cfg(feature = "gui")]
use crate::core::catalog::dict::is_classic_script_magic;
use crate::core::media::{ani::parse_nkpi_ani, parse_ani};
use crate::core::script::{
    lst::resolve_lst_reference,
    paths::{ArchiveLink, resolve_ref_with_fallback},
};
#[cfg(feature = "gui")]
use crate::core::text::mixed::TextCodec;

use super::super::media::MediaPreviewService;
#[cfg(feature = "gui")]
use super::PreparedText;
use super::{LoadedDocument, MAX_EDITOR_BYTES, MAX_OPEN_TABS, WorkspaceSession};

#[cfg(feature = "gui")]
const MAX_STRING_TABLES: usize = 2;
#[cfg(feature = "gui")]
const MIN_BACKGROUND_BYTES: usize = 256 * 1024;

#[cfg(feature = "gui")]
struct StringTableKey {
    path: String,
    raw: Arc<[u8]>,
    codec: TextCodec,
}

#[cfg(feature = "gui")]
impl StringTableKey {
    fn matches(&self, path: &str, raw: &[u8], codec: TextCodec) -> bool {
        self.path == path && self.codec == codec && self.raw.as_ref() == raw
    }
}

#[cfg(feature = "gui")]
#[derive(Default)]
pub(super) struct StringTables {
    cache: Vec<(StringTableKey, StringTablePreview)>,
    pending: Option<PendingTable>,
    background: bool,
    waiting_codec: Option<TextCodec>,
}

#[cfg(feature = "gui")]
struct PendingTable {
    key: StringTableKey,
    result: Receiver<StringTableResult>,
    // Dropping interest cancels work, but keep its slot until the worker exits.
    interest: Option<Arc<()>>,
}

#[cfg_attr(feature = "gui", derive(Clone))]
struct StringTablePreview {
    rendered: Rendered,
    tags: Vec<String>,
}

#[cfg(feature = "gui")]
struct StringTableResult {
    preview: StringTablePreview,
    prepared: Option<PreparedText>,
}

#[cfg(feature = "gui")]
impl StringTables {
    pub(super) fn clear(&mut self) {
        self.cache.clear();
        self.clear_selection();
    }

    pub(super) fn clear_selection(&mut self) {
        self.waiting_codec = None;
        if let Some(pending) = &mut self.pending {
            pending.interest = None;
        }
    }

    fn cache(&mut self, key: StringTableKey, preview: StringTablePreview) {
        if self.cache.len() == MAX_STRING_TABLES {
            self.cache.remove(0);
        }
        self.cache.push((key, preview));
    }

    fn request(&mut self, path: &str, raw: &[u8], codec: TextCodec) {
        self.waiting_codec = Some(codec);
        if let Some(pending) = &mut self.pending {
            // The selected document itself is the latest-only queue. Don't copy
            // its bytes until the previous decode has actually released the slot.
            if !pending.key.matches(path, raw, codec) {
                pending.interest = None;
            }
            return;
        }
        let (sender, result) = mpsc::sync_channel(1);
        let interest = Arc::new(());
        let active = Arc::downgrade(&interest);
        let raw = Arc::<[u8]>::from(raw);
        let worker_raw = raw.clone();
        let worker_path = path.to_owned();
        rayon::spawn(move || {
            let work = || {
                prepare_table(&worker_path, &worker_raw, codec, || {
                    active.strong_count() != 0
                })
            };
            if let Ok(Some(table)) = std::panic::catch_unwind(work) {
                let _ = sender.send(table);
            }
        });
        self.pending = Some(PendingTable {
            key: StringTableKey {
                path: path.to_owned(),
                raw,
                codec,
            },
            result,
            interest: Some(interest),
        });
    }
}

#[cfg(feature = "gui")]
fn prepare_table(
    path: &str,
    raw: &[u8],
    codec: TextCodec,
    active: impl Fn() -> bool + Sync,
) -> Option<StringTableResult> {
    let rendered = render_plain_text_while(path, raw, codec, &active)?;
    active().then_some(())?;
    let mut tags = Vec::new();
    let mut prepared = None;
    if let Rendered::Text { text, .. } = &rendered {
        tags = crate::core::catalog::extract_tags_from_plain_text(text);
        if text.len() <= MAX_EDITOR_BYTES {
            prepared = Some(PreparedText::while_active(text, &active)?);
        }
    }
    active().then_some(StringTableResult {
        preview: StringTablePreview { rendered, tags },
        prepared,
    })
}

impl WorkspaceSession {
    pub fn rebuild_tree_rows(&mut self) {
        if let Some(tree) = &self.tree {
            self.rows = tree.visible_rows(&self.expanded);
        } else {
            self.rows.clear();
        }
    }

    pub fn toggle_dir(&mut self, dir: String) {
        if dir.is_empty() || !self.tree.as_ref().is_some_and(|tree| tree.has_dir(&dir)) {
            return;
        }
        if self.expanded.remove(&dir) {
            if let Some(row) = TreeRow::find_index(&self.rows, &dir, RowKind::Dir) {
                let depth = self.rows[row].depth;
                let start = row + 1;
                let descendants = self.rows[start..]
                    .iter()
                    .take_while(|child| child.depth > depth)
                    .count();
                self.rows.drain(start..start + descendants);
            }
        } else {
            self.insert_visible_children(&dir);
            self.expanded.insert(dir);
        }
    }

    /// Expands all ancestor directories of `path_lower` so it becomes visible in the file tree.
    pub fn expand_ancestors(&mut self, path_lower: &str) {
        if let Some((dir, _)) = path_lower.trim_start_matches('/').rsplit_once('/') {
            self.expand_tree_dir(dir);
        }
    }

    pub(crate) fn expand_tree_dir(&mut self, dir: &str) {
        let dir = dir.trim_start_matches('/');
        if dir.is_empty() || !self.tree.as_ref().is_some_and(|tree| tree.has_dir(dir)) {
            return;
        }
        let mut first_closed = None;
        let ancestors = dir.match_indices('/').map(|(offset, _)| &dir[..offset]);
        for ancestor in ancestors.chain(std::iter::once(dir)) {
            if !self.expanded.contains(ancestor) {
                self.expanded.insert(ancestor.to_owned());
                first_closed.get_or_insert(ancestor);
            }
        }
        if let Some(dir) = first_closed {
            self.insert_visible_children(dir);
        }
    }

    fn insert_visible_children(&mut self, dir: &str) {
        if let Some(tree) = &self.tree
            && let Some(row) = TreeRow::find_index(&self.rows, dir, RowKind::Dir)
        {
            let mut children = Vec::new();
            tree.collect_rows(dir, self.rows[row].depth + 1, &self.expanded, &mut children);
            self.rows.splice(row + 1..row + 1, children);
        }
    }

    #[cfg(feature = "gui")]
    pub(crate) fn reveal_tree_file(&mut self, path: &str) -> Option<usize> {
        if let Some(row) = TreeRow::find_index(&self.rows, path, RowKind::File) {
            return Some(row);
        }
        if !self.tree.as_ref()?.contains_file(path) {
            return None;
        }
        self.expand_ancestors(path);
        TreeRow::find_index(&self.rows, path, RowKind::File)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn reveal_tree_dir(&mut self, path: &str) -> Option<usize> {
        self.expand_tree_dir(path);
        TreeRow::find_index(&self.rows, path, RowKind::Dir)
    }

    pub fn collapse_all_dirs(&mut self) {
        self.expanded.clear();
        self.file_name_cache.clear();
        self.rebuild_tree_rows();
    }

    /// Returns whether `path_lower` exists as a file in the currently opened archive.
    pub fn is_existing_entry(&self, path_lower: &str) -> bool {
        self.with_source(|g| g.entry_size(path_lower).is_some())
            .unwrap_or(false)
    }

    pub fn select_file(&mut self, path_lower: &str) -> Option<LoadedDocument> {
        self.select_file_preserving(path_lower, |_| false)
    }

    pub(crate) fn select_file_preserving(
        &mut self,
        path_lower: &str,
        preserve: impl Fn(&str) -> bool,
    ) -> Option<LoadedDocument> {
        let owned = path_lower.to_owned();
        if !self.open_tabs.iter().any(|p| p == &owned) {
            while self.open_tabs.len() >= MAX_OPEN_TABS {
                let Some(oldest) = self.open_tabs.iter().position(|path| !preserve(path)) else {
                    break;
                };
                self.open_tabs.remove(oldest);
            }
            self.open_tabs.push(owned.clone());
        }
        self.selected_path = Some(owned);
        self.compile_errors.clear();
        self.refresh_selected_file()
    }

    /// Closes an open file tab and activates a neighboring tab (or clears selection if none remain).
    pub fn close_tab(&mut self, path_lower: &str) -> Option<LoadedDocument> {
        let pos = self.open_tabs.iter().position(|p| p == path_lower)?;
        self.remove_tabs(pos, |path| path == path_lower)
    }

    pub(crate) fn remove_tabs(
        &mut self,
        next_index: usize,
        mut remove: impl FnMut(&str) -> bool,
    ) -> Option<LoadedDocument> {
        self.open_tabs.retain(|path| !remove(path));
        if self
            .selected_path
            .as_ref()
            .is_some_and(|path| !self.open_tabs.contains(path))
        {
            if self.open_tabs.is_empty() {
                self.clear_active_selection();
                return None;
            }
            let next_index = next_index.min(self.open_tabs.len() - 1);
            self.selected_path = Some(self.open_tabs[next_index].clone());
            self.compile_errors.clear();
            return self.refresh_selected_file();
        }
        None
    }

    pub fn navigate_push(&mut self, cur_line: usize, target_path: &str) -> Option<LoadedDocument> {
        if let Some(cur) = self.selected_path.clone()
            && cur != target_path
        {
            self.record_navigation(cur, cur_line);
        }
        self.select_file(target_path)
    }

    pub(crate) fn record_navigation(&mut self, previous: String, line: usize) {
        self.nav_back.push((previous, line));
        if self.nav_back.len() > 100 {
            self.nav_back.remove(0);
        }
        self.nav_fwd.clear();
    }

    pub fn nav_go_back(&mut self, cur_line: usize) -> Option<(Option<LoadedDocument>, usize)> {
        let (target, line) = self.nav_back.pop()?;
        if let Some(cur) = self.selected_path.clone() {
            self.nav_fwd.push((cur, cur_line));
        }
        let doc = self.select_file(&target);
        Some((doc, line))
    }

    pub fn nav_go_forward(&mut self, cur_line: usize) -> Option<(Option<LoadedDocument>, usize)> {
        let (target, line) = self.nav_fwd.pop()?;
        if let Some(cur) = self.selected_path.clone() {
            self.nav_back.push((cur, cur_line));
        }
        let doc = self.select_file(&target);
        Some((doc, line))
    }

    /// Reads the active file ONCE from the archive and derives info, rendered document,
    /// tag list, and `.img`/`.ani` media payloads from that single byte slice.
    pub fn refresh_selected_file(&mut self) -> Option<LoadedDocument> {
        let path = self.selected_path.clone()?;
        let src_arc = self.source.as_ref()?.clone();
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        let raw = guard.read_file(&path);
        let info = guard.file_info_rows_from_bytes(&path, &raw);
        let StringTablePreview { rendered, tags } = self.render_selected_bytes(&guard, &path, &raw);
        let can_edit_source = guard.can_edit();
        let can_edit_script = can_edit_source
            && matches!(rendered, Rendered::Script { .. })
            && (matches!(&*guard, Source::Classic(_))
                || matches!(
                    self.decompile_mode,
                    DecompileMode::NkpiTokens | DecompileMode::Compatible
                ) && guard.entry_nkpi_data_type(&path) == Some(1));
        let parsed_ani = if !path.ends_with(".ani") {
            None
        } else if self.source_is_nkpi && matches!(rendered, Rendered::Script { .. }) {
            match &*guard {
                Source::Nkpi(a) => parse_nkpi_ani(&raw, |id| a.resolve_string(id)),
                Source::Protected(a) => parse_nkpi_ani(&raw, |id| a.resolve_string(id)),
                _ => None,
            }
        } else {
            let text = match &rendered {
                Rendered::Script { text, .. } | Rendered::Text { text, .. } => Some(text.as_str()),
                _ => None,
            };
            parse_ani(&raw, text)
        };
        drop(guard);
        self.selected_raw = raw;
        self.selected_info = info;
        let parsed_img = MediaPreviewService::parse_img_blob(&self.selected_raw);
        let ani_rendered = parsed_ani
            .as_ref()
            .and_then(|ani| self.media.render_ani_for_viewer(ani));
        self.selected_img = parsed_img;
        self.selected_audio = crate::core::media::audio::AudioFormat::detect(&self.selected_raw);
        self.media_revision = self.media_revision.wrapping_add(1);
        self.selected_ani = parsed_ani;
        self.selected_ani_rendered = ani_rendered;

        Some(self.install_document(&path, rendered, &tags, can_edit_source, can_edit_script))
    }

    #[cfg(feature = "gui")]
    pub(crate) fn enable_background_string_tables(&mut self) {
        self.string_tables.background = true;
    }

    #[cfg(feature = "gui")]
    pub(crate) fn loading_string_table(&self) -> bool {
        self.string_tables.waiting_codec.is_some()
    }

    #[cfg(feature = "gui")]
    pub(crate) fn poll_string_tables(&mut self) -> Option<LoadedDocument> {
        let tables = &mut self.string_tables;
        let result = tables.pending.as_ref()?.result.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return None;
        }
        let pending = tables.pending.take()?;
        let (path, codec) = self.selected_path.as_deref().zip(tables.waiting_codec)?;
        if pending.interest.is_none() || !pending.key.matches(path, &self.selected_raw, codec) {
            tables.request(path, &self.selected_raw, codec);
            return None;
        }
        tables.clear_selection();
        let (preview, prepared) = match result {
            Ok(StringTableResult { preview, prepared }) => {
                tables.cache(pending.key, preview.clone());
                (preview, prepared)
            }
            Err(_) => (
                StringTablePreview {
                    rendered: Rendered::TooLarge(
                        "字符串表加载失败，请切换标签后重试，或在十六进制视图中查看原始字节".into(),
                    ),
                    tags: Vec::new(),
                },
                None,
            ),
        };
        let path = path.to_owned();
        let mut doc = self.install_document(
            &path,
            preview.rendered,
            &preview.tags,
            self.source_can_edit,
            false,
        );
        doc.prepared = prepared;
        Some(doc)
    }

    fn install_document(
        &mut self,
        path: &str,
        rendered: Rendered,
        tags: &[String],
        source_editable: bool,
        script_editable: bool,
    ) -> LoadedDocument {
        self.selected_tags =
            self.tag_store
                .resolve_for_file_with(path, &self.tag_index.version_key, tags, |norm| {
                    self.tag_index.native_comments_for(Some(path), norm)
                });
        self.is_script_editable = matches!(&rendered, Rendered::Script { text, .. } if
            script_editable && text.len() <= MAX_EDITOR_BYTES);
        self.is_text_editable = matches!(&rendered, Rendered::Text { text, lossless: true, .. } if
            source_editable && text.len() <= MAX_EDITOR_BYTES);
        self.is_text_lossy = matches!(
            &rendered,
            Rendered::Text {
                lossless: false,
                ..
            }
        );
        self.text_note = match &rendered {
            Rendered::Text { note, .. } => note
                .as_deref()
                .filter(|&s| s != crate::core::archive::render::COMPILED_ANI_NOTE)
                .map(str::to_owned),
            _ => None,
        };
        let text = match &rendered {
            Rendered::Script { text, .. } | Rendered::Text { text, .. }
                if text.len() <= MAX_EDITOR_BYTES =>
            {
                text.clone()
            }
            _ => String::new(),
        };
        self.rendered = Some(rendered);
        self.compile_errors.clear();
        LoadedDocument {
            text,
            read_only: !self.is_editable_file(),
            #[cfg(feature = "gui")]
            prepared: None,
        }
    }

    fn render_selected_bytes(
        &mut self,
        source: &Source,
        path: &str,
        raw: &[u8],
    ) -> StringTablePreview {
        #[cfg(feature = "gui")]
        if let Some(preview) = self.string_tables.preview(source, path, raw) {
            return preview;
        }
        let rendered = source.render_bytes(path, raw, self.decompile_mode, self.auto_links);
        let tags = match (source, &rendered) {
            (Source::Classic(_) | Source::Legacy(_), Rendered::Text { text, .. }) => {
                crate::core::catalog::extract_tags_from_plain_text(text)
            }
            _ => source.tags_from_bytes(path, raw),
        };
        StringTablePreview { rendered, tags }
    }
}

#[cfg(feature = "gui")]
impl StringTables {
    fn preview(&mut self, source: &Source, path: &str, raw: &[u8]) -> Option<StringTablePreview> {
        let plain_string_table = (matches!(source, Source::Legacy(_))
            || matches!(source, Source::Classic(_)) && !is_classic_script_magic(raw))
            && path.ends_with(".str")
            && raw.len() >= MIN_BACKGROUND_BYTES;
        if !self.background || !plain_string_table {
            self.clear_selection();
            return None;
        }
        let codec = source.text_codec();
        if let Some(index) = self
            .cache
            .iter()
            .position(|(key, _)| key.matches(path, raw, codec))
        {
            self.clear_selection();
            let cached = self.cache.remove(index);
            let preview = cached.1.clone();
            self.cache.push(cached);
            return Some(preview);
        }

        self.request(path, raw, codec);
        Some(StringTablePreview {
            rendered: Rendered::Empty,
            tags: Vec::new(),
        })
    }
}

impl WorkspaceSession {
    pub fn resolve_editor_link(&self, raw: &str, registry_operand: bool) -> Option<ArchiveLink> {
        let current = self.selected_path.as_deref().unwrap_or("");
        let raw = raw.trim();
        let tree = self.tree.as_ref();
        let explicit_dir = raw.ends_with(['/', '\\']);
        if !explicit_dir {
            let file = if registry_operand {
                let tree = tree?;
                let path =
                    resolve_lst_reference(current, raw, |path| tree.contains_file_or_rooted(path));
                path.and_then(|path| tree.file_path_or_rooted(path))
            } else {
                self.resolve_ref_path(raw)
            };
            if let Some(file) = file {
                return Some(ArchiveLink::File(file));
            }
        }

        // Only exact directory candidates can select a row in the archive tree.
        let tree = tree?;
        let exists = |path: &str| !path.is_empty() && tree.has_dir(path);
        let directory = if registry_operand {
            resolve_lst_reference(current, raw, exists)
        } else {
            resolve_ref_with_fallback(current, raw, exists, |_, _| None)
        };
        if let Some(directory) = directory {
            return Some(ArchiveLink::Directory(directory));
        }

        if explicit_dir
            || raw
                .rsplit_once(['/', '\\'])
                .is_some_and(|(_, leaf)| !leaf.contains('.'))
        {
            let mut directory = normalize_img_path(raw)?;
            if !directory.ends_with('/') {
                directory.push('/');
            }
            let has_pack = self
                .media
                .packs()?
                .packs_for_directory(&directory)
                .next()
                .is_some();
            return has_pack.then_some(ArchiveLink::ImageDirectory(directory));
        }
        None
    }

    pub fn resolve_ref_path(&self, raw: &str) -> Option<String> {
        let cur_path = self.selected_path.as_deref().unwrap_or("");
        self.with_source(|guard| {
            resolve_ref_with_fallback(
                cur_path,
                raw,
                |cand| guard.entry_size(cand).is_some(),
                |suffix, job_hint| guard.find_path_by_suffix(suffix, job_hint),
            )
        })
        .flatten()
    }

    pub fn resolve_string_link(&self, id: i32, name: &str) -> Option<String> {
        self.with_source(|guard| match guard {
            Source::Classic(pack) => Some(pack.strview.get_str_text(id, name.trim())),
            _ => guard.lookup_string_link(id, name.trim()),
        })
        .flatten()
    }
}

#[cfg(test)]
mod tree_tests {
    use super::*;
    use crate::core::archive::TreeIndex;

    #[test]
    fn incremental_tree_expansion_matches_full_traversal() {
        let mut session = WorkspaceSession::new_ephemeral();
        session.tree = Some(TreeIndex::build([
            "root.lst",
            "a",
            "a/file.lst",
            "a/sub/file.lst",
            "a/sub/sub/file.lst",
            "a-early/file.lst",
            "/a-early/file.lst",
            "other/final.lst",
        ]));
        session.rebuild_tree_rows();

        session.expand_tree_dir("a/missing");
        session.toggle_dir("missing".into());
        assert!(session.expanded.is_empty());
        let retained = session.rows.last().unwrap().full_path.as_ptr();
        for path in ["a/sub/sub/file.lst", "other/final.lst", "/a-early/file.lst"] {
            session.expand_ancestors(path);
            assert_visible_rows(&session);
            assert!(TreeRow::find_index(&session.rows, path, RowKind::File).is_some());
            assert_eq!(session.rows.last().unwrap().full_path.as_ptr(), retained);
        }
        session.expand_ancestors("a/sub/file.lst");
        session.toggle_dir("a".into());
        assert_visible_rows(&session);
        assert_eq!(session.rows.last().unwrap().full_path.as_ptr(), retained);
        session.toggle_dir("a".into());
        assert_visible_rows(&session);
    }

    fn assert_visible_rows(session: &WorkspaceSession) {
        let expected = session
            .tree
            .as_ref()
            .unwrap()
            .visible_rows(&session.expanded);
        assert_eq!(session.rows.len(), expected.len());
        for (index, (row, expected)) in session.rows.iter().zip(&expected).enumerate() {
            assert_eq!(row.depth, expected.depth);
            assert_eq!(row.kind, expected.kind);
            assert_eq!(row.full_path, expected.full_path);
            assert_eq!(
                TreeRow::find_index(&session.rows, &row.full_path, row.kind),
                Some(index)
            );
        }
    }
}

#[cfg(all(test, feature = "gui"))]
mod string_table_tests {
    use super::*;
    use crate::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn held_decode() -> (
        WorkspaceSession,
        mpsc::Sender<StringTableResult>,
        std::sync::Weak<()>,
    ) {
        let raw = vec![b'a'; MIN_BACKGROUND_BYTES];
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"strings".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("a.str", &raw),
                ("b.str", &raw),
                ("c.str", &raw),
                ("small.str", b"small"),
            ],
        ));
        let codec = source.text_codec();
        let mut session = WorkspaceSession::new_ephemeral();
        session.set_source(source);
        session.enable_background_string_tables();
        let (tx, result) = mpsc::channel();
        let interest = Arc::new(());
        let active = Arc::downgrade(&interest);
        session.string_tables.pending = Some(PendingTable {
            key: StringTableKey {
                path: "a.str".into(),
                raw: raw.into(),
                codec,
            },
            result,
            interest: Some(interest),
        });
        session.select_file("a.str").unwrap();
        (session, tx, active)
    }

    #[test]
    fn rapid_switches_keep_one_slot_and_only_start_the_last_request() {
        let (mut session, tx, active) = held_decode();
        session.refresh_selected_file().unwrap();
        assert_eq!(active.strong_count(), 1);
        for path in ["b.str", "a.str", "c.str", "c.str"] {
            session.select_file(path).unwrap();
            assert!(session.loading_string_table());
            assert!(session.poll_string_tables().is_none());
            assert_eq!(active.strong_count(), 0);
            assert_eq!(
                session.string_tables.pending.as_ref().unwrap().key.path,
                "a.str"
            );
        }
        let codec = session.string_tables.waiting_codec.unwrap();
        tx.send(prepare_table("a.str", b"obsolete", codec, || true).unwrap())
            .unwrap();
        assert!(session.poll_string_tables().is_none());
        assert!(session.string_tables.cache.is_empty());
        let pending = session.string_tables.pending.as_mut().unwrap();
        assert_eq!(pending.key.path, "c.str");
        // Wait for real decoding without racing a repaint loop, then deliver it on demand.
        let ready = pending
            .result
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        pending.result = rx;
        tx.send(ready).unwrap();
        let doc = session.poll_string_tables().unwrap();
        assert_eq!(doc.text.as_bytes(), session.selected_raw);
        assert!(doc.prepared.is_some());
        assert!(!session.loading_string_table());
        assert_eq!(session.string_tables.cache.len(), 1);
        session.select_file("b.str").unwrap();
        assert_eq!(session.select_file("c.str").unwrap().text, doc.text);
        assert!(!session.loading_string_table());
        assert!(
            session
                .string_tables
                .pending
                .as_ref()
                .unwrap()
                .interest
                .is_none()
        );
    }

    #[test]
    fn cancelled_same_key_cannot_publish_and_disconnection_finishes_loading() {
        let (mut session, tx, active) = held_decode();
        let codec = session.string_tables.waiting_codec.unwrap();
        tx.send(prepare_table("a.str", b"obsolete", codec, || true).unwrap())
            .unwrap();
        session.select_file("small.str").unwrap();
        assert_eq!(active.strong_count(), 0);
        assert!(!session.loading_string_table());
        session.select_file("a.str").unwrap();
        assert!(session.poll_string_tables().is_none());
        assert!(session.loading_string_table());
        assert!(session.string_tables.cache.is_empty());
        session.close();
        assert!(!session.loading_string_table());

        let (mut session, tx, _) = held_decode();
        drop(tx);
        assert!(session.poll_string_tables().unwrap().read_only);
        assert!(!session.loading_string_table());
        assert!(session.string_tables.pending.is_none());
    }

    #[test]
    #[ignore = "requires ARAD_MEDIA_CLIENT with a classic PVF and multiple large string files"]
    fn real_large_tables_show_only_the_last_selection_after_a_burst() {
        use crate::core::text::{EncodingChoice, mixed::decode_text_fast};
        use std::time::{Duration, Instant};
        let root = std::path::PathBuf::from(std::env::var_os("ARAD_MEDIA_CLIENT").unwrap());
        let src = Source::open(&root.join("Script.pvf"), EncodingChoice::Auto).unwrap();
        let mut paths: Vec<_> = src
            .matching_paths(|p| p.ends_with(".str"))
            .into_iter()
            .filter_map(|p| Some((src.entry_size(&p)?, p)))
            .filter(|(n, _)| (MIN_BACKGROUND_BYTES..=MAX_EDITOR_BYTES / 2).contains(n))
            .collect();
        paths.sort_unstable();
        assert!(paths.len() >= 2);
        let last = &paths[0].1;
        let first = &paths.last().unwrap().1;
        let expected = decode_text_fast(last, &src.read_file(last), src.text_codec());
        let mut session = WorkspaceSession::new_ephemeral();
        session.set_source(src);
        session.enable_background_string_tables();
        for path in [first, last, first, first, last] {
            session.select_file(path).unwrap();
            assert!(session.loading_string_table());
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        let doc = loop {
            if let Some(doc) = session.poll_string_tables() {
                break doc;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(session.selected_path.as_ref(), Some(last));
        assert_eq!(session.string_tables.cache.len(), 1);
        assert!(session.string_tables.pending.is_none());
        assert!(
            doc.text == expected,
            "background and serial decoding differ"
        );
        println!(
            "largest_bytes={} final_bytes={}",
            paths.last().unwrap().0,
            paths[0].0
        );
    }

    #[test]
    fn cancellation_short_circuits_each_table_and_editor_stage() {
        let codec = TextCodec {
            base: TextEncoding::UTF8,
            comment: TextEncoding::UTF8,
        };
        let checkpoints = AtomicUsize::new(0);
        prepare_table("a.str", b"[name]\nvalue", codec, || {
            checkpoints.fetch_add(1, Ordering::Relaxed);
            true
        })
        .unwrap();
        let total = checkpoints.into_inner();
        assert!(total >= 7);
        for stop in 1..=total {
            let calls = AtomicUsize::new(0);
            assert!(
                prepare_table("a.str", b"[name]\nvalue", codec, || {
                    calls.fetch_add(1, Ordering::Relaxed) + 1 != stop
                })
                .is_none()
            );
            assert_eq!(calls.load(Ordering::Relaxed), stop);
        }
    }
}
