// SPDX-License-Identifier: GPL-3.0-only
//! Deterministic offscreen CPUI tests, keymap & 6-theme verification,
//! layout matrix checks, and media hover overlay verification.

use arad_forge::core::archive::Source;
use arad_forge::core::text::EncodingChoice;
use arad_forge::service::session::FileOpKind;
use arad_forge::service::{BatchFileEdit, EditOutcome, TextPatch, UserPrefs};
use arad_forge::ui::widgets::HoverTarget;
use arad_forge::ui::widgets::code_editor::MediaHoverFrames;
use arad_forge::ui::{AradForgeApp, KEYMAP_BINDINGS, ThemeId};
use cpui::{App, Context, Offscreen, Shortcut};

use super::ui_cash_shop::click;

use crate::fixtures::{
    build_synthetic_npk, build_synthetic_v2_img, build_synthetic_v2_img_with_size, build_test_pack,
};

pub(super) fn control_bounds(ctx: &Context, label: &str) -> Option<cpui::accesskit::Rect> {
    ctx.accessibility().nodes.iter().find_map(|(_, node)| {
        (node.label() == Some(label) || node.value() == Some(label))
            .then(|| node.bounds())
            .flatten()
    })
}

fn point_at(ctx: &mut Context, label: &str) {
    let rect = control_bounds(ctx, label).unwrap_or_else(|| panic!("missing {label}"));
    ctx.input.pointer = Some((
        ((rect.x0 + rect.x1) / 2.0) as f32,
        ((rect.y0 + rect.y1) / 2.0) as f32,
    ));
}

#[test]
fn tag_filter_badge_restores_the_unfiltered_dictionary() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[("sample.etc", b"sample")]));
    app.session.tag_index.present_tags = vec!["first".into(), "match_this".into()];
    app.left_mode = 1;
    app.tag_filter = "MATCH_THIS".into();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100.0, 760.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "[match_this]").is_some());
    assert!(control_bounds(&ctx, "[first]").is_none());
    let close = ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.description() == Some("已筛选")).then(|| node.label().unwrap().to_owned())
        })
        .expect("close filter badge");
    click(&mut ctx, &mut target, &mut app, &close);
    ctx.frame(&mut target, &mut app);
    assert!(app.tag_filter.is_empty());
    assert!(control_bounds(&ctx, "[first]").is_some());
    assert!(control_bounds(&ctx, "2/2").is_some());
}

#[test]
fn offscreen_explorer_filename_hit_shows_full_title_without_opening_empty_find() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let title = "这是用于检查窄侧栏悬停提示是否保留末尾内容的很长的技能名称";
    let path = "skill/swordman/gorecross.skl";
    app.load_source_sync(memory_pvf(&[(
        path,
        format!("[name]\n`{title}`\n").as_bytes(),
    )]));
    app.show_left = true;
    app.show_right = false;
    app.left_pane_width = 220.;
    app.session.search_kind_idx = 2;
    app.session.search_text = "GoreCross.skl".into();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(900., 640., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "搜索");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.session.search_result.is_none() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
        ctx.frame(&mut target, &mut app);
    }
    ctx.frame(&mut target, &mut app);
    point_at(&mut ctx, "gorecross.skl");
    ctx.frame(&mut target, &mut app);
    std::thread::sleep(std::time::Duration::from_millis(
        u64::from(app.session.annotations.left.file_hover_delay_ms) + 50,
    ));
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, title).is_some());
    assert!(control_bounds(&ctx, path).is_some());
    click(&mut ctx, &mut target, &mut app, "gorecross.skl");
    assert_eq!(app.session.selected_path.as_deref(), Some(path));
    assert!(!app.editor.find.open);
}

#[test]
fn offscreen_outline_hover_and_summary_languages_keep_sources() {
    use arad_forge::core::catalog::{
        AnnotationProfile, NativeComment, ResolvedTag, SummaryLanguage,
    };
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let path = "skill/sample.skl";
    app.load_source_sync(memory_pvf(&[(path, b"[level property]\n1\n")]));
    app.select_file(path);
    app.show_left = false;
    app.show_right = true;
    app.right_tab = 0;
    let original = "스킬 특성 설명 스킬 레벨에 따라 달라지는 속성을 설정하는 항목입니다";
    app.session.selected_tags = vec![ResolvedTag {
        norm: "level property".into(),
        tag: "[level property]".into(),
        native_comments: vec![NativeComment {
            lang: "韩",
            text: original.into(),
            count: 1,
        }],
        library_comment: Some("[level property] //技能特征\n1 99 //技能级别".into()),
        prase_comment: None,
        user_comment: None,
    }];
    app.session.annotations.right.outline_note_max_chars = 12;
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100., 720., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    let short = arad_forge::core::catalog::clean_bookmark_summary(original, 12).unwrap();
    assert!(control_bounds(&ctx, original).is_none());
    point_at(&mut ctx, &short);
    ctx.frame(&mut target, &mut app);
    std::thread::sleep(std::time::Duration::from_millis(160));
    ctx.frame(&mut target, &mut app);
    let tip = control_bounds(&ctx, original).expect("full outline note");
    assert!(tip.x0 >= 0. && tip.x1 <= 1100.);
    app.session.annotations.right.show_outline_tooltips = false;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, original).is_none());
    ctx.input.pointer = None;
    app.session.annotations.left.derive_dir_notes = false;
    for (lang, _) in SummaryLanguage::OPTIONS {
        app.session.annotations.right.summary_language = lang;
        let json = app.session.annotations.to_json_string();
        let loaded = AnnotationProfile::from_json_str(&json).unwrap().0;
        assert_eq!(loaded.right, app.session.annotations.right);
        assert_eq!(loaded.left, app.session.annotations.left);
    }
    let old = r#"{"convenience":{"right":{"chinese_only_summaries":true}}}"#;
    let migrated = AnnotationProfile::from_json_str(old).unwrap().0;
    assert_eq!(migrated.right.summary_language, SummaryLanguage::Chinese);
    assert_eq!(migrated.left.file_hover_delay_ms, 400);
    assert!(migrated.right.show_outline_tooltips && migrated.left.derive_dir_notes);
    app.session.annotations.right.summary_language = SummaryLanguage::Chinese;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "技能特征").is_some());
    assert!(control_bounds(&ctx, &short).is_none());
    let section = &app.editor.outline()[0];
    let hover = app.session.describe_tag_hover(
        "[level property]",
        &section.norm,
        section.line,
        &section.col,
        app.editor.outline(),
        app.editor.lines(),
    );
    assert!(hover.lines.iter().any(|(line, _)| line.contains(original)));
    assert!(
        hover
            .lines
            .iter()
            .any(|(line, _)| line.contains("技能级别"))
    );
    app.session.annotations.right.summary_language = SummaryLanguage::Korean;
    assert_eq!(
        app.session
            .resolve_tag_summary(&section.norm, usize::MAX)
            .as_deref(),
        Some(original)
    );
    app.session.annotations.right.summary_language = SummaryLanguage::Bilingual;
    assert_eq!(
        app.session
            .resolve_section_summary(section, app.editor.lines(), usize::MAX)
            .unwrap(),
        format!("技能特征 · {original}")
    );
    let short_both = app.session.resolve_tag_summary(&section.norm, 12).unwrap();
    assert!(short_both.starts_with("技能特征 · 스킬"));
    app.session.annotations.right.bilingual_korean_first = true;
    assert_eq!(
        app.session
            .resolve_tag_summary(&section.norm, usize::MAX)
            .unwrap(),
        format!("{original} · 技能特征")
    );
    let short_ko = app.session.resolve_tag_summary(&section.norm, 12).unwrap();
    assert!(short_ko.starts_with("스킬 특성") && short_ko.contains(" · 技能"));
    let json = app.session.annotations.to_json_string();
    assert!(
        AnnotationProfile::from_json_str(&json)
            .unwrap()
            .0
            .right
            .bilingual_korean_first
    );
    app.session.selected_tags[0].library_comment = None;
    assert_eq!(
        app.session
            .resolve_tag_summary(&section.norm, usize::MAX)
            .as_deref(),
        Some(original)
    );
    app.session.annotations.right.summary_language = SummaryLanguage::Chinese;
    assert_eq!(
        app.session
            .resolve_section_summary(section, app.editor.lines(), 36),
        None
    );
    app.session.selected_tags[0].user_comment = Some("自定义技能说明".into());
    assert_eq!(
        app.session
            .resolve_section_summary(section, app.editor.lines(), 36)
            .as_deref(),
        Some("自定义技能说明")
    );
}

#[test]
fn offscreen_tree_aligns_sibling_files_and_directories_at_each_depth() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[
        ("equipment/character/armor/item.equ", b"item"),
        ("equipment/character/index.lst", b"index"),
        ("equipment/price.tbl", b"price"),
        ("root.str", b"root"),
    ]));
    app.session
        .expanded
        .extend(["equipment".into(), "equipment/character".into()]);
    app.session.rebuild_tree_rows();
    let mut ctx = Context::new(app.current_cpui_theme());
    for (width, scale) in [(200., 1.), (320., 1.5)] {
        app.left_pane_width = width;
        let mut target = Offscreen::new(1200., 720., scale).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let x = |name| {
            control_bounds(&ctx, name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .x0
        };
        for (folder, file) in [
            ("equipment", "root.str"),
            ("character", "price.tbl"),
            ("armor", "index.lst"),
        ] {
            assert!(
                (x(folder) - x(file)).abs() <= 1.,
                "{folder}: {} vs {file}: {}",
                x(folder),
                x(file)
            );
        }
        assert!(x("character") >= x("equipment") + 11.);
        assert!(x("armor") >= x("character") + 11.);
    }
}

#[test]
fn offscreen_tree_and_search_keep_fallback_names_and_skill_descriptions_without_packs() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.left_pane_width = 210.;
    app.session.annotations.left.file_hover_delay_ms = 100;
    app.load_source_sync(memory_pvf(&[
        (
            "monster/long_monster_filename.mob",
            "[name2]\n`雪山守卫队长`\n".as_bytes(),
        ),
        (
            "skill/long_skill_filename.skl",
            "[name2]\n`寒冰斩`\n[basic explain]\n`斩击前方敌人。\\n附加冰属性攻击。`\n".as_bytes(),
        ),
    ]));
    app.session
        .expanded
        .extend(["monster".into(), "skill".into()]);
    app.session.rebuild_tree_rows();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1000., 700., 1.5).unwrap();
    for search in [false, true] {
        ctx.input.pointer = None;
        if search {
            app.session.search_kind_idx = 3;
            app.session.search_text = "long_".into();
            ctx.frame(&mut target, &mut app);
            click(&mut ctx, &mut target, &mut app, "搜索");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            ctx.frame(&mut target, &mut app);
            if (!search || app.session.search_result.is_some())
                && control_bounds(&ctx, "— 雪山守卫队长").is_some()
                && control_bounds(&ctx, "— 寒冰斩").is_some()
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing secondary names: search={search}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        use arad_forge::core::catalog::FileHover;
        for mode in [FileHover::Detailed, FileHover::Basic, FileHover::Off] {
            app.session.annotations.left.file_hover = mode;
            point_at(&mut ctx, "long_skill_filename.skl");
            ctx.frame(&mut target, &mut app);
            std::thread::sleep(std::time::Duration::from_millis(180));
            ctx.frame(&mut target, &mut app);
            assert_eq!(
                control_bounds(&ctx, "斩击前方敌人。\n附加冰属性攻击。").is_some(),
                mode == FileHover::Detailed,
                "description: {mode:?} search={search}"
            );
            assert_eq!(
                control_bounds(&ctx, "skill/long_skill_filename.skl").is_some(),
                mode != FileHover::Off,
                "path: {mode:?} search={search}"
            );
            assert!(control_bounds(&ctx, "— 寒冰斩").is_some());
        }
        app.session.annotations.left.file_hover = FileHover::Detailed;
    }
}

#[test]
fn offscreen_pinned_skill_uses_the_rooted_archive_path_for_preview_and_open() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let path = "/skill/special.skl";
    app.load_source_sync(memory_pvf(&[(
        path,
        b"[name]\n`Special`\n[explain]\n`Pinned explanation`\n",
    )]));
    app.session.expanded.clear();
    app.session.rebuild_tree_rows();
    app.session.annotations.left.file_hover_delay_ms = 100;
    app.session.annotations.toggle_pin(path);
    assert_eq!(
        app.session.annotations.left.pinned_paths,
        ["skill/special.skl"]
    );
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100., 720., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    point_at(&mut ctx, "special.skl");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if control_bounds(&ctx, "Pinned explanation").is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "missing pinned skill preview"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(control_bounds(&ctx, path).is_some());
    click(&mut ctx, &mut target, &mut app, "special.skl");
    assert_eq!(app.session.selected_path.as_deref(), Some(path));
}

#[test]
fn offscreen_directory_titles_follow_file_notes_without_image_packs() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let dir = "monster/babydragon";
    let path = "monster/babydragon/babydragon.mob";
    app.load_source_sync(memory_pvf(&[(path, "[name]\n`弗利特`\n".as_bytes())]));
    app.show_left = true;
    app.session.expanded.insert("monster".into());
    app.session.expanded.remove(dir);
    app.session.rebuild_tree_rows();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100., 720., 1.).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if control_bounds(&ctx, "— 弗利特").is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "missing derived directory title"
        );
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    assert!(control_bounds(&ctx, "babydragon.mob").is_none());
    app.session.annotations.set_file_note(path, "文件备注");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "— 文件备注").is_some());
    app.session.annotations.left.derive_dir_notes = false;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "— 文件备注").is_none());
    app.session.annotations.set_dir_note(dir, "目录备注");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "— 目录备注").is_some());
    app.session.annotations.left.derive_dir_notes = true;
    app.session.set_dir_note(r"Monster\BabyDragon", "").unwrap();
    assert!(app.session.annotations.has_dir_override(dir));
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "— 文件备注").is_none());
    app.session.reset_dir_note_to_default(dir).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "— 文件备注").is_some());
    app.session.annotations.left.show_dir_notes = false;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "— 文件备注").is_none());
}

#[test]
fn offscreen_annotation_controls_hide_without_deleting_directory_notes() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[("a/item.etc", b"sample")]));
    app.session.annotations.set_dir_note("a", "手工备注");
    // The tab hit boxes move while the sheet slides in. A fixed number of
    // offscreen frames is not a fixed amount of animation time.
    let mut ctx = Context::new(cpui::Theme {
        motion: 0.0,
        ..app.current_cpui_theme()
    });
    ctx.set_keymap(arad_forge::ui::default_keymap());
    let mut target = Offscreen::new(1280., 860., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::parse("ctrl-,").unwrap());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "文件树与备注");
    ctx.frame(&mut target, &mut app);
    use arad_forge::core::catalog::{AnnotationProfile, FileHover, SummaryLanguage};
    for (label, expected) in [
        ("关闭悬浮卡", FileHover::Off),
        ("仅基本信息", FileHover::Basic),
        ("含技能说明", FileHover::Detailed),
    ] {
        click(&mut ctx, &mut target, &mut app, label);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.session.annotations.left.file_hover, expected);
        assert!(app.session.annotations.left.show_file_notes);
        assert_eq!(
            AnnotationProfile::from_json_str(&app.session.annotations.to_json_string())
                .unwrap()
                .0
                .left
                .file_hover,
            expected
        );
    }
    app.session.annotations.left.file_hover_delay_ms = 650;
    let loaded = AnnotationProfile::from_json_str(&app.session.annotations.to_json_string())
        .unwrap()
        .0;
    assert_eq!(loaded.left.file_hover_delay_ms, 650);
    click(&mut ctx, &mut target, &mut app, "隐藏目录备注");
    assert_eq!(app.session.resolve_tree_dir_note("a"), None);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "显示目录备注");
    assert_eq!(app.session.resolve_tree_dir_note("a"), Some("手工备注"));
    click(
        &mut ctx,
        &mut target,
        &mut app,
        "用同名脚本的文件备注补全空白目录备注",
    );
    assert!(!app.session.annotations.left.derive_dir_notes);
    click(&mut ctx, &mut target, &mut app, "编辑器与大纲");
    ctx.frame(&mut target, &mut app);
    // The priority can be chosen even before enabling the bilingual mode.
    click(&mut ctx, &mut target, &mut app, "韩文优先");
    assert!(app.session.annotations.right.bilingual_korean_first);
    assert_eq!(
        app.session.annotations.right.summary_language,
        SummaryLanguage::Auto
    );
    for (label, expected) in [
        ("仅中文", SummaryLanguage::Chinese),
        ("仅韩文", SummaryLanguage::Korean),
        ("中韩双语", SummaryLanguage::Bilingual),
        ("自动", SummaryLanguage::Auto),
    ] {
        click(&mut ctx, &mut target, &mut app, label);
        assert_eq!(app.session.annotations.right.summary_language, expected);
        if expected == SummaryLanguage::Bilingual {
            ctx.frame(&mut target, &mut app);
            assert!(app.session.annotations.right.bilingual_korean_first);
            click(&mut ctx, &mut target, &mut app, "中文优先");
            assert!(!app.session.annotations.right.bilingual_korean_first);
        }
    }
    click(
        &mut ctx,
        &mut target,
        &mut app,
        "悬停大纲行时显示完整节名和摘要",
    );
    assert!(!app.session.annotations.right.show_outline_tooltips);
    assert!(app.session.annotations.right.show_hover_cards);
}

#[test]
fn offscreen_tag_hover_uses_the_original_comment_not_the_summary() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[("sample.etc", b"sample")]));
    let comment = "标签的完整注释应当保留超出单行摘要长度的内容，包括末尾的文字";
    app.session.tag_index.present_tags = vec!["custom tag".into()];
    app.session
        .tag_store
        .sync_user_rules(&[arad_forge::core::catalog::UserTagRule::normalized(
            "custom tag",
            "*",
            None,
            comment,
        )
        .unwrap()]);
    app.left_mode = 1;
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100., 760., 1.).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, comment).is_none());
    point_at(&mut ctx, "[custom tag]");
    ctx.frame(&mut target, &mut app);
    std::thread::sleep(std::time::Duration::from_millis(130));
    ctx.frame(&mut target, &mut app);
    let tip = control_bounds(&ctx, comment).expect("full tag comment");
    assert!(tip.x0 > 0. && tip.x1 < 1100.);
}

