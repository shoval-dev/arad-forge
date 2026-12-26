// SPDX-License-Identifier: GPL-3.0-only
//! Native OS file dialogs and modal confirmation / quick-edit dialogs.

use std::sync::Arc;

use cpui::{FileDialog, FileDialogOutcome, Ui};

use super::media::PngFrame;
use crate::core::archive::Rendered;
use crate::core::catalog::builtin_dir_note;
use crate::service::diagnostics::{count, io_fields};
use crate::service::mcp::render_pvf_skill_markdown;
use crate::ui::shell::{AradForgeApp, WindowDialogs};
use crate::ui::widgets::bookmark_file_type_select;

const SCOPE_OPTIONS: [(usize, &str); 2] = [(0, "全局 (*)"), (1, "仅当前封包")];

/// CPUI accepts only one native picker per window. Keep its payload until
/// that window reports a result (including cancel/unavailable) or closes.
pub(crate) enum NativePicker {
    Explorer(super::batch::Target),
    Open,
    Save,
    ExportFile(u64),
    ImportRaw(u64),
    ImagePacks,
    IndexCacheDir,
    Png(Arc<PngFrame>),
    ImportAnnotations { replace: bool },
    ExportAnnotations { full: bool },
    ExportSkill,
    // These views consume their own outcomes, but still share the window slot.
    View(&'static str),
}

impl WindowDialogs {
    pub(crate) fn pick(
        &mut self,
        ui: &mut Ui<'_>,
        dialog: FileDialog,
        picker: NativePicker,
    ) -> bool {
        if self.picker.is_some() {
            ui.toast("请先完成当前文件选择");
            return false;
        }
        self.picker_serial = self.picker_serial.wrapping_add(1);
        ui.show_file_dialog((ui.window(), self.picker_serial), dialog);
        self.picker = Some(picker);
        true
    }

    // The caller owns the view-specific action. Keep the completed key, not
    // a borrowed path or the serial of a picker opened later in this frame.
    pub(crate) fn view_outcome<'a>(
        &mut self,
        ui: &'a Ui<'_>,
        name: &str,
    ) -> Option<FileDialogOutcome<'a>> {
        let (_, serial) = self.view_result.take_if(|(view, _)| *view == name)?;
        ui.file_dialog_outcome((ui.window(), serial))
    }
}

impl AradForgeApp {
    // CPUI exposes open dialogs by key only. Both forwarded commands and
    // media-preview Escape handling must yield to the current window's modal.
    pub(crate) fn window_dialog_open(ui: &Ui<'_>) -> bool {
        [
            "confirm-close",
            "confirm-close-tabs",
            "confirm-replace-pvf",
            "workspace-recovery",
            "open-dropped-archive",
            "annotations-studio",
            "preview-annotations",
            "edit-tag",
            "edit-tree-note",
            super::tree_ops::MODAL,
            super::lst_check::LST_CHECK_SHEET,
            super::media::IMAGE_DIRECTORY_SHEET,
            "batch-edit",
            "navigation-palette",
            "pvf-compare",
            "world-drop-edit",
            "ai-assist",
            "diagnostics",
            "about",
        ]
        .into_iter()
        .any(|key| ui.is_dialog_open(key))
    }

    // --- Native file dialog triggers ---

