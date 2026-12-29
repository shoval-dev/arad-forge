// SPDX-License-Identifier: GPL-3.0-only
//! Left explorer pane: archive search bar, search results, customizable pinned shortcuts,
//! virtual directory tree with custom dir/file notes + right-click editing + counts,
//! and cached editable tag dictionary.

use std::borrow::Cow;

use cpui::{Color, Font, IconName, Response, Side, Style, TextDirection, Ui};

use crate::core::archive::{RowKind, SearchKind};
use crate::core::catalog::{FileHover, FileNoteSource, clean_bookmark_summary};
use crate::core::text::{format_count, truncate_chars};
use crate::service::SEARCH_KIND_OPTIONS;
use crate::ui::shell::{AradForgeApp, TreeReveal};
use crate::ui::widgets::icon_btn;

use super::batch::TransferKind;
use super::tree_ops::TreeContextAction;
use super::{SELECTED_ROW_ACCENT_MIX, row_icons};

/// Keep the distinguishing end of an overflowing label. Use the renderer's
/// shaped clusters, not byte/character counts that can split a composed glyph.
fn fit_tree_text<'a>(
    ui: &Ui<'_>,
    font: Font,
    text: &'a str,
    width: f32,
    head_share: f32,
) -> Cow<'a, str> {
    let fonts = ui.font_system();
    let full = fonts.measure(font, text);
    if full <= width {
        return Cow::Borrowed(text);
    }
    let space = (width - fonts.measure(font, "…") - 1.0).max(0.0);
    let (mut head, mut tail) = (0, text.len());
    let mut head_width = 0.0;
    let mut bidi = false;
    fonts.clusters(font, text, TextDirection::Ltr, |cluster| {
        bidi |= cluster.rtl;
        let end = cluster.x + cluster.width;
        if end <= space * head_share {
            head = cluster.range.end;
            head_width = end;
        } else if full - cluster.x <= space - head_width {
            tail = tail.min(cluster.range.start);
        }
    });
    // The visual order of a bidirectional line need not match byte order.
    // Leave these to CPUI's native truncation, as for any unshrinkable glyph.
    if bidi || head >= tail || tail == text.len() {
        return Cow::Borrowed(text);
    }
    Cow::Owned(format!("{}…{}", &text[..head], &text[tail..]))
}

/// Keep the leading portion of a display note at narrow widths, and preserve
/// both the beginning and distinguishing end once there is room to do so.
fn fit_note_text<'a>(
    ui: &Ui<'_>,
    font: Font,
    text: &'a str,
    width: f32,
    min_middle_width: f32,
) -> Cow<'a, str> {
    let fonts = ui.font_system();
    if fonts.measure(font, text) <= width {
        return Cow::Borrowed(text);
    }
    if width >= min_middle_width {
        return fit_tree_text(ui, font, text, width, 0.60);
    }
    let space = (width - fonts.measure(font, "…") - 1.0).max(0.0);
    let mut head = 0;
    let mut bidi = false;
    fonts.clusters(font, text, TextDirection::Ltr, |cluster| {
        bidi |= cluster.rtl;
        if cluster.x + cluster.width <= space {
            head = cluster.range.end;
        }
    });
    if head == 0 && !bidi {
        return Cow::Borrowed("…");
    }
    if bidi || head >= text.len() {
        return Cow::Borrowed(text);
    }
    Cow::Owned(format!("{}…", &text[..head]))
}

struct FileRowDisplay<'a> {
    file: &'a str,
    folded_suffix: Option<&'a str>,
    note: Option<&'a str>,
    file_color: Color,
    note_color: Color,
    code: Option<i32>,
    directory: &'a str,
}

fn redundant_file_code(file: &str, code: i32) -> bool {
    let stem = file.rsplit_once('.').map_or(file, |(base, _)| base);
    !stem.is_empty()
        && stem.bytes().all(|b| b.is_ascii_digit())
        && stem.parse::<i32>().ok() == Some(code)
}

fn render_code(ui: &mut Ui<'_>, code: Option<i32>) {
    if let Some(id) = code {
        ui.text(format_args!("<{id}>"))
            .text_sm()
            .muted()
            .layout_priority(4.0);
    }
}

/// Unified single-line file row format: `filename [— display name] [<id>] [directory/]`.
/// Only folds a repeated sibling prefix in-place when that prefix itself dominates the
/// row width, keeping every sibling in the same prefix series visually consistent.
fn file_row_label(ui: &mut Ui<'_>, row: FileRowDisplay<'_>) {
    const GAP: f32 = 5.0;
    ui.row()
        .w_fill()
        .min_w(0)
        .gap(GAP)
        .items_center()
        .overflow_hidden()
        .children(|ui| {
            let theme = ui.theme();
            let font = Font::ui(theme.font_size);
            let small = Font::ui(theme.font_size_sm);
            let available = ui.available_width();
            let measure = |font, text: &str| ui.font_system().measure(font, text).ceil();
            // Keep identifiers in the tooltip when the inline ID would crowd out the name.
            let mut shown_code = row.code.filter(|&id| !redundant_file_code(row.file, id));
            let mut id_w = shown_code.map_or(0.0, |id| measure(small, &format!("<{id}>")) + GAP);
            if row.note.is_some() && available - id_w < 7.0 * theme.font_size {
                shown_code = None;
                id_w = 0.0;
            }
            let budget = (available - id_w - 1.0).max(0.0);
            let note_raw = row.note.filter(|s| !s.is_empty());
            let note_full = note_raw.map(|s| format!("— {s}"));
            let dash_w = measure(small, "— ");
            let note_w = note_full.as_deref().map_or(0.0, |s| measure(small, s));
            let full_w = measure(font, row.file);
            let mut file_w = note_full.as_deref().map_or(budget, |_| {
                // Short localized names often distinguish otherwise similar monster/skill paths.
                let note_budget = if row.file.ends_with(".mob") || row.file.ends_with(".skl") {
                    (budget - 6.0 * theme.font_size).clamp(budget * 0.50, budget * 0.64)
                } else {
                    (budget * 0.38).max(48.0).min(budget * 0.50)
                };
                budget - (GAP + note_w).min(note_budget)
            });
            let folded_label = row.folded_suffix.and_then(|suffix| {
                let prefix = row.file.strip_suffix(suffix)?;
                let folded = format!("…{suffix}");
                let prefix_w = measure(font, prefix);
                let folded_w = measure(font, &folded);
                (prefix_w >= available * 0.5 && folded_w < full_w).then_some(folded)
            });
            let use_folded = folded_label.is_some();
            let chosen_file = folded_label.as_deref().unwrap_or(row.file);
            // A percentage alone can leave only the extension under wide fonts.
            // Keep three identifying digits if we can still reserve at least
            // three em for the note, including its separator and ellipsis.
            if use_folded
                && file_w < budget
                && let Some((stem, ext)) = chosen_file.rsplit_once('.')
                && let Some(digits) = stem.get(stem.len().saturating_sub(3)..)
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                let tail_w = measure(font, &format!("…{digits}.{ext}")) + 1.0;
                let min_note = (dash_w + measure(small, "…")).max(3.0 * theme.font_size_sm);
                if tail_w + GAP + min_note <= budget {
                    file_w = file_w.max(tail_w);
                }
            }
            let file_head = if use_folded { 0.0 } else { 0.45 };
            let shown_file = fit_tree_text(ui, font, chosen_file, file_w, file_head);
            let shown_file_w = measure(font, &shown_file);
            let remaining = (budget - shown_file_w - GAP).max(0.0);
            let note_body_w = (remaining - dash_w).max(0.0);
            let min_note_body_w = measure(small, "…");
            let shown_note = note_raw.and_then(|raw| {
                if note_body_w < min_note_body_w {
                    return None;
                }
                let fitted = fit_note_text(ui, small, raw, note_body_w, 3.6 * theme.font_size_sm);
                Some(format!("— {fitted}"))
            });
            let space = remaining
                - shown_note
                    .as_deref()
                    .map_or(0.0, |s| measure(small, s) + GAP);

            ui.text(shown_file)
                .aria_label(chosen_file)
                .text_color(row.file_color)
                .truncate();
            if let Some(note) = shown_note {
                ui.text(note)
                    .aria_label(note_full.as_deref().unwrap_or_default())
                    .text_sm()
                    .text_color(row.note_color)
                    .truncate();
            }
            render_code(ui, shown_code);
            if !row.directory.is_empty() && space > 60.0 {
                ui.text(format_args!("{}/", row.directory))
                    .text_sm()
                    .mono()
                    .muted()
                    .w_fill()
                    .truncate();
            }
        });
}

#[derive(Default)]
struct TreePosition {
    top: f32,
    returning: bool,
}