#[test]
fn offscreen_archive_search_opens_find_and_closing_clears_matches() {
    use arad_forge::core::script::buffer::Pos;

    let path = &format!(
        "equipment/{}search.etc",
        "a-long-directory-name/another-long-directory/".repeat(12)
    );
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = true;
    app.show_right = false;
    app.left_pane_width = 200.0;
    app.load_source_sync(memory_pvf(&[(path, b"heading\nmarker.a\nmarker.a")]));
    app.session.search_text = "marker.a".into();
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.set_keymap(arad_forge::ui::default_keymap());
    let mut target = Offscreen::new(820.0, 620.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "搜索");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while control_bounds(&ctx, "search.etc").is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "archive search result"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        ctx.frame(&mut target, &mut app);
    }
    let filename = control_bounds(&ctx, "search.etc").unwrap();
    assert!(filename.x1 < f64::from(app.left_pane_width));
    app.session.search_text.clear();
    app.session.search_kind_idx = 3;
    point_at(&mut ctx, "search.etc");
    ctx.frame(&mut target, &mut app);
    std::thread::sleep(std::time::Duration::from_millis(
        u64::from(app.session.annotations.left.file_hover_delay_ms) + 50,
    ));
    ctx.frame(&mut target, &mut app);
    let stale_row = control_bounds(&ctx, "search.etc").unwrap();
    assert_eq!(
        filename.y0, stale_row.y0,
        "editing a query must not shift results"
    );
    let tooltip = control_bounds(&ctx, path).expect("full search path tooltip");
    assert!(
        control_bounds(&ctx, "25 字节").is_some(),
        "search result size"
    );
    assert!(tooltip.x0 > 0.0 && tooltip.x1 < 820.0);
    assert!(tooltip.y0 > 0.0 && tooltip.y1 < 620.0);
    #[cfg(any(windows, target_os = "macos"))]
    {
        let selected = app.session.selected_path.clone();
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        let (x, y) = ctx.input.pointer.unwrap();
        ctx.input.pointer = Some((x + 24.0, y));
        let drag = ctx
            .frame(&mut target, &mut app)
            .drag_out
            .expect("search result starts a native file drag");
        assert_eq!(drag.label(), "1 file");
        assert!(drag.as_files().is_empty());
        ctx.input.drag_ended = Some(cpui::DragEnd::Cancelled);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.session.selected_path, selected);
    }
    click(&mut ctx, &mut target, &mut app, "search.etc");
    assert!(app.editor.find.open);
    assert_eq!(app.editor.find.query, "marker.a");
    assert_eq!(app.editor.find.matches.len(), 2);
    assert_eq!(app.editor.caret().line, 1);
    assert!(control_bounds(&ctx, "1/2").is_some());

    click(&mut ctx, &mut target, &mut app, "返回文件树");
    assert!(control_bounds(&ctx, "marker.a").is_some());
    click(&mut ctx, &mut target, &mut app, "×");
    assert!(!app.editor.find.open);
    assert!(app.editor.find.matches.is_empty());
    assert!(app.editor.cursor_snapshot().selected_text.is_none());
    assert!(control_bounds(&ctx, "marker.a").is_none());

    ctx.input.pointer = None;
    ctx.input.push_key(cpui::Key::F3);
    ctx.frame(&mut target, &mut app);
    assert!(app.editor.find.open);
    assert_eq!(app.editor.caret().line, 2);

    ctx.input.push_shortcut(Shortcut::parse("ctrl-f").unwrap());
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::command('a'));
    ctx.input.text.push_str("heading");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.editor.find.query, "heading");
    assert_eq!(app.editor.find.matches.len(), 1);
    assert_eq!(app.editor.caret().line, 0);
    ctx.input.push_key(cpui::Key::SelectAll);
    ctx.input.push_key(cpui::Key::Backspace);
    ctx.frame(&mut target, &mut app);
    assert!(app.editor.find.open);
    assert!(app.editor.find.matches.is_empty());
    assert!(app.editor.cursor_snapshot().selected_text.is_none());
    ctx.input.text.push_str("marker.a");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.editor.find.matches.len(), 2);
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.editor.find.open);
    assert!(app.editor.find.matches.is_empty());
    assert!(app.editor.cursor_snapshot().selected_text.is_none());
    assert!(control_bounds(&ctx, "marker.a").is_none());

    app.editor.select_range(Pos::new(2, 3), Pos::new(2, 3));
    app.session.search_text = "search.".into();
    click(&mut ctx, &mut target, &mut app, "搜索");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.session.search_result.is_none() {
        assert!(std::time::Instant::now() < deadline, "second search result");
        std::thread::sleep(std::time::Duration::from_millis(5));
        ctx.frame(&mut target, &mut app);
    }
    // Match the search row. The open tab shares its filename.
    let result = ctx
        .accessibility()
        .nodes
        .iter()
        .filter(|(_, node)| {
            node.label() == Some("search.etc") || node.value() == Some("search.etc")
        })
        .filter_map(|(_, node)| node.bounds())
        .find(|bounds| bounds.x1 < f64::from(app.left_pane_width))
        .expect("result in the search pane");
    ctx.input.pointer = Some((
        ((result.x0 + result.x1) / 2.0) as f32,
        ((result.y0 + result.y1) / 2.0) as f32,
    ));
    ctx.frame(&mut target, &mut app);
    ctx.input.secondary = true;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "打开并在目录树中定位");
    assert!(app.session.search_result.is_none());
    assert_eq!(app.session.selected_path.as_deref(), Some(path.as_str()));
    assert_eq!(app.editor.caret(), Pos::new(2, 3));
}

#[test]
fn offscreen_archive_drop_layout_keeps_long_paths_and_actions_inside_dialog() {
    let filename = format!("{}-候选版本.PVF", "ArchiveRevision".repeat(8));
    let archive = std::path::Path::new("archives")
        .join("目录较长的测试封包")
        .join("nested-archive-directory")
        .join(&filename);
    let full_path = archive.to_string_lossy();

    for (width, height, scale, theme, dirty) in [
        (960.0, 620.0, 1.0, ThemeId::ZedOneLight, false),
        (310.0, 520.0, 1.5, ThemeId::CatppuccinMocha, true),
    ] {
        let path = "etc/draft.etc";
        let mut app = AradForgeApp::with_prefs(UserPrefs {
            theme_id: theme.id_str().into(),
            ..UserPrefs::default()
        });
        app.load_source_sync(memory_pvf(&[(path, b"before")]));
        app.select_file(path);
        // Cover a saved wide sidebar at the main window's minimum size,
        // and the narrow layout shared by the floating editor.
        app.left_pane_width = 520.0;
        app.show_left = width >= 960.0;
        app.show_right = app.show_left;
        if dirty {
            app.editor.replace_all_text("draft", 1);
        }
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(width, height, scale).unwrap();
        ctx.input.file_hover = true;
        ctx.frame(&mut target, &mut app);
        ctx.set_theme(cpui::Theme {
            motion: 0.0,
            ..app.current_cpui_theme()
        });
        for label in ["检查", "编辑操作"] {
            let bounds = control_bounds(&ctx, label).unwrap_or_else(|| panic!("missing {label}"));
            assert!(bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width) - 6.0);
        }
        let hint = control_bounds(&ctx, "拖到这里打开封包").expect("drop hint");
        assert!((hint.x0 + hint.x1 - f64::from(width)).abs() < 2.0);
        ctx.input.file_hover = false;
        ctx.input.dropped = vec![archive.clone()];
        ctx.frame(&mut target, &mut app);
        let (title, cancel, open) = if dirty {
            ("打开新封包前要保存吗？", "取消", "不保存")
        } else {
            ("打开封包？", "取消", "打开")
        };
        let panel = ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.is_modal() && node.label() == Some(title))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("archive dialog");
        assert!(panel.x0 >= 15.0 && panel.x1 <= f64::from(width) - 15.0);
        assert!(panel.y0 >= 15.0 && panel.y1 <= f64::from(height) - 15.0);
        for label in [&full_path, "复制路径", cancel, open] {
            let bounds = control_bounds(&ctx, label).unwrap_or_else(|| panic!("missing {label}"));
            assert!(
                bounds.x0 >= panel.x0 + 18.0
                    && bounds.x1 <= panel.x1 - 18.0
                    && bounds.y0 >= panel.y0
                    && bounds.y1 <= panel.y1 - 18.0,
                "{theme:?} {label} outside the dialog content: {bounds:?} / {panel:?}"
            );
        }
        if dirty {
            let save = control_bounds(&ctx, "另存为…").expect("save action");
            assert!(save.x0 >= panel.x0 + 18.0 && save.x1 <= panel.x1 - 18.0);
            assert!(save.y0 >= panel.y0 && save.y1 <= panel.y1 - 18.0);
        }
        let path = control_bounds(&ctx, &full_path).unwrap();
        assert!(path.y1 - path.y0 > 22.0, "path should wrap");

        point_at(&mut ctx, "复制路径");
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        let frame = ctx.frame(&mut target, &mut app);
        assert_eq!(frame.clipboard.as_deref(), Some(full_path.as_ref()));
    }
}

#[test]
fn offscreen_archive_drop_confirms_before_loading_and_protects_drafts() {
    struct EditAfterConfirmation {
        app: AradForgeApp,
        injected: bool,
    }

    impl App for EditAfterConfirmation {
        fn ui(&mut self, ui: &mut cpui::Ui<'_>) {
            let was_open = ui.is_dialog_open("open-dropped-archive");
            self.app.ui(ui);
            if was_open && !self.injected && !ui.is_dialog_open("open-dropped-archive") {
                self.app.editor = arad_forge::ui::widgets::CodeEditor::new();
                self.app.editor.set_text("before".into(), false);
                self.app.editor.replace_all_text("new draft", 2);
                self.injected = true;
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("新封包.PVF");
    build_test_pack()
        .save(&archive, &std::sync::atomic::AtomicU32::new(0))
        .unwrap();
    let bad_archive = dir.path().join("invalid.pvf");
    std::fs::write(&bad_archive, b"invalid sample").unwrap();
    let path = "etc/draft.etc";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[(path, b"before")]));
    app.select_file(path);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1000.0, 680.0, 1.0).unwrap();
    ctx.input.file_hover = true;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "拖到这里打开封包").is_some());
    // Drop and hover can arrive in the same frame.
    ctx.input.dropped = vec![archive.clone()];
    ctx.frame(&mut target, &mut app);
    ctx.input.file_hover = false;
    assert!(control_bounds(&ctx, "拖到这里打开封包").is_none());
    assert!(control_bounds(&ctx, "打开封包？").is_some());
    assert!(control_bounds(&ctx, &archive.display().to_string()).is_some());
    assert_eq!(app.session.selected_path.as_deref(), Some(path));
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    for _ in 0..12 {
        ctx.frame(&mut target, &mut app);
    }
    assert_eq!(app.session.selected_path.as_deref(), Some(path));

    app.editor.replace_all_text("draft", 1);
    assert!(app.editor.is_dirty());
    ctx.input.dropped = vec![archive.clone()];
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "取消");
    assert_eq!(app.editor.text(), "draft");

    ctx.input.dropped = vec![archive.clone()];
    ctx.frame(&mut target, &mut app);
    point_at(&mut ctx, "不保存");
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    app.editor.replace_all_text("changed while confirming", 2);
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "不保存").is_some());
    assert_eq!(app.editor.text(), "changed while confirming");
    click(&mut ctx, &mut target, &mut app, "取消");

    // A rebuilt editor at the same path used to repeat the old draft's local version.
    app.editor = arad_forge::ui::widgets::CodeEditor::new();
    app.editor.set_text("before".into(), false);
    app.editor.replace_all_text("first draft", 1);
    ctx.input.dropped = vec![archive.clone()];
    ctx.frame(&mut target, &mut app);
    point_at(&mut ctx, "不保存");
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    // A fast job may finish in a later layout pass of the release frame.
    let mut harness = EditAfterConfirmation {
        app,
        injected: false,
    };
    ctx.frame(&mut target, &mut harness);
    assert!(harness.injected, "edit injected after confirmation");
    let mut app = harness.app;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while control_bounds(&ctx, "打开封包时又有了改动，请重新确认").is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "stale approval rejected"
        );
        assert_eq!(app.session.selected_path.as_deref(), Some(path));
        std::thread::sleep(std::time::Duration::from_millis(5));
        ctx.frame(&mut target, &mut app);
    }
    assert_eq!(app.editor.text(), "new draft");

    ctx.input.dropped = vec![bad_archive];
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "不保存");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !app
        .session
        .logs
        .iter()
        .any(|line| line.starts_with("[错误]"))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "invalid archive result"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        ctx.frame(&mut target, &mut app);
    }
    assert_eq!(app.editor.text(), "new draft");

    ctx.input.dropped = vec![archive.clone()];
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "不保存");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.session.source_path().as_ref() != Some(&archive) {
        assert!(
            std::time::Instant::now() < deadline,
            "archive opened after confirmation"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        ctx.frame(&mut target, &mut app);
    }
    assert!(!app.editor.is_dirty());
}

#[test]
fn offscreen_editor_replace_tracks_text_edits_and_expands_captures() {
    use arad_forge::core::script::buffer::Pos;

    let path = "etc/replace.etc";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(memory_pvf(&[(path, b"val=100\nval=200\nval=300")]));
    app.select_file(path);
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.set_keymap(arad_forge::ui::default_keymap());
    let mut target = Offscreen::new(880.0, 480.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::parse("ctrl-h").unwrap());
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, ".*");
    ctx.input.push_shortcut(Shortcut::parse("ctrl-h").unwrap());
    ctx.frame(&mut target, &mut app);
    ctx.input.text.push_str(r"^val=(\d+)");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "1/3").is_some());
    ctx.input.push_key(cpui::Key::F3);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.editor.caret().line, 1);

    app.editor.replace_all_text("val=200\nval=300", 1);
    app.editor.goto_line(0);
    app.editor.find.replacement = "number=$1".into();
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "1/2").is_some());
    click(&mut ctx, &mut target, &mut app, "替换");
    assert_eq!(app.editor.text(), "number=200\nval=300");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("val=300")
    );

    app.editor.select_range(Pos::new(1, 0), Pos::new(1, 7));
    click(&mut ctx, &mut target, &mut app, "×");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("val=300")
    );

    ctx.input.push_key(cpui::Key::F3);
    ctx.frame(&mut target, &mut app);
    assert!(app.editor.find.open);
    app.editor.select_range(Pos::new(1, 0), Pos::new(1, 7));
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.editor.find.open);
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("val=300")
    );
}

pub(super) fn open_context_menu(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut AradForgeApp,
    label: &str,
) {
    point_at(ctx, label);
    ctx.input.secondary = true;
    ctx.frame(target, app);
    ctx.frame(target, app);
}

#[test]
fn offscreen_tab_mouse_actions_close_the_intended_tabs() {
    let paths = ["a.etc", "b.etc", "c.etc", "d.etc"].map(|name| format!("etc/{name}"));
    let files = paths
        .each_ref()
        .map(|path| (path.as_str(), b"notes".as_slice()));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(memory_pvf(&files));
    for file in &paths {
        app.select_file(file);
    }
    app.select_file(&paths[0]);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100.0, 520.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);

    point_at(&mut ctx, "d.etc");
    ctx.input.middle_pressed = true;
    ctx.input.middle_down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.middle_down = false;
    ctx.input.middle_released = true;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.open_tabs, paths[..3]);
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[0]));

    open_context_menu(&mut ctx, &mut target, &mut app, "b.etc");
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[0]));
    click(&mut ctx, &mut target, &mut app, "关闭左侧所有标签");
    assert_eq!(app.session.open_tabs, paths[1..3]);
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[1]));

    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "b.etc");
    click(&mut ctx, &mut target, &mut app, "关闭右侧所有标签");
    assert_eq!(app.session.open_tabs, paths[1..2]);
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[1]));

    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "b.etc");
    click(&mut ctx, &mut target, &mut app, "关闭此标签");
    assert!(app.session.open_tabs.is_empty());
    assert!(app.session.selected_path.is_none());
}

#[test]
fn offscreen_tab_menu_groups_and_closes_documents() {
    let paths = ["etc/a.etc", "etc/b.etc", "etc/c.etc"];
    let files = paths.map(|path| (path, b"notes\nsecond line".as_slice()));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(memory_pvf(&files));
    for path in paths {
        app.select_file(path);
    }
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1180.0, 740.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);

    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "关闭其他标签");
    assert_eq!(app.session.open_tabs, [paths[0]]);
    assert_eq!(app.session.selected_path.as_deref(), Some(paths[0]));

    app.select_file(paths[1]);
    app.editor.goto_line(1);
    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "新建垂直文档组");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.selected_path.as_deref(), Some(paths[0]));
    assert!(control_bounds(&ctx, "a.etc").unwrap().x0 > control_bounds(&ctx, "b.etc").unwrap().x0);

    click(&mut ctx, &mut target, &mut app, "激活文档组");
    assert_eq!(app.session.selected_path.as_deref(), Some(paths[1]));
    assert_eq!(app.editor.caret().line, 1);
    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "新建水平文档组");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "a.etc").unwrap().y0 > control_bounds(&ctx, "b.etc").unwrap().y0);

    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "浮动");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "a.etc").is_none());
    assert!(arad_forge::ui::AradForgeApp::close_requested(
        &mut app,
        cpui::Window::named("document-group")
    ));
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "a.etc").is_some());

    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "停靠");
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        control_bounds(&ctx, "a.etc").unwrap().y0,
        control_bounds(&ctx, "b.etc").unwrap().y0
    );

    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "关闭所有标签");
    assert!(app.session.open_tabs.is_empty());
    assert!(app.session.selected_path.is_none());
}

#[test]
fn offscreen_tab_drafts_survive_switches_moves_and_confirmed_close() {
    let paths = ["etc/a.etc", "etc/b.etc", "etc/c.etc"];
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(memory_pvf(
        &paths.map(|path| (path, b"original\nline two".as_slice())),
    ));
    for path in paths {
        app.select_file(path);
    }
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1180.0, 740.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "a.etc");
    click(&mut ctx, &mut target, &mut app, "新建垂直文档组");
    app.editor.replace_all_text("draft a", 1);

    app.select_file(paths[1]);
    app.editor.replace_all_text("draft b", 2);
    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "c.etc");
    click(&mut ctx, &mut target, &mut app, "新建垂直文档组");
    assert_eq!(app.session.selected_path.as_deref(), Some(paths[2]));
    app.select_file(paths[0]);
    assert_eq!(app.editor.text(), "draft a");
    assert!(app.editor.is_dirty());
    assert!(app.editor.undo());
    assert_eq!(app.editor.text(), "original\nline two");
    assert!(app.editor.redo());

    app.select_file(paths[1]);
    assert_eq!(app.editor.text(), "draft b");
    ctx.frame(&mut target, &mut app);
    open_context_menu(&mut ctx, &mut target, &mut app, "● a.etc");
    click(&mut ctx, &mut target, &mut app, "关闭此标签");
    assert!(app.session.open_tabs.iter().any(|path| path == paths[0]));
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "放弃修改");
    assert!(!app.session.open_tabs.iter().any(|path| path == paths[0]));
    assert_eq!(app.editor.text(), "draft b");
    assert!(app.editor.is_dirty());
    assert_eq!(app.session.selected_raw, b"original\nline two");
}

#[test]
fn tab_capacity_evicts_a_clean_tab_before_an_unapplied_edit() {
    let paths: Vec<_> = (0..17).map(|index| format!("etc/{index}.etc")).collect();
    let files: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), b"original".as_slice()))
        .collect();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&files));
    app.select_file(&paths[0]);
    app.editor.replace_all_text("draft", 1);
    for path in &paths[1..] {
        app.select_file(path);
    }
    assert_eq!(app.session.open_tabs.len(), 16);
    assert!(!app.session.open_tabs.contains(&paths[1]));
    app.select_file(&paths[0]);
    assert_eq!(app.editor.text(), "draft");
    assert!(app.editor.is_dirty());
}

#[test]
fn navigating_to_the_active_tab_reloads_applied_changes() {
    let path = "etc/notes.etc";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[(path, b"original")]));
    app.select_file(path);
    assert!(matches!(
        app.session.apply_edit("updated\nsecond line"),
        EditOutcome::Applied { .. }
    ));
    app.navigate_to(path, 1);
    assert_eq!(app.editor.text(), "updated\nsecond line");
    assert_eq!(app.editor.caret().line, 1);
}