    pub(crate) fn trigger_open_dialog(&mut self, ui: &mut Ui<'_>) {
        let dlg = FileDialog::open_file()
            .title("打开封包")
            .filter("PVF / NPK", &["pvf", "npk"])
            .filter("所有文件", &["*"]);
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::Open);
    }

    pub(crate) fn trigger_save_pvf_dialog(&mut self, ui: &mut Ui<'_>) {
        self.save_before(ui, None);
    }

    pub(crate) fn show_save_picker(&mut self, ui: &mut Ui<'_>) -> bool {
        let source = self.session.source_path();
        let name = source.as_deref().and_then(|p| p.file_stem()).map_or_else(
            || "Script".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        let dlg = FileDialog::save_file()
            .title("另存为 PVF")
            .file_name(format!("{name}_edited.pvf"))
            .filter("PVF 封包", &["pvf"]);
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::Save)
    }

    pub(crate) fn trigger_export_dialog(&mut self, ui: &mut Ui<'_>) {
        let short = self
            .session
            .selected_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .unwrap_or("export.bin");
        let default_name = match &self.session.rendered {
            Some(Rendered::Script { .. }) => format!("{short}.txt"),
            _ => short.to_owned(),
        };
        let dlg = FileDialog::save_file()
            .title("导出文件")
            .file_name(default_name);
        self.dialogs.window(ui.window()).pick(
            ui,
            dlg,
            NativePicker::ExportFile(self.session.media_revision),
        );
    }

    fn allow_raw_import(&self, ui: &mut Ui<'_>) -> bool {
        if self.jobs.is_saving() {
            ui.toast("正在另存封包，请完成后再导入");
            return false;
        }
        if self.has_drafts() {
            ui.toast("请先应用或放弃未应用的草稿，再导入文件");
            return false;
        }
        true
    }

    pub(crate) fn trigger_import_raw_dialog(&mut self, ui: &mut Ui<'_>) {
        if !self.allow_raw_import(ui) {
            return;
        }
        let dlg = FileDialog::open_file().title("导入并覆盖当前文件");
        self.dialogs.window(ui.window()).pick(
            ui,
            dlg,
            NativePicker::ImportRaw(self.session.media_revision),
        );
    }

    pub(crate) fn trigger_pick_image_packs_dialog(&mut self, ui: &mut Ui<'_>) {
        let mut dlg = FileDialog::open_folder().title("选择客户端 ImagePacks2 目录");
        if let Some(root) = self.session.media.packs_root() {
            dlg = dlg.directory(root);
        } else if let Some(p) = self.session.source_path()
            && let Some(parent) = p.parent()
        {
            dlg = dlg.directory(parent);
        }
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::ImagePacks);
    }

    pub(crate) fn trigger_pick_index_cache_dialog(&mut self, ui: &mut Ui<'_>) {
        let mut dlg = FileDialog::open_folder().title("选择索引缓存目录");
        let cfg = crate::core::game_data::IndexCacheConfig {
            enabled: true,
            custom_dir: self.prefs.index_cache_dir.clone(),
        };
        if let Some(dir) = crate::core::game_data::resolve_cache_status_for(&cfg).active_dir()
            && dir.is_dir()
        {
            dlg = dlg.directory(dir);
        }
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::IndexCacheDir);
    }

    pub(crate) fn trigger_export_png_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        frame: usize,
        image: Arc<PngFrame>,
    ) {
        let stem = self
            .session
            .selected_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .and_then(|n| n.split('.').next())
            .unwrap_or("frame");
        let name = format!("{stem}_f{frame}.png");
        let dlg = FileDialog::save_file()
            .title("导出 PNG 图像")
            .file_name(name)
            .filter("PNG 图像", &["png"]);
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::Png(image));
    }

    pub(crate) fn trigger_import_annotations_json(&mut self, ui: &mut Ui<'_>, replace: bool) {
        let title = if replace {
            "覆盖导入注释书签与便利性配置 (JSON)"
        } else {
            "合并导入注释书签与便利性配置 (JSON)"
        };
        let dlg = FileDialog::open_file()
            .title(title)
            .filter("JSON 注释与配置", &["json"])
            .filter("所有文件", &["*"]);
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::ImportAnnotations { replace });
    }

    pub(crate) fn trigger_export_annotations_json(&mut self, ui: &mut Ui<'_>, full_library: bool) {
        let (title, name) = if full_library {
            (
                "导出完整 PVF 书签库与配置 (JSON)",
                "arad-forge-bookmarks-full.json",
            )
        } else {
            (
                "导出自定义注释与便利性配置 (JSON)",
                "arad-forge-annotations.json",
            )
        };
        let dlg = FileDialog::save_file()
            .title(title)
            .file_name(name)
            .filter("JSON 文件", &["json"]);
        self.dialogs.window(ui.window()).pick(
            ui,
            dlg,
            NativePicker::ExportAnnotations { full: full_library },
        );
    }

    pub(crate) fn trigger_export_skill_md_dialog(&mut self, ui: &mut Ui<'_>) {
        let dlg = FileDialog::save_file()
            .title("导出 AradForge PVF Skill 规范 (SKILL.md)")
            .file_name("SKILL.md")
            .filter("Markdown Skill", &["md"]);
        self.dialogs
            .window(ui.window())
            .pick(ui, dlg, NativePicker::ExportSkill);
    }

    // --- Native file dialog result handlers ---

    pub(crate) fn handle_file_dialog_results(&mut self, ui: &mut Ui<'_>) {
        let window = self.dialogs.window(ui.window());
        window.view_result = None;
        if ui.input().file_dialog.is_none() && ui.input().file_dialog_unavailable.is_none() {
            return;
        }
        // Match the window and request before taking its payload. Even two
        // exports of the same document must not accept each other's results.
        let Some(outcome) = ui.file_dialog_outcome((ui.window(), window.picker_serial)) else {
            return;
        };
        let Some(picker) = window.picker.take() else {
            return;
        };
        let chosen = match outcome {
            FileDialogOutcome::Chosen(paths) if !paths.is_empty() => Some(paths),
            FileDialogOutcome::Unavailable if !matches!(picker, NativePicker::View(_)) => {
                ui.toast("无法打开文件对话框，请重试");
                None
            }
            _ => None,
        };
        if let NativePicker::Explorer(target) = picker {
            if let Some(paths) = chosen {
                let files = paths.to_vec();
                self.start_transfer(ui, target, files);
            }
            return;
        }
        let path = match chosen {
            Some([path]) => Some(path),
            _ => None,
        };
        match (picker, path) {
            (NativePicker::View(name), _) => {
                window.view_result = Some((name, window.picker_serial))
            }
            // Cancellation and an unavailable picker must release the save guard.
            (NativePicker::Save, dest) => {
                let path = dest.cloned();
                self.save_chosen(ui, path);
            }
            (_, None) | (NativePicker::Explorer(_), _) => (),
            (NativePicker::Open, Some(p)) => {
                let path = p.clone();
                self.start_open_background(ui, path);
            }
            // Reloading the same path also replaces the selection revision.
            (NativePicker::ExportFile(revision) | NativePicker::ImportRaw(revision), _)
                if revision != self.session.media_revision =>
            {
                ui.toast("当前文件已切换或重新加载，操作已取消，请重新选择文件");
            }
            (NativePicker::ExportFile(_), Some(p)) => {
                let result = self.session.export_selected(p);
                self.diagnostics.outcome("file.export", result.is_ok(), []);
                match result {
                    Ok(msg) | Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            (NativePicker::ImportRaw(_), Some(p)) => {
                let p = p.clone();
                if !self.allow_raw_import(ui) {
                    return;
                }
                let result = self.session.import_raw_bytes(&p);
                self.diagnostics
                    .outcome("file.import_raw", result.is_ok(), []);
                match result {
                    Ok((msg, doc)) => {
                        self.sync_editor_document(doc);
                        ui.toast(msg);
                    }
                    Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            (NativePicker::ImagePacks, Some(p)) => {
                let result = self.session.mount_image_packs(p);
                let packs = result.as_ref().ok().and(self.session.media.packs());
                self.diagnostics.outcome(
                    "media.mount_packs",
                    result.is_ok(),
                    packs.map(|packs| ("npks", count(packs.npk_count()))),
                );
                match result {
                    Ok((resolved, msg)) => {
                        self.prefs.image_packs_dir = resolved.display().to_string();
                        self.save_prefs();
                        self.media.hover_cache = None;
                        self.media.viewer.invalidate_bitmap();
                        self.game_data.invalidate_icon();
                        ui.toast(msg);
                    }
                    Err(err) => {
                        ui.toast(err);
                    }
                }
            }
            (NativePicker::IndexCacheDir, Some(p)) => {
                let raw = p.display().to_string();
                let archive_path = self.session.source_path();
                let archive_parent = archive_path.as_deref().and_then(std::path::Path::parent);
                match crate::core::game_data::validate_custom_cache_dir(&raw, archive_parent) {
                    Ok(Some(resolved)) => {
                        let text = resolved.display().to_string();
                        self.prefs.index_cache_dir = text.clone();
                        let studio = &mut self.dialogs.window(ui.window()).studio;
                        studio.cache_dir_input = text;
                        studio.cache_dir_synced = true;
                        studio.cache_usage = None;
                        self.sync_index_cache_config();
                        ui.toast("已更新索引缓存目录");
                    }
                    Ok(None) => {}
                    Err(err) => {
                        ui.toast(err);
                    }
                }
            }
            (NativePicker::Png(frame), Some(p)) => {
                let result =
                    self.session
                        .export_rgba_as_png(p, frame.width, frame.height, &frame.rgba);
                self.diagnostics
                    .outcome("media.export_png", result.is_ok(), []);
                match result {
                    Ok(msg) | Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            (NativePicker::ImportAnnotations { replace }, Some(p)) => {
                let path = p.clone();
                self.preview_import(ui, &path, replace);
            }
            (NativePicker::ExportAnnotations { full }, Some(p)) => {
                let result = self.session.export_annotations_json(p, full);
                self.diagnostics
                    .outcome("annotations.export", result.is_ok(), []);
                match result {
                    Ok(msg) | Err(msg) => {
                        ui.toast(msg);
                    }
                }
            }
            (NativePicker::ExportSkill, Some(p)) => {
                let result = std::fs::write(p, render_pvf_skill_markdown().as_bytes());
                self.diagnostics.outcome(
                    "mcp.skill_export",
                    result.is_ok(),
                    result.as_ref().err().into_iter().flat_map(io_fields),
                );
                match result {
                    Ok(()) => {
                        self.session
                            .logs
                            .push(format!("[Skill] 已导出 {}", p.display()));
                        ui.toast(format!("已导出 SKILL.md：{}", p.display()));
                    }
                    Err(e) => {
                        ui.toast(format!("导出 SKILL.md 失败：{e}"));
                    }
                }
            }
        }
    }

    // --- Modal confirmation & quick-edit dialogs ---

    /// Enhanced quick inline tag bookmark editor dialog (multiline + version scope + file extension).
    pub(crate) fn render_edit_tag_dialog(&mut self, ui: &mut Ui<'_>) {
        let dialogs = self.dialogs.window(ui.window());
        let Some(tag_name) = dialogs.editing_tag.take() else {
            return;
        };
        let vk = &self.session.tag_index.version_key;
        let mut do_save = false;
        let mut do_clear = false;
        let mut do_close = false;

        ui.dialog("edit-tag")
            .title("编辑 PVF 标签书签")
            .children(|ui| {
                ui.column().w_fill().gap(12).children(|ui| {
                    ui.flow()
                        .w_fill()
                        .justify_between()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            ui.text(format_args!("[{tag_name}]")).mono().font_semibold();
                            if !vk.is_empty() {
                                ui.text(format_args!("当前封包：{vk}"))
                                    .w(224)
                                    .text_sm()
                                    .muted()
                                    .truncate()
                                    .tooltip(vk);
                            }
                        });
                    ui.flow().w_fill().gap(12).items_center().children(|ui| {
                        ui.column().gap(4).children(|ui| {
                            ui.text("生效范围").text_sm().muted();
                            ui.select(&mut dialogs.editing_tag_scope_idx, &SCOPE_OPTIONS)
                                .w(150)
                                .aria_label("生效范围");
                        });
                        ui.column().gap(4).children(|ui| {
                            ui.text("文件类型").text_sm().muted();
                            bookmark_file_type_select(ui, &mut dialogs.editing_tag_ext, 170.0);
                        });
                    });
                    ui.text_input(&mut dialogs.editing_tag_comment)
                        .aria_label("书签注释")
                        .placeholder("输入自定义书签（支持多行，留空恢复默认）…")
                        .multiline(4)
                        .w_fill();
                    ui.row()
                        .w_fill()
                        .justify_between()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("恢复默认").ghost().small().clicked() {
                                do_clear = true;
                            }
                            ui.row().items_center().gap(8).children(|ui| {
                                if ui.button("取消").outline().clicked() {
                                    do_close = true;
                                }
                                if ui.button("保存").primary().clicked() {
                                    do_save = true;
                                }
                            });
                        });
                });
            });

        if do_save || do_clear {
            let scope = if dialogs.editing_tag_scope_idx == 0 || vk.is_empty() {
                "*".to_owned()
            } else {
                vk.clone()
            };
            let ext = dialogs.editing_tag_ext.as_deref();
            let comment = if do_clear {
                String::new()
            } else {
                std::mem::take(&mut dialogs.editing_tag_comment)
            };
            match self
                .session
                .save_tag_bookmark_scoped(&tag_name, &scope, ext, comment)
            {
                Ok((toast, doc)) => {
                    self.sync_editor_document(doc);
                    ui.toast(toast);
                }
                Err(err) => {
                    ui.toast(err);
                }
            }
            ui.close_dialog("edit-tag");
        } else if do_close {
            ui.close_dialog("edit-tag");
        } else if ui.is_dialog_open("edit-tag") {
            dialogs.editing_tag = Some(tag_name);
        }
    }

    /// Quick inline dialog triggered from right-clicking any folder or file in the left tree.
    pub(crate) fn render_edit_tree_note_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some((is_dir, full_path)) = self.dialogs.editing_tree_note.take() else {
            return;
        };
        let title = if is_dir {
            "编辑左侧目录备注"
        } else {
            "编辑左侧文件备注"
        };
        let base_default = if is_dir {
            builtin_dir_note(&full_path)
        } else {
            None
        };
        let mut do_save = false;
        let mut do_clear = false;
        let mut do_reset = false;
        let mut do_close = false;

        ui.dialog("edit-tree-note").title(title).children(|ui| {
            ui.column().w_fill().gap(12).children(|ui| {
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text(&full_path).w_fill().mono().text_sm().selectable();
                    if let Some(base) = base_default {
                        ui.text(format_args!("基础默认：{base}")).text_sm().muted();
                    }
                });
                let note = ui
                    .text_input(&mut self.dialogs.editing_tree_note_text)
                    .placeholder("输入自定义备注（支持任意语言，留空即隐藏/清除）…")
                    .w_fill()
                    .response();
                ui.focus_on_open(&note);
                if note.submitted() {
                    do_save = true;
                }
                ui.flow()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.row().items_center().gap(4).children(|ui| {
                            if ui
                                .button(if base_default.is_some() {
                                    "隐藏备注"
                                } else {
                                    "清除备注"
                                })
                                .ghost()
                                .small()
                                .clicked()
                            {
                                do_clear = true;
                            }
                            if base_default.is_some()
                                && ui.button("恢复默认").ghost().small().clicked()
                            {
                                do_reset = true;
                            }
                        });
                        ui.row().items_center().gap(8).children(|ui| {
                            if ui.button("取消").outline().clicked() {
                                do_close = true;
                            }
                            if ui.button("保存").primary().clicked() {
                                do_save = true;
                            }
                        });
                    });
            });
        });

        if do_reset {
            match self.session.reset_dir_note_to_default(&full_path) {
                Ok(msg) | Err(msg) => {
                    ui.toast(msg);
                }
            }
            ui.close_dialog("edit-tree-note");
        } else if do_save || do_clear {
            let text = if do_clear {
                String::new()
            } else {
                std::mem::take(&mut self.dialogs.editing_tree_note_text)
            };
            let res = if is_dir {
                self.session.set_dir_note(&full_path, &text)
            } else {
                self.session.set_file_note(&full_path, &text)
            };
            match res {
                Ok(msg) | Err(msg) => {
                    ui.toast(msg);
                }
            }
            ui.close_dialog("edit-tree-note");
        } else if do_close {
            ui.close_dialog("edit-tree-note");
        } else if ui.is_dialog_open("edit-tree-note") {
            self.dialogs.editing_tree_note = Some((is_dir, full_path));
        }
    }
}
