// SPDX-License-Identifier: GPL-3.0-only
//! Capture representative UI states without opening a desktop window.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use arad_forge::{
    core::{archive::Source, media::encode_rgba_png, text::EncodingChoice},
    service::{EditOutcome, UserPrefs},
    ui::{
        AradForgeApp, ThemeId, default_keymap,
        widgets::{HoverTarget, code_editor::MediaHoverFrames},
    },
};
use cpui::{App, Context, Key, Offscreen, Shortcut, TextScale, Theme, Window};

use super::{
    fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size, build_test_pack},
    media_audio::pcm_wav,
    ui_cash_shop::click,
    ui_offscreen::{control_bounds, memory_pvf, open_context_menu},
};

const SCRIPT: &str = "skill/swordman/ghostslash.skl";

#[test]
fn offscreen_nkpi_opens_editable_and_applies_tag_changes_with_ctrl_s() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("script.pvf");
    std::fs::write(&input, super::archive::nkpi_edit_fixture(false, true)).unwrap();
    let mut review = Review::new(dir.path(), ThemeId::ZedOneLight, (1280., 800., 1.));
    review
        .app
        .load_source_sync(Source::open(&input, EncodingChoice::Auto).unwrap());
    review.app.select_file("script.skl");
    review.frame();
    let original = review.app.editor.text();
    let raw = review.app.session.selected_raw.clone();
    assert!(original.starts_with("#PVF_File"));
    assert!(review.app.session.is_script_editable);
    let changed = format!("{original}\n[required level]\n\t12\n");
    review.app.editor.replace_all_text(&changed, 1);
    review.frame();
    review.shortcut("ctrl-s");
    assert_eq!(review.app.session.history.cursor, 1);
    assert!(review.app.editor.text().contains("[required level]"));
    assert_eq!(review.app.session.selected_raw.len(), raw.len() + 10);
    review.app.editor.replace_all_text(&original, 1);
    review.frame();
    review.shortcut("ctrl-s");
    assert_eq!(review.app.session.history.cursor, 2);
    assert_eq!(review.app.session.selected_raw, raw);
    assert_eq!(review.app.editor.text(), original);
}

#[test]
fn offscreen_tag_editor_picker_and_scoped_replace() {
    const PATH: &str = "etc/tag-review.etc";
    const ORIGINAL: &str = "[first group]\r\n[type]\r\n200\r\n[/first group]\n[second group]\n[type]\r\n100\r200\n[/second group]\n";
    let temp = tempfile::tempdir().unwrap();
    let output = std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").map(PathBuf::from);
    let output = output.as_deref().unwrap_or(temp.path());
    std::fs::create_dir_all(output).unwrap();

    for (suffix, theme, size) in [
        ("wide", ThemeId::ZedOneLight, (1440., 900., 1.)),
        ("narrow", ThemeId::ZedOneLight, (960., 620., 1.5)),
    ] {
        let mut review = Review::new(output, theme, size);
        review.app.set_layout_preset(false, true);
        review.app.right_tab = 0;
        review
            .app
            .load_source_sync(memory_pvf(&[(PATH, ORIGINAL.as_bytes())]));
        review.app.select_file(PATH);
        review.shortcut("ctrl-shift-o");
        review.type_text("[type]");
        review.capture(
            &format!("tag-picker-{suffix}"),
            &["搜索词条", "[first group] · 200", "[second group] · 100"],
        );
        review.key(Key::Down);
        review.key(Key::Enter);
        assert_eq!(review.app.editor.caret().line, 5);

        review.context_menu_first_editor_row();
        review.capture(
            &format!("tag-actions-{suffix}"),
            &[
                "[first group]  L1",
                "选择词条值",
                "选择整段词条",
                "复制整段词条",
                "在此词条内替换…",
            ],
        );
        assert_eq!(review.app.editor.caret().line, 5);
        review.click("选择整段词条");
        assert_eq!(
            review.app.editor.cursor_snapshot().selected_text.as_deref(),
            Some("[first group]\n[type]\n200\n[/first group]")
        );
        review.app.editor.goto_line(5);
        review.context_menu_outline("[type]");
        review.click("选择词条值");
        assert_eq!(
            review.app.editor.cursor_snapshot().selected_text.as_deref(),
            Some("200")
        );
        review.context_menu_outline("[second group]");
        let frame = click(
            &mut review.ctx,
            &mut review.target,
            &mut review.app,
            "复制整段词条",
        );
        assert_eq!(
            frame.clipboard.as_deref(),
            Some("[second group]\n[type]\r\n100\r200\n[/second group]")
        );
        review.app.editor.goto_line(0);
        review.context_menu_outline("[second group]");
        review.click("在此词条内替换…");
        review.type_text("200");
        review.shortcut("ctrl-h");
        review.app.editor.find.replacement = "900".into();
        review.capture(
            &format!("tag-replace-{suffix}"),
            &[
                "查找文本",
                "替换文本",
                "替换此段全部",
                "词条范围 · [second group]  L5",
                "1/1",
            ],
        );
        review.click("替换此段全部");
        assert_eq!(
            review.app.editor.text(),
            ORIGINAL.replace("100\r200", "100\r900")
        );
        assert!(review.app.editor.undo());
        review.frame();
        assert_eq!(review.app.editor.text(), ORIGINAL);
        assert!(review.has("正文已变更，请重新选择要替换的词条"));
        assert!(review.app.editor.replace_all_matches(1).is_err());
    }
}

#[test]
fn offscreen_tag_editor_recognizes_values_and_rechecks_scope() {
    const PATH: &str = "etc/tag-boundaries.etc";
    const ORIGINAL: &str =
        "[parent] // header\r\n\t`a\n[not a tag]\r  b` // tail\n[child] 20\n[/parent]\n[tail] 20\n";
    let temp = tempfile::tempdir().unwrap();
    let mut review = Review::new(temp.path(), ThemeId::ZedOneLight, (1100., 720., 1.));
    review
        .app
        .load_source_sync(memory_pvf(&[(PATH, ORIGINAL.as_bytes())]));
    review.app.select_file(PATH);
    review.context_menu_first_editor_row();
    review.click("选择词条值");
    assert_eq!(
        review.app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("`a\n[not a tag]\n  b`")
    );

    review.context_menu_first_editor_row();
    review.click("在此词条内替换…");
    review.type_text("20");
    review.app.editor.find.replacement = "20".into();
    assert_eq!(review.app.editor.replace_all_matches(1).unwrap(), 0);
    assert!(!review.app.editor.is_dirty());

    review.app.editor.find.replacement = "30\r\n40".into();
    assert_eq!(review.app.editor.replace_all_matches(2).unwrap(), 1);
    assert_eq!(
        review.app.editor.text(),
        ORIGINAL.replace("[child] 20", "[child] 30\r\n40")
    );
    review.app.editor.find.query = "40".into();
    review.app.editor.find.replacement = "[/parent]".into();
    assert_eq!(review.app.editor.replace_all_matches(3).unwrap(), 1);
    let replaced = review.app.editor.text();
    assert!(review.app.editor.replace_all_matches(4).is_err());
    assert!(review.app.editor.undo());
    assert!(review.app.editor.undo());
    assert!(!review.app.editor.undo());
    assert_eq!(review.app.editor.text(), ORIGINAL);
    assert!(review.app.editor.redo());
    assert!(review.app.editor.redo());
    assert_eq!(review.app.editor.text(), replaced);

    review
        .app
        .editor
        .set_text("[first] 10 [second] 20\n[third] 30\n".into(), false);
    review.context_menu_first_editor_row();
    review.click("在此词条内替换…");
    assert!(!review.app.editor.find.open);
}

#[test]
fn offscreen_tag_picker_ranks_exact_tags_before_capped_results() {
    const PATH: &str = "etc/large-tag-list.etc";
    let mut script = String::new();
    for n in 0..120 {
        script.push_str(&format!("[type {n}]\n{n}\n"));
    }
    script.push_str("[type]\n999\n");
    let temp = tempfile::tempdir().unwrap();
    let mut review = Review::new(temp.path(), ThemeId::ZedOneLight, (1100., 720., 1.));
    review
        .app
        .load_source_sync(memory_pvf(&[(PATH, script.as_bytes())]));
    review.app.select_file(PATH);
    review.shortcut("ctrl-shift-o");
    review.type_text("[TYPE]");
    assert!(review.has("100+ 节"));
    assert!(review.has("999"));
    review.key(Key::Enter);
    review.frame();
    assert_eq!(review.app.editor.caret().line, 240);
    assert!(review.app.editor.has_focus());

    review.shortcut("ctrl-shift-o");
    review.type_text("[type]");
    for _ in 0..7 {
        review.key(Key::Down);
    }
    review.frame();
    assert!(review.has("[type 6]"));
    review.key(Key::Enter);
    assert_eq!(review.app.editor.caret().line, 12);

    review.shortcut("ctrl-shift-o");
    review.click("文件编辑器");
    assert!(review.has("搜索词条"));
    review.key(Key::Escape);
    review.frame();
    assert!(!review.has("搜索词条"));
    assert!(review.app.editor.has_focus());
}