#[test]
fn offscreen_stale_draft_cannot_overwrite_a_refreshed_entry() {
    let path = "etc/edit.etc";
    let other = "etc/other.etc";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(memory_pvf(&[(path, b"original"), (other, b"other")]));
    app.select_file(path);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 520.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "文件编辑器");
    ctx.input.push_key(cpui::Key::End);
    ctx.input.text.push_str(" draft");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.editor.text(), "original draft");

    app.session
        .source_clone()
        .unwrap()
        .write()
        .unwrap()
        .replace_entry(path, b"replacement")
        .unwrap();
    app.session.refresh_selected_file();
    app.select_file(other);
    app.select_file(path);
    assert_eq!(app.editor.text(), "original draft");
    assert!(app.editor.is_dirty());
    app.editor.replace_all_text("should remain read-only", 1);
    assert_eq!(app.editor.text(), "original draft");

    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "应用");
    assert_eq!(app.session.selected_raw, b"replacement");
    assert!(app.editor.is_dirty());
    assert_eq!(app.session.history.cursor, 0);
}

#[test]
fn oversized_text_preview_cannot_apply_the_empty_editor_placeholder() {
    let path = "etc/large.etc";
    let raw = vec![b'a'; arad_forge::service::MAX_EDITOR_BYTES + 1];
    let mut session = arad_forge::service::WorkspaceSession::new_ephemeral();
    session.load_source_sync(memory_pvf(&[(path, &raw)]));
    let doc = session.select_file(path).unwrap();
    assert!(doc.read_only && doc.text.is_empty());
    assert!(matches!(session.apply_edit(""), EditOutcome::NotEditable));
    assert_eq!(session.selected_raw, raw);
}

#[test]
fn offscreen_large_string_table_keeps_background_results_on_the_requested_file() {
    let path = "equipment/equipment.jpn.str";
    let small_path = "etc/notes.etc";
    let raw = b"name>value\r\n".repeat(23000);
    let source = memory_pvf(&[(path, &raw), (small_path, b"notes")]);
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(source);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(800.0, 520.0, 1.0).unwrap();
    app.select_file(path);
    assert!(!app.session.is_editable_file());
    app.select_file(small_path);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.editor.text(), "notes");
    app.navigate_to(path, 20000);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !app.session.is_editable_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "string table failed to load"
        );
        ctx.frame(&mut target, &mut app);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.editor.caret().line, 20000);
    assert_eq!(app.editor.text().as_bytes(), raw);
    app.select_file(small_path);
    app.select_file(path);
    assert!(app.session.is_editable_file());
    assert_eq!(app.editor.text().as_bytes(), raw);
    assert_eq!(app.editor.caret().line, 20000);

    app.select_file(small_path);
    let mut replacement = raw;
    replacement[0] = b'N';
    app.session
        .source_clone()
        .unwrap()
        .write()
        .unwrap()
        .replace_entry(path, &replacement)
        .unwrap();
    app.select_file(path);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !app.session.is_editable_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "modified string table failed to load"
        );
        ctx.frame(&mut target, &mut app);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.editor.text().as_bytes(), replacement);
    assert_eq!(app.editor.caret().line, 0);
}

#[test]
fn offscreen_archive_and_entry_paths_keep_their_context_and_actions() {
    let mut pack = build_test_pack();
    let archive = std::path::Path::new("archives")
        .join("long-directory-name-".repeat(5))
        .join("测试版本")
        .join("Script.pvf");
    let absolute = std::path::absolute(&archive).unwrap();
    pack.path = Some(archive);
    let mut app = AradForgeApp::with_prefs(UserPrefs {
        show_left: false,
        show_right: false,
        ..Default::default()
    });
    app.load_source_sync(Source::Classic(pack));
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    for scale in [1.0, 1.5] {
        ctx.set_text_scale(cpui::TextScale::Fixed(scale));
        ctx.frame(&mut target, &mut app);
        let parent = format!("测试版本{}", std::path::MAIN_SEPARATOR);
        let dir = control_bounds(&ctx, &parent).unwrap();
        let name = control_bounds(&ctx, "Script.pvf").unwrap();
        let menu = control_bounds(&ctx, "封包路径").unwrap();
        let toggle = control_bounds(&ctx, "切换明暗主题").unwrap();
        assert!(dir.width() > 20.0 && dir.x1 <= name.x0 && name.width() > 50.0);
        assert!(name.x1 <= menu.x0 && menu.x1 + 30.0 <= toggle.x0);
        assert!(control_bounds(&ctx, "最小化").unwrap().x1 <= 960.0);
    }
    click(&mut ctx, &mut target, &mut app, "封包路径");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, &absolute.to_string_lossy()).is_some());
    click(&mut ctx, &mut target, &mut app, "复制完整路径");
    ctx.set_text_scale(cpui::TextScale::Fixed(1.0));
    app.select_file("n_string.lst");
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "根目录 /").is_some());
    let entry = "skill/swordman/ghostslash.skl";
    app.select_file(entry);
    ctx.frame(&mut target, &mut app);
    #[cfg(any(windows, target_os = "macos"))]
    {
        point_at(&mut ctx, "swordman/");
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.pointer.as_mut().unwrap().0 += 32.0;
        let frame = ctx.frame(&mut target, &mut app);
        assert_eq!(frame.drag_out, Some(cpui::DragOut::text(entry)));
        ctx.input.drag_ended = Some(cpui::DragEnd::Cancelled);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(!app.show_left, "dragging must not also reveal the file");
    }
    click(&mut ctx, &mut target, &mut app, "swordman/");
    ctx.frame(&mut target, &mut app);
    assert!(app.show_left && app.session.expanded.contains("skill/swordman"));
    open_context_menu(&mut ctx, &mut target, &mut app, "swordman/");
    point_at(&mut ctx, "复制包内路径");
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    let frame = ctx.frame(&mut target, &mut app);
    assert_eq!(frame.clipboard.as_deref(), Some(entry));
}

#[test]
fn offscreen_encoding_menu_refreshes_visible_tree_and_editor_together() {
    use arad_forge::core::{archive::classic::ClassicPack, text::TextEncoding};
    let path = "equipment/shoes.equ";
    let raw = TextEncoding::KR.encode("[name]\n`샌들`\n[rarity]\n2\n");
    let mut pack =
        ClassicPack::from_memory_files(b"test".to_vec(), 1, 0, TextEncoding::KR, &[(path, &raw)]);
    pack.encoding_auto = true;
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(pack));
    app.session.expand_ancestors(path);
    app.select_file(path);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 720.0, 1.0).unwrap();
    for (choice, expected, stale) in [
        (None, "샌들", "击甸"),
        (Some("CN · GBK"), "击甸", "샌들"),
        (Some("KR · CP949"), "샌들", "击甸"),
    ] {
        if let Some(choice) = choice {
            let label = app.session.detected_encoding_label.clone();
            click(&mut ctx, &mut target, &mut app, &label);
            click(&mut ctx, &mut target, &mut app, choice);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            ctx.frame(&mut target, &mut app);
            if control_bounds(&ctx, &format!("— {expected}")).is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "tree did not show {expected}; editor: {}",
                app.editor.text()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(control_bounds(&ctx, &format!("— {stale}")).is_none());
        assert!(app.editor.text().contains(expected));
    }
}

#[test]
fn offscreen_status_encoding_menu_switches_once_and_protects_drafts() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[("notes.txt", b"original")]));
    app.select_file("notes.txt");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 720.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    let label = app.session.detected_encoding_label.clone();
    assert!(control_bounds(&ctx, &label).unwrap().y0 > 670.0);
    click(&mut ctx, &mut target, &mut app, &label);
    click(&mut ctx, &mut target, &mut app, "CN · GBK");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.encoding_idx, 2);
    assert!(control_bounds(&ctx, "封包编码").is_none());
    app.editor.replace_all_text("draft", 1);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "CN");
    click(&mut ctx, &mut target, &mut app, "KR · CP949");
    assert_eq!(app.session.encoding_idx, 2);
    assert_eq!(app.session.detected_encoding_label, "CN");
    assert_eq!(app.editor.text(), "draft");
    assert!(app.editor.is_dirty());
}

#[test]
fn offscreen_editor_context_menu_reveals_an_offscreen_file_in_the_tree() {
    let paths: Vec<_> = (0..80)
        .map(|i| format!("equipment/nested/{i:02}.str"))
        .collect();
    let files: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), b"name>Sample".as_slice()))
        .collect();
    let file = &paths[79];
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.left_mode = 1;
    app.load_source_sync(memory_pvf(&files));
    app.select_file(file);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 520.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "79.str").is_some());

    open_context_menu(&mut ctx, &mut target, &mut app, "文件编辑器");
    click(&mut ctx, &mut target, &mut app, "在目录树中定位当前文件");
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.show_left);
    assert_eq!(app.left_mode, 0);
    assert_eq!(app.session.selected_path.as_ref(), Some(file));
    assert!(app.session.expanded.contains("equipment/nested"));
    assert!(ctx.accessibility().nodes.iter().any(|(_, node)| {
        (node.label() == Some("79.str") || node.value() == Some("79.str"))
            && node
                .bounds()
                .is_some_and(|rect| rect.x1 < app.left_pane_width as f64)
    }));
}

#[test]
fn offscreen_tree_follows_tab_changes_without_taking_over_manual_browsing() {
    let mut paths: Vec<_> = (0..80).map(|i| format!("first/{i:02}.lst")).collect();
    paths.push("second/nested/other.lst".into());
    let files: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), b"contents".as_slice()))
        .collect();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_right = false;
    app.session.annotations.left.show_file_notes = false;
    app.load_source_sync(memory_pvf(&files));
    for path in [&paths[79], &paths[80], &paths[0]] {
        app.select_file(path);
    }
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 520.0, 1.0).unwrap();
    let tree_row = |ctx: &Context, label| {
        ctx.accessibility().nodes.iter().find_map(|(_, node)| {
            node.bounds().filter(|rect| {
                rect.x1 < 250.0
                    && rect.y0 >= 110.0
                    && rect.y1 <= 485.0
                    && (node.label() == Some(label) || node.value() == Some(label))
            })
        })
    };
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(tree_row(&ctx, "00.lst").is_some());
    assert!(tree_row(&ctx, "79.lst").is_none());
    assert!(!app.session.expanded.contains("second"));

    click(&mut ctx, &mut target, &mut app, "79.lst");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[79]));
    assert!(tree_row(&ctx, "79.lst").is_some());

    ctx.input.pointer = Some((160.0, 300.0));
    ctx.input.scroll = -3000.0;
    ctx.frame(&mut target, &mut app);
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(tree_row(&ctx, "00.lst").is_some());
    assert!(tree_row(&ctx, "79.lst").is_none());

    click(&mut ctx, &mut target, &mut app, "标签");
    click(&mut ctx, &mut target, &mut app, "other.lst");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.left_mode, 1);
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[80]));
    assert!(!app.session.expanded.contains("second"));

    app.left_mode = 0;
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.session.expanded.contains("second/nested"));
    assert!(tree_row(&ctx, "other.lst").is_some());

    // Start collapsing a directory just before another tab requests a reveal in it.
    app.select_file(&paths[0]);
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some((160.0, 300.0));
    ctx.input.scroll = -3000.0;
    ctx.frame(&mut target, &mut app);
    point_at(&mut ctx, "first");
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    app.select_file(&paths[79]);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(!app.session.expanded.contains("first"));
    assert!(tree_row(&ctx, "79.lst").is_none());

    click(&mut ctx, &mut target, &mut app, "全部折叠");
    ctx.frame(&mut target, &mut app);
    assert!(app.session.expanded.is_empty());
    assert!(tree_row(&ctx, "other.lst").is_none());
}

#[test]
fn offscreen_tree_preserves_compact_names_and_file_identity_while_resizing() {
    let paths = ["000120011", "000120012", "000120013"]
        .map(|id| format!("items/a/b/c/d/collection_outfit_{id}.equ"));
    let files: Vec<_> = paths
        .iter()
        .map(|p| (p.as_str(), b"data".as_slice()))
        .collect();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_right = false;
    app.left_pane_width = 510.0;
    app.load_source_sync(memory_pvf(&files));
    let name = "星空系列长款上衣：流光";
    let note_label = format!("— {name}");
    app.session.annotations.set_file_note(&paths[1], name);
    app.session.expand_ancestors(&paths[1]);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1200.0, 640.0, 1.5).unwrap();
    ctx.frame(&mut target, &mut app);
    let handle = ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.role() == cpui::accesskit::Role::Splitter)
                .then(|| node.bounds())
                .flatten()
        })
        .unwrap();
    let grab = (handle.width() * 0.5) as f32;
    ctx.input.pointer = Some((handle.x0 as f32 + grab, 280.0));
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    let original_y = control_bounds(&ctx, "collection_outfit_000120012.equ")
        .unwrap()
        .y0;
    for (width, expected_file) in [
        (320., "…000120012.equ"),
        (270., "…000120012.equ"),
        (200., "…000120012.equ"),
        (325., "…000120012.equ"),
        (510., "collection_outfit_000120012.equ"),
    ] {
        ctx.input.pointer = Some((width + grab, 280.0));
        ctx.frame(&mut target, &mut app);
        assert!((app.left_pane_width - width).abs() < 1.0);
        let file = control_bounds(&ctx, expected_file)
            .unwrap_or_else(|| panic!("{width}: missing {expected_file}"));
        let title = control_bounds(&ctx, &note_label)
            .unwrap_or_else(|| panic!("{width}: missing {note_label}"));
        assert!(
            file.width() > 35.0 && file.x1 <= title.x0,
            "{width}: file={file:?} title={title:?}"
        );
        assert!(
            title.width() > 30.0 && title.x1 < f64::from(width) - 10.0,
            "{width}: {title:?}"
        );
        assert_eq!(file.y0, original_y);
        assert!(control_bounds(&ctx, "文件树与备注").unwrap().x1 <= f64::from(width));
        assert!(app.session.selected_path.is_none());
    }
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "collection_outfit_000120011.equ").is_some());
    assert!(control_bounds(&ctx, "collection_outfit_000120012.equ").is_some());
    point_at(&mut ctx, "collection_outfit_000120012.equ");
    ctx.frame(&mut target, &mut app);
    std::thread::sleep(std::time::Duration::from_millis(
        u64::from(app.session.annotations.left.file_hover_delay_ms) + 50,
    ));
    ctx.frame(&mut target, &mut app);
    let tip = control_bounds(&ctx, &paths[1]).expect("full path on hover");
    assert!(
        tip.x0 > control_bounds(&ctx, &note_label).unwrap().x1 && tip.x1 < 1200.0,
        "tip={tip:?}"
    );
    click(
        &mut ctx,
        &mut target,
        &mut app,
        "collection_outfit_000120012.equ",
    );
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[1]));
    app.session.annotations.left.show_file_notes = false;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "collection_outfit_000120012.equ").is_some());
    assert!(control_bounds(&ctx, &note_label).is_none());
    app.session.annotations.left.show_file_notes = true;
    app.left_pane_width = 270.0;
    app.session.annotations.left.fold_file_prefixes = false;
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "collection_outfit_000120011.equ").is_some());
    assert!(control_bounds(&ctx, "collection_outfit_000120012.equ").is_some());
    assert!(control_bounds(&ctx, "…000120012.equ").is_none());
}

#[test]
fn offscreen_narrow_tree_keeps_differing_digits_and_discards_old_sibling_groups() {
    let ids = [
        "000123456789012345601",
        "000123456789012345602",
        "000123456789012345603",
    ];
    let paths = ids.map(|id| format!("collection_outfit_{id}.equ"));
    let files = paths.each_ref().map(|p| (p.as_str(), b"data".as_slice()));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_right = false;
    app.left_pane_width = 200.0;
    app.load_source_sync(memory_pvf(&files));
    for path in &paths[..2] {
        app.session.annotations.set_file_note(path, "同名装备");
    }
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1200.0, 640.0, 1.5).unwrap();
    ctx.frame(&mut target, &mut app);
    // Read the rendered value, not just the unabridged accessibility label.
    let accessibility = ctx.accessibility();
    let labels = ids.map(|id| format!("…{id}.equ"));
    for (label, tail) in [
        (&labels[0], "601.equ"),
        (&labels[1], "602.equ"),
        (&labels[2], "603.equ"),
    ] {
        let (_, node) = accessibility
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label.as_str()))
            .unwrap_or_else(|| panic!("missing folded row {label}"));
        let shown = node.value().unwrap();
        assert!(
            shown.starts_with('…') && shown.ends_with(tail),
            "{label} => {shown}"
        );
        assert!(node.bounds().unwrap().x1 < 190.0);
    }
    let note_nodes: Vec<_> = accessibility
        .nodes
        .iter()
        .filter(|(_, node)| node.label() == Some("— 同名装备"))
        .collect();
    assert_eq!(note_nodes.len(), 2);
    for (label, (_, note_node)) in labels[..2].iter().zip(&note_nodes) {
        let file_bounds = control_bounds(&ctx, label).unwrap();
        let note_bounds = note_node.bounds().unwrap();
        assert!(
            file_bounds.x1 <= note_bounds.x0 && note_bounds.x1 < 190.0,
            "{label}: file={file_bounds:?} note={note_bounds:?}"
        );
    }
    click(&mut ctx, &mut target, &mut app, &labels[1]);
    assert_eq!(app.session.selected_path.as_ref(), Some(&paths[1]));

    // The same path is no longer part of a series in the replacement archive.
    app.load_source_sync(memory_pvf(&files[..2]));
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, &paths[0]).is_some());
    assert!(control_bounds(&ctx, &labels[0]).is_none());
}