fn tree_dir_toggle(ui: &mut Ui<'_>, click: Option<(String, Response)>) -> Option<String> {
    // CPUI counts nearby presses across widgets. Pair completed clicks at tree scope:
    // the row ID includes the list index and our (kind, full path) key.
    let input = ui.input();
    let released = input.released;
    let interrupted = input.cancel
        || input.secondary
        || input.middle_pressed
        || input.scroll != 0.0
        || input.scroll_x != 0.0;
    ui.local_mut(
        "tree-dir-click",
        || None,
        |pending| {
            // Another input can share a frame with a primary release. Honor
            // the completed click, but don't pair it with either neighbor.
            if interrupted || (released && click.is_none()) {
                *pending = None;
                return click.map(|(path, _)| path);
            }
            let (path, row) = click?;
            if row.clicks() > 1 && pending.take() == Some(row.id()) {
                return None;
            }
            *pending = released.then(|| row.id());
            Some(path)
        },
    )
}

fn skill_hint(ui: &mut Ui<'_>, preview: Option<&row_icons::FilePreview>, mode: FileHover) {
    if mode == FileHover::Detailed
        && let Some(text) = preview.and_then(|entry| entry.description.as_deref())
    {
        // Leave space for title, path and actions even in short windows.
        let lines = (ui.window_size().1 / (ui.theme().font_size_sm * 1.7) - 9.0).clamp(2.0, 24.0);
        ui.text(text).line_clamp(lines as u32);
        ui.text("在可视化中查看完整技能说明").text_sm().muted();
    }
}

fn folder_color(theme: &cpui::Theme) -> Color {
    let tint = theme.foreground.mix(theme.accent, 0.52);
    // The selected row already contains the accent. Maintain contrast against that tint.
    if theme.is_dark() {
        tint.mix(Color::hex(0xffffff), 0.16)
    } else {
        tint.mix(Color::hex(0), 0.15)
    }
}

fn tree_note_color(theme: &cpui::Theme) -> Color {
    let muted = theme.foreground.mix(theme.muted_foreground, 0.38);
    if theme.is_dark() {
        muted
    } else {
        muted.mix(Color::hex(0), 0.14)
    }
}

fn file_extension_color(label: &str, dark: bool) -> Option<Color> {
    let (light, night) = match label.rsplit_once('.')?.1 {
        "str" => (0x005e4e, 0x62d4bb),
        "lst" => (0x3f5680, 0xacc6ee),
        _ => return None,
    };
    Some(Color::hex(if dark { night } else { light }))
}

pub(super) fn item_rarity_color(rarity: i32, dark: bool) -> Option<Color> {
    let (light, night) = match rarity {
        1 => (0x005496, 0x87caff),
        2 => (0x7033a9, 0xd9b3ff),
        3 => (0x942064, 0xffa2d4),
        4 => (0x6e4d00, 0xf6d266),
        5 => (0x9c3041, 0xffaab3),
        6 => (0x8e420f, 0xffae71),
        7 => (0x6d438a, 0xe7a9ff),
        8 => (0x005c53, 0x5eead4),
        _ => return None,
    };
    Some(Color::hex(if dark { night } else { light }))
}

/// Unfiltered rows borrow the original tag list; a filter stores only matching indices.
pub(crate) struct TagFilter {
    query: String,
    tag_count: usize,
    prefer_native: bool,
    indices: Vec<usize>,
}

impl AradForgeApp {
    fn explorer_search_bar(&mut self, ui: &mut Ui<'_>, searching: bool) {
        let mut submit = false;
        let mut add = false;
        let mut remove = None;
        let width = ui.available_width();
        let scale = ui.theme().text_scale.max(1.0);
        let count = self.session.search_layers.len();
        let rows = std::iter::once((
            &mut self.session.search_kind_idx,
            &mut self.session.search_text,
        ))
        .chain(
            self.session
                .search_layers
                .iter_mut()
                .map(|(kind, text)| (kind, text)),
        );
        for (i, (kind, text)) in rows.enumerate() {
            ui.key(("archive-query", i), |ui| {
                ui.row().w_fill().gap(3).items_center().children(|ui| {
                    let select_width = if width < 240.0 * scale {
                        72.0
                    } else if *kind == 4 {
                        116.
                    } else {
                        82.0
                    };
                    ui.select(kind, &SEARCH_KIND_OPTIONS)
                        .w(select_width * scale)
                        .aria_label("搜索类型");
                    let hint = match *kind {
                        2 => "显示名或文件名…",
                        3 => "完整路径或片段…",
                        4 => "[HP MAX] 或 [minimum level]>=50",
                        5 => "排除名称或路径…",
                        _ if i > 0 => "在结果中搜索…",
                        _ => "搜索…",
                    };
                    let input = ui.text_input(text).placeholder(hint).w_fill().response();
                    if input.focused() {
                        self.editor.suppress_canvas_commands();
                    }
                    submit |= input.submitted();
                    if i == 0 {
                        add = ui
                            .button("添加搜索条件")
                            .icon(IconName::Plus)
                            .icon_only()
                            .small()
                            .ghost()
                            .disabled(count >= 5)
                            .tooltip("在结果中继续搜索或排除（脚本内容支持 [tag]、![tag]、[tag]>=50、[tag] 30..60）")
                            .clicked();
                        submit |= ui
                            .button("搜索")
                            .icon(IconName::Search)
                            .icon_only()
                            .outline()
                            .loading(searching)
                            .tooltip("搜索全部条件")
                            .clicked();
                    } else if icon_btn(ui, "移除搜索条件", IconName::Minus, "移除此条件")
                    {
                        remove = Some(i - 1);
                    }
                });
            });
        }
        if add {
            self.session.search_layers.push((0, String::new()));
        }
        if let Some(i) = remove {
            self.session.search_layers.remove(i);
        }
        if submit && !searching {
            self.start_search_background(ui);
        }
    }