#[test]
#[ignore = "requires ARAD_FORGE_TAG_REVIEW_CLIENTS and ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn real_pvf_tag_editor_review() {
    use arad_forge::core::archive::DecompileMode;
    use arad_forge::service::CheckOutcome;

    let roots = std::env::var_os("ARAD_FORGE_TAG_REVIEW_CLIENTS").expect("client directories");
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").expect("output"));
    std::fs::create_dir_all(&output).unwrap();
    let roots: Vec<_> = std::env::split_paths(&roots).collect();
    assert!(!roots.is_empty(), "no client directories");
    let ms = |time: Instant| 1e3 * time.elapsed().as_secs_f64();
    let mut failures = Vec::new();
    for (case, root) in roots.iter().enumerate() {
        let run = std::panic::catch_unwind(|| {
            let archive = root.join("Script.pvf");
            let start = Instant::now();
            let source = Source::open(&archive, EncodingChoice::Auto).unwrap();
            let open = ms(start);
            let entries = source.file_count();
            let kind = source.kind_label().to_owned();
            let size = archive.metadata().unwrap().len() as f64 / (1024. * 1024.);
            let mut candidates = [
                SCRIPT,
                "skill/swordman/upper.skl",
                "skill/swordman/guard.skl",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
            let tree = source.tree_index();
            for (prefix, ext) in [
                ("quest/", ".qst"),
                ("skill/", ".skl"),
                ("monster/", ".mob"),
                ("equipment/", ".equ"),
            ] {
                let mut count = 0;
                tree.visit_paths_under(prefix, &mut |path| {
                    if path.ends_with(ext)
                        && source
                            .entry_size(path)
                            .is_some_and(|bytes| (256..256 * 1024).contains(&bytes))
                    {
                        candidates.push(path.to_owned());
                        count += 1;
                    }
                    count < 12
                });
            }
            drop(tree);
            let mut review = Review::new(&output, ThemeId::ZedOneLight, (1440., 900., 1.));
            review.app.set_layout_preset(false, true);
            review.app.right_tab = 0;
            let start = Instant::now();
            review.app.load_source_sync(source);
            let install = ms(start);
            if review.app.session.source_is_nkpi && review.app.session.source_can_edit {
                assert_eq!(review.app.session.decompile_mode, DecompileMode::Compatible);
            } else {
                review.app.session.decompile_mode = DecompileMode::Compatible;
            }
            review.app.session.auto_links = false;
            let mut document = None;
            for path in candidates {
                let start = Instant::now();
                review.app.select_file(&path);
                let editor = &review.app.editor;
                let Some((section, row, value)) = editor.outline().iter().find_map(|section| {
                    if section.close.is_some() {
                        return None;
                    }
                    let head = &editor.lines()[section.line][section.col.end..];
                    let first_line = (!head.trim().is_empty()).then_some((section.line, head));
                    let value_rows = (section.line + 1..=section.end_line)
                        .map(|line| (line, editor.lines()[line].as_str()));
                    first_line
                        .into_iter()
                        .chain(value_rows)
                        .find_map(|(row, text)| {
                            let value = text.split_whitespace().next()?;
                            value.parse::<i32>().ok().map(|_| (section, row, value))
                        })
                }) else {
                    continue;
                };
                document = Some((
                    path,
                    section.norm.clone(),
                    section.line,
                    row,
                    value.to_owned(),
                    ms(start),
                ));
                break;
            }
            let (path, tag, line, row, value, select) =
                document.expect("a real script with a numeric tag");
            let start = Instant::now();
            review.frame();
            let first_frame = ms(start);
            let start = Instant::now();
            review.shortcut("ctrl-shift-o");
            let picker = ms(start);
            assert!(review.has("搜索词条"));
            let start = Instant::now();
            review.type_text(&tag);
            let filter = ms(start);
            review.capture(&format!("real-{:02}-picker", case + 1), &["搜索词条"]);
            review.key(Key::Enter);
            let writable = review.app.session.is_editable_file();
            let mut scoped_edit = false;
            if writable {
                let original = review.app.editor.text();
                let replacement = if value == "17" { "18" } else { "17" };
                let expected = review.app.editor.lines()[row].replacen(&value, replacement, 1);
                review.app.editor.goto_line(line);
                review.context_menu_outline(&format!("[{tag}]"));
                review.click("在此词条内替换…");
                review.type_text(&value);
                review.app.editor.find.replacement = replacement.into();
                review.capture(
                    &format!("real-{:02}-replace", case + 1),
                    &["查找文本", "替换此段全部"],
                );
                review.click("替换");
                assert_eq!(review.app.editor.lines()[row], expected);
                assert!(matches!(
                    review.app.session.syntax_check(&review.app.editor.text()),
                    CheckOutcome::Passed { .. }
                ));
                assert!(review.app.editor.undo());
                assert_eq!(review.app.editor.text(), original);
                scoped_edit = true;
            }
            let mut frame_times: Vec<_> = (0..21)
                .map(|_| {
                    let start = Instant::now();
                    review.frame();
                    ms(start)
                })
                .collect();
            frame_times.sort_unstable_by(f64::total_cmp);
            let start = Instant::now();
            review
                .app
                .session
                .mount_image_packs(&root.join("ImagePacks2"))
                .unwrap();
            let mount = ms(start);
            let packs = review
                .app
                .session
                .media
                .packs()
                .expect("mounted NPK library");
            let start = Instant::now();
            let sprites = packs.search_img_paths("", 12);
            let index = ms(start);
            assert!(!sprites.is_empty());
            assert!(
                sprites
                    .iter()
                    .any(|(img, _)| packs.read_img_blob(img).is_some())
            );
            println!(
                "REAL {:02}: {kind}, {size:.1} MiB, entries={entries} script={path} tag={tag:?} writable={writable} scoped_edit={scoped_edit} open_ms={open:.1} install_ms={install:.1} select_ms={select:.1} first_frame_ms={first_frame:.1} picker_ms={picker:.1} filter_ms={filter:.1} frame_p50_ms={:.1} frame_p95_ms={:.1} npks={} npk_unreadable={} npk_mount_ms={mount:.1} npk_index_ms={index:.1}",
                case + 1,
                frame_times[10],
                frame_times[19],
                packs.npk_count(),
                packs.failed_index_count()
            );
        });
        if run.is_err() {
            failures.push(case + 1);
            println!("REAL {:02}: FAILED", case + 1);
        }
    }
    assert!(failures.is_empty(), "failed client cases: {failures:?}");
}

struct Review<'a> {
    app: AradForgeApp,
    ctx: Context,
    target: Offscreen,
    output: &'a Path,
}

impl<'a> Review<'a> {
    fn new(output: &'a Path, theme: ThemeId, size: (f32, f32, f32)) -> Self {
        Self::with_density(output, theme, size, false)
    }

    fn with_density(
        output: &'a Path,
        theme: ThemeId,
        size: (f32, f32, f32),
        compact_ui: bool,
    ) -> Self {
        let mut prefs = UserPrefs {
            compact_ui,
            theme_id: theme.id_str().into(),
            ..Default::default()
        };
        for path in ["archives/Script.pvf", "resources/Sprite.npk"] {
            prefs.record_recent(path);
        }
        let app = AradForgeApp::with_prefs(prefs);
        let ctx = Context::new(app.current_cpui_theme());
        let mut review = Self {
            target: Offscreen::new(size.0, size.1, size.2).unwrap(),
            app,
            ctx,
            output,
        };
        // Let the app install its theme and keymap before disabling transitions.
        review.frame();
        review.ctx.set_keymap(default_keymap());
        review.ctx.set_theme(Theme {
            motion: 0.0,
            ..review.app.current_cpui_theme()
        });
        review
    }

    fn frame(&mut self) {
        self.ctx.frame(&mut self.target, &mut self.app);
    }

    fn click(&mut self, label: &str) {
        self.frame();
        click(&mut self.ctx, &mut self.target, &mut self.app, label);
    }

    fn shortcut(&mut self, keys: &str) {
        self.ctx.input.push_shortcut(Shortcut::parse(keys).unwrap());
        self.frame();
    }

    fn type_text(&mut self, text: &str) {
        self.ctx.input.text.push_str(text);
        self.frame();
    }

    fn key(&mut self, key: Key) {
        self.ctx.input.push_key(key);
        self.frame();
    }

    fn context_menu(&mut self, label: &str) {
        self.frame();
        open_context_menu(&mut self.ctx, &mut self.target, &mut self.app, label);
    }

    fn context_menu_first_editor_row(&mut self) {
        self.frame();
        let canvas = control_bounds(&self.ctx, "文件编辑器").unwrap();
        self.ctx.input.pointer = Some((canvas.x0 as f32 + 90.0, canvas.y0 as f32 + 6.0));
        self.ctx.input.secondary = true;
        self.frame();
        self.frame();
    }