#[test]
fn offscreen_tree_and_search_unify_file_name_display_across_mixed_siblings() {
    let dir = "equipment/character/swordman/weapon/beamsword";
    let rows = [
        (
            format!("{dir}/101040018.equ"),
            b"[name]\n`\xe5\xa4\xa9\xe8\x84\x8a\xe4\xb9\xbe\xe5\x9d\xa4\xe5\x89\x91`\n[rarity]\n3\n"
                .as_slice(),
            "101040018.equ",
            "— 天脊乾坤剑",
        ),
        (
            format!("{dir}/101040019.equ"),
            b"[name]\n`\xe5\xbc\x82\xe5\x8f\xb7\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n2\n".as_slice(),
            "101040019.equ",
            "— 异号光剑",
        ),
        (
            format!("{dir}/beamswd_lowhalogen.equ"),
            b"[name]\n`\xe4\xb8\x8d\xe4\xbd\xbf\xe7\x94\xa8`\n[rarity]\n0\n".as_slice(),
            "beamswd_lowhalogen.equ",
            "— 不使用",
        ),
        (
            format!("{dir}/beamswd_mildlicht.equ"),
            b"[name]\n`\xe5\x9c\xa3\xe6\x84\x88\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n2\n".as_slice(),
            "beamswd_mildlicht.equ",
            "— 圣愈光剑",
        ),
        (
            format!("{dir}/beamswd_oldjuno.equ"),
            b"[name]\n`\xe5\x8f\xa4\xe8\x80\x81\xe7\x9a\x84\xe6\x9c\xb1\xe8\xaf\xba\xe6\x98\x9f\xe5\x89\x91`\n[rarity]\n2\n"
                .as_slice(),
            "beamswd_oldjuno.equ",
            "— 古老的朱诺星剑",
        ),
        (
            format!("{dir}/beamswd_snakeeye.equ"),
            b"[name]\n`\xe8\x9b\x87\xe7\x9c\xbc\xe6\x9e\x81\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n3\n".as_slice(),
            "beamswd_snakeeye.equ",
            "— 蛇眼极光剑",
        ),
        (
            format!("{dir}/lgcy_beamsaber_rokel.equ"),
            b"[name]\n`\xe4\xbc\xa0\xe6\x89\xbf\xef\xbc\x9a\xe7\x82\xbd\xe7\x84\xb0\xe5\xa4\xa9\xe4\xbd\xbf\xe7\x9a\x84\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n2\n"
                .as_slice(),
            "lgcy_beamsaber_rokel.equ",
            "— 传承：炽焰天使的光剑",
        ),
        (
            format!("{dir}/n_beamswd_bsaber.equ"),
            b"[name]\n`\xe9\xaa\x91\xe5\x85\xb5\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n0\n".as_slice(),
            "n_beamswd_bsaber.equ",
            "— 骑兵光剑",
        ),
        (
            format!("{dir}/n_beamswd_fluore.equ"),
            b"[name]\n`\xe8\x90\xa4\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n0\n".as_slice(),
            "n_beamswd_fluore.equ",
            "— 萤光剑",
        ),
        (
            format!("{dir}/n_beamswd_lowhalogen.equ"),
            b"[name]\n`\xe4\xbd\x8e\xe5\x8d\xa4\xe5\x85\x89\xe5\x89\x91`\n[rarity]\n0\n".as_slice(),
            "n_beamswd_lowhalogen.equ",
            "— 低卤光剑",
        ),
    ];
    let lst = "\
        101040018\t`character/swordman/weapon/beamsword/101040018.equ`\n\
        101040099\t`character/swordman/weapon/beamsword/101040019.equ`\n\
        10001\t`character/swordman/weapon/beamsword/beamswd_lowhalogen.equ`\n\
        10002\t`character/swordman/weapon/beamsword/beamswd_mildlicht.equ`\n\
        10003\t`character/swordman/weapon/beamsword/beamswd_oldjuno.equ`\n\
        10004\t`character/swordman/weapon/beamsword/lgcy_beamsaber_rokel.equ`\n";
    let mut files: Vec<(&str, &[u8])> = rows.iter().map(|(p, b, _, _)| (p.as_str(), *b)).collect();
    files.push(("equipment/equipment.lst", lst.as_bytes()));

    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_right = false;
    // Linux fallback fonts are wider and would elide the longest name.
    app.left_pane_width = if cfg!(windows) { 380.0 } else { 600.0 };
    app.load_source_sync(memory_pvf(&files));
    app.session.expand_ancestors(&rows[0].0);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1200.0, 720.0, 1.0).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if control_bounds(&ctx, "<10004>").is_some()
            && control_bounds(&ctx, "<101040099>").is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "missing tree item IDs"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Prefix-foldable siblings (mildlicht/oldjuno/snakeeye), collided siblings
    // (beamswd_lowhalogen + n_beamswd_*), short-prefix siblings (lgcy_*), and
    // numeric-ID siblings must all use the same `filename — display name` format.
    for (_, _, file, note) in &rows {
        let fb = control_bounds(&ctx, file).unwrap_or_else(|| panic!("missing file {file}"));
        let nb = control_bounds(&ctx, note).unwrap_or_else(|| panic!("missing note {note}"));
        assert!(
            fb.x1 <= nb.x0 && (fb.y0 - nb.y0).abs() < 4.0,
            "{file} / {note}: fb={fb:?} nb={nb:?}"
        );
    }
    assert!(control_bounds(&ctx, "oldjuno").is_none());
    assert!(control_bounds(&ctx, "mildlicht").is_none());
    // Exact numeric-ID filenames omit the redundant `<id>` suffix, while mismatched IDs keep it.
    assert!(control_bounds(&ctx, "<101040018>").is_none());
    assert!(control_bounds(&ctx, "<101040099>").is_some());
    assert!(control_bounds(&ctx, "<10003>").is_some());

    // Search results must match the same `filename — display name [<id>]` format
    // for both listed (with <id>) and unlisted (without <id>) items.
    app.session.search_kind_idx = 3;
    app.session.search_text = "beamsword/".into();
    click(&mut ctx, &mut target, &mut app, "搜索");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if app.session.search_result.is_some()
            && control_bounds(&ctx, "<10003>").is_some()
            && control_bounds(&ctx, "<101040099>").is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "missing search results"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    for (file, note) in [
        ("101040018.equ", "— 天脊乾坤剑"),
        ("beamswd_oldjuno.equ", "— 古老的朱诺星剑"),
        ("beamswd_snakeeye.equ", "— 蛇眼极光剑"),
        ("lgcy_beamsaber_rokel.equ", "— 传承：炽焰天使的光剑"),
    ] {
        let fb = control_bounds(&ctx, file).unwrap_or_else(|| panic!("search missing {file}"));
        let nb = control_bounds(&ctx, note).unwrap_or_else(|| panic!("search missing {note}"));
        assert!(fb.x1 <= nb.x0, "search {file} / {note}: {fb:?} vs {nb:?}");
    }
    assert!(control_bounds(&ctx, "<101040018>").is_none());
    assert!(control_bounds(&ctx, "[蛇眼极光剑]").is_none());
}

#[test]
fn offscreen_tree_colors_extensions_and_item_rarity_without_mounted_packs() {
    let item = "equipment/test.equ";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.session.annotations.left.show_file_notes = false;
    app.load_source_sync(memory_pvf(&[
        (item, b"[name]\n`Example`\n[rarity]\n2\n"),
        ("equipment/test.lst", b"1\t`test.equ`\n"),
        ("equipment/test.str", b"name>Sample\n"),
    ]));
    app.session.expand_ancestors(item);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 520.0, 1.0).unwrap();
    let has_color = |ctx: &Context, target: &mut Offscreen, label, color: [u8; 3]| {
        let rect = control_bounds(ctx, label).unwrap_or_else(|| panic!("missing {label}"));
        let shot = target.snapshot();
        let mut rows = rect.y0 as usize..(rect.y1.ceil() as usize).min(shot.height as usize);
        let columns = rect.x0 as usize..(rect.x1.ceil() as usize).min(shot.width as usize);
        rows.any(|y| {
            columns.clone().any(|x| {
                let pixel = shot.pixels[y * shot.width as usize + x];
                let [b, g, r, _] = pixel.to_le_bytes();
                [r, g, b]
                    .into_iter()
                    .zip(color)
                    .all(|(actual, expected)| actual.abs_diff(expected) <= 20)
            })
        })
    };
    ctx.frame(&mut target, &mut app);
    assert!(has_color(&ctx, &mut target, "test.lst", [0x3f, 0x56, 0x80]));
    assert!(has_color(&ctx, &mut target, "test.str", [0x00, 0x5e, 0x4e]));
    let wait_for_rarity_color =
        |ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp, color| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                ctx.frame(target, app);
                if has_color(ctx, target, "test.equ", color) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing rarity color {color:?}"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
    wait_for_rarity_color(&mut ctx, &mut target, &mut app, [0x70, 0x33, 0xa9]);
    assert!(control_bounds(&ctx, "<1>").is_some());
    app.session.search_kind_idx = 4;
    app.session.search_text = "[rarity]".into();
    click(&mut ctx, &mut target, &mut app, "搜索");
    let start = std::time::Instant::now();
    while app.session.search_result.is_none() {
        ctx.frame(&mut target, &mut app);
        assert!(start.elapsed().as_secs() < 5);
    }
    wait_for_rarity_color(&mut ctx, &mut target, &mut app, [0x70, 0x33, 0xa9]);
    assert!(control_bounds(&ctx, "<1>").is_some());
    click(&mut ctx, &mut target, &mut app, "返回文件树");
    app.select_file(item);
    let edited = app.editor.text().replace("\n2", "\n3");
    assert!(matches!(
        app.session.apply_edit(&edited),
        EditOutcome::Applied { .. }
    ));
    wait_for_rarity_color(&mut ctx, &mut target, &mut app, [0x94, 0x20, 0x64]);
}

pub(super) fn memory_pvf(files: &[(&str, &[u8])]) -> Source {
    use arad_forge::core::archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY};
    use arad_forge::core::text::TextEncoding;

    Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        files,
    ))
}

fn draw_until_tree_icons(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut AradForgeApp,
    files: &[&str],
) -> Vec<(f32, f32, f32, f32)> {
    let labels: Vec<_> = files
        .iter()
        .map(|file| {
            let kind = if file.ends_with(".skl") {
                "技能"
            } else if file.ends_with(".equ") || file.ends_with(".stk") {
                "物品"
            } else {
                "文件"
            };
            format!("{kind}图标 · {file}")
        })
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(target, app);
        let nodes = &ctx.accessibility().nodes;
        let bounds: Option<Vec<_>> = labels
            .iter()
            .map(|label| {
                let rect = nodes.iter().find_map(|(_, node)| {
                    (node.label() == Some(label.as_str()))
                        .then(|| node.bounds())
                        .flatten()
                })?;
                let (x0, y0, x1, y1) = (
                    rect.x0 as f32,
                    rect.y0 as f32,
                    rect.x1 as f32,
                    rect.y1 as f32,
                );
                assert!(x0 > 0.0 && x1 < app.left_pane_width);
                assert!((18.0 - (x1 - x0).max(y1 - y0)).abs() < 1.0);
                Some((x0, y0, x1, y1))
            })
            .collect();
        if let Some(bounds) = bounds {
            return bounds;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tree icons did not appear for {files:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn offscreen_skill_tree_icons_keep_rows_aligned_through_edits_and_mounts() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;

    let alpha = "skill/fighter/alpha.skl";
    let beta = "skill/fighter/beta.skl";
    let gamma = "skill/fighter/gamma.skl";
    let txt = "skill/fighter/notes.txt";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                alpha,
                b"[name]\n`Alpha`\n[icon]\n`Item/visual-test.img`\t0\n",
            ),
            (beta, b"[name]\n`Beta`\n[icon]\n`Item/visual-test.img`\t1\n"),
            (gamma, b"[name]\n`Gamma`\n"),
            (txt, b"notes"),
        ],
    ));
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.left_pane_width = 200.0;
    app.load_source_sync(source);
    app.session.expand_ancestors(alpha);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).expect("offscreen");
    let has = |ctx: &Context, text| {
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
    };
    ctx.frame(&mut target, &mut app);
    assert!(!has(&ctx, "技能图标 · alpha.skl"));

    let root =
        std::env::temp_dir().join(format!("arad_forge_skill_preview_{}", std::process::id()));
    let packs = root.join("with_icon");
    let other_packs = root.join("without_icon");
    std::fs::create_dir_all(&packs).unwrap();
    std::fs::create_dir_all(&other_packs).unwrap();
    let img = build_synthetic_v2_img();
    for (dir, name) in [
        (&packs, "sprite/item/visual-test.img"),
        (&other_packs, "sprite/item/other.img"),
    ] {
        std::fs::write(
            dir.join("sprite_item.npk"),
            build_synthetic_npk(&[(name, &img)]),
        )
        .unwrap();
    }
    app.session.mount_image_packs(&packs).unwrap();
    let bounds = draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["alpha.skl", "beta.skl"]);
    let [(x0, y0, x1, y1), (next_x, next_y, _, _)] = bounds[..] else {
        panic!("two skill icons");
    };
    assert!((next_x - x0).abs() < 0.5);
    assert!((next_y - y0 - app.current_cpui_theme().row_height).abs() < 0.5);
    assert!(app.session.selected_path.is_none());
    assert!(has(&ctx, "— Alpha"));
    assert!(has(&ctx, "— Beta"));

    app.session.annotations.left.show_file_notes = false;
    ctx.frame(&mut target, &mut app);
    assert!(!has(&ctx, "— Alpha"));
    assert!(!has(&ctx, "— Beta"));
    assert!(has(&ctx, "技能图标 · alpha.skl"));
    app.session.annotations.left.show_file_notes = true;
    ctx.frame(&mut target, &mut app);
    assert!(has(&ctx, "— Alpha"));
    assert!(!has(&ctx, "技能图标 · gamma.skl"));
    assert!(!has(&ctx, "技能图标 · notes.txt"));
    let shot = target.snapshot();
    assert!((y0 as usize..y1 as usize).any(|y| {
        shot.pixels[y * shot.width as usize + x0 as usize..y * shot.width as usize + x1 as usize]
            .iter()
            .any(|pixel| pixel & 0x00ff_ffff == 0x00ff_0000)
    }));

    ctx.input.pointer = Some(((x0 + x1) * 0.5, (y0 + y1) * 0.5));
    ctx.frame(&mut target, &mut app);
    ctx.input.down = true;
    ctx.input.pressed = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.selected_path.as_deref(), Some(alpha));

    let edited = app
        .editor
        .text()
        .replace("Alpha", "Edited skill title")
        .replace("`Item/visual-test.img`\t0", "`Item/visual-test.img`\t99");
    assert!(matches!(
        app.session.apply_edit(&edited),
        EditOutcome::Applied { .. }
    ));
    ctx.frame(&mut target, &mut app);
    assert!(has(&ctx, "技能图标 · beta.skl"));
    assert!(!has(&ctx, "技能图标 · alpha.skl"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !has(&ctx, "— Edited skill title") {
        assert!(std::time::Instant::now() < deadline, "edited skill name");
        std::thread::sleep(std::time::Duration::from_millis(10));
        ctx.frame(&mut target, &mut app);
    }

    let edit = app.session.history.cursor;
    app.session.checkout_history(edit - 1).unwrap();
    draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["alpha.skl", "beta.skl"]);
    app.session.checkout_history(edit).unwrap();
    draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["beta.skl"]);
    assert!(!has(&ctx, "技能图标 · alpha.skl"));
    app.session.checkout_history(edit - 1).unwrap();
    draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["alpha.skl", "beta.skl"]);
    app.select_file(txt);
    app.session.mount_image_packs(&other_packs).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(!has(&ctx, "技能图标 · alpha.skl"));
    assert!(!has(&ctx, "技能图标 · beta.skl"));
    app.session.mount_image_packs(&packs).unwrap();
    draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["alpha.skl", "beta.skl"]);
    app.session.collapse_all_dirs();
    ctx.frame(&mut target, &mut app);
    assert!(!has(&ctx, "技能图标 · alpha.skl"));
    assert!(!has(&ctx, "技能图标 · beta.skl"));
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn offscreen_previews_icons_from_scripts_with_or_without_list_entries() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;

    let list = "stackable/stackable.lst";
    let ore = "stackable/ore.stk";
    let potion = "stackable/potion.stk";
    let retired = "stackable/retired.stk";
    let broken = "stackable/unavailable.stk";
    let disabled = "stackable/disabled.stk";
    let sword = "equipment/sword.equ";
    let pet = "creature/test.cre";
    let misc = "etc/misc.etc";
    let panel = "etc/panel.ui";
    let item = b"[name]\n`Visual item`\n[icon]\n`Item/visual-test.img`\t0\n";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            ("equipment/equipment.lst", b"1\t`sword.equ`\n"),
            (
                list,
                b"2\t`ore.stk`\n4\t`unavailable.stk`\n5\t`disabled.stk`\n",
            ),
            ("stackable/stackable.chn.lst", b"2\t`retired.stk`\n"),
            (sword, item),
            (ore, item),
            (
                potion,
                "[name]\n`Healing potion`\n[아이콘]\n`Item/visual-test.img`\t0\n[stackable type]\n`[consume]`\n".as_bytes(),
            ),
            (retired, item),
            (broken, b"[icon]\n`Item/visual-test.img`\t99\n"),
            (
                disabled,
                "[name]\n`@GBK936@不使用`\n[icon]\n`Item/visual-test.img`\t0\n".as_bytes(),
            ),
            (pet, item),
            (misc, item),
            (panel, item),
        ],
    ));
    let root = std::env::temp_dir().join(format!("arad_forge_item_icons_{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let img = build_synthetic_v2_img();
    let wide = build_synthetic_v2_img_with_size(108, 54);
    std::fs::write(
        root.join("sprite_item.npk"),
        build_synthetic_npk(&[
            ("sprite/item/visual-test.img", &img),
            ("sprite/item/visual-wide.img", &wide),
        ]),
    )
    .unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    app.session.expand_ancestors(sword);
    app.session.expand_ancestors(ore);
    app.session.expand_ancestors(pet);
    app.session.expand_ancestors(misc);
    app.session.mount_image_packs(&root).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    let icon_visible = |ctx: &Context, file: &str| {
        let label = format!("物品图标 · {file}");
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(label.as_str()))
    };
    let bounds = draw_until_tree_icons(
        &mut ctx,
        &mut target,
        &mut app,
        &[
            "sword.equ",
            "ore.stk",
            "potion.stk",
            "retired.stk",
            "disabled.stk",
            "test.cre",
            "misc.etc",
            "panel.ui",
        ],
    );
    assert!((bounds[0].0 - bounds[1].0).abs() < 0.5);
    assert!((bounds[2].1 - bounds[1].1 - app.current_cpui_theme().row_height).abs() < 0.5);
    assert!(!icon_visible(&ctx, "unavailable.stk"));

    app.session.search_kind_idx = 3;
    app.session.search_text = "ore.stk".into();
    click(&mut ctx, &mut target, &mut app, "搜索");
    let start = std::time::Instant::now();
    while app.session.search_result.is_none() {
        ctx.frame(&mut target, &mut app);
        assert!(start.elapsed().as_secs() < 5);
    }
    draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["ore.stk"]);
    assert!(control_bounds(&ctx, "<2>").is_some());
    click(&mut ctx, &mut target, &mut app, "返回文件树");

    app.select_file(potion);
    let edited = app
        .editor
        .text()
        .replace("visual-test.img", "visual-wide.img");
    assert_ne!(edited, app.editor.text());
    assert!(matches!(
        app.session.apply_edit(&edited),
        EditOutcome::Applied { .. }
    ));
    let (x0, y0, x1, y1) =
        draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["potion.stk"])[0];
    assert!(((x1 - x0) - 2.0 * (y1 - y0)).abs() < 1.0);

    let edited = edited.replace(".img`\t0", ".img`\t99");
    assert!(matches!(
        app.session.apply_edit(&edited),
        EditOutcome::Applied { .. }
    ));
    ctx.frame(&mut target, &mut app);
    assert!(!icon_visible(&ctx, "potion.stk"));
    assert!(icon_visible(&ctx, "ore.stk"));
    app.session.checkout_history(0).unwrap();
    let restored = draw_until_tree_icons(&mut ctx, &mut target, &mut app, &["potion.stk"])[0];
    assert!(((restored.2 - restored.0) - (restored.3 - restored.1)).abs() < 1.0);

    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires a local dungeon PVF, entry path, expected grid, and PNG output path"]
fn offscreen_real_greed_png() {
    let arg = |key| std::env::var_os(key).unwrap_or_else(|| panic!("set {key}"));
    let source = Source::open(arg("ARAD_GREED_PVF").as_ref(), EncodingChoice::Auto).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    let entry = arg("ARAD_GREED_ENTRY").into_string().unwrap();
    let expected = arg("ARAD_GREED_EXPECTED").into_string().unwrap();
    app.session.expand_ancestors(&entry);
    app.select_file(&entry);
    let grid_line = app
        .editor
        .lines()
        .iter()
        .position(|line| line.contains(&expected))
        .unwrap();
    app.editor.goto_line(grid_line.saturating_sub(1));
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 880.0, 1.0).unwrap();
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    super::ui_cash_shop::screenshot(&mut target, arg("ARAD_GREED_PNG"));
}