    pub(crate) fn render_explorer_pane(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let dark = self.theme_id.is_dark();
        let searching = self.jobs.is_searching();
        let mut open_studio_tab: Option<usize> = None;

        ui.column().fill().bg_surface().p(10).gap(8).children(|ui| {
            self.explorer_search_bar(ui, searching);

            // The virtual list is not mounted while results are visible. Keep
            // its fractional top row in the parent, not in the results list.
            const TREE_POSITION: &str = "archive-tree-position";
            if self.session.search_result.is_some() {
                ui.local_mut(TREE_POSITION, TreePosition::default, |position| {
                    position.returning = true
                });
                ui.key("archive-search-results", |ui| {
                    self.render_search_results(ui)
                });
                return;
            }

            // The actual pane can be narrower than the saved splitter position.
            let width = ui.available_width();
            let scale = t.text_scale.max(1.0);
            // Mode switch: 文件 / 标签 + convenience shortcut button
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .gap(4)
                .children(|ui| {
                    ui.segmented(&mut self.left_mode).small().children(|g| {
                        g.item(0, "文件");
                        g.item(1, "标签");
                    });
                    if self.left_mode == 0 {
                        ui.row().items_center().gap(2).children(|ui| {
                            if width >= 255.0 * scale
                                && let Some(tree) = &self.session.tree
                            {
                                ui.text(format_args!("{}", tree.total_files))
                                    .text_sm()
                                    .muted();
                            }
                            if self.session.source_can_edit_tree
                                && width >= 210.0 * scale
                                && ui
                                    .button("新建文件")
                                    .icon(IconName::FilePlus)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("在当前封包中新建文件…")
                                    .clicked()
                            {
                                let initial_dir = self
                                    .session
                                    .selected_path
                                    .as_deref()
                                    .and_then(|p| p.rsplit_once('/').map(|(d, _)| d.to_owned()))
                                    .unwrap_or_default();
                                self.open_create_file_dialog(ui, initial_dir);
                            }
                            if ui
                                .button("定位当前文件")
                                .icon(IconName::Locate)
                                .icon_only()
                                .ghost()
                                .small()
                                .disabled(self.session.selected_path.is_none())
                                .tooltip("在目录树中定位当前文件")
                                .clicked()
                            {
                                self.locate_current_file();
                            }
                            if ui
                                .button("全部折叠")
                                .icon(IconName::ChevronUp)
                                .icon_only()
                                .ghost()
                                .small()
                                .disabled(self.session.expanded.is_empty())
                                .tooltip("全部折叠目录")
                                .clicked()
                            {
                                self.tree_reveal = TreeReveal::Idle;
                                self.located_tree_dir = None;
                                self.session.collapse_all_dirs();
                            }
                            if icon_btn(
                                ui,
                                "文件树与备注",
                                IconName::Gear,
                                "自定义文件树与备注（前缀折叠、备注、计数、常用置顶）",
                            ) {
                                open_studio_tab = Some(1);
                            }
                        });
                    } else if ui
                        .button("管理 / JSON")
                        .icon(IconName::Bookmark)
                        .ghost()
                        .small()
                        .tooltip("打开 PVF 书签管理与 JSON 导入导出")
                        .clicked()
                    {
                        open_studio_tab = Some(0);
                    }
                });

            if self.left_mode == 1 {
                ui.key("archive-tag-dictionary", |ui| {
                    self.render_tag_dictionary(ui, &mut open_studio_tab);
                });
                return;
            }

            self.render_pinned_shortcuts(ui);

            // Virtual directory tree
            let row_count = self.session.rows.len();
            let fold_prefixes = self.session.annotations.left.fold_file_prefixes;
            let show_dir_counts = self.session.annotations.left.show_dir_counts;
            let show_file_notes = self.session.annotations.left.show_file_notes;
            let file_hover = self.session.annotations.left.file_hover;
            let hover_delay = std::time::Duration::from_millis(
                self.session.annotations.left.file_hover_delay_ms.into(),
            );
            let mut dir_click = None;
            let mut pick_file: Option<String> = None;
            let mut edit_note: Option<(bool, String)> = None;
            let mut clear_note: Option<(bool, String)> = None;
            let mut reset_dir_note: Option<String> = None;
            let mut toggle_pin: Option<String> = None;
            let mut copy_path: Option<String> = None;
            let mut transfer = None;
            let mut batch_folder: Option<String> = None;
            let mut search_folder: Option<String> = None;
            let mut open_visual: Option<String> = None;
            let mut tree_action: Option<TreeContextAction> = None;
            let clip_hint = self
                .dialogs
                .tree_clipboard
                .as_ref()
                .map(|c| (c.basename().to_owned(), c.cut));
            let mut name_budget = 24usize;
            let mut needs_more_notes = false;
            let mut visible_icons = Vec::new();

            // Revealing a file can expand the tree and load row icons. Jump
            // directly rather than painting intermediate rows during a glide.
            const CHEVRON: f32 = 13.0;
            const TREE_GAP: f32 = 5.0;
            let indent_step = (width / scale / 16.0).clamp(12.0, 20.0);
            // Keep room for the distinguishing filename suffix and a short note in narrow panes.
            let indent_limit = ((width - 150.0) * 0.5).clamp(24.0, 120.0);
            let folder_color = folder_color(&t);
            let archive = self.session.source_revision;
            #[cfg(any(windows, target_os = "macos"))]
            let drag_waker = ui.waker();
            let tree = ui
                .list(row_count)
                .row_height(t.row_height)
                .scrollbar_gutter()
                .fill();
            let tree_list = tree.show(|ui, i| {
                let row = &self.session.rows[i];
                let is_dir = row.kind == RowKind::Dir;
                let use_preview =
                    !is_dir && (row.full_path.ends_with(".skl") || row.full_path.ends_with(".mob"));
                let is_map = !is_dir && row.full_path.ends_with(".map");
                let preview = self.media.row_icons.get(&row.full_path);
                let file_note = if (use_preview || is_map) && show_file_notes {
                    self.session.annotations.combine_file_note(
                        &row.full_path,
                        preview.and_then(|entry| entry.name.clone()),
                    )
                } else if !is_dir && show_file_notes {
                    let (note, more) = self.session.resolve_tree_row_note(i, &mut name_budget);
                    needs_more_notes |= more;
                    let row = &self.session.rows[i];
                    match note {
                        Some(note) => Some(note),
                        None => preview
                            .and_then(|entry| entry.name.as_deref())
                            .map(str::trim)
                            .filter(|name| {
                                !name.is_empty()
                                    && *name != row.label
                                    && !(name.starts_with('<')
                                        && name.ends_with('>')
                                        && name.contains("::"))
                            })
                            .and_then(|name| {
                                self.session
                                    .annotations
                                    .combine_file_note(&row.full_path, Some(name.to_owned()))
                            }),
                    }
                } else {
                    None
                };
                let row = &self.session.rows[i];
                if !is_dir && preview.is_none() && (!is_map || show_file_notes) {
                    self.media
                        .row_icons
                        .queue_tree_visible(&mut visible_icons, &row.full_path);
                }
                let selected = if is_dir {
                    self.located_tree_dir.as_deref()
                } else if self.located_tree_dir.is_none() {
                    self.session.selected_path.as_deref()
                } else {
                    None
                };
                let is_sel = selected == Some(row.full_path.as_str());
                let bg = t.surface;
                // Reserve the disclosure column for leaves too, independent of thumbnail loading.
                let disclosure = if is_dir { 0.0 } else { CHEVRON + TREE_GAP };
                let indent = (row.depth as f32 * indent_step).min(indent_limit) + 4.0 + disclosure;
                let st = Style::row()
                    .fill()
                    .min_w(0)
                    .pl(indent)
                    .pr(3)
                    .gap(TREE_GAP)
                    .items_center()
                    .rounded(4)
                    .overflow_hidden()
                    .bg(bg);

                let dir_note = if is_dir {
                    self.session.resolve_tree_dir_note(&row.full_path)
                } else {
                    None
                };

                let notes = &self.session.annotations;
                let mut title_preview = preview;
                let derived = if is_dir
                    && dir_note.is_none()
                    && notes.left.show_dir_notes
                    && notes.left.derive_dir_notes
                    && show_file_notes
                    && !notes.has_dir_override(&row.full_path)
                    && let Some(path) = self
                        .session
                        .tree
                        .as_ref()
                        .and_then(|tree| tree.directory_title_path(&row.full_path))
                {
                    let cached = self.media.row_icons.get(&path);
                    title_preview = cached;
                    let source = notes.left.file_note_source;
                    if cached.is_none()
                        && source != FileNoteSource::CustomOnly
                        && !(source == FileNoteSource::CustomThenNative
                            && notes.custom_file_note(&path).is_some())
                    {
                        self.media.row_icons.queue(&mut visible_icons, &path);
                    }
                    notes.combine_file_note(&path, cached.and_then(|preview| preview.name.clone()))
                } else {
                    None
                };
                let dir_note = dir_note.or(derived.as_deref());

                let render_content = |ui: &mut Ui<'_>| match row.kind {
                    RowKind::Dir => {
                        let open = self.session.expanded.contains(&row.full_path);
                        ui.icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(CHEVRON)
                        .text_color(t.muted_foreground);
                        ui.icon(if open {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        })
                        .size(row_icons::ICON_EDGE as f32)
                        .text_color(folder_color);
                        ui.text(&row.label)
                            .font_semibold()
                            .truncate()
                            .layout_priority(2.0);
                        if let Some(dn) = dir_note {
                            ui.text(format_args!("— {dn}"))
                                .text_sm()
                                .text_color(tree_note_color(&t))
                                .truncate();
                        }
                        if show_dir_counts
                            && row.file_count > 0
                            && dir_note.is_none_or(|note| {
                                let fonts = ui.font_system();
                                let label = fonts.measure(Font::ui(t.font_size), &row.label);
                                let note = fonts.measure(Font::ui(t.font_size_sm), note);
                                // Count is secondary; the complete value is also in the tooltip.
                                indent + label + note + 10.0 * t.font_size < width
                            })
                        {
                            ui.spacer();
                            ui.text(format!("({})", format_count(row.file_count)))
                                .text_sm()
                                .muted();
                        }
                    }
                    RowKind::File => {
                        let code = preview.and_then(|p| p.code);
                        let rarity_color = preview
                            .and_then(|entry| entry.rarity)
                            .and_then(|rarity| item_rarity_color(rarity, dark));
                        let label_color = rarity_color
                            .or_else(|| file_extension_color(&row.label, dark))
                            .unwrap_or(t.foreground);
                        row_icons::render_icon(
                            ui,
                            preview.and_then(|entry| entry.bitmap.as_ref()),
                            &row.label,
                        );
                        let folded_suffix = fold_prefixes
                            .then(|| {
                                self.session
                                    .tree
                                    .as_ref()?
                                    .compact_file_name(&row.full_path)
                                    .map(|file| file.suffix)
                            })
                            .flatten();
                        file_row_label(
                            ui,
                            FileRowDisplay {
                                file: &row.label,
                                folded_suffix,
                                note: file_note.as_deref(),
                                file_color: label_color,
                                note_color: rarity_color.unwrap_or_else(|| tree_note_color(&t)),
                                code,
                                directory: "",
                            },
                        );
                        if let Some(grade) = preview.and_then(|p| p.grade) {
                            ui.badge(grade);
                        }
                    }
                };
                // Avoid activating a replacement row when a branch shifts indices during a click.
                ui.key((archive, is_dir, &row.full_path), |ui| {
                    let st = super::menu_target(ui, st, is_sel);
                    let (_, resp) = ui
                        .container(st)
                        .hover(|s| {
                            if is_sel {
                                s
                            } else {
                                s.bg(t.surface.mix(t.accent, 0.10))
                            }
                        })
                        .children_with_response(render_content);
                    #[cfg(any(windows, target_os = "macos"))]
                    if !is_dir {
                        self.archive_drags.entry(
                            ui,
                            &resp,
                            self.session.source.as_ref(),
                            &row.full_path,
                            &drag_waker,
                        );
                    }
                    if file_hover != FileHover::Off && resp.hovered() {
                        // One hover target includes the icon and the space between
                        // columns. Keep the neighboring rows clear for comparison.
                        ui.tooltip_with(&resp, &row.full_path)
                            .side(Side::Right)
                            .delay(hover_delay)
                            .children(|ui| {
                                if let Some(note) = dir_note.or(file_note.as_deref()) {
                                    ui.text(note).font_medium();
                                }
                                skill_hint(ui, title_preview, file_hover);
                                ui.text(&row.full_path);
                                if is_dir && show_dir_counts {
                                    ui.text(format_args!("{} 个文件", row.file_count));
                                }
                                if !is_dir {
                                    render_code(ui, preview.and_then(|p| p.code));
                                    #[cfg(any(windows, target_os = "macos"))]
                                    ui.text("可拖出原始文件").text_sm().muted();
                                }
                            });
                    }

                    let menu = ui.context_menu(&resp).children(|ui| {
                        let annotations = &self.session.annotations;
                        let has_active_note = if is_dir {
                            dir_note.is_some()
                        } else {
                            annotations.custom_file_note(&row.full_path).is_some()
                        };
                        let can_reset_dir = is_dir && annotations.has_dir_override(&row.full_path);
                        let is_pinned = annotations.is_pinned(&row.full_path);
                        let can_edit_tree = self.session.source_can_edit_tree;
                        if is_dir {
                            if ui
                                .menu_item("在此目录中搜索…")
                                .icon(IconName::Search)
                                .clicked()
                            {
                                search_folder = Some(row.full_path.clone());
                            }
                            if ui
                                .menu_item("批处理此目录…")
                                .icon(IconName::Edit)
                                .disabled(!self.session.source_can_edit)
                                .clicked()
                            {
                                batch_folder = Some(row.full_path.clone());
                            }
                            ui.menu_separator();
                            ui.submenu("文件操作")
                                .icon(IconName::Files)
                                .disabled(!can_edit_tree)
                                .children(|ui| {
                                    if ui.menu_item("新建文件…").icon(IconName::FilePlus).clicked()
                                    {
                                        tree_action = Some(TreeContextAction::CreateFile {
                                            dir: row.full_path.clone(),
                                        });
                                    }
                                    if let Some((name, cut)) = &clip_hint {
                                        let label = if *cut {
                                            format!("移动粘贴「{name}」到此目录…")
                                        } else {
                                            format!("粘贴「{name}」到此目录…")
                                        };
                                        if ui.menu_item(label).icon(IconName::Clipboard).clicked() {
                                            tree_action = Some(TreeContextAction::PasteInto {
                                                target_dir: row.full_path.clone(),
                                            });
                                        }
                                    }
                                    ui.menu_separator();
                                    if ui
                                        .menu_item("重命名 / 移动目录…")
                                        .icon(IconName::Edit)
                                        .clicked()
                                    {
                                        tree_action = Some(TreeContextAction::RenameOrMove {
                                            path: row.full_path.clone(),
                                            is_dir: true,
                                        });
                                    }
                                    if ui.menu_item("复制目录").icon(IconName::Copy).clicked() {
                                        tree_action = Some(TreeContextAction::CopyItem {
                                            path: row.full_path.clone(),
                                            is_dir: true,
                                        });
                                    }
                                    if ui.menu_item("剪切目录").icon(IconName::Scissors).clicked()
                                    {
                                        tree_action = Some(TreeContextAction::CutItem {
                                            path: row.full_path.clone(),
                                            is_dir: true,
                                        });
                                    }
                                    ui.menu_separator();
                                    if ui
                                        .menu_item("删除目录…")
                                        .icon(IconName::Trash)
                                        .danger()
                                        .clicked()
                                    {
                                        tree_action = Some(TreeContextAction::Delete {
                                            path: row.full_path.clone(),
                                            is_dir: true,
                                        });
                                    }
                                });
                        } else {
                            if self.session.source_kind_label != "NPK封包"
                                && self.game_data.supports_visual_path(&row.full_path)
                            {
                                if ui
                                    .menu_item("在可视化中打开")
                                    .icon(IconName::Table)
                                    .clicked()
                                {
                                    open_visual = Some(row.full_path.clone());
                                }
                                ui.menu_separator();
                            }
                            let parent_dir =
                                row.full_path.rsplit_once('/').map_or("", |(dir, _)| dir);
                            ui.submenu("文件操作")
                                .icon(IconName::Files)
                                .disabled(!can_edit_tree)
                                .children(|ui| {
                                    if ui
                                        .menu_item("重命名 / 移动…")
                                        .icon(IconName::Edit)
                                        .clicked()
                                    {
                                        tree_action = Some(TreeContextAction::RenameOrMove {
                                            path: row.full_path.clone(),
                                            is_dir: false,
                                        });
                                    }
                                    if ui.menu_item("克隆为新文件…").icon(IconName::Copy).clicked()
                                    {
                                        tree_action = Some(TreeContextAction::CloneFile {
                                            path: row.full_path.clone(),
                                        });
                                    }
                                    ui.menu_separator();
                                    if ui.menu_item("复制条目").icon(IconName::Copy).clicked() {
                                        tree_action = Some(TreeContextAction::CopyItem {
                                            path: row.full_path.clone(),
                                            is_dir: false,
                                        });
                                    }
                                    if ui.menu_item("剪切条目").icon(IconName::Scissors).clicked()
                                    {
                                        tree_action = Some(TreeContextAction::CutItem {
                                            path: row.full_path.clone(),
                                            is_dir: false,
                                        });
                                    }
                                    if let Some((name, cut)) = &clip_hint {
                                        let label = if *cut {
                                            format!("移动粘贴「{name}」到同目录…")
                                        } else {
                                            format!("粘贴「{name}」到同目录…")
                                        };
                                        if ui.menu_item(label).icon(IconName::Clipboard).clicked() {
                                            tree_action = Some(TreeContextAction::PasteInto {
                                                target_dir: parent_dir.to_owned(),
                                            });
                                        }
                                    }
                                    ui.menu_separator();
                                    if ui
                                        .menu_item("删除文件…")
                                        .icon(IconName::Trash)
                                        .danger()
                                        .clicked()
                                    {
                                        tree_action = Some(TreeContextAction::Delete {
                                            path: row.full_path.clone(),
                                            is_dir: false,
                                        });
                                    }
                                });
                        }
                        if is_dir {
                            if ui.menu_item("批量导出…").icon(IconName::Download).clicked() {
                                transfer =
                                    Some((row.full_path.clone(), TransferKind::ExportFolder));
                            }
                            if ui
                                .menu_item("导入文件到此目录…")
                                .icon(IconName::Upload)
                                .disabled(!self.session.source_can_edit)
                                .clicked()
                            {
                                transfer =
                                    Some((row.full_path.clone(), TransferKind::ImportFilesToDir));
                            }
                            if ui
                                .menu_item("批量导入…")
                                .icon(IconName::Upload)
                                .disabled(!self.session.source_can_edit)
                                .clicked()
                            {
                                transfer =
                                    Some((row.full_path.clone(), TransferKind::ImportFolder));
                            }
                        } else {
                            let parent_dir =
                                row.full_path.rsplit_once('/').map_or("", |(dir, _)| dir);
                            if ui.menu_item("导出文件…").icon(IconName::Download).clicked() {
                                transfer = Some((row.full_path.clone(), TransferKind::ExportFile));
                            }
                            if ui
                                .menu_item("导入并替换此文件…")
                                .icon(IconName::Upload)
                                .disabled(!self.session.source_can_edit)
                                .clicked()
                            {
                                transfer = Some((row.full_path.clone(), TransferKind::ReplaceFile));
                            }
                            if ui
                                .menu_item("导入文件到同目录…")
                                .icon(IconName::Upload)
                                .disabled(!self.session.source_can_edit)
                                .clicked()
                            {
                                transfer =
                                    Some((parent_dir.to_owned(), TransferKind::ImportFilesToDir));
                            }
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item(if is_dir {
                                "编辑目录备注…"
                            } else {
                                "编辑文件备注…"
                            })
                            .icon(IconName::Edit)
                            .clicked()
                        {
                            edit_note = Some((is_dir, row.full_path.clone()));
                        }
                        if has_active_note
                            && ui
                                .menu_item(if is_dir {
                                    "隐藏 / 清空目录备注"
                                } else {
                                    "清空自定义备注"
                                })
                                .icon(IconName::Trash)
                                .clicked()
                        {
                            clear_note = Some((is_dir, row.full_path.clone()));
                        }
                        if can_reset_dir
                            && ui
                                .menu_item("恢复默认目录备注")
                                .icon(IconName::Rollback)
                                .clicked()
                        {
                            reset_dir_note = Some(row.full_path.clone());
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item(if is_pinned {
                                "取消常用置顶"
                            } else {
                                "置顶到常用区"
                            })
                            .icon(IconName::MapPin)
                            .clicked()
                        {
                            toggle_pin = Some(row.full_path.clone());
                        }
                        if ui.menu_item("复制路径").icon(IconName::Copy).clicked() {
                            copy_path = Some(row.full_path.clone());
                        }
                        if !is_dir
                            && let Some(hit) = self
                                .dialogs
                                .lst_code_cache
                                .lookup(&self.session, &row.full_path)
                        {
                            if ui
                                .menu_item(format!("复制 lst ID ({})", hit.code))
                                .icon(IconName::Hash)
                                .clicked()
                            {
                                tree_action = Some(TreeContextAction::CopyLstId(
                                    hit.code,
                                    hit.lst_path.clone(),
                                ));
                            }
                            if !hit.extra_codes.is_empty()
                                && ui
                                    .menu_item(format!(
                                        "复制全部 lst ID ({})",
                                        hit.formatted_codes()
                                    ))
                                    .icon(IconName::Hash)
                                    .clicked()
                            {
                                tree_action = Some(TreeContextAction::CopyLstAllIds(
                                    hit.all_codes(),
                                    hit.lst_path,
                                ));
                            }
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item("自定义文件树与备注…")
                            .icon(IconName::Gear)
                            .clicked()
                        {
                            open_studio_tab = Some(1);
                        }
                    });

                    super::track_menu(ui, menu);
                    if resp.clicked() {
                        match row.kind {
                            RowKind::Dir => dir_click = Some((row.full_path.clone(), resp)),
                            RowKind::File => pick_file = Some(row.full_path.clone()),
                        }
                    }
                });
            });

            if let Some(dir) = tree_dir_toggle(ui, dir_click) {
                self.session.toggle_dir(dir);
                self.located_tree_dir = None;
                self.tree_reveal = TreeReveal::Idle;
                ui.request_repaint();
            }
            if let Some(file) = pick_file {
                self.navigate_to(&file, 0);
                self.located_tree_dir = None;
                self.tree_reveal = TreeReveal::Idle;
                ui.request_repaint();
            }
            let offset = ui.scroll_offset(&tree_list);
            let restore = ui.local_mut(TREE_POSITION, TreePosition::default, |position| {
                if std::mem::take(&mut position.returning) && self.tree_reveal == TreeReveal::Idle {
                    return Some(position.top * t.row_height);
                }
                position.top = offset / t.row_height;
                None
            });
            if let Some(y) = restore {
                ui.set_scroll_offset(&tree_list, y);
                ui.request_repaint();
            } else if !self.apply_tree_reveal(ui, &tree_list, row_count) {
                self.media.row_icons.collect_visible(visible_icons);
                if needs_more_notes {
                    ui.request_repaint();
                }
            }
            if let Some((is_dir, path)) = edit_note {
                self.open_tree_note_editor(ui, is_dir, path);
            }
            if let Some((is_dir, path)) = clear_note {
                let res = if is_dir {
                    self.session.set_dir_note(&path, "")
                } else {
                    self.session.set_file_note(&path, "")
                };
                match res {
                    Ok(msg) | Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            if let Some(dir) = reset_dir_note {
                match self.session.reset_dir_note_to_default(&dir) {
                    Ok(msg) | Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            if let Some(path) = toggle_pin {
                match self.session.toggle_pin_path(&path) {
                    Ok((_, msg)) | Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            if let Some(path) = copy_path {
                ui.copy_text(&path);
                ui.toast(format!("已复制路径：{path}"));
            }
            if let Some((path, kind)) = transfer {
                self.pick_transfer(ui, path, kind);
            }
            if let Some(dir) = batch_folder {
                self.open_folder_batch(ui, dir);
            }
            if let Some(path) = open_visual {
                if self.has_unapplied_edits() {
                    ui.toast("请先应用或放弃当前脚本修改");
                } else {
                    self.game_data.open_path_in_visual(&path);
                }
            }
            if let Some(dir) = search_folder {
                self.session.search_kind_idx = 3;
                self.session.search_text = format!("{dir}/");
                self.session.search_layers = vec![(4, String::new())];
                self.start_search_background(ui);
            }
            if let Some(action) = tree_action {
                self.handle_tree_context_action(ui, action);
            }
        });

        if let Some(tab) = open_studio_tab {
            self.open_annotations_studio(ui, tab);
        }
    }

    /// Returns whether the viewport is changing and its old rows should skip preview loading.
    fn apply_tree_reveal(&mut self, ui: &mut Ui<'_>, list: &Response, row_count: usize) -> bool {
        let request = std::mem::take(&mut self.tree_reveal);
        if request == TreeReveal::Idle {
            return false;
        }
        let row = if let Some(dir) = &self.located_tree_dir {
            self.session.reveal_tree_dir(dir)
        } else if let Some(path) = &self.session.selected_path.clone() {
            self.session.reveal_tree_file(path)
        } else {
            None
        };
        let Some(row) = row else {
            return false;
        };
        let row_height = ui.theme().row_height;
        let extent = row_count as f32 * row_height;
        let metrics = ui
            .scroll_metrics(list)
            .filter(|metrics| metrics.viewport > 0.0 && (metrics.extent - extent).abs() < 1.0);
        if let Some(metrics) = metrics
            && self.session.rows.len() == row_count
        {
            let top = row as f32 * row_height;
            let bottom = top + row_height.min(metrics.viewport);
            if top < metrics.offset || bottom > metrics.offset + metrics.viewport {
                ui.scroll_to_row(list, row);
                ui.request_repaint();
                return true;
            }
            return false;
        }
        // CPUI exposes the previous layout. Wait for it to include the new rows.
        // Bound the retries in case there is no room to lay out the tree.
        self.tree_reveal = match request {
            TreeReveal::Requested => TreeReveal::AfterLayout(2),
            TreeReveal::AfterLayout(frames) if frames > 1 => TreeReveal::AfterLayout(frames - 1),
            _ => TreeReveal::Idle,
        };
        self.tree_reveal != TreeReveal::Idle
    }

    fn render_search_results(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let dark = self.theme_id.is_dark();
        let mut visible_icons = Vec::new();
        let mut clear_search = false;
        let mut batch = false;
        let mut export_hits = false;
        let mut copy_all_paths = false;
        let mut copy_all_ids = false;
        let mut pick = None;
        let mut open_visual: Option<String> = None;
        let mut tree_action: Option<TreeContextAction> = None;

        if let Some(search) = &self.session.search_result {
            let res = &search.outcome;
            let stale = !self.session.explorer_result_current();
            let warning = "结果已过期，请重新搜索后再批处理";
            let narrow = ui.available_width() < 300. * t.text_scale.max(1.);
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    if ui
                        .button("返回文件树")
                        .icon(IconName::ArrowLeft)
                        .ghost()
                        .small()
                        .clicked()
                    {
                        clear_search = true;
                    }
                    ui.row().items_center().gap(2).children(|ui| {
                        let edit = ui
                            .button("批处理")
                            .small()
                            .ghost()
                            .icon(IconName::Edit)
                            .disabled(
                                res.hits.is_empty()
                                    || stale
                                    || res.truncated
                                    || !self.session.source_can_edit
                                    || self.jobs.is_busy(),
                            )
                            .tooltip(if stale {
                                warning
                            } else {
                                "批量编辑本次搜索结果"
                            });
                        batch = if narrow { edit.icon_only() } else { edit }.clicked();
                        let more = ui
                            .button("搜索结果操作")
                            .icon(IconName::ChevronDown)
                            .icon_only()
                            .ghost()
                            .small()
                            .disabled(res.hits.is_empty() || stale || self.jobs.is_busy())
                            .tooltip("导出搜索结果、复制全部路径或物品 ID")
                            .response();
                        ui.dropdown_menu(&more).children(|ui| {
                            if ui
                                .menu_item("批量导出搜索结果…")
                                .icon(IconName::Download)
                                .clicked()
                            {
                                export_hits = true;
                            }
                            if ui
                                .menu_item("复制全部命中路径")
                                .icon(IconName::Copy)
                                .clicked()
                            {
                                copy_all_paths = true;
                            }
                            if ui
                                .menu_item("复制全部已登记 ID")
                                .icon(IconName::Hash)
                                .disabled(self.session.source_kind_label == "NPK封包")
                                .clicked()
                            {
                                copy_all_ids = true;
                            }
                        });
                    });
                    // Keep the list anchored when the user edits a query while
                    // pointing at a result from the previous search.
                    if stale {
                        ui.text(warning)
                            .text_sm()
                            .text_color(t.warning)
                            .truncate()
                            .tooltip(warning);
                    } else if narrow {
                        ui.text(format_args!(
                            "{} 条{}",
                            res.hits.len(),
                            if res.truncated { "+" } else { "" }
                        ))
                        .text_sm()
                        .muted()
                        .truncate()
                        .tooltip(format_args!(
                            "{} 条{} · {} ms",
                            res.hits.len(),
                            if res.truncated { "+" } else { "" },
                            res.elapsed_ms
                        ));
                    } else {
                        ui.text(format_args!(
                            "{} 条{} · {} ms",
                            res.hits.len(),
                            if res.truncated { "+" } else { "" },
                            res.elapsed_ms
                        ))
                        .text_sm()
                        .muted()
                        .truncate();
                    }
                });

            if !res.message.is_empty() {
                ui.text(&res.message).text_sm().muted();
            }

            let selected = self.session.selected_path.as_deref();
            let show_file_notes = self.session.annotations.left.show_file_notes;
            let file_hover = self.session.annotations.left.file_hover;
            let hover_delay = std::time::Duration::from_millis(
                self.session.annotations.left.file_hover_delay_ms.into(),
            );
            let clip_hint = self
                .dialogs
                .tree_clipboard
                .as_ref()
                .map(|c| (c.basename().to_owned(), c.cut));
            let stripe = t.surface.mix(t.foreground, 0.03);
            let archive = self.session.source_revision;
            #[cfg(any(windows, target_os = "macos"))]
            let drag_waker = ui.waker();
            let results = ui
                .list(res.hits.len())
                .row_height(t.row_height)
                .scrollbar_gutter()
                .fill();
            results.show(|ui, i| {
                let h = &res.hits[i];
                let is_sel = selected == Some(h.path.as_str());
                let bg = if i % 2 == 1 { stripe } else { t.surface };
                let st = Style::row()
                    .fill()
                    .px(6)
                    .gap(6)
                    .items_center()
                    .rounded(4)
                    .overflow_hidden()
                    .bg(bg);
                let (directory, filename) = h.path.rsplit_once('/').unwrap_or(("", &h.path));
                let icons = &self.media.row_icons;
                let preview = icons.get(&h.path);
                if preview.is_none()
                    && (!h.path.ends_with(".map") || show_file_notes && h.name.is_none())
                {
                    icons.queue_tree_visible(&mut visible_icons, &h.path);
                }
                let rarity = preview
                    .and_then(|p| p.rarity)
                    .and_then(|r| item_rarity_color(r, dark));
                let native_name = h
                    .name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .filter(|n| {
                        *n != filename
                            && !(n.starts_with('<') && n.ends_with('>') && n.contains("::"))
                    })
                    .or_else(|| preview?.name.as_deref());
                let display_note = if show_file_notes {
                    self.session
                        .annotations
                        .combine_file_note(&h.path, native_name.map(str::to_owned))
                } else {
                    None
                };
                ui.key((archive, &h.path), |ui| {
                    let st = super::menu_target(ui, st, is_sel);
                    let (_, resp) = ui
                        .container(st)
                        .hover(|s| {
                            if is_sel {
                                s
                            } else {
                                s.bg(t.surface.mix(t.accent, 0.10))
                            }
                        })
                        .children_with_response(|ui| {
                            row_icons::render_icon(
                                ui,
                                preview.and_then(|p| p.bitmap.as_ref()),
                                filename,
                            );
                            if let Some(grade) = preview.and_then(|p| p.grade) {
                                ui.badge(grade);
                            }
                            let label_color = rarity
                                .or_else(|| file_extension_color(filename, dark))
                                .unwrap_or(t.foreground);
                            file_row_label(
                                ui,
                                FileRowDisplay {
                                    file: filename,
                                    folded_suffix: None,
                                    note: display_note.as_deref(),
                                    file_color: label_color,
                                    note_color: rarity.unwrap_or_else(|| tree_note_color(&t)),
                                    code: preview.and_then(|p| p.code),
                                    directory,
                                },
                            );
                        });
                    #[cfg(any(windows, target_os = "macos"))]
                    self.archive_drags.entry(
                        ui,
                        &resp,
                        self.session.source.as_ref(),
                        &h.path,
                        &drag_waker,
                    );
                    let visual_ok = self.session.source_kind_label != "NPK封包"
                        && self.game_data.supports_visual_path(&h.path);
                    let can_edit_tree = self.session.source_can_edit_tree;
                    let menu = ui.context_menu(&resp).children(|ui| {
                        if visual_ok
                            && ui
                                .menu_item("在可视化中打开")
                                .icon(IconName::Table)
                                .clicked()
                        {
                            open_visual = Some(h.path.clone());
                        }
                        if ui.menu_item("复制完整路径").icon(IconName::Copy).clicked() {
                            ui.copy_text(&h.path);
                            ui.toast("已复制封包内完整路径");
                        }
                        if let Some(hit) =
                            self.dialogs.lst_code_cache.lookup(&self.session, &h.path)
                        {
                            if ui
                                .menu_item(format!("复制 lst ID ({})", hit.code))
                                .icon(IconName::Hash)
                                .clicked()
                            {
                                tree_action = Some(TreeContextAction::CopyLstId(
                                    hit.code,
                                    hit.lst_path.clone(),
                                ));
                            }
                            if !hit.extra_codes.is_empty()
                                && ui
                                    .menu_item(format!(
                                        "复制全部 lst ID ({})",
                                        hit.formatted_codes()
                                    ))
                                    .icon(IconName::Hash)
                                    .clicked()
                            {
                                tree_action = Some(TreeContextAction::CopyLstAllIds(
                                    hit.all_codes(),
                                    hit.lst_path,
                                ));
                            }
                        }
                        let locate_clicked = ui
                            .menu_item("打开并在目录树中定位")
                            .icon(IconName::Locate)
                            .clicked();
                        ui.menu_separator();
                        ui.submenu("文件操作")
                            .icon(IconName::Files)
                            .disabled(!can_edit_tree)
                            .children(|ui| {
                                if ui
                                    .menu_item("新建同目录文件…")
                                    .icon(IconName::FilePlus)
                                    .clicked()
                                {
                                    tree_action = Some(TreeContextAction::CreateFile {
                                        dir: directory.to_owned(),
                                    });
                                }
                                if ui
                                    .menu_item("重命名 / 移动…")
                                    .icon(IconName::Edit)
                                    .clicked()
                                {
                                    tree_action = Some(TreeContextAction::RenameOrMove {
                                        path: h.path.clone(),
                                        is_dir: false,
                                    });
                                }
                                if ui.menu_item("克隆为新文件…").icon(IconName::Copy).clicked()
                                {
                                    tree_action = Some(TreeContextAction::CloneFile {
                                        path: h.path.clone(),
                                    });
                                }
                                ui.menu_separator();
                                if ui.menu_item("复制条目").icon(IconName::Copy).clicked() {
                                    tree_action = Some(TreeContextAction::CopyItem {
                                        path: h.path.clone(),
                                        is_dir: false,
                                    });
                                }
                                if ui.menu_item("剪切条目").icon(IconName::Scissors).clicked() {
                                    tree_action = Some(TreeContextAction::CutItem {
                                        path: h.path.clone(),
                                        is_dir: false,
                                    });
                                }
                                if let Some((clip_name, cut)) = &clip_hint {
                                    let label = if *cut {
                                        format!("移动粘贴「{clip_name}」到同目录…")
                                    } else {
                                        format!("粘贴「{clip_name}」到同目录…")
                                    };
                                    if ui.menu_item(label).icon(IconName::Clipboard).clicked() {
                                        tree_action = Some(TreeContextAction::PasteInto {
                                            target_dir: directory.to_owned(),
                                        });
                                    }
                                }
                                ui.menu_separator();
                                if ui
                                    .menu_item("删除文件…")
                                    .icon(IconName::Trash)
                                    .danger()
                                    .clicked()
                                {
                                    tree_action = Some(TreeContextAction::Delete {
                                        path: h.path.clone(),
                                        is_dir: false,
                                    });
                                }
                            });
                        locate_clicked
                    });
                    let locate = super::track_menu(ui, menu).unwrap_or_default();
                    if file_hover != FileHover::Off {
                        let title = display_note.as_deref().unwrap_or(filename);
                        ui.tooltip_with(
                            &resp,
                            format_args!("{title}\n{}\n{} 字节", h.path, h.size),
                        )
                        .side(Side::Right)
                        .delay(hover_delay)
                        .children(|ui| {
                            ui.text(title).font_medium();
                            skill_hint(ui, preview, file_hover);
                            ui.text(&h.path).mono();
                            render_code(ui, preview.and_then(|p| p.code));
                            ui.text(format_args!("{} 字节", format_count(h.size)))
                                .muted();
                        });
                    }
                    if resp.clicked() || locate {
                        // A filename-only hit has no corresponding text to find in the editor.
                        let req = &search.request;
                        let highlight = match req.kind {
                            SearchKind::String | SearchKind::Script => true,
                            SearchKind::Name => h.name.as_deref().is_some_and(|name| {
                                crate::core::text::search::KeywordMatcher::new(
                                    &req.keyword,
                                    req.start_match,
                                    req.use_like,
                                )
                                .matches(name)
                            }),
                            _ => false,
                        };
                        let query = (!locate && highlight).then(|| search.request.keyword.clone());
                        pick = Some((h.path.clone(), query, locate));
                    }
                });
            });
        }

        self.media.row_icons.collect_visible(visible_icons);
        if batch {
            self.open_search_batch(ui);
        }
        if export_hits {
            self.export_search_results(ui);
        }
        if let Some(path) = open_visual {
            if self.has_unapplied_edits() {
                ui.toast("请先应用或放弃当前脚本修改");
            } else {
                self.game_data.open_path_in_visual(&path);
            }
        }
        if copy_all_paths && let Some(search) = &self.session.search_result {
            let text: String = search
                .outcome
                .hits
                .iter()
                .map(|h| h.path.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let count = search.outcome.hits.len();
            ui.copy_text(&text);
            ui.toast(format!("已复制 {count} 条命中路径"));
        }
        if copy_all_ids
            && let Some(search) = &self.session.search_result
            && let Some(src) = self.session.source_clone()
            && let Ok(guard) = src.read()
        {
            let ids: Vec<String> = search
                .outcome
                .hits
                .iter()
                .filter_map(|h| {
                    guard
                        .lookup_lst_code(&h.path)
                        .map(|hit| hit.code.to_string())
                })
                .collect();
            if ids.is_empty() {
                ui.toast("当前搜索结果中没有已登记的 lst ID");
            } else {
                let count = ids.len();
                ui.copy_text(ids.join("\n"));
                ui.toast(format!("已复制 {count} 个已登记 lst ID"));
            }
        }
        if let Some(action) = tree_action {
            self.handle_tree_context_action(ui, action);
        }
        if clear_search {
            // Opening a hit should not take over manual browsing. Explicit
            // "locate in tree" still exits through locate_current_file instead.
            self.tree_reveal = TreeReveal::Idle;
            self.jobs.discard_search_result();
            self.session.search_result = None;
        }
        if let Some((p, query, locate)) = pick {
            if locate {
                if self.session.selected_path.as_deref() != Some(p.as_str()) {
                    self.activate_document_tab(&p);
                }
                if self.session.selected_path.as_deref() == Some(p.as_str()) {
                    self.locate_current_file();
                }
            } else {
                self.navigate_to(&p, 0);
                if let Some(query) = query {
                    self.active_tab = 0;
                    let is_script = self
                        .session
                        .search_result
                        .as_ref()
                        .is_some_and(|r| r.request.kind == SearchKind::Script);
                    if is_script
                        && let Some((tag, is_missing)) =
                            crate::core::archive::search::extract_query_tag(&query)
                    {
                        if !is_missing {
                            self.editor.highlight_query(tag);
                        }
                    } else {
                        self.editor.highlight_query(&query);
                    }
                }
            }
        }
    }

    fn render_pinned_shortcuts(&mut self, ui: &mut Ui<'_>) {
        if !self.session.annotations.left.show_pinned
            || self.session.annotations.left.pinned_paths.is_empty()
        {
            return;
        }
        let t = ui.theme();
        let mut pin_open_file: Option<String> = None;
        let mut pin_open_dir: Option<String> = None;
        let mut unpin_path: Option<String> = None;

        let mut hovered_icons = Vec::new();
        let pin_box = Style::column()
            .w_fill()
            .p(6)
            .gap(3)
            .rounded(t.radius_sm)
            .border(1, t.border)
            .bg(t.background);
        ui.container(pin_box).children(|ui| {
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.row().items_center().gap(4).children(|ui| {
                        ui.icon(IconName::MapPin).size(12).text_color(t.accent);
                        ui.text("常用置顶").text_sm().font_medium().muted();
                    });
                    ui.text(format_args!(
                        "{}",
                        self.session.annotations.left.pinned_paths.len()
                    ))
                    .text_sm()
                    .muted();
                });
            for p in &self.session.annotations.left.pinned_paths {
                // Pins are normalized without leading slashes. Use the actual archive
                // key for previews and navigation, retaining the stored key to unpin.
                let file_path = self.session.tree.as_ref().and_then(|tree| {
                    if tree.contains_file(p) {
                        Some(Cow::Borrowed(p.as_str()))
                    } else {
                        tree.file_path_or_rooted(p.clone()).map(Cow::Owned)
                    }
                });
                let is_file = file_path.is_some();
                let archive_path = file_path.as_deref().unwrap_or(p);
                let short = p.rsplit('/').next().unwrap_or(p);
                let custom_note: Option<Cow<'_, str>> = if is_file {
                    if self.session.annotations.left.show_file_notes {
                        let native = self
                            .session
                            .file_name_cache
                            .get(archive_path)
                            .and_then(|opt| opt.as_deref())
                            .or_else(|| {
                                self.media
                                    .row_icons
                                    .get(archive_path)
                                    .and_then(|entry| entry.name.as_deref())
                            })
                            .filter(|n| {
                                !n.is_empty()
                                    && *n != short
                                    && !(n.starts_with('<') && n.ends_with('>') && n.contains("::"))
                            })
                            .map(str::to_owned);
                        self.session
                            .annotations
                            .combine_file_note(p, native)
                            .map(Cow::Owned)
                    } else {
                        None
                    }
                } else {
                    self.session.resolve_tree_dir_note(p).map(Cow::Borrowed)
                };
                let row_st = Style::row()
                    .w_fill()
                    .px(4)
                    .py(2)
                    .gap(4)
                    .items_center()
                    .rounded(4)
                    .overflow_hidden();
                let selected =
                    is_file && self.session.selected_path.as_deref() == Some(archive_path);
                let row_st = if selected {
                    row_st.bg(t.surface.mix(t.accent, SELECTED_ROW_ACCENT_MIX))
                } else {
                    row_st
                };
                ui.container(row_st)
                    .hover(|s| {
                        if selected {
                            s
                        } else {
                            s.bg(t.surface.mix(t.accent, 0.10))
                        }
                    })
                    .children(|ui| {
                        let (_, resp) = ui
                            .row()
                            .fill()
                            .gap(5)
                            .items_center()
                            .overflow_hidden()
                            .children_with_response(|ui| {
                                ui.icon(if is_file {
                                    IconName::File
                                } else {
                                    IconName::Folder
                                })
                                .size(12);
                                ui.text(short).truncate().layout_priority(2.0);
                                if let Some(note) = custom_note.as_deref() {
                                    ui.text(format!("— {note}")).text_sm().muted().truncate();
                                }
                            });
                        let left = &self.session.annotations.left;
                        if left.file_hover != FileHover::Off && resp.hovered() {
                            if is_file
                                && left.file_hover == FileHover::Detailed
                                && p.ends_with(".skl")
                            {
                                self.media
                                    .row_icons
                                    .queue_visible(&mut hovered_icons, archive_path);
                            }
                            ui.tooltip_with(&resp, p)
                                .side(Side::Right)
                                .delay(std::time::Duration::from_millis(
                                    left.file_hover_delay_ms.into(),
                                ))
                                .children(|ui| {
                                    if let Some(note) = custom_note.as_deref() {
                                        ui.text(note).font_medium();
                                    }
                                    skill_hint(
                                        ui,
                                        self.media.row_icons.get(archive_path),
                                        left.file_hover,
                                    );
                                    ui.text(archive_path);
                                });
                        }
                        if resp.clicked() {
                            if is_file {
                                pin_open_file = Some(archive_path.to_owned());
                            } else {
                                pin_open_dir = Some(p.clone());
                            }
                        }
                        if icon_btn(ui, "取消置顶", IconName::Close, "取消置顶") {
                            unpin_path = Some(p.clone());
                        }
                    });
            }
        });

        self.media.row_icons.collect_visible(hovered_icons);
        if let Some(f) = pin_open_file {
            self.navigate_to(&f, 0);
        }
        if let Some(d) = pin_open_dir {
            self.locate_tree_directory(&d);
            ui.request_repaint();
        }
        if let Some(p) = unpin_path {
            match self.session.toggle_pin_path(&p) {
                Ok((_, msg)) | Err(msg) => {
                    ui.toast(msg);
                }
            }
        }
    }

    fn render_tag_dictionary(&mut self, ui: &mut Ui<'_>, open_studio_tab: &mut Option<usize>) {
        let t = ui.theme();
        ui.row().w_fill().gap(6).items_center().children(|ui| {
            if ui
                .text_input(&mut self.tag_filter)
                .placeholder("过滤标签名或书签…")
                .response()
                .focused()
            {
                self.editor.suppress_canvas_commands();
            }
        });

        let query = self.tag_filter.trim();
        let prefer_native = self.session.annotations.right.prefer_native_comments;
        let index = &self.session.tag_index;
        let present_len = index.present_tags.len();
        if query.is_empty() {
            self.tag_filter_cache = None;
        } else if self.tag_filter_cache.as_ref().is_none_or(|cache| {
            !cache.query.eq_ignore_ascii_case(query)
                || cache.tag_count != present_len
                || cache.prefer_native != prefer_native
        }) {
            let query = query.to_ascii_lowercase();
            let indices = index
                .present_tags
                .iter()
                .enumerate()
                .filter_map(|(i, tag)| {
                    if tag.contains(&query) {
                        return Some(i);
                    }
                    self.session
                        .tag_store
                        .resolve_single(&index.version_key, tag, &index.native_comments)
                        .primary_comment_with_pref(prefer_native)
                        .is_some_and(|comment| comment.to_ascii_lowercase().contains(&query))
                        .then_some(i)
                })
                .collect();
            self.tag_filter_cache = Some(TagFilter {
                query,
                tag_count: present_len,
                prefer_native,
                indices,
            });
        }
        let filtered = self.tag_filter_cache.as_ref();
        let filtered_len = filtered.map_or(present_len, |cache| cache.indices.len());

        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .children(|ui| {
                if filtered.is_none() {
                    ui.text("标签索引").font_medium().text_sm().muted();
                } else if ui.badge("已筛选").closable().closed() {
                    self.tag_filter.clear();
                    ui.request_repaint();
                }
                ui.text(format_args!("{filtered_len}/{present_len}"))
                    .text_sm()
                    .muted();
            });

        let mut clicked_tag: Option<(String, bool)> = None;
        let mut edit_tag: Option<String> = None;
        let stripe = t.surface.mix(t.foreground, 0.03);
        let tags = ui.list(filtered_len).row_height(t.row_height).fill();
        tags.show(|ui, i| {
            let tag_norm = &index.present_tags[filtered.map_or(i, |cache| cache.indices[i])];
            let resolved = self.session.tag_store.resolve_single(
                &self.session.tag_index.version_key,
                tag_norm,
                &self.session.tag_index.native_comments,
            );
            let bg = if i % 2 == 1 { stripe } else { t.surface };
            let st = Style::row()
                .fill()
                .px(6)
                .gap(4)
                .items_center()
                .rounded(4)
                .overflow_hidden()
                .bg(bg);
            ui.key(tag_norm, |ui| {
                let st = super::menu_target(ui, st, false);
                let mut menu = None;
                ui.container(st)
                    .hover(|s| s.bg(t.surface.mix(t.accent, 0.10)))
                    .children(|ui| {
                        let (_, resp) = ui
                            .row()
                            .fill()
                            .gap(6)
                            .items_center()
                            .overflow_hidden()
                            .children_with_response(|ui| {
                                ui.text(format_args!("[{tag_norm}]"))
                                    .mono()
                                    .truncate()
                                    .layout_priority(2.0);
                                if let Some(cmt) = resolved
                                    .primary_comment_with_pref(prefer_native)
                                    .and_then(|c| clean_bookmark_summary(c, 20))
                                {
                                    ui.text(cmt).text_sm().muted().truncate();
                                } else if let Some(nat) = resolved.native_comments.first() {
                                    ui.text(format_args!(
                                        "[{}] {}",
                                        nat.lang,
                                        truncate_chars(&nat.text, 16)
                                    ))
                                    .text_sm()
                                    .muted()
                                    .truncate();
                                }
                            });
                        if resp.hovered() {
                            let comment = resolved
                                .primary_comment_with_pref(prefer_native)
                                .or_else(|| {
                                    resolved.native_comments.first().map(|n| n.text.as_str())
                                });
                            ui.tooltip_with(&resp, format_args!("[{tag_norm}]"))
                                .side(Side::Right)
                                .children(|ui| {
                                    ui.text(format_args!("[{tag_norm}]")).mono();
                                    if let Some(comment) = comment {
                                        ui.text(comment);
                                    }
                                });
                        }
                        menu = ui.context_menu(&resp).children(|ui| {
                            if ui
                                .menu_item("在当前封包搜索此标签")
                                .icon(IconName::Search)
                                .clicked()
                            {
                                clicked_tag = Some((tag_norm.clone(), false));
                            }
                            if ui
                                .menu_item("搜索缺失此标签的脚本")
                                .icon(IconName::Search)
                                .clicked()
                            {
                                clicked_tag = Some((tag_norm.clone(), true));
                            }
                            if ui.menu_item("编辑标签书签…").icon(IconName::Edit).clicked()
                            {
                                edit_tag = Some(tag_norm.clone());
                            }
                            ui.menu_separator();
                            if ui
                                .menu_item("打开书签管理与 JSON 导入导出…")
                                .icon(IconName::Bookmark)
                                .clicked()
                            {
                                *open_studio_tab = Some(0);
                            }
                        });
                        if resp.clicked() {
                            clicked_tag = Some((tag_norm.clone(), false));
                        }
                        if icon_btn(
                            ui,
                            "编辑书签",
                            IconName::Edit,
                            &format!("编辑 [{tag_norm}] 书签注释"),
                        ) {
                            edit_tag = Some(tag_norm.clone());
                        }
                    });
                super::track_menu(ui, menu);
            });
        });

        if let Some(tag_norm) = edit_tag {
            self.open_tag_bookmark_editor(ui, tag_norm);
        } else if let Some((tag_norm, missing)) = clicked_tag {
            self.session.search_layers.clear();
            self.session.search_kind_idx = 4;
            self.session.search_text = if missing {
                format!("![{tag_norm}]")
            } else {
                format!("[{tag_norm}]")
            };
            self.start_search_background(ui);
        }
    }
}

#[cfg(test)]
mod click_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ThemeId;

    fn luminance(color: Color) -> f32 {
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    }

    #[test]
    fn primary_button_text_stays_readable_in_all_states() {
        for id in ThemeId::ALL {
            let theme = id.cpui_theme(false);
            let fg = luminance(theme.accent_foreground);
            for bg in [theme.accent, theme.accent_hover, theme.accent_active] {
                let bg = luminance(bg);
                let contrast = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
                assert!(contrast >= 4.5, "{id:?}: {contrast:.2}:1");
            }
        }
    }

    #[test]
    fn redundant_file_code_matches_only_exact_numeric_stems() {
        assert!(redundant_file_code("101040018.equ", 101040018));
        assert!(redundant_file_code("00001.qst", 1));
        assert!(!redundant_file_code("101040018.equ", 101040019));
        assert!(!redundant_file_code("beamswd_oldjuno.equ", 28252));
        assert!(!redundant_file_code("+1.equ", 1));
        assert!(!redundant_file_code(".equ", 0));
    }

    #[test]
    fn tree_file_colors_have_readable_contrast_in_each_theme() {
        for id in ThemeId::ALL {
            let theme = id.cpui_theme(false);
            let dark = id.is_dark();
            let colors = ["test.str", "test.lst"]
                .into_iter()
                .map(|label| file_extension_color(label, dark).unwrap())
                .chain([folder_color(&theme), tree_note_color(&theme)])
                .chain((1..=8).map(|rarity| item_rarity_color(rarity, dark).unwrap()));
            for color in colors {
                for background in [
                    theme.surface,
                    theme.surface.mix(theme.accent, SELECTED_ROW_ACCENT_MIX),
                ] {
                    let fg = luminance(color);
                    let bg = luminance(background);
                    let contrast = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
                    assert!(contrast >= 4.5, "{id:?}: {color:?} has {contrast:.2}:1");
                }
            }
        }
    }
}