    fn context_menu_outline(&mut self, label: &str) {
        self.frame();
        let canvas = control_bounds(&self.ctx, "文件编辑器").unwrap();
        let row = self
            .ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label) || node.value() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
                    .filter(|bounds| bounds.x0 >= canvas.x1)
            })
            .unwrap_or_else(|| panic!("missing outline tag {label}"));
        self.ctx.input.pointer = Some((
            ((row.x0 + row.x1) * 0.5) as f32,
            ((row.y0 + row.y1) * 0.5) as f32,
        ));
        self.ctx.input.secondary = true;
        self.frame();
        self.frame();
    }

    fn escape(&mut self) {
        self.ctx.input.push_key(Key::Escape);
        self.frame();
    }

    fn until(&mut self, label: &str) {
        self.wait_for(Duration::from_secs(5), label, |review| review.has(label));
    }

    fn has(&self, label: &str) -> bool {
        self.ctx
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
    }

    fn wait_for(&mut self, timeout: Duration, state: &str, ready: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            self.frame();
            if ready(self) {
                return;
            }
            assert!(Instant::now() < deadline, "missing {state}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn capture(&mut self, name: &str, expected: &[&str]) {
        self.capture_below(name, expected, 0);
    }

    fn capture_below(&mut self, name: &str, expected: &[&str], top: u32) {
        self.settle_capture(name, expected);
        let shot = self.target.snapshot();
        let pixels = &shot.pixels[(top * shot.width) as usize..];
        assert!(
            pixels.iter().any(|pixel| *pixel != pixels[0]),
            "{name} is blank"
        );
        let rgba: Vec<_> = pixels
            .iter()
            .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8])
            .collect();
        let png = encode_rgba_png(shot.width, shot.height - top, &rgba).unwrap();
        std::fs::write(self.output.join(format!("{name}.png")), png).unwrap();
    }

    fn settle_capture(&mut self, name: &str, expected: &[&str]) {
        self.ctx.input.pointer = None;
        self.frame();
        self.frame();
        assert_eq!(
            self.ctx.theme().motion,
            0.0,
            "capture requires settled overlays"
        );
        let tree = self.ctx.accessibility();
        for &label in expected {
            assert!(
                tree.nodes.iter().any(|(_, node)| {
                    [node.label(), node.value(), node.description()].contains(&Some(label))
                        && (node.is_modal()
                            || node.bounds().is_some_and(|bounds| {
                                bounds.width() > 0.0 && bounds.height() > 0.0
                            }))
                }),
                "{name}: missing {label}"
            );
        }
    }

    fn load_script(&mut self) {
        self.app
            .load_source_sync(Source::Classic(build_test_pack()));
        self.app.select_file("string/swordman.str");
        self.app.select_file(SCRIPT);
        self.frame();
    }
}

#[test]
fn file_info_wraps_long_paths_without_altering_the_text() {
    let tmp = tempfile::tempdir().unwrap();
    let mut review = Review::new(tmp.path(), ThemeId::ZedOneLight, (1100.0, 740.0, 1.0));
    review.load_script();
    review.app.right_tab = 3;
    review.app.right_pane_width = 220.0;
    let path = format!("skill/{}/ghostslash.skl", "long-file-name".repeat(8));
    review.app.session.selected_info = vec![
        ("路径".into(), path.clone()),
        ("扩展名".into(), "skl".into()),
    ];
    review.frame();
    review.frame();

    let tree = review.ctx.accessibility();
    let value_bounds = |value: &str| {
        tree.nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(value) || node.value() == Some(value))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("missing {value}"))
    };
    let long = value_bounds(&path);
    let short = value_bounds("skl");
    assert!(long.height() > 2.0 * short.height(), "{long:?} {short:?}");
    assert!(long.x1 <= 1100.0, "{long:?}");
    assert!(review.has("指定"));
}

#[test]
fn tree_operation_fields_show_conflicts_and_keep_keyboard_submission() {
    use cpui::accesskit::{Invalid, Role};

    let temp = tempfile::tempdir().unwrap();
    let capture = std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").map(PathBuf::from);
    let output = capture.as_deref().unwrap_or(temp.path());
    std::fs::create_dir_all(output).unwrap();
    let mut review = Review::new(output, ThemeId::ZedOneLight, (1100.0, 740.0, 1.0));
    review.load_script();

    for (row, action, title, field, conflicting, valid, written, shot) in [
        (
            "skill",
            "新建文件…",
            "新建封包文件",
            "封包内路径",
            SCRIPT,
            "skill/new.skl",
            "skill/new.skl",
            "tree-create-conflict",
        ),
        (
            "ghostslash.skl",
            "克隆为新文件…",
            "克隆为新文件",
            "封包内路径",
            SCRIPT,
            "skill/clone.skl",
            "skill/clone.skl",
            "tree-clone-conflict",
        ),
        (
            "etc",
            "粘贴「swordman」到此目录…",
            "复制目录",
            "目标目录路径",
            "skill/swordman",
            "etc/copied",
            "etc/copied/ghostslash.skl",
            "tree-copy-conflict",
        ),
        (
            "new.skl",
            "重命名 / 移动…",
            "重命名 / 移动文件",
            "新文件路径",
            "skill/clone.skl",
            "skill/swordman/renamed.skl",
            "skill/swordman/renamed.skl",
            "tree-rename-conflict",
        ),
    ] {
        if title == "复制目录" {
            review.context_menu("swordman");
            review.click("文件操作");
            review.click("复制目录");
        }
        review.context_menu(row);
        review.click("文件操作");
        review.click(action);
        review.until(title);
        let path_id = |review: &Review<'_>| {
            review
                .ctx
                .accessibility()
                .nodes
                .iter()
                .find_map(|(id, node)| {
                    (node.role() == Role::TextInput && node.label() == Some(field)).then_some(*id)
                })
                .unwrap_or_else(|| panic!("missing {field} input"))
        };
        let id = path_id(&review);
        assert_eq!(review.ctx.accessibility().focus, id);
        review.shortcut("ctrl-a");
        review.type_text(conflicting);
        review.frame();
        let tree = review.ctx.accessibility();
        let node = &tree
            .nodes
            .iter()
            .find(|(node_id, _)| *node_id == id)
            .unwrap()
            .1;
        assert_eq!(node.invalid(), Some(Invalid::True), "{title}");
        let error = node.description().unwrap();
        assert!(
            error.contains("已存在") || error.contains("相同"),
            "{title}: {error}"
        );
        if capture.is_some() {
            review.capture(shot, &[title, field, error]);
        }
        let revision = review.app.session.history.revision();
        review.key(Key::Enter);
        assert!(review.has(field), "{title} closed on a conflicting path");
        assert_eq!(review.app.session.history.revision(), revision, "{title}");
        review.key(Key::Tab);
        assert_ne!(review.ctx.accessibility().focus, id);
        review.click(field);
        assert_eq!(review.ctx.accessibility().focus, id);
        review.shortcut("ctrl-a");
        review.type_text(valid);
        review.frame();
        assert!(
            review
                .ctx
                .accessibility()
                .nodes
                .iter()
                .any(|(node_id, node)| { *node_id == id && node.invalid().is_none() })
        );
        review.key(Key::Enter);
        review.frame();
        assert!(!review.has(field), "{title} did not close");
        assert!(
            review.app.session.is_existing_entry(written),
            "missing {written}"
        );
        if title == "重命名 / 移动文件" {
            assert!(!review.app.session.is_existing_entry("skill/new.skl"));
        }
    }
}

#[test]
#[ignore = "requires a real archive, matching ImagePacks2 and output directory"]
fn capture_real_client_review() {
    run_client_review(|r, script, other| r.check_client_editor(script, other));
}

#[test]
#[ignore = "requires a real archive, matching ImagePacks2 and output directory"]
fn capture_real_visual_review() {
    run_client_review(|r, script, _| r.check_client_visuals(script));
}

#[test]
#[ignore = "requires a real archive, matching ImagePacks2 and output directory"]
fn capture_real_shelf_and_quest_review() {
    run_client_review(|r, _, _| {
        r.click("可视化");
        r.wait_for(
            Duration::from_secs(120),
            "NPC shelf and item catalog",
            |r| r.has("在售商品") && r.has("物品词典"),
        );
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(25));
            r.frame();
        }
        r.capture("shelf", &["商店脚本格式", "搜索物品词典", "词典稀有度"]);
        r.click("任务");
        r.until("任务类型");
        r.wait_for(Duration::from_secs(10), "quest detail", |r| {
            r.has("接取 NPC") || r.has("最低等级")
        });
        r.capture("quest", &["搜索任务名称、编号或脚本", "打开源脚本"]);
        r.resize_client(true);
        r.capture("quest-narrow", &["任务类型", "打开源脚本"]);
        assert_eq!(r.app.session.history.cursor, 0);
    });
}

#[test]
#[ignore = "requires a real archive, matching ImagePacks2 and output directory"]
fn capture_real_quest_and_batch_review() {
    let pvf = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_PVF").expect("readable PVF"));
    let packs = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_PACKS").expect("ImagePacks2"));
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").expect("output"));
    std::fs::create_dir_all(&output).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mut r = Review::new(&output, ThemeId::ZedOneLight, (1440.0, 900.0, 1.0));
    r.app.session.annotations.persist_path = Some(temp.path().join("annotations.json"));
    let source = Source::open(&pvf, EncodingChoice::Auto).unwrap();
    eprintln!(
        "opened {} entries ({})",
        source.file_count(),
        source.kind_label()
    );
    r.app.load_source_sync(source);
    r.app.session.mount_image_packs(&packs).unwrap();

    r.click("可视化");
    r.wait_for(Duration::from_secs(120), "visual index", |r| {
        r.has("打开源脚本") || r.has("在售商品")
    });
    r.click("任务");
    r.until("任务类型");
    r.wait_for(Duration::from_secs(15), "quest detail", |r| {
        r.has("完成条件") || r.has("最低等级")
    });
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(25));
        r.frame();
    }
    r.capture("quest", &["任务类型", "完成条件类型", "打开源脚本"]);

    if r.has("编辑完成条件") {
        r.click("编辑完成条件");
        r.until("编辑任务完成条件");
        r.capture("quest-condition-modal", &["编辑任务完成条件", "确认修改"]);
        r.click("取消");
    }
    if r.has("编辑完成奖励") {
        r.click("编辑完成奖励");
        r.until("编辑任务完成奖励");
        r.capture("quest-reward-modal", &["编辑任务完成奖励", "确认修改"]);
        r.click("取消");
    }
    if r.has("批量编辑") {
        r.click("批量编辑");
        r.until("批处理工作台");
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(20));
            r.frame();
        }
        r.capture(
            "quest-batch-sheet",
            &["批处理工作台", "任务结构", "预览变更"],
        );
        r.click("取消");
    }
    r.resize_client(true);
    r.capture("quest-narrow", &["任务类型", "打开源脚本"]);
    assert_eq!(r.app.session.history.cursor, 0);
}