#[test]
#[ignore = "requires a local PVF and its ImagePacks2 plus a PNG output path"]
fn offscreen_real_file_icons_png() {
    let arg = |key| std::env::var_os(key).unwrap_or_else(|| panic!("set {key}"));
    let source =
        Source::open(arg("ARAD_SKILL_PREVIEW_PVF").as_ref(), EncodingChoice::Auto).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    app.session
        .mount_image_packs(arg("ARAD_SKILL_PREVIEW_PACKS").as_ref())
        .unwrap();
    app.left_pane_width = 360.0;
    let entry = arg("ARAD_SKILL_PREVIEW_ENTRY").into_string().unwrap();
    app.session.expand_ancestors(&entry);
    app.select_file(&entry);
    let file = entry.rsplit('/').next().unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 1000.0, 1.0).expect("offscreen");
    assert!(app.session.rows.iter().any(|row| row.full_path == entry));
    // Selecting the file already schedules a reveal. Scrolling from the top
    // again on the next frame can overshoot the requested row entirely.
    let bounds = draw_until_tree_icons(&mut ctx, &mut target, &mut app, &[file]);
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    if let Ok(expected) = std::env::var("ARAD_FILE_PREVIEW_EXPECTED_NAME") {
        let label = format!("— {expected}");
        assert!(ctx.accessibility().nodes.iter().any(|(_, node)| {
            node.value() == Some(label.as_str()) || node.label() == Some(label.as_str())
        }));
        assert!(app.editor.text().contains(&expected));
    }
    let shot = target.snapshot();
    // Include the file's folder and neighboring rows in the screenshot.
    let (width, height) = (700, 240);
    let top = (bounds[0].1 as usize).saturating_sub(70).max(39);
    let rgba: Vec<u8> = shot
        .pixels
        .chunks_exact(shot.width as usize)
        .skip(top.min(shot.height as usize - height as usize))
        .take(height as usize)
        .flat_map(|row| &row[..width as usize])
        .flat_map(|pixel| {
            let [_, r, g, b] = pixel.to_be_bytes();
            [r, g, b, 255]
        })
        .collect();
    app.session
        .export_rgba_as_png(arg("ARAD_SKILL_PREVIEW_PNG").as_ref(), width, height, &rgba)
        .unwrap();
}

#[test]
#[ignore = "requires a local PVF, optional ImagePacks2, entry path, and PNG output path"]
fn offscreen_real_explorer_review_png() {
    let arg = |key| std::env::var_os(key).unwrap_or_else(|| panic!("set {key}"));
    let source = Source::open(arg("ARAD_EXPLORER_PVF").as_ref(), EncodingChoice::Auto).unwrap();
    let mut prefs = UserPrefs::default();
    if let Ok(theme) = std::env::var("ARAD_EXPLORER_THEME") {
        prefs.theme_id = theme;
    }
    let mut app = AradForgeApp::with_prefs(prefs);
    app.load_source_sync(source);
    if let Some(packs) = std::env::var_os("ARAD_EXPLORER_PACKS") {
        app.session.mount_image_packs(packs.as_ref()).unwrap();
    }
    app.left_pane_width = std::env::var("ARAD_EXPLORER_WIDTH")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(380.0);
    let entry = arg("ARAD_EXPLORER_ENTRY").into_string().unwrap();
    app.session.expand_ancestors(&entry);
    app.select_file(&entry);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 900.0, 1.0).expect("offscreen");
    assert!(
        app.session.rows.iter().any(|row| row.full_path == entry),
        "missing entry {entry}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    for frame in 0..80 {
        ctx.frame(&mut target, &mut app);
        if frame >= 15 && std::time::Instant::now() > deadline {
            break;
        }
        if frame >= 12 {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    if let Ok(query) = std::env::var("ARAD_EXPLORER_SEARCH") {
        app.session.search_kind_idx = 3;
        app.session.search_text = query;
        click(&mut ctx, &mut target, &mut app, "搜索");
        let search_deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while app.session.search_result.is_none() {
            ctx.frame(&mut target, &mut app);
            assert!(
                std::time::Instant::now() < search_deadline,
                "search timeout"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        for _ in 0..35 {
            ctx.frame(&mut target, &mut app);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    let shot = target.snapshot();
    let width = (app.left_pane_width as usize + 60).min(shot.width as usize);
    let height = shot.height as usize;
    let rgba: Vec<u8> = shot
        .pixels
        .chunks_exact(shot.width as usize)
        .take(height)
        .flat_map(|row| &row[..width])
        .flat_map(|pixel| {
            let [_, r, g, b] = pixel.to_be_bytes();
            [r, g, b, 255]
        })
        .collect();
    app.session
        .export_rgba_as_png(
            arg("ARAD_EXPLORER_PNG").as_ref(),
            width as u32,
            height as u32,
            &rgba,
        )
        .unwrap();
}

#[test]
#[ignore = "requires ARAD_FORGE_DROP_UI_CLIENT with a matching Script.pvf and ImagePacks2"]
fn real_world_drop_icons_render_offscreen() {
    use crate::ui_cash_shop::{click, screenshot};
    use arad_forge::core::{
        game_data::{Document, GameIndex},
        media::ImagePackLibrary,
    };
    use std::{collections::HashMap, path::PathBuf};

    let client = PathBuf::from(std::env::var_os("ARAD_FORGE_DROP_UI_CLIENT").expect("client root"));
    let source = Source::open(
        &client.join("Script.pvf"),
        arad_forge::core::text::EncodingChoice::Auto,
    )
    .unwrap();
    let index = GameIndex::build(&source);
    let packs_path = std::env::var_os("ARAD_FORGE_DROP_CLIENT_PACKS").map_or(client, PathBuf::from);
    let packs = ImagePackLibrary::open(&packs_path).unwrap();
    let mut expected = HashMap::new();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    let source = app.session.source_clone().unwrap();
    app.session.mount_image_packs(&packs_path).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1500.0, 900.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "可视化");
    click(&mut ctx, &mut target, &mut app, "世界掉落");
    let mut check_rows = |rows: &[DropViewportRow]| {
        rows.iter().all(|(id, image)| {
            let expected = expected.entry(*id).or_insert_with(|| {
                let entry = index.item(*id)?;
                let icon = Document::item_icon(&source.read().unwrap(), &entry.path)?;
                icon.decode(&packs)?;
                Some(format!("物品图标 · {}", entry.path))
            });
            image.as_ref().map(|(label, _)| label) == expected.as_ref()
        })
    };
    let initial = wait_for_drop_viewport(&mut ctx, &mut target, &mut app, &mut check_rows);
    let initial_icons = initial.iter().filter(|(_, icon)| icon.is_some()).count();
    assert!(initial_icons > 0);
    if let Some(output) = std::env::var_os("ARAD_FORGE_DROP_UI_SCREENSHOT") {
        screenshot(&mut target, output);
    }
    let first = initial[0].0;
    click(&mut ctx, &mut target, &mut app, &first.to_string());
    ctx.input.push_key(cpui::Key::End);
    let last = wait_for_drop_viewport(&mut ctx, &mut target, &mut app, |rows| {
        rows.first().is_some_and(|row| row.0 != first) && check_rows(rows)
    });
    let last_icons = last.iter().filter(|(_, icon)| icon.is_some()).count();
    assert!(last_icons > 0);
    println!(
        "world-drop viewport: {initial_icons}/{} first rows, {last_icons}/{} final rows",
        initial.len(),
        last.len()
    );
}

type DropViewportRow = (i32, Option<(String, cpui::accesskit::Rect)>);

fn visible_drop_rows(ctx: &Context) -> Vec<DropViewportRow> {
    use cpui::accesskit::{Node, Role};
    let tree = ctx.accessibility();
    let nodes: std::collections::HashMap<_, _> =
        tree.nodes.iter().map(|(id, node)| (*id, node)).collect();
    let Some(table) = tree.nodes.iter().map(|(_, node)| node).find(|node| {
        node.role() == Role::Table
            && node
                .children()
                .iter()
                .any(|id| nodes[id].label() == Some("物品 ID"))
    }) else {
        return Vec::new();
    };
    let column = table
        .children()
        .iter()
        .map(|id| nodes[id])
        .find_map(|node| {
            (node.label() == Some("物品 ID"))
                .then(|| node.bounds())
                .flatten()
        })
        .unwrap();
    let table_bounds = table.bounds().unwrap();
    table
        .children()
        .iter()
        .map(|id| nodes[id])
        .filter(|row| {
            row.role() == Role::Row
                && row.bounds().is_some_and(|bounds| {
                    let center = (bounds.y0 + bounds.y1) / 2.0;
                    center > column.y1 && center < table_bounds.y1
                })
        })
        .map(|row| {
            let cells = row.children().iter().map(|id| nodes[id]);
            let within_id_column = |node: &&Node| {
                node.bounds().is_some_and(|bounds| {
                    let center = (bounds.x0 + bounds.x1) / 2.0;
                    center > column.x0 && center < column.x1
                })
            };
            let id = cells
                .clone()
                .filter(within_id_column)
                .find_map(|node| node.value().or_else(|| node.label())?.parse().ok())
                .expect("each visible drop row has an item ID");
            let image = cells
                .filter(|node| node.role() == Role::Image)
                .find_map(|node| Some((node.label()?.to_owned(), node.bounds()?)));
            (id, image)
        })
        .collect()
}

fn wait_for_drop_viewport(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut AradForgeApp,
    mut ready: impl FnMut(&[DropViewportRow]) -> bool,
) -> Vec<DropViewportRow> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    loop {
        ctx.frame(target, app);
        let visible = visible_drop_rows(ctx);
        if !visible.is_empty() && ready(&visible) {
            return visible;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "world-drop viewport did not resolve: {visible:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn world_drop_virtualizes_large_tables_at_narrow_width() {
    use crate::ui_cash_shop::click;
    use arad_forge::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };
    use std::fmt::Write;

    let mut script = String::from("[world drop]\n1 100\n");
    for id in 20_001..=32_000 {
        writeln!(script, "{id}\t1").unwrap();
    }
    script.push_str("-1\n[/world drop]\n");
    let mut files = vec![("etc/worlddrop.etc".to_owned(), script)];
    let mut item_list = String::new();
    for id in (20_001..=20_060).chain([32_000]) {
        if id == 20_004 {
            continue;
        }
        writeln!(item_list, "{id}\t`{id}.stk`").unwrap();
        let (name, frame) = match id {
            20_002 => ("test", 99),
            20_003 => ("missing", 0),
            _ => ("test", id % 2),
        };
        files.push((
            format!("stackable/{id}.stk"),
            format!("[name]\n`{id}`\n[icon]\n`Item/{name}.img`\t{frame}\n"),
        ));
    }
    files.push(("stackable/stackable.lst".into(), item_list));
    let files: Vec<_> = files
        .iter()
        .map(|(path, script)| (path.as_str(), script.as_bytes()))
        .collect();
    let pack = ClassicPack::from_memory_files(
        b"world-drop-virtualization".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &files,
    );
    let dir = std::env::temp_dir().join(format!("arad_forge_drop_ui_{}", std::process::id()));
    let main_packs = dir.join("main");
    let other_packs = dir.join("other");
    let img = build_synthetic_v2_img();
    for (path, name) in [
        (&main_packs, "sprite/item/test.img"),
        (&other_packs, "sprite/item/unrelated.img"),
    ] {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(
            path.join("sprite_item.npk"),
            build_synthetic_npk(&[(name, &img)]),
        )
        .unwrap();
    }
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(pack));
    app.session.mount_image_packs(&main_packs).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(760.0, 1120.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "可视化");
    click(&mut ctx, &mut target, &mut app, "世界掉落");
    let text_visible = |ctx: &Context, value| {
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.value() == Some(value))
    };
    let check_first = |rows: &[DropViewportRow]| {
        rows.len() > 19
            && rows.iter().all(|(id, image)| {
                let expected = !matches!(id, 20_002..=20_004);
                image.is_some() == expected
            })
    };
    let first = wait_for_drop_viewport(&mut ctx, &mut target, &mut app, check_first);
    assert!(text_visible(&ctx, "12000 条物品记录"));
    assert!(text_visible(&ctx, "20001"));
    assert!(!text_visible(&ctx, "32000"));
    assert!(ctx.accessibility().nodes.len() < 450);
    let shot = target.snapshot();
    for (id, image) in &first {
        if let Some((label, bounds)) = image {
            assert_eq!(*label, format!("物品图标 · stackable/{id}.stk"));
            assert!(
                (bounds.y0.ceil() as usize..bounds.y1.floor() as usize).any(|y| {
                    let offset = y * shot.width as usize;
                    shot.pixels
                        [offset + bounds.x0.ceil() as usize..offset + bounds.x1.floor() as usize]
                        .iter()
                        .any(|pixel| pixel & 0x00ff_ffff == 0x00ff_0000)
                }),
                "item {id} has an image node but no red sprite pixels"
            );
        }
    }
    app.session.mount_image_packs(&other_packs).unwrap();
    ctx.frame(&mut target, &mut app);
    let remounted = visible_drop_rows(&ctx);
    assert!(
        remounted
            .iter()
            .map(|(id, _)| id)
            .eq(first.iter().map(|(id, _)| id))
    );
    assert!(remounted.iter().all(|(_, image)| image.is_none()));
    app.session.mount_image_packs(&main_packs).unwrap();
    wait_for_drop_viewport(&mut ctx, &mut target, &mut app, check_first);

    click(
        &mut ctx,
        &mut target,
        &mut app,
        "物品图标 · stackable/20001.stk",
    );
    ctx.input.push_key(cpui::Key::End);
    wait_for_drop_viewport(&mut ctx, &mut target, &mut app, |rows| {
        rows.iter().any(|row| {
            row.0 == 32_000
                && row
                    .1
                    .as_ref()
                    .is_some_and(|(label, _)| label == "物品图标 · stackable/32000.stk")
        })
    });
    assert!(text_visible(&ctx, "32000"));
    assert!(!text_visible(&ctx, "20001"));
    assert!(ctx.accessibility().nodes.len() < 450);
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn visual_workbench_opens_and_returns_to_the_source_editor() {
    use arad_forge::core::game_data::{Detail, Document, View};

    let mut target = Offscreen::new(1280.0, 800.0, 1.0).expect("offscreen");
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(crate::game_data::fixture());
    let packs = std::env::temp_dir().join(format!("arad_forge_visual_ui_{}", std::process::id()));
    std::fs::create_dir_all(&packs).unwrap();
    let img = build_synthetic_v2_img();
    std::fs::write(
        packs.join("sprite_item.npk"),
        build_synthetic_npk(&[("sprite/item/visual-test.img", &img)]),
    )
    .unwrap();
    app.session.mount_image_packs(&packs).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    let center = |ctx: &Context, label: &str| {
        let bounds = ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label) || label.ends_with('%') && node.value() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("missing action {label}"));
        assert!(
            bounds.x1 - bounds.x0 > 2.0 && bounds.y1 - bounds.y0 > 2.0,
            "{label} is clipped: {bounds:?}"
        );
        (
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        )
    };
    let click = |ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp, label| {
        ctx.input.pointer = Some(center(ctx, label));
        ctx.frame(target, app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(target, app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(target, app);
    };
    click(&mut ctx, &mut target, &mut app, "可视化");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if ctx
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("打开源脚本"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "visual index did not load"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let labels = |ctx: &Context, label| {
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
    };
    click(&mut ctx, &mut target, &mut app, "杂货商  ·  supplies.shp");
    click(&mut ctx, &mut target, &mut app, "商店脚本格式");
    click(&mut ctx, &mut target, &mut app, "固定格位");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "商店解析失败"));
    click(&mut ctx, &mut target, &mut app, "商店脚本格式");
    click(&mut ctx, &mut target, &mut app, "自动识别");
    ctx.frame(&mut target, &mut app);
    assert!(!labels(&ctx, "商店解析失败"));
    assert!(labels(&ctx, "NPC 头像"));
    assert!(labels(&ctx, "Pot  ·  900"));
    assert!(labels(&ctx, "商品图标"));
    click(&mut ctx, &mut target, &mut app, "查看详情");
    assert!(labels(&ctx, "袖珍罐奖池"));
    click(&mut ctx, &mut target, &mut app, "返回上一个条目");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "NPC 头像"));
    click(&mut ctx, &mut target, &mut app, "更换商品");
    click(&mut ctx, &mut target, &mut app, "搜索物品名称或输入 ID");
    ctx.input.text.push_str("blade");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "Blade  ·  102");
    let access = app.session.source_clone().unwrap();
    let source = access.read().unwrap();
    let doc = Document::load(&source, "itemshop/supplies.shp", View::Shop).unwrap();
    let Detail::Shop(shop) = doc.detail else {
        panic!("shop")
    };
    assert_eq!(shop.tabs[0].slots[0].0, 102);
    assert_eq!(shop.tabs[1].slots[0].0, 101);
    drop(source);
    click(&mut ctx, &mut target, &mut app, "导师  ·  market.shp");
    assert!(labels(&ctx, "Sword  ·  101"));
    click(&mut ctx, &mut target, &mut app, "装备（第 3 页）");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "Pot  ·  900"));
    assert!(!labels(&ctx, "Sword  ·  101"));
    click(&mut ctx, &mut target, &mut app, "空页");
    ctx.frame(&mut target, &mut app);
    assert!(!labels(&ctx, "Pot  ·  900"));
    click(&mut ctx, &mut target, &mut app, "装备（第 1 页）");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "Sword  ·  101"));
    click(&mut ctx, &mut target, &mut app, "杂货商  ·  legacy.shp");
    ctx.frame(&mut target, &mut app);
    let from = center(&ctx, "Sword  ·  101");
    let icon_in_first_cell = |pixel: u32| {
        let snap = target.snapshot();
        let (x, y) = (from.0 as usize, from.1 as usize);
        (y - 13..y + 13).any(|row| {
            snap.pixels[row * snap.width as usize + x - 13..row * snap.width as usize + x + 13]
                .iter()
                .any(|&px| px & 0x00ff_ffff == pixel)
        })
    };
    assert!(icon_in_first_cell(0xff0000), "NPK red texel renders red");
    assert!(
        !icon_in_first_cell(0x0000ff),
        "NPK red texel must never render blue"
    );
    let adjacent = center(&ctx, "空格位 2");
    let next_row = center(&ctx, "空格位 8");
    assert!(adjacent.0 > from.0 && adjacent.1 == from.1);
    assert!(next_row.1 > from.1 && next_row.0 == from.0);
    let bounds = ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some("Sword  ·  101"))
                .then(|| node.bounds())
                .flatten()
        })
        .unwrap();
    assert!(bounds.x1 - bounds.x0 < f64::from(adjacent.0 - from.0));
    assert!(bounds.y1 - bounds.y0 < f64::from(next_row.1 - from.1));
    ctx.input.pointer = Some(from);
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some(next_row);
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    {
        let source = access.read().unwrap();
        let doc = Document::load(&source, "itemshop/legacy.shp", View::Shop).unwrap();
        let Detail::Shop(shop) = doc.detail else {
            panic!("shop")
        };
        assert_eq!(shop.tabs[0].slots[0].0, -1);
        assert_eq!(shop.tabs[0].slots[2].0, 102);
        assert_eq!(shop.tabs[0].slots[7].0, 101);
    }
    let edited = app.session.history.cursor;
    app.session.checkout_history(edited - 1).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "Sword  ·  101"));
    assert!(labels(&ctx, "空格位 8"));
    app.session.checkout_history(edited).unwrap();
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "空格位 1"));
    assert!(labels(&ctx, "Sword  ·  101"));
    click(&mut ctx, &mut target, &mut app, "技能");
    click(&mut ctx, &mut target, &mut app, "技能树");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "技能图标"));
    assert!(labels(&ctx, "学习等级"));
    assert!(!labels(&ctx, "列"));
    click(&mut ctx, &mut target, &mut app, "查询角色等级");
    ctx.input.text.push('9');
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "初学 连击"));
    click(&mut ctx, &mut target, &mut app, "初学 连击");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "踢击 · 技能 Lv.2"));
    click(&mut ctx, &mut target, &mut app, "踢击 · 技能 Lv.2");
    click(&mut ctx, &mut target, &mut app, "清除");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "踢击");
    click(&mut ctx, &mut target, &mut app, "调整位置");
    assert!(labels(&ctx, "列"));
    click(&mut ctx, &mut target, &mut app, "返回技能参数");
    click(&mut ctx, &mut target, &mut app, "学习等级");
    ctx.input.push_key(cpui::Key::End);
    ctx.input.push_key(cpui::Key::Backspace);
    ctx.input.text.push('8');
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "应用修改");
    let source = access.read().unwrap();
    let doc = Document::load(&source, "skill/fighter/kick.skl", View::Skill).unwrap();
    let Detail::Skill(skill) = doc.detail else {
        panic!("skill")
    };
    assert_eq!(skill.groups[0].1[0].value, "8");
    drop(source);
    click(&mut ctx, &mut target, &mut app, "技能列表");
    click(&mut ctx, &mut target, &mut app, "二觉技  ·  7");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "二觉技"));
    click(&mut ctx, &mut target, &mut app, "觉醒阶段");
    click(&mut ctx, &mut target, &mut app, "二觉 · Kaiser");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "查询角色等级");
    ctx.input.text.push_str("85");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "初学 二觉技"));
    click(&mut ctx, &mut target, &mut app, "世界掉落");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if labels(&ctx, "4 条物品记录") {
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "world drop tables did not load"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(labels(&ctx, "Blade"));
    assert!(labels(&ctx, "50.0000%"));
    assert!(labels(&ctx, "100.0000%"));
    let item_order = |ctx: &Context, name| {
        ctx.accessibility()
            .nodes
            .iter()
            .position(|(_, node)| node.label() == Some(name) || node.value() == Some(name))
            .unwrap_or_else(|| panic!("missing item {name}"))
    };
    assert!(item_order(&ctx, "Blade") > item_order(&ctx, "Sword"));
    click(&mut ctx, &mut target, &mut app, "物品名称");
    ctx.frame(&mut target, &mut app);
    assert!(item_order(&ctx, "Blade") < item_order(&ctx, "Sword"));
    click(&mut ctx, &mut target, &mut app, "物品名称");
    ctx.frame(&mut target, &mut app);
    assert!(item_order(&ctx, "Blade") > item_order(&ctx, "Sword"));
    click(&mut ctx, &mut target, &mut app, "权重");
    ctx.frame(&mut target, &mut app);
    assert!(
        item_order(&ctx, "Blade") < item_order(&ctx, "Sword"),
        "column sorts by the numeric weight"
    );
    click(&mut ctx, &mut target, &mut app, "筛选掉落物品");
    ctx.input.text.push_str("pot");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "2 条物品记录"));
    assert!(labels(&ctx, "Pot"));
    assert!(labels(&ctx, "50.0000%"));
    assert!(!labels(&ctx, "Blade"));
    click(&mut ctx, &mut target, &mut app, "打开物品图鉴");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "返回上一个条目");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "2 条物品记录"));
    assert!(labels(&ctx, "ID 900  ·  权重 100  ·  50.0000%"));
    let original_revision = app.session.history.cursor;
    click(&mut ctx, &mut target, &mut app, "50.0000%");
    click(&mut ctx, &mut target, &mut app, "50.0000%");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "编辑掉落物品"));
    click(&mut ctx, &mut target, &mut app, "池内占比");
    ctx.input.text.push_str("10");
    ctx.frame(&mut target, &mut app);
    assert!(labels(&ctx, "权重 11  ·  池内占比 9.9099%"));
    ctx.input.push_key(cpui::Key::SelectAll);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_key(cpui::Key::Backspace);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "物品权重");
    ctx.input.push_key(cpui::Key::End);
    ctx.frame(&mut target, &mut app);
    ctx.input.text.push('5');
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "应用修改");
    assert_eq!(app.session.history.cursor, original_revision + 1);
    {
        let source = access.read().unwrap();
        for (path, band, weight) in [
            ("etc/worlddrop.etc", 1, 1005),
            ("etc/worlddropnetcafe.etc", 0, 600),
        ] {
            let doc = Document::load(&source, path, View::Drops).unwrap();
            let Detail::Drops(table) = doc.detail else {
                panic!("drop table")
            };
            assert_eq!(table.bands[band].items.last(), Some(&(900, weight)));
        }
    }
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if labels(&ctx, "ID 900  ·  权重 1005  ·  90.9502%") {
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "edited row did not stay selected after sorting"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    app.session.checkout_history(original_revision).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "物品图鉴");
    let icon_in_item_row = |ctx: &Context, target: &Offscreen, label: &str| {
        let bounds = ctx.accessibility().nodes.iter().find_map(|(_, node)| {
            (node.label() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })?;
        let shot = target.snapshot();
        let x = bounds.x0 as usize;
        let width = shot.width as usize;
        Some((bounds.y0 as usize..bounds.y1 as usize).any(|y| {
            shot.pixels[y * width + x..y * width + x + 32]
                .iter()
                .any(|pixel| pixel & 0x00ff_ffff == 0xff0000)
        }))
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if icon_in_item_row(&ctx, &target, "Sword  ·  101") == Some(true)
            && icon_in_item_row(&ctx, &target, "Pot  ·  900") == Some(true)
            && icon_in_item_row(&ctx, &target, "Healing potion") == Some(true)
        {
            break;
        }
        assert!(std::time::Instant::now() < until, "missing inventory icons");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        icon_in_item_row(&ctx, &target, "Blade  ·  102"),
        Some(false)
    );
    click(&mut ctx, &mut target, &mut app, "NPC 商店");
    click(&mut ctx, &mut target, &mut app, "打开源脚本");
    assert_eq!(
        app.session.selected_path.as_deref(),
        Some("itemshop/legacy.shp")
    );
    std::fs::remove_file(packs.join("sprite_item.npk")).ok();
    std::fs::remove_dir(packs).ok();
}