#[test]
#[ignore = "requires a real archive, matching ImagePacks2 and output directory"]
fn capture_real_item_codex_review() {
    let pvf = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_PVF").expect("readable PVF"));
    let packs = std::env::var_os("ARAD_FORGE_REVIEW_PACKS").map(PathBuf::from);
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").expect("output"));
    std::fs::create_dir_all(&output).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mut r = Review::new(&output, ThemeId::ZedOneLight, (1440.0, 900.0, 1.0));
    r.app.session.annotations.persist_path = Some(temp.path().join("annotations.json"));
    let source = Source::open(&pvf, EncodingChoice::Auto).unwrap();
    eprintln!(
        "opened {} entries ({})",
        source.file_count(),
        source.kind_label()
    );
    r.app.load_source_sync(source);
    if let Some(packs) = packs {
        r.app.session.mount_image_packs(&packs).unwrap();
    }

    r.click("可视化");
    r.wait_for(Duration::from_secs(120), "visual index", |r| {
        r.has("物品图鉴") && (r.has("打开源脚本") || r.has("在售商品"))
    });
    r.click("物品图鉴");
    r.wait_for(Duration::from_secs(120), "item codex metadata", |r| {
        r.has("物品类型")
            && r.has("打开源脚本")
            && !r
                .ctx
                .accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label().is_some_and(|l| l.starts_with("正在建立筛选索引")))
    });
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(25));
        r.frame();
    }
    r.capture("01-item-default", &["物品类型", "打开源脚本"]);

    // Expand advanced filters
    if r.has("更多筛选") {
        r.click("更多筛选");
        r.frame();
        r.capture(
            "02-item-filters-expanded",
            &["装备部位", "适用职业", "稀有度", "最低等级"],
        );
    }

    // Capture a rich high-rarity weapon (Epic/Unique/Rare) so we verify multi-stat + skill/trigger layout
    let pick_option_starting = |r: &mut Review<'_>, dropdown: &str, prefixes: &[&str]| -> bool {
        r.click(dropdown);
        r.frame();
        let opt = prefixes.iter().find_map(|prefix| {
            r.ctx.accessibility().nodes.iter().find_map(|(_, n)| {
                [n.label(), n.value()]
                    .into_iter()
                    .flatten()
                    .find(|s| s.starts_with(prefix))
                    .map(str::to_owned)
            })
        });
        if let Some(label) = opt {
            r.click(&label);
            for _ in 0..18 {
                std::thread::sleep(Duration::from_millis(25));
                r.frame();
            }
            true
        } else {
            r.escape();
            false
        }
    };
    if pick_option_starting(&mut r, "物品类型", &["角色装备"]) {
        let _ = pick_option_starting(&mut r, "装备部位", &["武器"]);
        let _ = pick_option_starting(&mut r, "稀有度", &["4 · 史诗", "3 · 神器", "2 · 稀有"]);
        r.capture("01b-item-rich-weapon", &["打开源脚本"]);
        if r.has("重置") {
            r.click("重置");
            r.frame();
        }
    }

    // Pick each category to visually verify cards, beads, recipes, clothed avatars, and jars/packages
    let targets = [
        ("03-item-card", "怪物卡片"),
        ("03b-item-bead", "附魔宝珠"),
        ("04-item-recipe", "制作图纸"),
        ("05-item-avatar", "时装装扮"),
        ("06-item-jar", "礼盒 / 袖珍罐"),
    ];
    for (shot, kind_prefix) in targets {
        if pick_option_starting(&mut r, "物品类型", &[kind_prefix]) {
            r.capture(shot, &["打开源脚本"]);
            if shot == "03-item-card" {
                // Click a second monster card (e.g. #3601) to verify numeric stat/upgrade rendering
                if let Some(second) = r.ctx.accessibility().nodes.iter().find_map(|(_, n)| {
                    n.label()
                        .filter(|l| l.contains("3601") || l.contains("3602"))
                        .map(str::to_owned)
                }) {
                    r.click(&second);
                    for _ in 0..10 {
                        std::thread::sleep(Duration::from_millis(20));
                        r.frame();
                    }
                    r.capture("03a-item-card-second", &["打开源脚本"]);
                }
            }
        }
    }

    // Back to default equipment & narrow 960x620 @ 1.5x scale check
    r.click("物品类型");
    r.frame();
    if let Some(label) = r.ctx.accessibility().nodes.iter().find_map(|(_, n)| {
        [n.label(), n.value()]
            .into_iter()
            .flatten()
            .find(|s| s.starts_with("角色装备"))
            .map(str::to_owned)
    }) {
        r.click(&label);
        for _ in 0..16 {
            std::thread::sleep(Duration::from_millis(25));
            r.frame();
        }
    } else {
        r.escape();
    }
    r.resize_client(true);
    r.capture("07-item-narrow-150", &["物品类型", "打开源脚本"]);

    // Dark theme check at 1440x900
    r.resize_client(false);
    r.app.set_theme(ThemeId::ZedOneDark);
    r.ctx.set_theme(Theme {
        motion: 0.0,
        ..r.app.current_cpui_theme()
    });
    for _ in 0..6 {
        r.frame();
    }
    r.capture("08-item-dark", &["物品类型", "打开源脚本"]);
    assert_eq!(r.app.session.history.cursor, 0);
}

#[test]
#[ignore = "requires a real archive, matching ImagePacks2 and output directory"]
fn capture_real_media_review() {
    run_client_review(|r, _, _| r.check_client_media());
}

#[test]
#[ignore = "requires ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn capture_classic_script_tail() {
    use arad_forge::core::archive::DecompileMode;

    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let mut review = Review::new(&output, ThemeId::ZedOneLight, (1160.0, 740.0, 1.0));
    let mut pack = build_test_pack();
    let mut raw = pack.file_data_by_path(SCRIPT).unwrap().into_owned();
    raw.extend_from_slice(&[0x5b, 0x76]);
    assert!(pack.write_file_by_path(SCRIPT, &raw));
    review.app.session.decompile_mode = DecompileMode::Compatible;
    review.app.load_source_sync(Source::Classic(pack));
    review.app.select_file(SCRIPT);
    let original = review.app.editor.text();
    assert!(original.contains("{tail=5B76}"));
    let edited = original.replacen("1.5", "2.5", 1);
    assert_ne!(original, edited);
    assert!(matches!(
        review.app.session.apply_edit(&edited),
        EditOutcome::Applied { .. }
    ));
    assert!(
        review.app.session.selected_raw.ends_with(&[0x5b, 0x76]),
        "editing a number must preserve the script suffix"
    );
    review.app.select_file("string/swordman.str");
    review.app.select_file(SCRIPT);
    assert!(review.app.editor.text().contains("2.5"));
    review.capture("classic-script-tail", &["文件编辑器"]);
    review.app.session.decompile_mode = DecompileMode::Structured;
    review.app.select_file("string/swordman.str");
    review.app.select_file(SCRIPT);
    assert!(review.app.editor.text().contains("{tail=5B76}"));
    review.capture("classic-script-tail-structured", &["文件编辑器"]);
}

#[test]
#[ignore = "requires ARAD_FORGE_REVIEW_NPK, ARAD_FORGE_REVIEW_IMG and output directory"]
fn capture_selected_real_img() {
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").unwrap());
    let npk = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_NPK").unwrap());
    let member = std::env::var("ARAD_FORGE_REVIEW_IMG").unwrap();
    std::fs::create_dir_all(&output).unwrap();
    let mut review = Review::new(&output, ThemeId::ZedOneLight, (1160.0, 740.0, 1.0));
    review
        .app
        .load_source_sync(Source::open(&npk, EncodingChoice::Auto).unwrap());
    review.app.select_file(&member);
    review.capture("selected-img-first", &["下一帧", "导出 PNG"]);
    review.click("下一帧");
    review.capture("selected-img-next", &["上一帧", "导出 PNG"]);
}