fn check_display_setting(
    label: &str,
    current: fn(&AradForgeApp) -> bool,
    stored: fn(&arad_forge::core::catalog::AnnotationProfile) -> bool,
) {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file("skill/swordman/ghostslash.skl");
    let original = app.editor.text();
    assert!(current(&app));
    app.queue_open_annotations_studio(2);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 1000.0, 1.0).expect("offscreen");
    for _ in 0..4 {
        ctx.frame(&mut target, &mut app);
    }
    for enabled in [false, true] {
        let bounds = ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("Tab markers setting");
        ctx.input.pointer = Some((
            (bounds.x0 + 15.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        ));
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(stored(&app.session.annotations), enabled);
        assert_eq!(current(&app), enabled);
        let (saved, _) = arad_forge::core::catalog::AnnotationProfile::from_json_str(
            &app.session.annotations.to_json_string(),
        )
        .expect("saved settings");
        assert_eq!(stored(&saved), enabled);
        for path in ["string/swordman.str", "skill/swordman/ghostslash.skl"] {
            app.select_file(path);
            assert_eq!(current(&app), enabled);
            assert!(!app.editor.is_dirty());
        }
        assert_eq!(app.editor.text(), original);
    }
}

#[test]
fn tab_markers_settings_switch_applies_across_open_files() {
    check_display_setting(
        "显示 Tab 箭头（行首与数组元素之间）",
        |app| app.editor.show_tab_markers,
        |profile| profile.right.show_tab_markers,
    );
}

#[test]
fn word_wrap_settings_switch_applies_across_open_files() {
    check_display_setting(
        "自动换行（按编辑区宽度显示）",
        |app| app.editor.word_wrap,
        |profile| profile.right.word_wrap,
    );
}

#[test]
fn keymap_shortcuts_all_parse() {
    for &(spec, _) in KEYMAP_BINDINGS {
        assert!(
            Shortcut::parse(spec).is_some(),
            "Shortcut::parse failed for {spec:?}"
        );
    }
}

#[test]
fn all_six_themes_roundtrip_id_index_and_polarity() {
    for (i, &id) in ThemeId::ALL.iter().enumerate() {
        assert_eq!(id.index(), i);
        assert_eq!(ThemeId::from_index(i), id);
        assert_eq!(ThemeId::from_id_str(id.id_str()), id);
        let th = id.cpui_theme(false);
        assert_eq!(th.is_dark(), id.is_dark());
        assert_ne!(id.toggle_polarity().is_dark(), id.is_dark());
        let _ = id.editor_palette(&th);
    }
}

#[test]
fn offscreen_welcome_renders_across_light_and_dark_themes() {
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).expect("offscreen surface");
    for &theme_id in &ThemeId::ALL {
        let mut prefs = UserPrefs {
            theme_id: theme_id.id_str().to_owned(),
            ..Default::default()
        };
        prefs.record_recent("fixtures/sample.pvf");
        let mut app = AradForgeApp::with_prefs(prefs);
        let mut ctx = Context::new(app.current_cpui_theme());
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);
        let snap = target.snapshot();
        assert_eq!((snap.width, snap.height), (1280, 800));
        let first = snap.pixels[0];
        assert!(
            snap.pixels.iter().any(|&px| px != first),
            "welcome rendered blank for {theme_id:?}"
        );
    }
}

#[test]
fn offscreen_about_opens_from_tools_menu() {
    let mut target = Offscreen::new(960.0, 620.0, 1.5).expect("offscreen");
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let mut ctx = Context::new(app.current_cpui_theme());
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    let tree = ctx.accessibility();
    assert!(!tree.nodes.iter().any(|(_, node)| {
        node.label() == Some("窗口菜单")
            || node
                .value()
                .is_some_and(|text| text.contains("支持经典 PVF"))
    }));
    assert!(control_bounds(&ctx, "关于").is_none());
    click(&mut ctx, &mut target, &mut app, "工具");
    click(&mut ctx, &mut target, &mut app, "关于 AradForge");
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| { node.is_modal() && node.label() == Some("关于 AradForge") })
    );
}

#[test]
fn offscreen_ai_dialog_controls_stay_inside_panel() {
    for &theme_id in &ThemeId::ALL {
        let mut target = Offscreen::new(960.0, 620.0, 1.5).expect("offscreen");
        let mut app = AradForgeApp::with_prefs(UserPrefs {
            theme_id: theme_id.id_str().to_owned(),
            ..Default::default()
        });
        let mut ctx = Context::new(app.current_cpui_theme());
        app.queue_open_ai_assist_dialog();
        for _ in 0..4 {
            ctx.frame(&mut target, &mut app);
        }
        let tree = ctx.accessibility();
        let panel = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.is_modal() && node.label() == Some("AI 协助与内置 MCP 服务器"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("AI dialog bounds");
        for label in [
            "启用内置 MCP",
            "复制提示词",
            "复制 HTTP MCP 配置",
            "复制 Stdio MCP 配置",
            "Claude Code 命令",
            "导出 SKILL.md…",
            "关闭",
        ] {
            let bounds = tree
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(
                bounds.x0 >= panel.x0
                    && bounds.x1 <= panel.x1
                    && bounds.y0 >= panel.y0
                    && bounds.y1 <= panel.y1,
                "{theme_id:?} {label} outside dialog: {bounds:?} / {panel:?}"
            );
        }
    }
}

#[test]
fn offscreen_about_fields_and_copy_across_themes() {
    check_about_layout(false, 1.5);
    check_about_layout(true, 1.0);
}

fn check_about_layout(compact_ui: bool, scale: f32) {
    let repository = env!("CARGO_PKG_REPOSITORY");
    let links = [
        (repository, ""),
        ("GPL-3.0-only", "/blob/HEAD/LICENSE"),
        ("提交 Issue", "/issues/new"),
        ("贡献指南", "/blob/HEAD/CONTRIBUTING.md"),
        ("贡献者名单", "/graphs/contributors"),
    ];
    let mut fields = vec![
        "项目地址",
        "开源许可",
        "阿拉德锻炉",
        "PVF / NPK 资源编辑器",
        "版本",
        env!("CARGO_PKG_VERSION"),
        "特别感谢",
        "拾君，以及每一位提交代码、完善文档或反馈问题的朋友。",
        "关闭",
    ];
    if let Some(revision) = option_env!("ARAD_FORGE_GIT_REVISION") {
        fields.extend(["构建", revision]);
        fields.extend(option_env!("ARAD_FORGE_GIT_BRANCH"));
    }
    fields.extend(links.map(|(label, _)| label));
    let profile = std::str::from_utf8(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/about-author.txt"
    )))
    .unwrap_or_default();
    let mut profile = profile
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim);
    let name = profile.next().filter(|name| !name.is_empty());
    let email = name.and_then(|_| profile.next().filter(|email| !email.is_empty()));
    if let Some(name) = name {
        fields.extend(["作者", name]);
    }
    if let Some(email) = email {
        fields.extend([email, "复制邮箱"]);
    }

    let mut target = Offscreen::new(960.0, 620.0, scale).expect("offscreen");
    for &theme_id in &ThemeId::ALL {
        let mut app = AradForgeApp::with_prefs(UserPrefs {
            theme_id: theme_id.id_str().to_owned(),
            compact_ui,
            ..Default::default()
        });
        let mut ctx = Context::new(app.current_cpui_theme());
        app.queue_open_about_dialog();
        for _ in 0..4 {
            ctx.frame(&mut target, &mut app);
        }
        let tree = ctx.accessibility();
        let panel = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.is_modal() && node.label() == Some("关于 AradForge"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("About dialog bounds");
        if name.is_none() {
            assert!(
                tree.nodes
                    .iter()
                    .all(|(_, node)| node.label() != Some("作者") && node.value() != Some("作者"))
            );
        }
        for &label in &fields {
            assert!(
                tree.nodes.iter().any(|(_, node)| {
                    (node.label() == Some(label) || node.value() == Some(label))
                        && node.bounds().is_some_and(|bounds| {
                            bounds.x0 >= panel.x0
                                && bounds.x1 <= panel.x1
                                && bounds.y0 >= panel.y0
                                && bounds.y1 <= panel.y1
                        })
                }),
                "{theme_id:?} missing About field inside dialog: {label}"
            );
        }
        let title = control_bounds(&ctx, "阿拉德锻炉").unwrap();
        let version = control_bounds(&ctx, "版本").unwrap();
        assert!(title.x1 < version.x0 && version.y0 < title.y1 && version.y1 > title.y0);
        let labels =
            ["项目地址", "开源许可", "特别感谢"].map(|label| control_bounds(&ctx, label).unwrap());
        let [project, license, credits] = labels;
        assert!(labels.iter().all(|r| (r.x0 - project.x0).abs() <= 1.0));
        assert!(project.y1 <= license.y0 && license.y1 <= credits.y0);
        assert!(((license.y0 - project.y0) - (credits.y0 - license.y0)).abs() <= 1.0);
        let buttons = ["提交 Issue", "贡献指南", "贡献者名单", "关闭"]
            .map(|label| control_bounds(&ctx, label).unwrap());
        assert!(
            buttons
                .windows(2)
                .all(|pair| pair[0].x1 <= pair[1].x0 && (pair[0].y0 - pair[1].y0).abs() <= 1.0)
        );
        if email.is_none() {
            assert!(control_bounds(&ctx, "复制邮箱").is_none());
        }
        let actions = links
            .into_iter()
            .map(|(label, path)| (label, format!("{repository}{path}")))
            .chain(email.map(|email| ("复制邮箱", email.to_owned())));
        // Offscreen apps copy links instead of launching a system browser.
        for (label, expected) in actions {
            point_at(&mut ctx, label);
            ctx.frame(&mut target, &mut app);
            ctx.input.pressed = true;
            ctx.input.down = true;
            ctx.frame(&mut target, &mut app);
            ctx.input.down = false;
            ctx.input.released = true;
            let frame = ctx.frame(&mut target, &mut app);
            assert!(
                frame.clipboard.as_deref() == Some(expected.as_str()),
                "{theme_id:?}: unexpected clipboard for {label}"
            );
        }
    }
}

#[test]
fn offscreen_tabs_use_width_and_offer_all_open_files() {
    let mut target = Offscreen::new(1800.0, 900.0, 1.0).expect("offscreen");
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file("skill/swordman/ghostslash.skl");
    app.show_left = false;
    app.show_right = false;
    app.session.open_tabs = (0..8).map(|i| format!("itemshop/test{i}.shp")).collect();
    app.session.selected_path = app.session.open_tabs.first().cloned();
    let mut ctx = Context::new(app.current_cpui_theme());
    for _ in 0..4 {
        ctx.frame(&mut target, &mut app);
    }
    let tree = ctx.accessibility();
    let closable = tree
        .nodes
        .iter()
        .filter(|(_, node)| node.description() == Some("关闭标签 (Ctrl+W)"))
        .count();
    assert_eq!(closable, 8, "all short tabs fit the wide editor");
    click(&mut ctx, &mut target, &mut app, "全部标签");
    for path in &app.session.open_tabs {
        assert!(
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.description() == Some(path.as_str())),
            "missing {path}"
        );
    }
}

#[test]
fn narrow_tab_strip_keeps_only_the_active_close_target_and_switches_files() {
    let mut app = AradForgeApp::with_prefs(UserPrefs {
        show_left: true,
        left_width: 280.0,
        show_right: true,
        right_width: 300.0,
        ..Default::default()
    });
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file("string/swordman.str");
    app.select_file("skill/swordman/ghostslash.skl");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    let tree = ctx.accessibility();
    let close_count = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.label() == Some("关闭标签"))
        .count();
    assert_eq!(close_count, 1);
    let tab = control_bounds(&ctx, "关闭标签").unwrap();
    let view = control_bounds(&ctx, "脚本解码选项").unwrap();
    assert!(tab.y0 < view.y1 && tab.y1 > view.y0);
    click(&mut ctx, &mut target, &mut app, "全部标签");
    click(&mut ctx, &mut target, &mut app, "swordman.str");
    assert_eq!(
        app.session.selected_path.as_deref(),
        Some("string/swordman.str")
    );
    assert_eq!(app.session.open_tabs.len(), 2);
}

#[test]
fn offscreen_split_tabs_and_find_controls_fit_at_large_text_scale() {
    let long_tab = "etc/very-long-file-name-for-the-active-document.etc";
    let mut app = AradForgeApp::with_prefs(UserPrefs {
        show_left: false,
        show_right: false,
        ..Default::default()
    });
    app.load_source_sync(memory_pvf(&[
        ("etc/other.etc", b"notes"),
        (long_tab, b"matching text"),
    ]));
    app.select_file("etc/other.etc");
    app.select_file(long_tab);
    let mut ctx = Context::new(app.current_cpui_theme());
    ctx.set_keymap(arad_forge::ui::default_keymap());
    let mut target = Offscreen::new(960.0, 620.0, 1.5).unwrap();
    ctx.frame(&mut target, &mut app);
    open_context_menu(
        &mut ctx,
        &mut target,
        &mut app,
        "very-long-file-name-for-the-active-document.etc",
    );
    click(&mut ctx, &mut target, &mut app, "新建垂直文档组");

    // Force both panes on: preference flags alone allow the responsive layout
    // to hide them, leaving right_pane_width unrelated to the editor boundary.
    app.set_layout_preset(true, true);
    ctx.set_text_scale(cpui::TextScale::Fixed(1.5));
    ctx.input.push_shortcut(Shortcut::parse("ctrl-h").unwrap());
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    let bounds = |label| control_bounds(&ctx, label).unwrap_or_else(|| panic!("missing {label}"));
    let canvas = bounds("文件编辑器");
    assert!(
        canvas.height() >= 80.0,
        "find bar left too little room: {canvas:?}"
    );
    let pane_right = f64::from(960.0 - app.right_pane_width);
    for label in [
        "查找文本",
        "替换文本",
        "查找选项",
        "↑",
        "↓",
        "×",
        "全部替换",
    ] {
        let control = bounds(label);
        assert!(
            control.width() >= 20.0 && control.x0 >= canvas.x0 && control.x1 <= pane_right,
            "{label}: {control:?} outside {canvas:?}"
        );
        assert!(control.y0 < canvas.y0, "{label} below the find bar");
    }
    let close_tab = ctx
        .accessibility()
        .nodes
        .iter()
        .filter(|(_, node)| node.label() == Some("关闭标签"))
        .filter_map(|(_, node)| node.bounds())
        .find(|rect| rect.x0 >= canvas.x0 && rect.x1 <= pane_right)
        .expect("active pane close button");
    assert!(close_tab.width() >= 24.0, "clipped tab: {close_tab:?}");
    click(&mut ctx, &mut target, &mut app, "查找选项");
    click(&mut ctx, &mut target, &mut app, "区分大小写");
    assert!(app.editor.find.opts.case_sensitive);
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(app.editor.find.open, "Escape closes the options menu first");
    click(&mut ctx, &mut target, &mut app, "×");
    assert!(!app.editor.find.open);
}

#[test]
fn offscreen_document_bar_only_shows_relevant_actions() {
    let mut app = AradForgeApp::with_prefs(UserPrefs {
        show_left: false,
        show_right: false,
        ..Default::default()
    });
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file("string/swordman.str");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    for label in [
        "全部标签",
        "应用",
        "节跳转",
        "脚本解码选项",
        "注释",
        "关于",
        "导入",
        "导出",
    ] {
        assert!(control_bounds(&ctx, label).is_none(), "unexpected {label}");
    }
    click(&mut ctx, &mut target, &mut app, "文件");
    for label in ["导出当前文件…", "导入并覆盖当前文件…", "注释与配置 JSON"]
    {
        assert!(control_bounds(&ctx, label).is_some(), "missing {label}");
    }
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    app.select_file("skill/swordman/ghostslash.skl");
    ctx.frame(&mut target, &mut app);
    let tab = control_bounds(&ctx, "关闭标签").unwrap();
    let decode = control_bounds(&ctx, "脚本解码选项").unwrap();
    let path = control_bounds(&ctx, "swordman/").unwrap();
    let check = control_bounds(&ctx, "检查").unwrap();
    let canvas = control_bounds(&ctx, "文件编辑器").unwrap();
    assert!(control_bounds(&ctx, "全部标签").is_some());
    assert!(tab.y0 < decode.y1 && tab.y1 > decode.y0);
    assert!(path.y0 < check.y1 && path.y1 > check.y0);
    assert!(path.y0 >= tab.y1 && check.y1 <= canvas.y0);
    click(&mut ctx, &mut target, &mut app, "节跳转");
    assert!(app.editor.symbols.open);
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    let inlays = app.editor.show_inlay_bookmarks;
    click(&mut ctx, &mut target, &mut app, "编辑操作");
    click(&mut ctx, &mut target, &mut app, "内联书签");
    assert_eq!(app.editor.show_inlay_bookmarks, !inlays);
    assert_eq!(app.session.annotations.right.show_inlay_bookmarks, !inlays);
    ctx.input.push_key(cpui::Key::Escape);
    ctx.frame(&mut target, &mut app);
    app.editor
        .replace_all_text(&app.editor.text().replace("1.5", "2.5"), 1);
    ctx.frame(&mut target, &mut app);
    let apply = control_bounds(&ctx, "应用").unwrap();
    assert!(apply.y1 <= canvas.y0 && apply.x1 < 960.0);
    click(&mut ctx, &mut target, &mut app, "应用");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.session.history.cursor, 1);
    assert!(control_bounds(&ctx, "应用").is_none());
    click(&mut ctx, &mut target, &mut app, "Hex");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "检查").is_none());
    assert!(control_bounds(&ctx, "导出").is_some());
}

#[test]
fn offscreen_editor_menus_change_options_and_preserve_drafts() {
    use arad_forge::core::archive::DecompileMode;
    use cpui::accesskit::{Role, Toggled};

    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file("skill/swordman/ghostslash.skl");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1100.0, 700.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "脚本解码选项");
    click(&mut ctx, &mut target, &mut app, "兼容");
    assert_eq!(app.session.decompile_mode, DecompileMode::Compatible);
    click(&mut ctx, &mut target, &mut app, "脚本解码选项");
    assert!(ctx.accessibility().nodes.iter().any(|(_, node)| {
        node.role() == Role::MenuItem
            && node.label() == Some("兼容")
            && node.description() == Some("当前解码模式")
    }));
    let original_links = app.session.auto_links;
    click(&mut ctx, &mut target, &mut app, "字符串链接");
    assert_eq!(app.session.auto_links, !original_links);
    ctx.frame(&mut target, &mut app);
    assert!(ctx.accessibility().nodes.iter().any(|(_, node)| {
        node.role() == Role::MenuItemCheckBox
            && node.label() == Some("字符串链接")
            && node.toggled()
                == Some(if original_links {
                    Toggled::False
                } else {
                    Toggled::True
                })
    }));
    click(&mut ctx, &mut target, &mut app, "结构化");
    assert_eq!(app.session.decompile_mode, DecompileMode::Structured);

    let draft = "[outer]
[inner]
text
[/inner]
[/outer]
";
    app.editor.replace_all_text(draft, 1);
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "脚本解码选项").is_none());
    click(&mut ctx, &mut target, &mut app, "编辑操作");
    click(&mut ctx, &mut target, &mut app, "全部折叠");
    click(&mut ctx, &mut target, &mut app, "编辑操作");
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| { node.label() == Some("全部折叠") && node.is_disabled() })
    );
    click(&mut ctx, &mut target, &mut app, "全部展开");
    assert_eq!(app.editor.text(), draft);
    assert!(app.editor.is_dirty());
}

#[test]
fn offscreen_workbench_renders_layouts_history_tabs_and_hover() {
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).expect("offscreen surface");
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let mut ctx = Context::new(app.current_cpui_theme());

    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file("skill/swordman/ghostslash.skl");
    assert!(!app.session.selected_tags.is_empty());

    let cur = app.editor.text();
    let modified = cur.replacen("\t1.5", "\t2.5", 1);
    assert!(matches!(
        app.session.apply_edit(&modified),
        EditOutcome::Applied { .. }
    ));

    // Also record an AI-attributed step and render both History filter modes + AI Assist dialog.
    app.session
        .apply_ai_batch_edits(
            &[BatchFileEdit {
                op: FileOpKind::Edit,
                path: "skill/swordman/ghostslash.skl".into(),
                content: None,
                edits: vec![TextPatch {
                    old_text: "\t2.5".into(),
                    new_text: "\t3.5".into(),
                    replace_all: false,
                }],
            }],
            false,
            "AI 测试：提高倍率",
        )
        .expect("apply ai edit");
    assert_eq!(app.session.history.active_ai_steps(), 1);

    app.editor.force_hover_for_preview(
        HoverTarget::Tag {
            raw: "[name]".into(),
            norm: "name".into(),
            line: 0,
            range: 0..6,
        },
        (120.0, 20.0),
    );
    for (left, right) in [(true, true), (true, false), (false, true), (false, false)] {
        app.show_left = left;
        app.show_right = right;
        for rtab in 0..4 {
            app.right_tab = rtab;
            ctx.frame(&mut target, &mut app);
        }
        let snap = target.snapshot();
        let first = snap.pixels[0];
        assert!(
            snap.pixels.iter().any(|&px| px != first),
            "layout ({left}, {right}) rendered blank"
        );
    }

    app.show_left = true;
    app.show_right = true;
    app.active_tab = 1;
    app.left_mode = 1;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    let before_pixels = target.snapshot().pixels.to_vec();
    assert!(before_pixels.iter().any(|&px| px != before_pixels[0]));

    // Open the bottom-right AI Assist modal dialog and verify it renders cleanly.
    app.queue_open_ai_assist_dialog();
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    let dialog_snap = target.snapshot();
    assert_ne!(
        before_pixels.as_slice(),
        dialog_snap.pixels,
        "AI Assist dialog should visibly render above workbench"
    );
}

#[test]
fn offscreen_npk_img_viewer_and_media_hover_overlay() {
    let dir = std::env::temp_dir().join(format!("arad_forge_ui_media_test_{}", std::process::id()));
    let packs_dir = dir.join("ImagePacks2");
    std::fs::create_dir_all(&packs_dir).unwrap();

    let img_blob = build_synthetic_v2_img();
    let img_name = "sprite/item/test_icon.img";
    let npk = build_synthetic_npk(&[(img_name, &img_blob), ("sprite/item/other.img", &img_blob)]);
    let npk_path = packs_dir.join("sprite_item.npk");
    std::fs::write(&npk_path, &npk).unwrap();

    let mut target = Offscreen::new(1280.0, 800.0, 1.0).expect("offscreen");
    let npk_src = Source::open(&npk_path, EncodingChoice::Auto).expect("open npk");
    let mut npk_app = AradForgeApp::with_prefs(UserPrefs::default());
    npk_app.load_source_sync(npk_src);
    npk_app.select_file(img_name);
    assert!(npk_app.session.selected_img.is_some());
    let mut ctx = Context::new(npk_app.current_cpui_theme());
    ctx.frame(&mut target, &mut npk_app);
    ctx.frame(&mut target, &mut npk_app);
    let snap_npk = target.snapshot();
    assert!(snap_npk.pixels.iter().any(|&px| px != snap_npk.pixels[0]));

    // Toggle both preview layers through the GUI. Export must still see the
    // original semi-transparent source when both layers are enabled again.
    for label in ["增强半透明", "灰色背景", "增强半透明", "灰色背景"] {
        click(&mut ctx, &mut target, &mut npk_app, label);
    }
    // Changing selection with the native dialog open must not retarget export.
    let img = npk_app
        .session
        .selected_img
        .as_ref()
        .unwrap()
        .decode_frame_tight(&npk_app.session.selected_raw, 0, 0)
        .unwrap();
    let png = arad_forge::core::media::encode_rgba_png(img.width, img.height, &img.rgba).unwrap();
    point_at(&mut ctx, "导出 PNG");
    ctx.frame(&mut target, &mut npk_app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut npk_app);
    ctx.input.down = false;
    ctx.input.released = true;
    let (dialog, _) = ctx.frame(&mut target, &mut npk_app).file_dialog.unwrap();
    npk_app.load_source_sync(Source::Classic(build_test_pack()));
    npk_app.select_file("string/swordman.str");
    let dest = dir.join("frame.png");
    ctx.input.file_dialog = Some((dialog, vec![dest.clone()]));
    ctx.frame(&mut target, &mut npk_app);
    assert_eq!(std::fs::read(dest).unwrap(), png);

    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.session
        .mount_image_packs(&packs_dir)
        .expect("mount test ImagePacks2");
    app.select_file("skill/swordman/ghostslash.skl");
    let mut ctx2 = Context::new(app.current_cpui_theme());
    ctx2.frame(&mut target, &mut app);
    ctx2.frame(&mut target, &mut app);
    let before = target.snapshot().pixels.clone();

    app.editor.force_hover_for_preview(
        HoverTarget::MediaRef {
            raw: "Item/test_icon.img".into(),
            frames: MediaHoverFrames::Adjacent(Some(0)),
            line: 0,
            range: 0..6,
        },
        (160.0, 48.0),
    );
    ctx2.frame(&mut target, &mut app);
    ctx2.frame(&mut target, &mut app);
    let after = target.snapshot().pixels.clone();
    assert_ne!(
        before, after,
        "mouse-near media hover overlay should visibly render above editor"
    );
    click(&mut ctx2, &mut target, &mut app, "固定预览");
    app.select_file("string/swordman.str");
    ctx2.input.pointer = None;
    for _ in 0..3 {
        ctx2.frame(&mut target, &mut app);
    }
    let title = "固定预览 · test_icon.img";
    assert!(
        control_bounds(&ctx2, title).is_some(),
        "pin must survive tab switches"
    );
    app.select_file("skill/swordman/ghostslash.skl");
    app.editor.force_hover_for_preview(
        HoverTarget::MediaRef {
            raw: "Item/other.img".into(),
            frames: MediaHoverFrames::Adjacent(Some(0)),
            line: 0,
            range: 0..6,
        },
        (42.0, 48.0),
    );
    for _ in 0..3 {
        ctx2.frame(&mut target, &mut app);
    }
    click(&mut ctx2, &mut target, &mut app, "固定预览");
    app.select_file("string/swordman.str");
    ctx2.input.pointer = None;
    for _ in 0..3 {
        ctx2.frame(&mut target, &mut app);
    }
    let first = control_bounds(&ctx2, title).unwrap();
    let second = control_bounds(&ctx2, "固定预览 · other.img").unwrap();
    assert!(
        second.x1 <= first.x0,
        "comparison panels must not overlap initially"
    );
    app.session.mount_image_packs(&packs_dir).unwrap();
    ctx2.frame(&mut target, &mut app);
    assert!(
        control_bounds(&ctx2, title).is_none(),
        "remounted packs must invalidate pins"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires the affected PVF and matching ImagePacks2"]
fn offscreen_real_icon_picks_packs_from_hover() {
    use arad_forge::core::{
        archive::{DecompileMode, Rendered, SearchKind, SearchRequest},
        game_data::Document,
    };
    use std::{path::PathBuf, thread, time::Duration};

    let pvf_path = PathBuf::from(std::env::var_os("ARAD_FORGE_ICON_PVF").unwrap());
    let packs = PathBuf::from(std::env::var_os("ARAD_FORGE_ICON_PACKS").unwrap());
    let source = Source::open(&pvf_path, EncodingChoice::Auto).unwrap();
    let raw_path = std::env::var("ARAD_FORGE_ICON_PATH").unwrap();
    let matches_icon = |path: &str| {
        Document::item_icon(&source, path)
            .is_some_and(|icon| icon.path.eq_ignore_ascii_case(&raw_path) && icon.frame == 1)
    };
    let script_path = std::env::var("ARAD_FORGE_ICON_SCRIPT").unwrap_or_else(|_| {
        source
            .search(&SearchRequest {
                kind: SearchKind::String,
                keyword: raw_path.clone(),
                start_match: false,
                use_like: false,
                max: 100,
            })
            .hits
            .into_iter()
            .find(|hit| matches_icon(&hit.path))
            .expect("equipment with the reported icon")
            .path
    });
    assert!(
        matches_icon(&script_path),
        "{script_path} must reference {raw_path} #1"
    );
    let (Rendered::Text { text, .. } | Rendered::Script { text, .. }) =
        source.render(&script_path, DecompileMode::Structured, false)
    else {
        panic!("equipment should render as a script");
    };
    let lower_path = raw_path.to_ascii_lowercase();
    let excerpt = text
        .lines()
        .skip_while(|line| !line.to_ascii_lowercase().contains(&lower_path))
        .take_while(|line| !line.trim_start().starts_with('['))
        .fold(String::from("[icon]\n"), |mut excerpt, line| {
            excerpt.push_str(line);
            excerpt.push('\n');
            excerpt
        });
    assert!(excerpt.to_ascii_lowercase().contains(&lower_path));

    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[(&script_path, excerpt.as_bytes())]));
    app.set_layout_preset(false, false);
    app.select_file(&script_path);
    app.editor.show_media_hover = true;
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let hover = |ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp| {
        ctx.frame(target, app);
        let editor = control_bounds(ctx, "文件编辑器").expect("editor");
        ctx.input.pointer = Some((editor.x0 as f32 + 130.0, editor.y0 as f32 + 32.0));
        ctx.frame(target, app);
        thread::sleep(Duration::from_millis(170));
        ctx.frame(target, app);
    };
    hover(&mut ctx, &mut target, &mut app);
    point_at(&mut ctx, "指定 ImagePacks2…");
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    let (dialog_id, dialog) = ctx
        .frame(&mut target, &mut app)
        .file_dialog
        .expect("folder chooser requested by the hover button");
    assert_eq!(dialog.kind, cpui::FileDialogKind::OpenFolder);
    ctx.input.released = false;
    ctx.input.file_dialog = Some((dialog_id, vec![packs]));
    ctx.frame(&mut target, &mut app);
    let library = app
        .session
        .media
        .packs()
        .expect("selected folder was mounted");
    let image = library.decode_img_frame(&raw_path, 1, true).unwrap();
    assert_eq!(image.requested_frame, 1);
    assert_eq!(image.version, arad_forge::core::media::ImgVersion::V2);
    assert_eq!((image.image.width, image.image.height), (28, 28));

    ctx.input.pointer = None;
    ctx.frame(&mut target, &mut app);
    hover(&mut ctx, &mut target, &mut app);
    if let Some(output) = std::env::var_os("ARAD_FORGE_ICON_SCREENSHOT") {
        super::ui_cash_shop::screenshot(&mut target, output);
    }
    let tree = ctx.accessibility();
    let captions: Vec<_> = tree
        .nodes
        .iter()
        .flat_map(|(_, node)| [node.label(), node.value()].into_iter().flatten())
        .filter(|text| text.contains("帧 #") || text.contains(".img"))
        .collect();
    assert!(
        captions
            .iter()
            .any(|text| text.contains("帧 #1") && text.contains("28×28")),
        "expected the decoded frame caption; got {captions:?} for {excerpt:?}",
    );
}

fn ui_control_bounds(ctx: &Context, label: &str) -> Option<cpui::accesskit::Rect> {
    ctx.accessibility().nodes.iter().find_map(|(_, node)| {
        (node.label() == Some(label) || node.value() == Some(label))
            .then(|| node.bounds())
            .flatten()
    })
}

fn ui_control_source(files: &[(&str, &[u8])]) -> Source {
    use arad_forge::core::archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY};
    use arad_forge::core::text::TextEncoding;

    Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        files,
    ))
}