fn run_client_review(check: impl FnOnce(&mut Review<'_>, &str, &str)) {
    let pvf = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_PVF").expect("readable PVF"));
    let packs = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_PACKS").expect("ImagePacks2"));
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").expect("output"));
    std::fs::create_dir_all(&output).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mut review = Review::new(&output, ThemeId::ZedOneLight, (1440.0, 900.0, 1.0));
    review.app.session.annotations.persist_path = Some(temp.path().join("annotations.json"));
    let source = Source::open(&pvf, EncodingChoice::Auto).unwrap();
    eprintln!("opened {} entries", source.file_count());
    let mut skills = Vec::new();
    source
        .tree_index()
        .visit_paths_under("skill/swordman/", &mut |path| {
            if path.ends_with(".skl") {
                skills.push(path.to_owned());
            }
            true
        });
    skills.sort_unstable();
    let script = [
        SCRIPT,
        "skill/swordman/upper.skl",
        "skill/swordman/guard.skl",
    ]
    .into_iter()
    .find(|path| source.entry_size(path).is_some())
    .or_else(|| skills.first().map(String::as_str))
    .expect("swordman script");
    let other = skills
        .iter()
        .find(|path| path.as_str() != script)
        .expect("second swordman script");
    review.app.load_source_sync(source);
    review.app.session.mount_image_packs(&packs).unwrap();
    check(&mut review, script, other);
}

impl Review<'_> {
    fn check_client_editor(&mut self, script: &str, other: &str) {
        use arad_forge::core::catalog::annotations::AnnotationProfile;

        const NOTE_INPUT: &str = "书签注释";
        const NOTE: &str = "离屏核验 · 技能字段";
        let timeout = Duration::from_secs(90);
        let filename = script.rsplit('/').next().unwrap();
        self.app.select_file(other);
        self.app.select_file(script);
        self.frame();
        let (tag, line) = self
            .app
            .editor
            .outline()
            .iter()
            .find(|section| section.line > 0)
            .map(|section| (section.norm.clone(), section.line))
            .unwrap_or_else(|| {
                panic!(
                    "missing outline for {script}: {:?}",
                    self.app.editor.text().chars().take(180).collect::<String>()
                )
            });
        let tag_label = format!("[{tag}]");
        let source = self.app.session.source_clone().unwrap();
        let raw = source.read().unwrap().read_file(script);
        assert_eq!(self.app.session.selected_raw, raw);
        assert!(!self.app.editor.text().contains('\u{fffd}'));
        self.capture("01-script-outline", &["文件编辑器", "节大纲", filename]);

        self.click("Hex");
        self.capture(
            "02-hex",
            &["OFFSET    00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F  |ASCII           |"],
        );
        assert_eq!(
            self.app.session.selected_raw, raw,
            "Hex uses original bytes"
        );
        self.click("内容");
        self.app.session.search_kind_idx = 3;
        self.app.session.search_text = script.into();
        self.click("搜索");
        self.wait_for(timeout, "exact real path search", |review| {
            review
                .app
                .session
                .search_result
                .as_ref()
                .is_some_and(|result| result.outcome.hits.iter().any(|hit| hit.path == script))
        });
        self.capture("03-search", &["返回文件树"]);
        self.click("返回文件树");
        if self.app.session.source_is_nkpi && !self.app.session.is_editable_file() {
            self.shortcut("ctrl-f");
            self.type_text(&tag_label);
            self.capture("04-find-structured", &["查找文本"]);
            self.escape();
            self.click("脚本解码选项");
            self.click("编辑 Token");
        }
        self.shortcut("ctrl-h");
        self.type_text(if self.app.editor.text().starts_with("#NKPI_Tokens") {
            "#NKPI_Tokens"
        } else {
            &tag_label
        });
        self.capture("04-find-replace", &["查找文本", "替换文本"]);
        self.escape();

        let original = self.app.editor.text();
        let mut lines: Vec<_> = original.lines().map(str::to_owned).collect();
        let (replacement, line_to_edit) = lines
            .iter_mut()
            .find_map(|line| {
                if original.starts_with("#NKPI_Tokens") {
                    let mut words = line.split_whitespace();
                    let kind = words.next()?;
                    let value = words.next()?.parse::<i32>().ok()?;
                    if matches!(kind, "0" | "1") {
                        return Some((format!("{kind} {}", value.saturating_add(1)), line));
                    }
                    return None;
                }
                let (start, value) = line.trim_end().rsplit_once(char::is_whitespace)?;
                let n = value.parse::<i32>().ok()?;
                Some((format!("{start} {}", n.saturating_add(1)), line))
            })
            .expect("editable numeric field in real skill");
        *line_to_edit = replacement;
        let changed = lines.join("\n");
        assert_ne!(changed, original);
        self.app.editor.replace_all_text(&changed, 1);
        self.frame();
        self.shortcut("ctrl-s");
        assert_eq!(self.app.session.history.cursor, 1, "apply real script edit");
        assert_ne!(source.read().unwrap().read_file(script), raw);
        self.click("历史(1)");
        self.capture("05-history", &["#1", "撤销"]);
        self.click("撤销");
        assert_eq!(
            source.read().unwrap().read_file(script),
            raw,
            "undo restores exact bytes"
        );
        self.click("重做");
        assert_ne!(source.read().unwrap().read_file(script), raw);
        self.click("撤销");

        self.wait_for(
            Duration::from_secs(10),
            "history notifications dismissed",
            |r| !r.has("已还原至初始状态"),
        );
        if self.app.session.decompile_mode == arad_forge::core::archive::DecompileMode::NkpiTokens {
            self.click("脚本解码选项");
            self.click("结构化");
        }
        self.click("信息");
        self.capture("06-file-info", &["文件信息"]);
        self.click("大纲");
        self.app.editor.goto_line(0);
        self.click(&tag_label);
        assert_eq!(
            self.app.editor.caret().line,
            line,
            "outline navigates to tag"
        );
        self.shortcut("alt-b");
        self.click("生效范围");
        self.click("仅当前封包");
        self.click(NOTE_INPUT);
        self.key(Key::SelectAll);
        self.type_text(NOTE);
        self.capture("07-edit-bookmark", &["编辑 PVF 标签书签", "保存", NOTE]);
        self.click("保存");
        let saved = format!("已保存 [{tag}] 书签");
        self.wait_for(timeout, "bookmark notification dismissed", |r| {
            !r.has(&saved)
        });
        let profile =
            std::fs::read_to_string(self.app.session.annotations.persist_path.as_ref().unwrap())
                .unwrap();
        let (profile, _) = AnnotationProfile::from_json_str(&profile).unwrap();
        assert!(profile.tag_bookmarks.iter().any(|rule| {
            rule.tag == tag
                && rule.scope == self.app.session.tag_index.version_key
                && rule.comment == NOTE
        }));
        self.app.select_file(other);
        self.app.select_file(script);
        self.app.editor.goto_line(line);
        self.shortcut("alt-b");
        self.capture("07b-bookmark-reopened", &[NOTE_INPUT, NOTE]);
        self.click("取消");
        self.click("书签");
        self.capture("08-bookmarks", &["书签管理", NOTE]);
        self.click("书签管理");
        self.capture("09-studio-bookmarks", &["注释书签与工作台配置", "保存书签"]);
        self.click("内置库");
        self.capture("09b-studio-library", &["载入编辑"]);
        let file_tab = format!("当前文件 ({})", self.app.session.selected_tags.len());
        self.click(&file_tab);
        self.capture(
            "09c-studio-current-file",
            &[&file_tab, "载入编辑", "本版本", ".skl"],
        );
        self.click("文件树与备注");
        self.capture("10-studio-left", &["文件树与备注", "导入 JSON"]);
        self.click("编辑器与大纲");
        self.capture("11-studio-right", &["书签与大纲", "编辑器显示"]);
        self.escape();

        self.click("定位当前文件");
        self.frame();
        self.context_menu(filename);
        self.click("编辑文件备注…");
        self.capture("11b-file-note", &["编辑左侧文件备注", script]);
        self.type_text("脚本校对");
        self.key(Key::Enter);
        assert_eq!(
            self.app
                .session
                .annotations
                .file_notes
                .get(script)
                .map(String::as_str),
            Some("脚本校对")
        );
        self.click("全部折叠");
        assert!(self.app.session.expanded.is_empty());
        if !self.has("skill") {
            let row = self
                .app
                .session
                .rows
                .iter()
                .position(|row| row.full_path == "skill")
                .expect("skill directory");
            let row_height = self.ctx.theme().row_height;
            self.ctx.input.pointer = Some((140.0, 300.0));
            self.ctx.input.scroll = -(self.app.session.rows.len() as f32 * row_height);
            self.frame();
            self.ctx.input.scroll = row.saturating_sub(2) as f32 * row_height;
            self.frame();
            self.until("skill");
        }
        self.context_menu("skill");
        self.click("编辑目录备注…");
        self.capture("11c-directory-note", &["编辑左侧目录备注", "skill"]);
        self.key(Key::SelectAll);
        self.type_text("技能目录");
        self.key(Key::Enter);
        assert_eq!(
            self.app
                .session
                .annotations
                .dir_notes
                .get("skill")
                .map(String::as_str),
            Some("技能目录")
        );

        self.wait_for(timeout, "directory note notification dismissed", |r| {
            !r.has("已更新目录备注：skill")
        });
        self.app.show_left = false;
        self.context_menu(filename);
        self.click("新建垂直文档组");
        self.click("激活文档组");
        assert_eq!(self.app.session.selected_path.as_deref(), Some(other));
        self.click("激活文档组");
        assert_eq!(self.app.session.selected_path.as_deref(), Some(script));
        self.capture("12-split", &["激活文档组", "文件编辑器"]);
        self.resize_client(true);
        self.app.show_left = true;
        self.shortcut("ctrl-h");
        self.capture("13-split-large-text", &["查找文本", "×"]);
        self.escape();
        self.app.queue_open_annotations_studio(0);
        self.capture("14-studio-large-text", &["保存书签", "导入 JSON"]);
        self.escape();
        self.resize_client(false);
    }

    fn resize_client(&mut self, narrow: bool) {
        let (w, h, zoom) = if narrow {
            (960.0, 620.0, 1.5)
        } else {
            (1440.0, 900.0, 1.0)
        };
        self.target = Offscreen::new(w, h, 1.0).unwrap();
        self.ctx.set_text_scale(TextScale::Fixed(zoom));
        self.frame();
    }

    fn check_client_visuals(&mut self, script: &str) {
        use arad_forge::core::game_data::{Detail, Document, View};

        let timeout = Duration::from_secs(120);
        self.click("可视化");
        self.wait_for(timeout, "loaded NPC details", |review| {
            review.has("打开源脚本") && !review.has("正在读取条目…")
        });
        self.capture("15-npc-shop", &["商店脚本格式", "在售商品"]);
        let edit_slot = if self.has("更换商品") {
            "更换商品"
        } else {
            "放入商品"
        };
        self.click(edit_slot);
        self.capture("16-npc-picker", &["搜索物品名称或输入 ID", "取消"]);
        self.click("取消");

        self.click("技能");
        self.click("职业");
        self.click("格斗家（女）");
        self.capture("17-skill-other-class", &["格斗家（女）", "查询角色等级"]);
        self.click("职业");
        self.click("鬼剑士（男）");
        self.click("搜索技能名称或 ID");
        self.type_text(script);
        self.key(Key::Enter);
        let access = self.app.session.source_clone().unwrap();
        let document = Document::load(&access.read().unwrap(), script, View::Skill).unwrap();
        let Detail::Skill(skill) = &document.detail else {
            panic!("skill document must match the editor script");
        };
        assert!(!skill.description.contains("\\n"));
        self.capture("18-skill-detail", &[&skill.name, "查询角色等级"]);
        if document.editable && self.has("学习等级") {
            let original = access.read().unwrap().read_file(script);
            let cursor = self.app.session.history.cursor;
            let level = if skill.learning.first == Some(6) {
                "5"
            } else {
                "6"
            };
            self.click("学习等级");
            self.key(Key::SelectAll);
            self.type_text(level);
            self.capture("18b-skill-edit", &["应用修改", "学习等级", level]);
            self.click("应用修改");
            assert_eq!(self.app.session.history.cursor, cursor + 1);
            let changed = access.read().unwrap().read_file(script);
            assert_ne!(changed, original);
            let loaded = Document::load(&access.read().unwrap(), script, View::Skill).unwrap();
            let Detail::Skill(edited) = loaded.detail else {
                panic!("edited skill document");
            };
            assert_eq!(edited.learning.first, level.parse().ok());
            self.app.session.checkout_history(cursor).unwrap();
            assert_eq!(access.read().unwrap().read_file(script), original);
            self.app.session.checkout_history(cursor + 1).unwrap();
            assert_eq!(access.read().unwrap().read_file(script), changed);
            self.app.session.checkout_history(cursor).unwrap();
            self.frame();
        }
        self.click("查询角色等级");
        self.type_text("20");
        self.frame();
        assert!(self.ctx.accessibility().nodes.iter().any(|(_, node)| {
            [node.label(), node.value()]
                .into_iter()
                .flatten()
                .any(|label| label.starts_with("角色 Lv.20 "))
        }));
        self.capture("19-skill-level", &["清除", &skill.name, "20"]);
        self.resize_client(true);
        self.capture(
            "20-skill-large-text",
            &[&skill.name, "查询角色等级", "打开源脚本"],
        );
        self.resize_client(false);
        self.click("清除");
        if self.has("技能树") {
            self.click("技能树");
            self.capture("21-skill-tree", &["调整位置", "查询角色等级"]);
            self.click("调整位置");
            self.frame();
            let coords = if self.has("横坐标（像素）") {
                ["横坐标（像素）", "纵坐标（像素）"]
            } else {
                ["列", "行"]
            };
            self.capture(
                "22-skill-tree-position",
                &[coords[0], coords[1], "返回技能参数"],
            );
            self.click("返回技能参数");
            self.click("狂战士");
            self.capture("22b-skill-tree-branch", &["狂战士", "技能图标"]);
            self.resize_client(true);
            self.capture("22c-skill-tree-large-text", &["狂战士", "查询角色等级"]);
            self.resize_client(false);
        } else {
            self.capture("21-skill-trainer", &["导师学习技能", "查询角色等级"]);
        }
        self.click("世界掉落");
        self.wait_for(timeout, "real world-drop rows", |review| {
            review.has("当前 PVF 没有世界掉落表")
                || (review.has("掉落详情")
                    && !review.has("正在读取掉落表…")
                    && !review.has("等待封包操作完成…"))
        });
        if self.has("当前 PVF 没有世界掉落表") {
            self.capture("23-world-drop-unavailable", &["当前 PVF 没有世界掉落表"]);
        } else {
            assert!(
                !self.has("没有匹配记录"),
                "real world-drop table has no visible rows"
            );
            self.capture("23-world-drop", &["掉落详情", "等级档位"]);
            if self.has("编辑物品") {
                self.click("编辑物品");
                self.capture("24-world-drop-edit", &["取消"]);
                self.click("取消");
            }
            self.click("等级档位");
            self.capture("25-world-drop-levels", &["掉落详情", "新增档位"]);
        }
        self.click("物品图鉴");
        self.capture("26-item-catalog", &["打开源脚本", "物品类型"]);
        self.click("打开源脚本");
        let item_path = self.app.session.selected_path.clone().unwrap();
        let Detail::Item(item) = Document::load(&access.read().unwrap(), &item_path, View::Item)
            .unwrap()
            .detail
        else {
            panic!("item catalog must return to the item source");
        };
        let icon = item.icon.expect("item icon");
        self.app.editor.force_hover_for_preview(
            HoverTarget::MediaRef {
                raw: icon.path.clone(),
                frames: MediaHoverFrames::Adjacent(Some(icon.frame)),
                line: 2,
                range: 0..6,
            },
            (150.0, 100.0),
        );
        self.wait_for(timeout, "matching NPK icon preview", |review| {
            review.ctx.accessibility().nodes.iter().any(|(_, node)| {
                [node.label(), node.value()]
                    .into_iter()
                    .flatten()
                    .any(|label| label.to_ascii_lowercase().contains(".npk · v"))
            })
        });
        self.capture("27-real-img-hover", &["文件编辑器"]);
        self.click("可视化");
        self.click("商城");
        self.frame();
        if !self.has("新增商品") && self.has("newcashshop_nexon.etc") {
            self.click("newcashshop_nexon.etc");
            self.frame();
        }
        if !self.has("新增商品") {
            self.click("商城分类");
            let category = self
                .ctx
                .accessibility()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    [node.label(), node.value()]
                        .into_iter()
                        .flatten()
                        .find(|s| s.contains(" · item (") && !s.ends_with("(0)"))
                        .map(str::to_owned)
                })
                .expect("nonempty item category");
            self.click(&category);
        }
        self.capture("28-cash-shop", &["商城界面布局", "新增商品"]);
        self.click("返回脚本");
    }

    fn check_client_media(&mut self) {
        if let Ok(path) = std::env::var("ARAD_FORGE_REVIEW_ANI") {
            assert!(self.app.session.is_existing_entry(&path));
            self.app.select_file(&path);
            self.capture("28-real-inlays", &["内容"]);
            assert!(!self.has("编译版 ANI：支持增删帧和标签，保存时保留二进制格式。"));
        }
        let mut candidates = Vec::new();
        self.app.session.tree.as_ref().unwrap().visit_paths_under(
            "character/swordman/",
            &mut |path| {
                if path.ends_with(".ani") {
                    candidates.push(path.to_owned());
                }
                true
            },
        );
        candidates.sort_unstable();
        for path in candidates.iter().take(24) {
            self.app.select_file(path);
            let Some(animation) = &self.app.session.selected_ani_rendered else {
                continue;
            };
            if animation.frames.len() < 2 {
                continue;
            }
            assert!(
                animation.frames[0]
                    .rgba
                    .acquire()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel[3] > 0)
            );
            self.click("动画");
            self.capture("29-real-animation", &["下一帧", "导出当前帧 PNG"]);
            self.click("下一帧");
            self.capture("30-real-animation-next", &["上一帧"]);
            eprintln!("animation {path}");
            self.check_client_npk();
            return;
        }
        panic!("no renderable real swordman animation");
    }
    fn check_client_npk(&mut self) {
        let packs = self.app.session.media.packs().unwrap();
        let root = packs.root().to_owned();
        let (image, npk) = packs
            .search_img_paths("item/", 32)
            .into_iter()
            .find(|(path, _)| {
                packs
                    .decode_img_frame(path, 0, true)
                    .is_ok_and(|frame| frame.total_frames > 1)
            })
            .expect("multi-frame item sprite");
        let archive = Source::open(&root.join(npk), EncodingChoice::Auto).unwrap();
        self.app.load_source_sync(archive);
        self.app.select_file(&image);
        self.capture("31-real-image", &["下一帧", "导出 PNG"]);
        self.click("下一帧");
        self.capture("32-real-image-next", &["上一帧"]);
        let sound = std::env::var_os("ARAD_FORGE_REVIEW_SOUNDS")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.parent().unwrap().join("SoundPacks"))
            .join("sounds_equip_title.npk");
        let archive = Source::open(&sound, EncodingChoice::Auto).unwrap();
        let clip = archive
            .paths()
            .into_iter()
            .find(|p| p.ends_with(".ogg") || p.ends_with(".wav"))
            .expect("real audio clip");
        self.app.load_source_sync(archive);
        self.app.select_file(&clip);
        assert!(self.app.session.selected_audio.is_some());
        self.capture("33-real-audio", &["音频预览"]);
    }
}

#[test]
fn bookmark_editors_preserve_the_winning_rule_and_its_archive() {
    let temp = tempfile::tempdir().unwrap();
    let mut review = Review::new(temp.path(), ThemeId::ZedOneLight, (1280.0, 800.0, 1.0));
    review.load_script();
    let version = review.app.session.tag_index.version_key.clone();
    for (scope, ext, comment) in [
        ("*", None, "全局注释"),
        (&version, Some("skl"), "当前技能注释"),
        ("other-archive", Some("custom"), "另一封包注释"),
    ] {
        review
            .app
            .session
            .save_tag_bookmark_scoped("name", scope, ext, comment.into())
            .unwrap();
    }
    review.app.select_file(SCRIPT);
    let tag = review
        .app
        .editor
        .outline()
        .iter()
        .find(|s| s.norm == "name")
        .unwrap();
    review.app.editor.goto_line(tag.line);
    review.shortcut("alt-b");
    review.until("当前技能注释");
    review.click("取消");

    review.app.queue_open_annotations_studio(0);
    review.frame();
    review.click("过滤书签");
    review.type_text("另一封包注释");
    review.click("载入编辑");
    review.until("书签原封包");
    review.until(".custom");
    review.click("书签注释内容");
    review.key(Key::SelectAll);
    review.type_text("另一封包修订");
    review.click("保存书签");
    assert_eq!(review.app.session.annotations.tag_bookmarks.len(), 3);
    for (scope, ext, expected) in [
        ("*", "skl", "全局注释"),
        (&version, "skl", "当前技能注释"),
        ("other-archive", "custom", "另一封包修订"),
    ] {
        assert_eq!(
            review
                .app
                .session
                .tag_store
                .lookup_user_comment(scope, Some(ext), "name")
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn quick_bookmark_editor_keeps_a_custom_file_extension() {
    let temp = tempfile::tempdir().unwrap();
    let mut review = Review::new(temp.path(), ThemeId::ZedOneLight, (1280.0, 800.0, 1.0));
    let mut pack = build_test_pack();
    let bytes = pack.file_data_by_path(SCRIPT).unwrap().into_owned();
    let custom_path = "skill/swordman/ghostslash.custom";
    pack.upsert_file_by_path(custom_path, &bytes);
    review.app.load_source_sync(Source::Classic(pack));
    for (ext, comment) in [(None, "全局注释"), (Some("custom"), "专用注释")] {
        review
            .app
            .session
            .save_tag_bookmark_scoped("name", "*", ext, comment.into())
            .unwrap();
    }
    review.app.select_file(custom_path);
    let tag = review
        .app
        .editor
        .outline()
        .iter()
        .find(|section| section.norm == "name")
        .unwrap();
    review.app.editor.goto_line(tag.line);
    review.shortcut("alt-b");
    review.until("专用注释");
    review.until(".custom");
    review.click("书签注释");
    review.key(Key::SelectAll);
    review.type_text("专用修订");
    review.click("保存");
    let store = &review.app.session.tag_store;
    assert_eq!(
        store
            .lookup_user_comment("*", Some("custom"), "name")
            .as_deref(),
        Some("专用修订")
    );
    assert_eq!(
        store.lookup_user_comment("*", None, "name").as_deref(),
        Some("全局注释")
    );
}

#[test]
#[ignore = "writes local screenshots to ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn capture_save_prompts() {
    use std::sync::atomic::AtomicU32;

    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let mut review = Review::new(&output, ThemeId::CatppuccinMocha, (620.0, 540.0, 1.5));
    review.ctx.set_text_scale(TextScale::Fixed(1.25));
    review.load_script();
    let text = review.app.editor.text().replacen("1.5", "2.5", 1);
    review.app.editor.replace_all_text(&text, 1);
    assert!(!review.app.close_requested(Window::MAIN));
    review.capture(
        "save-close-draft",
        &["退出前要保存修改吗？", "取消", "另存为…", "不保存"],
    );
    review.click("取消");
    review.shortcut("ctrl-w");
    review.capture(
        "save-close-tab",
        &["关闭标签页前要保留修改吗？", "取消", "放弃修改", "保留修改"],
    );
    review.click("取消");

    let temporary = tempfile::tempdir().unwrap();
    let target = temporary
        .path()
        .join(format!("{}.pvf", "archive-copy-".repeat(8)));
    build_test_pack().save(&target, &AtomicU32::new(0)).unwrap();
    review
        .ctx
        .input
        .push_shortcut(Shortcut::parse("ctrl-shift-s").unwrap());
    let picker = review
        .ctx
        .frame(&mut review.target, &mut review.app)
        .file_dialog
        .unwrap()
        .0;
    review.ctx.input.file_dialog = Some((picker, vec![target.clone()]));
    review.capture(
        "save-replace-copy",
        &["替换已有文件？", "取消", "备份并替换"],
    );
    review.click("取消");
    review.ctx.input.dropped = vec![target];
    review.capture(
        "save-before-opening",
        &["打开新封包前要保存吗？", "取消", "不保存", "另存为…"],
    );
    review.click("取消");
    assert!(review.app.editor.is_dirty());
}

#[test]
#[ignore = "writes synthetic README screenshots to ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn capture_readme_screenshots() {
    use arad_forge::core::catalog::TagStore;

    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let size = (1440., 900., 1.);

    let mut editor = Review::new(&output, ThemeId::ZedOneDark, size);
    editor.app.session.tag_store =
        TagStore::from_tsv(include_str!("../../assets/tag_comments.tsv"));
    editor.app.load_source_sync(memory_pvf(&[
        ("demo/readme.txt", b"Synthetic AradForge demo archive\n"),
        ("skill/demo/demo_strike.skl", b"[name]\n`Demo Strike`\n\n[required level]\n10\n\n[maximum level]\n5\n\n[dungeon]\n    [cool time]\n    1200\n    [consume MP]\n    8\n[/dungeon]\n\n[pvp]\n    [cool time]\n    2400\n    [consume MP]\n    12\n[/pvp]\n"),
        ("skill/demo/demo_guard.skl", b"[name]\n`Demo Guard`\n"),
        ("skill/demo/demo_step.skl", b"[name]\n`Demo Step`\n"),
    ]));
    editor.app.select_file("skill/demo/demo_strike.skl");
    editor.capture("pvf-editor", &["文件编辑器", "节大纲"]);
    editor.shortcut("ctrl-shift-o");
    editor.type_text("cool time");
    editor.capture("pvf-tags", &["搜索词条"]);

    let mut visual = Review::new(&output, ThemeId::ZedOneLight, size);
    visual
        .app
        .load_source_sync(super::game_data::quest_fixture());
    visual.click("可视化");
    visual.click("任务");
    visual.until("打开源脚本");
    visual.capture("pvf-quests", &["任务", "打开源脚本"]);

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("demo.npk");
    let img = build_synthetic_v2_img_with_size(72, 48);
    let img_path = "sprite/demo/checkerboard.img";
    std::fs::write(&path, build_synthetic_npk(&[(img_path, &img)])).unwrap();
    let mut media = Review::new(&output, ThemeId::ZedOneLight, size);
    media
        .app
        .load_source_sync(Source::open(&path, EncodingChoice::Auto).unwrap());
    media.app.select_file(img_path);
    // Leave out the title bar, which displays the archive's local absolute path.
    media.capture_below("npk-image", &["下一帧", "导出 PNG"], 40);
}

#[test]
#[ignore = "writes local screenshots to ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn capture_ui_review() {
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let wide = (1440.0, 900.0, 1.0);
    let minimum = (960.0, 620.0, 1.5);
    let light = ThemeId::ZedOneLight;
    let mut review = Review::new(&output, light, wide);
    review.capture("01-welcome", &["打开封包…", "Script.pvf"]);
    review.load_script();
    review.capture("02-script-outline", &["节大纲", "文件编辑器"]);
    let original = review.app.editor.text();
    let changed = original.replacen("1.5", "2.5", 1);
    assert_ne!(changed, original, "history fixture must modify the script");
    assert!(matches!(
        review.app.session.apply_edit(&changed),
        EditOutcome::Applied { .. }
    ));
    assert_eq!(review.app.session.history.cursor, 1);
    review.app.select_file("string/swordman.str");
    review.app.select_file(SCRIPT);
    assert_eq!(review.app.editor.text(), changed);
    for (tab, name, expected) in [
        (1, "03-history", "#1"),
        (2, "04-bookmarks", "书签管理"),
        (3, "05-info", "文件信息"),
    ] {
        review.app.right_tab = tab;
        review.capture(name, &[expected]);
    }
    review.app.right_tab = 0;
    review.app.left_mode = 1;
    review.capture("06-tag-dictionary", &["管理 / JSON"]);
    review.app.left_mode = 0;
    review.app.session.search_kind_idx = 3;
    review.app.session.search_text = "ghostslash".into();
    review.click("搜索");
    review.until("返回文件树");
    let hits = &review
        .app
        .session
        .search_result
        .as_ref()
        .unwrap()
        .outcome
        .hits;
    assert!(hits.iter().any(|hit| hit.path == SCRIPT));
    review.capture("07-archive-search", &["返回文件树"]);
    review.click("返回文件树");
    review.click("Hex");
    review.capture("08-hex", &["Hex"]);
    review.click("内容");
    review.shortcut("ctrl-h");
    review.capture("09-find-replace", &["查找文本", "替换文本"]);
    review.escape();
    review.shortcut("ctrl-g");
    review.capture("10-go-to-line", &["跳转到行"]);
    review.escape();
    review.shortcut("ctrl-shift-o");
    review.capture("11-go-to-symbol", &["搜索词条"]);
    review.escape();
    review.click("全部标签");
    review.capture("12-open-tabs", &["swordman.str"]);
    for (label, name, expected) in [
        ("文件", "13-file-menu", "最近打开"),
        ("编辑", "14-edit-menu", "撤销操作步骤"),
        ("视图", "15-view-menu", "左侧资源栏"),
        ("工具", "16-bookmark-entry", "PVF 书签管理…"),
        ("编辑操作", "17-editor-menu", "内联书签"),
    ] {
        review.escape();
        review.click(label);
        review.capture(name, &[expected]);
    }

    for (tab, name) in [
        (0, "18-studio-bookmarks"),
        (1, "19-studio-left"),
        (2, "20-studio-right"),
    ] {
        let mut review = Review::new(&output, light, minimum);
        review.load_script();
        review.app.queue_open_annotations_studio(tab);
        review.capture(name, &["注释书签与工作台配置"]);
    }
    let mut review = Review::new(&output, light, minimum);
    review.app.queue_open_ai_assist_dialog();
    review.capture("21-ai-assist", &["AI 协助与内置 MCP 服务器", "复制提示词"]);
    let mut review = Review::new(&output, ThemeId::ZedOneDark, minimum);
    review.app.queue_open_about_dialog();
    review.capture("22-about", &["关于 AradForge", "版本"]);
    let mut review = Review::new(&output, light, minimum);
    review.click("工具");
    review.click("诊断日志…");
    review.capture("23-diagnostics", &["报告包含版本、操作结果和耗时。"]);
    let mut review = Review::new(&output, light, minimum);
    review.load_script();
    review.ctx.input.file_hover = true;
    review.capture("24-drag-archive", &["拖到这里打开封包"]);
    review.ctx.input.file_hover = false;
    review.ctx.input.dropped = vec!["archives/脚本资源封包.pvf".into()];
    review.frame();
    review.capture("25-drop-confirmation", &["打开封包？"]);

    let dir = tempfile::tempdir().unwrap();
    let image = build_synthetic_v2_img_with_size(128, 96);
    let wav = pcm_wav();
    let file = dir.path().join("preview.npk");
    let img_path = "sprite/item/visual-test.img";
    let ani_path = "sprite/item/visual-test.ani";
    let ani = format!(
        "[LOOP] 1\n[FRAME000]\n[IMAGE] `{img_path}` 0\n[IMAGE POS] 0 0\n[DELAY] 80\n[FRAME001]\n[IMAGE] `{img_path}` 1\n[IMAGE POS] 24 16\n[DELAY] 90\n"
    );
    std::fs::write(
        &file,
        build_synthetic_npk(&[
            (img_path, &image),
            (ani_path, ani.as_bytes()),
            ("sounds/sample.wav", &wav),
        ]),
    )
    .unwrap();
    let mut review = Review::new(&output, ThemeId::ZedOneDark, wide);
    review
        .app
        .load_source_sync(Source::open(&file, EncodingChoice::Auto).unwrap());
    for (path, name, expected) in [
        (img_path, "26-image", "下一帧"),
        (ani_path, "27-animation", "下一帧"),
        ("sounds/sample.wav", "28-audio", "音频预览"),
    ] {
        review.app.select_file(path);
        review.capture(name, &[expected]);
    }

    let mut review = Review::new(&output, light, wide);
    review.app.load_source_sync(super::game_data::fixture());
    review.app.session.mount_image_packs(dir.path()).unwrap();
    review.click("可视化");
    review.until("杂货商  ·  supplies.shp");
    review.click("杂货商  ·  supplies.shp");
    review.capture("29-npc-shop", &["在售商品", "更换商品"]);
    review.click("更换商品");
    review.capture("30-shop-picker", &["取消"]);
    review.click("取消");
    review.click("查看详情");
    review.capture("31-pot-loot", &["袖珍罐奖池"]);
    review.click("技能");
    review.capture("32-skill-list", &["技能树"]);
    review.click("技能树");
    review.capture("33-skill-tree", &["普通技能"]);
    review.click("世界掉落");
    review.until("4 条物品记录");
    review.capture("34-world-drop", &["4 条物品记录"]);
    review.click("编辑物品");
    review.capture("35-world-drop-edit", &["取消"]);
    review.click("取消");
    review.click("等级档位");
    review.capture("41-world-drop-levels", &["等级档位"]);
    review.click("物品图鉴");
    review.click("Sword  ·  101");
    review.capture("36-items", &["打开源脚本", "Sword"]);

    let mut review = Review::new(&output, light, wide);
    review.app.load_source_sync(super::cash_shop::fixture());
    review.click("可视化");
    review.click("商城");
    review.until("newcashshop.etc");
    review.click("newcashshop.etc");
    review.capture("37-cash-shop", &["商城界面布局", "新增商品"]);
    review.click("新增商品");
    review.capture("38-cash-shop-add", &["商城界面布局"]);
    for (layout, name) in [
        ("初版六格货架", "42-cash-shop-legacy"),
        ("NewCashShop 分类页", "43-cash-shop-categories"),
        ("新版 CeraShop · JP S4A3", "44-cash-shop-jp"),
        ("新版 CeraShop · JP SAO", "45-cash-shop-sao"),
    ] {
        review.click("商城界面布局");
        review.click(layout);
        review.capture(name, &[layout]);
    }

    let mut review = Review::new(&output, ThemeId::CatppuccinMocha, minimum);
    review.load_script();
    review.capture("39-dark-minimum", &["节大纲"]);
    review.shortcut("ctrl-h");
    review.capture("40-replace-minimum", &["查找文本", "替换文本"]);
    review.escape();
    review.click("脚本解码选项");
    review.capture("46-decoding-menu", &["兼容", "字符串链接"]);
    review.escape();
    review.click("编辑操作");
    review.capture("47-edit-actions", &["全部展开", "格式化缩进"]);
    review.escape();
    let tag_line = review
        .app
        .editor
        .text()
        .lines()
        .position(|line| line == "[name]")
        .unwrap();
    review.app.editor.goto_line(tag_line);
    review.shortcut("alt-b");
    review.until("编辑 PVF 标签书签");
    review.capture("48-edit-bookmark", &["编辑 PVF 标签书签"]);

    let mut review = Review::new(&output, light, wide);
    review.load_script();
    review.context_menu("ghostslash.skl");
    review.capture("49-file-context-menu", &["编辑文件备注…"]);
    review.escape();
    review.app.show_left = false;
    review.context_menu("ghostslash.skl");
    review.capture("57-tab-context-menu", &["新建垂直文档组"]);
    review.click("新建垂直文档组");
    review.capture("50-split-editor", &["激活文档组", "文件编辑器"]);

    review.app.show_left = true;
    review.app.show_right = true;
    review.target = Offscreen::new(minimum.0, minimum.1, minimum.2).unwrap();
    review.ctx.set_text_scale(TextScale::Fixed(1.5));
    review.shortcut("ctrl-h");
    review.capture(
        "58-split-large-text",
        &["关闭标签", "查找文本", "替换文本", "×"],
    );

    let mut review = Review::new(&output, light, minimum);
    review.load_script();
    review.context_menu("skill");
    review.click("编辑目录备注…");
    review.until("编辑左侧目录备注");
    let tree = review.ctx.accessibility();
    assert!(tree.nodes.iter().any(|(id, node)| {
        *id == tree.focus && node.role() == cpui::accesskit::Role::TextInput
    }));
    review.capture("56-directory-note", &["编辑左侧目录备注"]);
    review.click("取消");
    review.frame();
    review.app.editor.force_hover_for_preview(
        HoverTarget::Tag {
            raw: "[name]".into(),
            norm: "name".into(),
            line: 2,
            range: 0..6,
        },
        (150.0, 100.0),
    );
    review.capture("51-tag-hover", &["[name]"]);
    review.app.session.mount_image_packs(dir.path()).unwrap();
    review.app.editor.force_hover_for_preview(
        HoverTarget::MediaRef {
            raw: "Item/visual-test.img".into(),
            frames: MediaHoverFrames::Adjacent(Some(0)),
            line: 2,
            range: 0..6,
        },
        (150.0, 100.0),
    );
    review.until("visual-test.img");
    review.capture("52-image-hover", &["visual-test.img", "preview.npk · V2"]);
    review.click("固定预览");
    review.app.select_file("string/swordman.str");
    review.capture("59-pinned-preview", &["固定预览 · visual-test.img"]);

    let mut review = Review::new(&output, light, minimum);
    review.load_script();
    review.shortcut("ctrl-p");
    review.capture("60-quick-open", &["快速检索"]);

    let mut review = Review::new(&output, light, minimum);
    review.load_script();
    review.app.editor.replace_all_text("未应用的草稿", 1);
    review.shortcut("ctrl-w");
    review.until("关闭标签页前要保留修改吗？");
    review.capture("53-confirm-close-tab", &["放弃修改"]);
    review.escape();
    assert!(!review.app.close_requested(Window::MAIN));
    review.capture(
        "54-confirm-close-window",
        &["退出前要保存修改吗？", "不保存"],
    );

    for theme in ThemeId::ALL {
        let mut review = Review::with_density(&output, theme, minimum, true);
        review.load_script();
        review.capture(&format!("55-compact-{}", theme.id_str()), &["节大纲"]);
    }
}

#[path = "workbench.rs"]
mod workbench;