#[test]
fn offscreen_ui_control_img_hover_browses_only_the_referenced_frames() {
    let dir = tempfile::tempdir().unwrap();
    let mut img = b"Neople Img File\0".to_vec();
    let total = 300i32;
    for word in [total * 36, 0, 2, total] {
        img.extend_from_slice(&word.to_le_bytes());
    }
    for _ in 0..total {
        for word in [0x10i32, 5, 1, 1, 4, 0, 0, 1, 1] {
            img.extend_from_slice(&word.to_le_bytes());
        }
    }
    for frame in 0..total {
        img.extend_from_slice(&[0xC7, (frame >> 8) as u8, frame as u8, 255]);
    }
    std::fs::write(
        dir.path().join("sprite_interface.npk"),
        build_synthetic_npk(&[("sprite/interface/windowcommon.img", &img)]),
    )
    .unwrap();

    let path = "ui/control.ui";
    let script = b"[ui controls]\n\t`[image]`\t`191`\t190\t114\t1\n\t`Interface/WindowCommon.img`\t1\t28\n[/ui controls]\n";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(ui_control_source(&[(path, script)]));
    app.session.mount_image_packs(dir.path()).unwrap();
    app.set_layout_preset(false, false);
    app.select_file(path);
    app.editor.show_media_hover = true;
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let frame_label = |frame| format!("帧 #{frame} / 共 {total} 帧  ·  1×1  ·  ARGB8888");
    hover_ui_control_img_path(&mut ctx, &mut target, &mut app);
    assert!(ui_control_bounds(&ctx, &frame_label(28)).is_some());
    assert!(ui_control_bounds(&ctx, "下一张").is_none());
    assert!(target.snapshot().pixels.contains(&0xFF1C00C7));

    app.editor.set_text(
        "[ui controls]\n\t`[board image]`\t`412`\t0\t0\t1\n\t`Interface/WindowCommon.img`\t11\t268\t299\t213\t214\t215\t216\t217\t218\t219\t220\t221\n[/ui controls]\n".into(),
        false,
    );
    hover_ui_control_img_path(&mut ctx, &mut target, &mut app);
    for (position, frame) in [268, 299, 213, 214, 215, 216, 217, 218, 219, 220, 221]
        .into_iter()
        .enumerate()
    {
        assert!(
            ui_control_bounds(&ctx, &format!("{}/11", position + 1)).is_some(),
            "pager is missing position {} for frame {frame}",
            position + 1
        );
        assert!(ui_control_bounds(&ctx, &frame_label(frame)).is_some());
        if position < 10 {
            click(&mut ctx, &mut target, &mut app, "下一张");
            ctx.frame(&mut target, &mut app);
        }
    }
    click(&mut ctx, &mut target, &mut app, "上一张");
    ctx.frame(&mut target, &mut app);
    assert!(ui_control_bounds(&ctx, &frame_label(220)).is_some());

    app.editor.set_text(
        "[ui controls]\n\t`[image]`\t`191`\t190\t114\t1\n\t`Interface/WindowCommon.img`\t1\t300\n[/ui controls]\n".into(),
        false,
    );
    hover_ui_control_img_path(&mut ctx, &mut target, &mut app);
    assert!(ui_control_bounds(&ctx, "IMG 帧索引越界: 300（共 300 帧）").is_some());
    assert!(ui_control_bounds(&ctx, &frame_label(0)).is_none());

    app.editor.set_text(
        "[ui controls]\n\t`[button]`\t`ok`\t0\t0\t1\n\t`Interface/WindowCommon.img`\t4\t1\t300\t28\t2\n[/ui controls]\n".into(),
        false,
    );
    hover_ui_control_img_path(&mut ctx, &mut target, &mut app);
    assert!(ui_control_bounds(&ctx, &frame_label(1)).is_some());
    let next = ui_control_bounds(&ctx, "下一张").unwrap();
    click(&mut ctx, &mut target, &mut app, "下一张");
    ctx.frame(&mut target, &mut app);
    assert!(ui_control_bounds(&ctx, "2/4").is_some());
    assert!(ui_control_bounds(&ctx, "IMG 帧索引越界: 300（共 300 帧）").is_some());
    let after = ui_control_bounds(&ctx, "下一张").unwrap();
    assert_eq!(
        next, after,
        "pager moved when the declared frame was unavailable"
    );
    click(&mut ctx, &mut target, &mut app, "下一张");
    ctx.frame(&mut target, &mut app);
    assert!(ui_control_bounds(&ctx, "3/4").is_some());
    assert!(ui_control_bounds(&ctx, &frame_label(28)).is_some());
}

fn hover_ui_control_img_path(ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp) {
    ctx.input.pointer = None;
    ctx.frame(target, app);
    ctx.frame(target, app);
    let canvas = ui_control_bounds(ctx, "文件编辑器").expect("editor canvas");
    // Use the same default font set and metrics as the offscreen editor.
    // With taller fallback fonts, y=49 is still on the preceding row.
    let fonts = cpui_render::FontSystem::new(&cpui::FontSet::default()).unwrap();
    let fm = fonts.metrics(cpui::Font::mono(app.editor.font_size()));
    let line_h = (fm.ascent + fm.descent + 6.0).round().max(16.0);
    // Third row, past the line-number gutter, tab and opening backtick.
    ctx.input.pointer = Some((
        canvas.x0 as f32 + 36.0 + 12.0 * fm.cell.max(6.5),
        canvas.y0 as f32 + 2.5 * line_h,
    ));
    ctx.frame(target, app);
    std::thread::sleep(std::time::Duration::from_millis(170));
    ctx.frame(target, app);
}

#[test]
#[ignore = "requires ARAD_FORGE_UI_NPK_DIR and ARAD_FORGE_UI_SCREENSHOTS"]
fn real_ui_control_img_screenshots() {
    use super::ui_cash_shop::screenshot;
    use std::path::PathBuf;

    let packs = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_NPK_DIR").expect("NPK directory"));
    let output =
        PathBuf::from(std::env::var_os("ARAD_FORGE_UI_SCREENSHOTS").expect("output directory"));
    std::fs::create_dir_all(&output).unwrap();
    let path = "ui/control.ui";
    let script = b"[ui controls]\n\t`[image]`\t`191`\t190\t114\t1\n\t`Interface2/Profile/profile.img`\t1\t28\n[/ui controls]\n";
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(ui_control_source(&[(path, script)]));
    app.session.mount_image_packs(&packs).unwrap();
    app.set_layout_preset(false, false);
    app.select_file(path);
    app.editor.show_media_hover = true;
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    let mut ctx = Context::new(app.current_cpui_theme());
    let check_frame = |ctx: &Context, frame| {
        let prefix = format!("帧 #{frame} / 共 ");
        assert!(
            ctx.accessibility().nodes.iter().any(|(_, node)| {
                [node.label(), node.value()]
                    .into_iter()
                    .flatten()
                    .any(|label| label.starts_with(&prefix))
            }),
            "missing decoded frame #{frame}"
        );
    };
    hover_ui_control_img_path(&mut ctx, &mut target, &mut app);
    check_frame(&ctx, 28);
    assert!(ui_control_bounds(&ctx, "下一张").is_none());
    screenshot(&mut target, output.join("profile-frame-28.png"));

    app.editor.set_text(
        "[ui controls]\n\t`[board image]`\t`412`\t0\t0\t1\n\t`Interface/WindowCommon.img`\t11\t268\t299\t213\t214\t215\t216\t217\t218\t219\t220\t221\n[/ui controls]\n".into(),
        false,
    );
    hover_ui_control_img_path(&mut ctx, &mut target, &mut app);
    for (position, frame) in [268, 299, 213, 214, 215, 216, 217, 218, 219, 220, 221]
        .into_iter()
        .enumerate()
    {
        assert!(
            ui_control_bounds(&ctx, &format!("{}/11", position + 1)).is_some(),
            "expected page {} with frame #{frame}; got {:?}",
            position + 1,
            ctx.accessibility()
                .nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()].into_iter().flatten())
                .filter(|label| label.contains("帧 #") || label.contains("/11"))
                .collect::<Vec<_>>()
        );
        check_frame(&ctx, frame);
        if position == 1 {
            screenshot(&mut target, output.join("board-frame-299.png"));
        }
        if position < 10 {
            click(&mut ctx, &mut target, &mut app, "下一张");
            ctx.frame(&mut target, &mut app);
        }
    }
}

#[test]
#[ignore = "local timing probe; run in isolation with --nocapture"]
fn editor_frame_timings() {
    use std::time::Instant;
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(memory_pvf(&[("sample.etc", b"[name]\n`sample`")]));
    app.select_file("sample.etc");
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1280.0, 800.0, 1.0).unwrap();
    for (case, text, wrap) in [
        ("indented", format!("{}end", " ".repeat(48000)), true),
        ("long word", "abc".repeat(16000), true),
        ("short rows", "1\t23\t45\t`中文`\t67\n".repeat(5000), true),
        ("wrapped", "1\t23\t45\t`中文`\t67\t".repeat(2000), true),
        ("horizontal", "1\t23\t45\t`中文`\t67\t".repeat(100), false),
    ] {
        app.editor.set_text(text, false);
        app.editor.word_wrap = wrap;
        for _ in 0..5 {
            ctx.frame(&mut target, &mut app);
        }
        let mut samples = [0; 31];
        for sample in &mut samples {
            let start = Instant::now();
            ctx.frame(&mut target, &mut app);
            *sample = start.elapsed().as_micros();
        }
        samples.sort_unstable();
        eprintln!("{case}: median {} us, p90 {} us", samples[15], samples[27]);
    }
}

#[test]
fn offscreen_dungeon_preview_tracks_selection_layout_and_edits() {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let path = "dungeon/test.dgn";
    let text = b"[maze info]\n[size] 3 1\n[greed]\n`BBFFEE`\n[start map] 0 0\n[boss map] 2 0\n[maze info]\n[size] 1 1\n[greed] `AA`\n";
    app.load_source_sync(memory_pvf(&[(path, text)]));
    app.select_file(path);
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(1200.0, 800.0, 1.0).unwrap();
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(control_bounds(&ctx, "副本小地图  3 × 1").is_some());
    let bounds = control_bounds(&ctx, "房间连接预览").unwrap();
    let center = (
        (bounds.x0 + bounds.x1) as f32 / 2.0,
        (bounds.y0 + bounds.y1) as f32 / 2.0,
    );
    ctx.input.pointer = Some((center.0 - bounds.height() as f32, center.1));
    ctx.frame(&mut target, &mut app);
    let detail = |ctx: &Context, prefix: &str| {
        ctx.accessibility().nodes.iter().any(|(_, node)| {
            node.label()
                .or_else(|| node.value())
                .is_some_and(|text| text.starts_with(prefix))
        })
    };
    assert!(detail(&ctx, "(0, 0)  BB"));
    ctx.input.pointer = Some(center);
    assert!(!ctx.hover_changed());
    assert!(ctx.pointer_moved());
    ctx.frame(&mut target, &mut app);
    assert!(detail(&ctx, "(1, 0)  FF"));
    if let Some(out) = std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT") {
        let out = std::path::PathBuf::from(out);
        std::fs::create_dir_all(&out).unwrap();
        save_full_screenshot(&mut target, out.join("dungeon-room-hover.png"));
    }
    click(&mut ctx, &mut target, &mut app, "房间连接预览");
    assert_eq!(
        app.editor.cursor_snapshot().selected_text.as_deref(),
        Some("FF")
    );
    assert_eq!(app.editor.caret().col, 3);
    let original = app.editor.text();
    click(&mut ctx, &mut target, &mut app, "下一布局");
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "副本小地图  1 × 1").is_some());
    click(&mut ctx, &mut target, &mut app, "上一布局");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.editor.caret().line, 2);
    assert_eq!(app.editor.text(), original);
    app.editor
        .set_text_keep_view(original.replace("BBFFEE", "BBEE"), false);
    ctx.frame(&mut target, &mut app);
    assert!(control_bounds(&ctx, "房间连接预览").is_none());
    assert!(control_bounds(&ctx, "3 × 1 需要 3 格，实际 2 格").is_some());
}

#[test]
#[ignore = "requires a local PVF, standard minimap pack, dungeon and map entries and output directory"]
fn offscreen_real_dungeon_previews() {
    let arg = |key| std::env::var_os(key).unwrap_or_else(|| panic!("set {key}"));
    let source = Source::open(arg("ARAD_GREED_PVF").as_ref(), EncodingChoice::Auto).unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(source);
    app.session
        .mount_image_packs(arg("ARAD_GREED_PACKS").as_ref())
        .unwrap();
    app.session.annotations.right.prefer_native_comments = false;
    let out = std::path::PathBuf::from(arg("ARAD_GREED_OUT"));
    for (key, kind, expected) in [
        ("ARAD_GREED_DGN", "layout", "副本小地图"),
        ("ARAD_GREED_MULTI", "multi", "副本小地图"),
        ("ARAD_GREED_MAP", "map", "房间出入口"),
    ] {
        let entry = arg(key).into_string().unwrap();
        app.select_file(&entry);
        let section = app
            .editor
            .outline()
            .iter()
            .find(|s| s.norm == "greed")
            .unwrap()
            .clone();
        let summary = app
            .session
            .resolve_section_summary(&section, app.editor.lines(), 80)
            .unwrap();
        assert!(summary.starts_with(expected), "{entry}: {summary}");
        app.editor.goto_line(section.line);
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(1280.0, 880.0, 1.0).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        for i in 0.. {
            ctx.frame(&mut target, &mut app);
            if i >= 2 && (kind == "map" || control_bounds(&ctx, "小地图图块").is_some()) {
                break;
            }
            if std::time::Instant::now() > deadline {
                super::ui_cash_shop::screenshot(&mut target, out.join("timeout.png"));
                panic!("no ACT tiles in {entry}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(control_bounds(&ctx, "房间连接预览").is_some());
        if kind == "multi" {
            click(&mut ctx, &mut target, &mut app, "下一布局");
            ctx.frame(&mut target, &mut app);
            assert!(app.editor.caret().line > section.line);
        } else {
            app.editor.force_hover_for_preview(
                HoverTarget::Tag {
                    raw: "[greed]".into(),
                    norm: "greed".into(),
                    line: section.line,
                    range: section.col,
                },
                (82., 116.),
            );
            ctx.frame(&mut target, &mut app);
        }
        super::ui_cash_shop::screenshot(&mut target, out.join(format!("{kind}.png")));
    }
    if let Ok(entry) = std::env::var("ARAD_GREED_JOB") {
        app.select_file(&entry);
        let section = app
            .editor
            .outline()
            .iter()
            .find(|s| s.norm == "fighter")
            .unwrap()
            .clone();
        assert_eq!(
            app.session
                .resolve_section_summary(&section, app.editor.lines(), 80)
                .as_deref(),
            Some("格斗家（女）")
        );
        app.editor.goto_line(section.line);
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(1280., 880., 1.).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        assert!(control_bounds(&ctx, "房间连接预览").is_none());
        app.editor.force_hover_for_preview(
            HoverTarget::Tag {
                raw: "[fighter]".into(),
                norm: "fighter".into(),
                line: section.line,
                range: section.col,
            },
            (80., 122.),
        );
        ctx.frame(&mut target, &mut app);
        super::ui_cash_shop::screenshot(&mut target, out.join("job.png"));
    }
}

fn save_full_screenshot(target: &mut Offscreen, path: impl AsRef<std::path::Path>) {
    let shot = target.snapshot();
    let rgba: Vec<_> = shot
        .pixels
        .iter()
        .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8])
        .collect();
    let png = arad_forge::core::media::encode_rgba_png(shot.width, shot.height, &rgba).unwrap();
    std::fs::write(path, png).unwrap();
}

#[test]
fn offscreen_index_cache_settings_layout_and_actions() {
    let cache_dir = tempfile::tempdir().unwrap();
    let dir_path = cache_dir.path();
    std::fs::write(dir_path.join("index-00.idx"), vec![1u8; 1_572_864]).unwrap();
    std::fs::write(dir_path.join("heavy-09.idx"), vec![2u8; 2_621_440]).unwrap();
    std::fs::write(dir_path.join("keep.txt"), b"user note").unwrap();

    let shot_dir = std::env::var_os("ARAD_CACHE_SCREENSHOT_DIR").map(std::path::PathBuf::from);
    if let Some(ref out) = shot_dir {
        std::fs::create_dir_all(out).unwrap();
    }

    for (tag, theme, width, height) in [
        ("dark_1280", "zed-one-dark", 1280.0f32, 800.0f32),
        ("light_1280", "zed-one-light", 1280.0f32, 800.0f32),
        ("dark_narrow_920", "zed-one-dark", 920.0f32, 660.0f32),
    ] {
        let mut app = AradForgeApp::with_prefs(UserPrefs {
            theme_id: theme.into(),
            index_cache_enabled: true,
            index_cache_dir: dir_path.display().to_string(),
            ..Default::default()
        });
        app.load_source_sync(memory_pvf(&[("etc/sample.etc", b"[name]\n`sample`\n")]));
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(width, height, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        ctx.set_theme(cpui::Theme {
            motion: 0.0,
            ..app.current_cpui_theme()
        });
        app.queue_open_annotations_studio(3);
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        for label in [
            "索引缓存",
            "启用磁盘缓存（加速二次打开可视化工作台）",
            "自定义索引缓存目录",
            "选择目录…",
            "应用目录",
            "恢复默认目录",
            "复制路径",
            "刷新统计",
            "清空缓存文件",
        ] {
            let rect = control_bounds(&ctx, label)
                .unwrap_or_else(|| panic!("{tag}: missing control {label}"));
            assert!(
                rect.width() > 0.0
                    && rect.height() > 0.0
                    && rect.x0 >= 0.0
                    && rect.x1 <= f64::from(width)
                    && rect.y0 >= 0.0
                    && rect.y1 <= f64::from(height),
                "{tag}: control {label} out of viewport: {rect:?}"
            );
        }

        // Verify the directory input and folder-picker button sit cleanly side-by-side without overlap.
        let input_rect = control_bounds(&ctx, "自定义索引缓存目录").unwrap();
        let pick_rect = control_bounds(&ctx, "选择目录…").unwrap();
        assert!(
            input_rect.x1 <= pick_rect.x0 + 0.5 && input_rect.width() >= 180.0,
            "{tag}: input/button overlap or too cramped: input={input_rect:?} pick={pick_rect:?}"
        );

        // Verify destructive "清空缓存文件" is pushed clearly to the right of "刷新统计".
        let refresh_rect = control_bounds(&ctx, "刷新统计").unwrap();
        let clear_rect = control_bounds(&ctx, "清空缓存文件").unwrap();
        assert!(
            clear_rect.x0 - refresh_rect.x1 >= 120.0
                && (clear_rect.y0 - refresh_rect.y0).abs() <= 4.0,
            "{tag}: expected refresh and clear buttons on opposite ends: refresh={refresh_rect:?} clear={clear_rect:?}"
        );

        if let Some(ref out) = shot_dir {
            save_full_screenshot(&mut target, out.join(format!("cache_{tag}.png")));
        }

        // Run interactive checks on the primary viewport.
        if tag == "dark_1280" {
            click(
                &mut ctx,
                &mut target,
                &mut app,
                "启用磁盘缓存（加速二次打开可视化工作台）",
            );
            ctx.frame(&mut target, &mut app);
            assert!(!app.prefs.index_cache_enabled);
            if let Some(ref out) = shot_dir {
                save_full_screenshot(&mut target, out.join("cache_dark_disabled.png"));
            }

            click(
                &mut ctx,
                &mut target,
                &mut app,
                "启用磁盘缓存（加速二次打开可视化工作台）",
            );
            ctx.frame(&mut target, &mut app);
            assert!(app.prefs.index_cache_enabled);

            click(&mut ctx, &mut target, &mut app, "清空缓存文件");
            for _ in 0..3 {
                ctx.frame(&mut target, &mut app);
            }
            assert!(!dir_path.join("index-00.idx").exists());
            assert!(!dir_path.join("heavy-09.idx").exists());
            assert!(dir_path.join("keep.txt").is_file());

            // Restore test fixture files for subsequent theme iterations.
            std::fs::write(dir_path.join("index-00.idx"), vec![1u8; 1_572_864]).unwrap();
            std::fs::write(dir_path.join("heavy-09.idx"), vec![2u8; 2_621_440]).unwrap();

            click(&mut ctx, &mut target, &mut app, "恢复默认目录");
            for _ in 0..3 {
                ctx.frame(&mut target, &mut app);
            }
            assert!(app.prefs.index_cache_dir.is_empty());
            if let Some(ref out) = shot_dir {
                save_full_screenshot(&mut target, out.join("cache_dark_default_dir.png"));
            }
        }
    }
}
