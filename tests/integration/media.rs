// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for pure-Rust NPK / IMG (V1/V2/V4/V6) / ANI (text & S2A5 binary) /
//! `ImagePackLibrary` / `RgbaSurface` canvas ops / PNG export, plus a real-client matrix (`#[ignore]`).

use arad_forge::core::archive::npk::NpkArchive;
use arad_forge::core::archive::{DecompileMode, Rendered, Source};
use arad_forge::core::game_data::Icon;
use arad_forge::core::media::ani::{
    decode_binary_ani, encode_binary_ani, parse_binary_ani, parse_text_ani,
};
use arad_forge::core::media::{
    ImagePackLibrary, ImgDocument, ImgVersion, RgbaSurface, RgbaSurfaceMut, blit_rgba_tinted,
    composite_checkerboard, encode_rgba_png, parse_ani, render_ani_frames, scale_nearest,
};
use arad_forge::core::text::EncodingChoice;

use crate::fixtures::{
    build_synthetic_npk, build_synthetic_v2_img, build_synthetic_v2_img_with_size,
};

#[test]
fn synthetic_npk_image_pack_library_ani_and_png_pipeline() {
    let dir = std::env::temp_dir().join(format!("arad_forge_media_test_{}", std::process::id()));
    let packs_dir = dir.join("ImagePacks2");
    std::fs::create_dir_all(&packs_dir).unwrap();

    let img_blob = build_synthetic_v2_img();
    let img_path = "sprite/item/creature/artifact_blue_very_long_name_for_xor_tail.img";
    let npk_bytes = build_synthetic_npk(&[(img_path, &img_blob)]);
    let npk_file = packs_dir.join("sprite_item_creature.npk");
    std::fs::write(&npk_file, &npk_bytes).unwrap();

    let arc = NpkArchive::open(&npk_file).unwrap();
    assert_eq!(arc.entries.len(), 1);
    assert_eq!(arc.entries[0].path_lower, img_path);

    let fake_pvf = dir.join("Script.pvf");
    std::fs::write(&fake_pvf, b"stub").unwrap();
    let lib = ImagePackLibrary::discover_near(&fake_pvf).expect("discover ImagePacks2");
    assert_eq!(lib.npk_count(), 1);

    let res = lib
        .decode_img_frame(
            r"Item\Creature\artifact_blue_very_long_name_for_xor_tail.img",
            1,
            true,
        )
        .expect("decode link frame 1");
    assert_eq!(res.version, ImgVersion::V2);
    assert_eq!(res.total_frames, 2);
    assert_eq!(res.image.resolved_frame, 0);
    assert_eq!((res.image.width, res.image.height), (4, 4));
    assert_eq!(&res.image.rgba[0..4], &[255, 0, 0, 255]);
    let mut icon = Icon {
        path: img_path.into(),
        frame: 1,
    };
    assert_eq!(icon.decode(&lib).unwrap().resolved_frame, 0);
    icon.frame = 99;
    assert!(icon.decode(&lib).is_none());
    assert_eq!(
        lib.decode_img_frame(img_path, 99, true)
            .unwrap()
            .requested_frame,
        0
    );

    let ani_txt = format!(
        "[LOOP] 1\n[FRAME000]\n[IMAGE] `{img_path}` 0\n[IMAGE POS] 0 0\n[DELAY] 80\n\
         [FRAME001]\n[IMAGE] `{img_path}` 1\n[IMAGE POS] 2 1\n[DELAY] 90\n"
    );
    let ani = parse_ani(ani_txt.as_bytes(), Some(&ani_txt)).expect("parse text ani");
    let anim = render_ani_frames(&ani, &lib, 16).expect("render ani");
    assert_eq!(anim.frames.len(), 2);
    assert_eq!((anim.width, anim.height), (6, 5));
    assert_eq!(anim.frames[0].delay_ms, 80);
    assert_eq!(anim.frames[1].delay_ms, 90);

    let png = encode_rgba_png(anim.width, anim.height, &anim.frames[0].rgba).expect("encode png");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn npk_indexes_korean_asset_names_in_plain_and_xor_slots() {
    let img = build_synthetic_v2_img();
    let path = "sprite/item/테스트.img";
    let (encoded, _, lossy) = encoding_rs::EUC_KR.encode(path);
    assert!(!lossy && std::str::from_utf8(&encoded).is_err());
    let dir = tempfile::tempdir().unwrap();
    let npk = dir.path().join("sprite_item.npk");
    for xor in [false, true] {
        let mut bytes = build_synthetic_npk(&[("placeholder.img", &img)]);
        let slot = &mut bytes[28..28 + 256];
        let key = arad_forge::core::archive::npk::encrypt_npk_name("");
        slot.fill(0);
        slot[..encoded.len()].copy_from_slice(&encoded);
        if xor {
            for (byte, key) in slot.iter_mut().zip(key) {
                *byte ^= key;
            }
        }
        std::fs::write(&npk, bytes).unwrap();
        let index = NpkArchive::read_index_only(&npk).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].path_lower, path);
        assert_eq!(
            NpkArchive::open(&npk).unwrap().read_slice(path),
            Some(img.as_slice())
        );
    }
}

#[test]
fn ani_preview_rechecks_equal_length_changes_in_raw_and_decompiled_scripts() {
    use arad_forge::service::{MediaPreview, MediaPreviewService};
    let mut service = MediaPreviewService::default();
    for compiled in [false, true] {
        for image in ["a.img", "b.img"] {
            let script = format!("[FRAME000]\n[IMAGE] `{image}` 0\n[IMAGE POS] 0 0\n[DELAY] 80\n");
            let bytes = if compiled {
                &[0xb0, 0xd0][..]
            } else {
                script.as_bytes()
            };
            let preview = service.preview_ani(
                "animation.ani",
                None,
                Some(bytes),
                compiled.then_some(script.as_str()),
            );
            let MediaPreview::NeedsImagePacks { hint, .. } = preview.as_ref() else {
                panic!("expected a parsed animation")
            };
            assert!(hint.contains(image), "{hint}");
        }
    }
}

#[test]
fn npk_header_and_mapped_readers_reject_the_same_invalid_tables() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("test.npk");
    for count in [2u32, u32::MAX] {
        let mut bytes = build_synthetic_npk(&[("sprite/a.img", &[1])]);
        bytes[16..20].copy_from_slice(&count.to_le_bytes());
        std::fs::write(&file, bytes).unwrap();
        assert!(NpkArchive::read_index_only(&file).is_err());
        assert!(NpkArchive::open(&file).is_err());
    }
}

#[test]
fn failed_scoped_pack_is_reported_once_and_does_not_hide_valid_packs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sprite_bad.npk"), b"broken").unwrap();
    let valid = build_synthetic_npk(&[("sprite/item/good.img", &build_synthetic_v2_img())]);
    std::fs::write(dir.path().join("misc.npk"), valid).unwrap();
    let library = ImagePackLibrary::open(dir.path()).unwrap();
    assert_eq!(library.failed_index_count(), 0);
    let error = library
        .decode_img_frame("bad/missing.img", 0, true)
        .unwrap_err();
    assert!(error.contains("1 个 NPK 索引读取失败"));
    assert_eq!(library.search_img_paths("", 10).len(), 1);
    assert_eq!(library.failed_index_count(), 1);
    library.decode_img_frame("item/good.img", 0, true).unwrap();
}

#[test]
fn probing_an_img_alias_does_not_create_a_search_result() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = build_synthetic_npk(&[("sprite/item/icon.alt", &[1])]);
    std::fs::write(dir.path().join("sprite_item.npk"), bytes).unwrap();
    let library = ImagePackLibrary::open(dir.path()).unwrap();
    assert!(library.search_img_paths("", 10).is_empty());
    assert!(library.read_img_blob("item/icon.alt.img").is_some());
    assert!(library.search_img_paths("", 10).is_empty());
}

#[test]
fn duplicate_img_resolution_matches_before_and_after_full_indexing() {
    let dir = std::env::temp_dir().join(format!("arad_forge_duplicate_npk_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let direct = "sprite/item/rare_set/direct.img";
    let scoped = "sprite/item/rare_set/scoped.img";
    let first = build_synthetic_v2_img();
    let second = build_synthetic_v2_img_with_size(8, 8);
    for (name, entries) in [
        ("sprite_item_rare_set.npk", vec![(direct, first.as_slice())]),
        (
            "sprite_item_rare.npk",
            vec![(direct, second.as_slice()), (scoped, first.as_slice())],
        ),
        (
            "aaa.npk",
            vec![
                (scoped, second.as_slice()),
                ("sprite/item/rare_set/animation.ani", second.as_slice()),
            ],
        ),
    ] {
        std::fs::write(dir.join(name), build_synthetic_npk(&entries)).unwrap();
    }
    let cold = ImagePackLibrary::open(&dir).unwrap();
    let indexed = ImagePackLibrary::open(&dir).unwrap();
    assert_eq!(
        indexed.search_img_paths("", 10),
        [
            (direct.into(), "sprite_item_rare_set.npk".into()),
            (scoped.into(), "sprite_item_rare.npk".into()),
        ]
    );
    assert_eq!(
        indexed.search_img_paths(r"ITEM\RARE_SET", 1),
        [(direct.into(), "sprite_item_rare_set.npk".into())]
    );
    for path in [direct, scoped] {
        let before = cold.decode_img_frame(path, 1, true).unwrap();
        let after = indexed.decode_img_frame(path, 1, true).unwrap();
        assert_eq!((before.image.width, after.image.width), (4, 4));
        assert_eq!(before.npk_name, after.npk_name);
        assert_eq!(before.image.rgba, after.image.rgba);
    }
    drop((cold, indexed));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn concurrent_header_scans_preserve_order_limits_and_pack_priority() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("ImagePacks2");
    std::fs::create_dir_all(dir.join("not-a-file.npk")).unwrap();
    let shared = "sprite/shop/shared.img";
    let img = build_synthetic_v2_img();
    for i in (0..48).rev() {
        let path = format!("sprite/shop/{i:02}.img");
        let bytes = build_synthetic_npk(&[(&path, &img), (shared, &img)]);
        std::fs::write(dir.join(format!("sprite_shop_{i:02}.NPK")), bytes).unwrap();
    }
    let library = ImagePackLibrary::open(temp.path()).unwrap();
    assert_eq!(library.npk_count(), 48);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| library.read_img_blob(shared).unwrap().1);
        let search = scope.spawn(|| library.search_img_paths(r"SHOP\", 200));
        let hits = search.join().unwrap();
        assert_eq!(hits.len(), 49);
        assert_eq!(
            hits.last().unwrap(),
            &(shared.into(), "sprite_shop_00.NPK".into())
        );
        assert_eq!(reader.join().unwrap(), "sprite_shop_00.NPK");
        assert!(hits.is_sorted());
        assert_eq!(library.search_img_paths("", 0), hits[..1]);
        assert_eq!(library.search_img_paths("", 7), hits[..7]);
    });
}

#[test]
fn img_lookup_recovers_one_extra_directory_in_the_named_parent_pack() {
    let dir = tempfile::tempdir().unwrap();
    let parent_pack = "sprite_interface_event_set.npk";
    let parent_img = "sprite/interface/event_set/panel.img";
    let extra_dir_img = "sprite/interface/event_set/preview/panel.img";
    let exact_img = "sprite/interface/event_set/preview/atlas.img";
    let parent = build_synthetic_v2_img();
    let exact = build_synthetic_v2_img_with_size(8, 8);
    std::fs::write(
        dir.path().join(parent_pack),
        build_synthetic_npk(&[
            (parent_img, &parent),
            ("sprite/interface/event_set/atlas.img", &parent),
            ("sprite/interface/event_set/other/sibling.img", &parent),
        ]),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("misc.npk"),
        build_synthetic_npk(&[
            (exact_img, &exact),
            ("sprite/interface/event_set/foreign.img", &parent),
        ]),
    )
    .unwrap();

    let library = ImagePackLibrary::open(dir.path()).unwrap();
    let resolved = library
        .decode_img_frame(r"Interface\Event_Set\Preview\Panel.IMG", 1, true)
        .unwrap();
    assert_eq!(resolved.npk_name, parent_pack);
    assert_eq!((resolved.image.width, resolved.image.height), (4, 4));
    assert_eq!(
        library.read_img_blob(extra_dir_img).unwrap().0.as_ref(),
        &parent
    );
    let resolved = library.decode_img_frame(exact_img, 1, true).unwrap();
    assert_eq!(resolved.npk_name, "misc.npk");
    assert_eq!((resolved.image.width, resolved.image.height), (8, 8));

    for missing in [
        "sprite/interface/event_set/preview/sibling.img",
        "sprite/interface/event_set/preview/foreign.img",
        "sprite/interface/event_set/extra/preview/panel.img",
    ] {
        assert!(library.read_img_blob(missing).is_none(), "{missing}");
    }
}

#[test]
fn npk_retains_empty_entries_without_hiding_available_assets() {
    let dir = tempfile::tempdir().unwrap();
    let img = build_synthetic_v2_img();
    let empty = "sprite/interface/panels/preview/empty.img";
    let shared = "sprite/interface/panels/preview/shared.img";
    let duplicate = "sprite/interface/panels/preview/duplicate.img";
    let named_pack = dir.path().join("sprite_interface_panels_preview.npk");
    std::fs::write(
        &named_pack,
        build_synthetic_npk(&[
            (empty, &[]),
            (shared, &[]),
            (duplicate, &[]),
            (duplicate, &img),
        ]),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("misc.npk"),
        build_synthetic_npk(&[(shared, &img)]),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("sprite_interface_panels.npk"),
        build_synthetic_npk(&[
            ("sprite/interface/panels/empty.img", &img),
            ("sprite/interface/panels/item8765.img", &[]),
            ("sprite/interface/panels/item9876.img", &img),
        ]),
    )
    .unwrap();

    let index = NpkArchive::read_index_only(&named_pack).unwrap();
    assert_eq!(
        index.iter().map(|e| e.size).collect::<Vec<_>>(),
        [0, 0, img.len()]
    );
    let pack = NpkArchive::open(&named_pack).unwrap();
    assert_eq!(pack.entry_size(empty), Some(0));
    assert!(pack.read_slice(empty).is_none());
    assert_eq!(pack.read_slice(duplicate), Some(img.as_slice()));
    let library = ImagePackLibrary::open(dir.path()).unwrap();
    assert_eq!(
        library.decode_img_frame(shared, 0, true).unwrap().npk_name,
        "misc.npk"
    );
    assert!(
        library
            .decode_img_frame("Interface/Panels/item%04d.img", 0, true)
            .is_ok()
    );
    assert!(
        library
            .decode_img_frame(empty, 0, true)
            .unwrap_err()
            .contains("0 字节")
    );
    assert!(
        library
            .search_img_paths("/preview/empty.img", 10)
            .is_empty()
    );
    assert!(
        library
            .decode_img_frame("sprite/interface/panels/preview/missing.img", 0, true)
            .unwrap_err()
            .contains("未找到")
    );
}

#[test]
fn parses_multiline_text_ani_and_s2a5_binary_ani_exact() {
    let script = r#"
[LOOP]
	1
[FRAME MAX]
	2

[FRAME000]
	[IMAGE] `Creature/Balam/Balam.img` 25
	[IMAGE POS] -139 -238
	[RGBA] 255 240 200 180
	[GRAPHIC EFFECT] `LINEARDODGE`
	[DELAY] 80

[FRAME001]
	[IMAGE]
		`Creature/Balam/Balam.img`
		26
	[IMAGE POS]
		-140	-238
	[DELAY]
		120
"#;
    let ani = parse_text_ani(script).unwrap();
    assert!(!ani.is_binary);
    assert!(ani.is_loop);
    assert_eq!(ani.frames.len(), 2);
    assert_eq!(ani.frames[0].image_path, "Creature/Balam/Balam.img");
    assert_eq!(ani.frames[0].frame_index, 25);
    assert_eq!((ani.frames[0].pos_x, ani.frames[0].pos_y), (-139, -238));
    assert_eq!(ani.frames[0].rgba, [255, 240, 200, 180]);
    assert!(ani.frames[0].additive);
    assert!(!ani.frames[1].additive);
    assert_eq!(ani.frames[0].delay_ms, 80);
    assert_eq!(ani.frames[1].frame_index, 26);
    assert_eq!(ani.frames[1].delay_ms, 120);

    let mut buf = Vec::new();
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    let path = b"Character/Swordman/Equipment/Avatar/skin/sm_body%04d.img";
    buf.extend_from_slice(&(path.len() as u32).to_le_bytes());
    buf.extend_from_slice(path);
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // tag 0 (loop)
    buf.push(1u8);

    for (frame_idx, delay) in [(90u16, 150i32), (91u16, 180i32)] {
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0i16.to_le_bytes());
        buf.extend_from_slice(&frame_idx.to_le_bytes());
        buf.extend_from_slice(&(-120i32).to_le_bytes());
        buf.extend_from_slice(&(-200i32).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&11u16.to_le_bytes()); // GRAPHIC EFFECT
        buf.extend_from_slice(&(frame_idx - 90).to_le_bytes());
        buf.extend_from_slice(&12u16.to_le_bytes()); // DELAY
        buf.extend_from_slice(&delay.to_le_bytes());
    }

    let bin_ani = parse_binary_ani(&buf).unwrap();
    assert!(bin_ani.is_binary);
    assert!(bin_ani.is_loop);
    assert_eq!(bin_ani.frames.len(), 2);
    assert_eq!(bin_ani.frames[0].frame_index, 90);
    assert!(!bin_ani.frames[0].additive);
    assert!(bin_ani.frames[1].additive);
    assert_eq!(bin_ani.frames[0].delay_ms, 150);
    assert_eq!(bin_ani.frames[1].frame_index, 91);
    assert_eq!(bin_ani.frames[1].delay_ms, 180);

    let unpadded = buf.len();
    let aligned = unpadded.next_multiple_of(4);
    assert!(parse_binary_ani(&buf[..unpadded - 1]).is_none());
    assert_eq!(aligned - unpadded, 3);
    buf.extend_from_slice(&[0x71, 0x75, 0x69]);
    assert!(parse_binary_ani(&buf[..aligned - 1]).is_none());
    let padded = parse_binary_ani(&buf).unwrap();
    assert_eq!(padded.frames[1].frame_index, 91);
    assert_eq!(padded.frames[1].delay_ms, 180);
    buf.push(0);
    assert!(parse_binary_ani(&buf).is_none());
}

#[test]
fn compiled_ani_opens_as_an_editable_document_with_preview_and_outline() {
    use arad_forge::core::archive::{SearchKind, search::search_classic};
    use arad_forge::service::{CheckOutcome, EditOutcome, WorkspaceSession};
    let mut raw = vec![1, 0, 1, 0, 5, 0, 0, 0];
    raw.extend(b"a.img");
    raw.extend([0, 0, 2, 0]); // default header, two boxes
    for kind in [14, 15] {
        raw.extend([kind, 0]);
        raw.extend(
            [-7i32, -5, 50, 79, 10, 26]
                .into_iter()
                .flat_map(i32::to_le_bytes),
        );
    }
    raw.extend([0, 0, 155, 0]);
    raw.extend((-248i32).to_le_bytes());
    raw.extend((-375i32).to_le_bytes());
    raw.extend([2, 0, 12, 0, 250, 0, 0, 0, 13, 0, 1, 0]);
    let mut pack = crate::fixtures::build_test_pack();
    let path = "animation/motion.ani";
    pack.upsert_file_by_path(path, &raw);
    for (kind, query) in [
        (SearchKind::String, "SUPERARMOR"),
        (SearchKind::Number, "-375"),
    ] {
        assert!(
            search_classic(&pack, kind, query, false, false, 100)
                .hits
                .iter()
                .any(|h| h.path == path)
        );
    }
    let source = Source::Classic(pack);
    for (key, bytes) in [("other.bin", raw.as_slice()), (path, &raw[..raw.len() - 1])] {
        assert!(matches!(
            source.render_bytes(key, bytes, DecompileMode::Structured, false),
            Rendered::Hex
        ));
    }
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source);
    let doc = session.select_file(path).unwrap();
    assert!(!doc.read_only && session.is_text_editable);
    assert!(session.selected_ani.as_ref().unwrap().is_binary);
    assert!(!session.selected_tags.is_empty());
    assert!(doc.text.starts_with("[LOOP] 0\n[SHADOW] 1\n[FRAME MAX] 1\n\n[FRAME000]\n[IMAGE] `a.img` 155\n[IMAGE POS] -248 -375\n[IMAGE RATE] 1.000000 1.000000"));
    assert!(doc.text.contains("[DELAY] 250\n[DAMAGE TYPE] `SUPERARMOR`\n[DAMAGE BOX] -7 -5 50 79 10 26\n[ATTACK BOX] -7 -5 50 79 10 26"));
    let bad = doc.text.replace("[FRAME MAX] 1", "[FRAME MAX] 2");
    let formatting = doc
        .text
        .replace("[LOOP] 0", "[LOOP] 00")
        .replace("1.000000", "1")
        .replace("255 255", "255    255");
    assert!(matches!(
        session.apply_edit(&formatting),
        EditOutcome::Applied { .. }
    ));
    assert_eq!(session.history.cursor, 0);
    assert_eq!(session.selected_raw, raw);
    assert!(matches!(
        session.apply_edit(&bad),
        EditOutcome::EncodeFailed { .. }
    ));
    assert_eq!(session.selected_raw, raw);
    let edit = doc.text.replace("[DELAY] 250", "[DELAY] 125");
    assert!(matches!(
        session.syntax_check(&edit),
        CheckOutcome::Passed { .. }
    ));
    assert!(matches!(
        session.apply_edit(&edit),
        EditOutcome::Applied { .. }
    ));
    let mut expected = raw.clone();
    expected[raw.len() - 8] = 125;
    assert_eq!(session.selected_raw, expected);
    assert_eq!(
        session.selected_ani.as_ref().unwrap().frames[0].delay_ms,
        125
    );
    session.checkout_history(0).unwrap();
    assert_eq!(
        session
            .source_clone()
            .unwrap()
            .read()
            .unwrap()
            .read_file(path),
        raw
    );
    let duplicate = arad_forge::service::BatchFileEdit {
        op: arad_forge::service::session::FileOpKind::Create {
            clone_from: Some(path.into()),
        },
        path: "animation/clone.ani".into(),
        content: Some(edit),
        edits: vec![],
    };
    session
        .apply_ai_batch_edits(&[duplicate], false, "clone motion")
        .unwrap();
    assert_eq!(
        session
            .source_clone()
            .unwrap()
            .read()
            .unwrap()
            .read_file("animation/clone.ani"),
        expected
    );
}

#[test]
fn compiled_ani_single_file_transfer_keeps_binary_when_saved_and_reopened() {
    use arad_forge::core::text::EncodingChoice;
    use arad_forge::service::WorkspaceSession;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("motion.ani");
    let output = dir.path().join("edited.pvf");
    let path = "animation/motion.ani";
    let legacy_path = "animation/plain.ani";
    let mut raw = vec![1, 0, 1, 0, 5, 0, 0, 0];
    raw.extend(b"a.img");
    raw.extend([0; 18]);
    let legacy = b"[LOOP] 0\r\n[FRAME MAX] 0\r\n";
    let mut pack = crate::fixtures::build_test_pack();
    pack.upsert_file_by_path(path, &raw);
    pack.upsert_file_by_path(legacy_path, legacy);
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let doc = session.select_file(path).unwrap();
    session.export_selected(&file).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), doc.text);
    let (_, unchanged_doc) = session.import_raw_bytes(&file).unwrap();
    assert_eq!(unchanged_doc.unwrap().text, doc.text);
    assert_eq!(session.history.cursor, 0);

    let reformatted = format!("\u{feff}\r\n  {}\r\n", doc.text.replace('\n', "\r\n  "));
    std::fs::write(&file, reformatted).unwrap();
    let (_, unchanged_doc) = session.import_raw_bytes(&file).unwrap();
    assert_eq!(unchanged_doc.unwrap().text, doc.text);
    assert_eq!(session.selected_raw, raw);
    assert_eq!(session.history.cursor, 0);

    std::fs::write(&file, doc.text.replace("[FRAME MAX] 1", "[FRAME MAX] 2")).unwrap();
    assert!(session.import_raw_bytes(&file).is_err());
    assert_eq!(session.selected_raw, raw);
    assert_eq!(session.history.cursor, 0);

    let changed = doc.text.replace("a.img", "new.img");
    let utf16: Vec<_> = [0xff, 0xfe]
        .into_iter()
        .chain(
            changed
                .replace('\n', "\r\n")
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        )
        .collect();
    std::fs::write(&file, utf16).unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert_eq!(decode_binary_ani(&session.selected_raw).unwrap(), changed);
    assert_eq!(session.history.cursor, 1);
    session.save_verified_copy(&output).unwrap();
    let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
    assert_eq!(reopened.read_file(path), session.selected_raw);
    assert_eq!(reopened.read_file(legacy_path), legacy);
    session.checkout_history(0).unwrap();
    assert_eq!(session.selected_raw, raw);

    let other_edit = encode_binary_ani(&raw, &doc.text.replace("[DELAY] 0", "[DELAY] 27")).unwrap();
    let source = session.source.as_ref().unwrap().clone();
    source
        .write()
        .unwrap()
        .replace_entry(path, &other_edit)
        .unwrap();
    let cursor = session.history.cursor;
    assert_eq!(
        session.import_raw_bytes(&file).err().as_deref(),
        Some("条目已修改，请重新载入后再导入")
    );
    assert_eq!(source.read().unwrap().read_file(path), other_edit);
    assert_eq!(session.history.cursor, cursor);

    session.select_file(legacy_path).unwrap();
    let legacy_export = dir.path().join("plain.ani");
    session.export_selected(&legacy_export).unwrap();
    assert_eq!(std::fs::read(&legacy_export).unwrap(), legacy);
    std::fs::write(&legacy_export, b"[LOOP] 1\r\n[FRAME MAX] 0\r\n").unwrap();
    session.import_raw_bytes(&legacy_export).unwrap();
    assert_eq!(session.selected_raw, b"[LOOP] 1\r\n[FRAME MAX] 0\r\n");
}

#[test]
fn opaque_classic_ani_single_file_import_keeps_raw_replacement() {
    use arad_forge::service::WorkspaceSession;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("opaque.ani");
    let path = "animation/opaque.ani";
    let raw = [1, 0, 0];
    let replacement = [2, 0, 0];
    let mut pack = crate::fixtures::build_test_pack();
    pack.upsert_file_by_path(path, &raw);
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    session.select_file(path);
    assert!(matches!(session.rendered, Some(Rendered::Hex)));
    session.export_selected(&file).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), raw);
    std::fs::write(&file, replacement).unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert_eq!(session.selected_raw, replacement);
    session.checkout_history(0).unwrap();
    assert_eq!(session.selected_raw, raw);
}

#[test]
fn compiled_ani_rebuilds_sections_without_moving_hidden_fields_between_frames() {
    let mut raw = vec![3, 0, 0, 0, 1, 0, 28, 0, 7, 0];
    for id in 0..3 {
        raw.extend([0, 0, 255, 255]);
        raw.extend([0; 8]);
        raw.extend([2, 0, 23, 0, id, 9, 8, 7, 12, 0, 30, 0, 0, 0]);
    }
    let text = "// edit\n#PVF_File\n[FRAME MAX]\n3\n[LOOP] 1\n\
        [FRAME002]\n[PLAY SOUND]\n`hit // sound`\n[DELAY] 31 // ms\n\
        [ATTACK BOX] 1 2 3 4 5 6\n[DAMAGE BOX] 6 5 4 3 2 1\n[ATTACK BOX] 2 3 4 5 6 7\n\
        [FRAME003]\n[PRELOAD] 1\n[SHADOW] 1\n[IMAGE POS] -2 3\n[IMAGE]\n`new.img` 9\n\
        [FRAME000]\n[GRAPHIC EFFECT] 6 2 50\n[IMAGE] `new.img` 2\n";
    let edited = encode_binary_ani(&raw, text).unwrap();
    assert!(edited.windows(4).any(|w| w == [28, 0, 7, 0]));
    let markers: Vec<_> = edited
        .windows(6)
        .filter(|w| w[..2] == [23, 0] && w[3..] == [9, 8, 7])
        .map(|w| w[2])
        .collect();
    assert_eq!(markers, [2, 0]);
    let preview = parse_binary_ani(&edited).unwrap();
    assert_eq!(preview.frames.len(), 3);
    assert_eq!(preview.frames[1].image_path, "new.img");
    assert_eq!(preview.frames[1].frame_index, 9);
    let decoded = decode_binary_ani(&edited).unwrap();
    assert!(decoded.contains("[PLAY SOUND] `hit // sound`"));
    assert!(decoded.contains("[PRELOAD] 1\n[SHADOW] 1"));
    assert!(
        decoded.contains(
            "[ATTACK BOX] 1 2 3 4 5 6\n[DAMAGE BOX] 6 5 4 3 2 1\n[ATTACK BOX] 2 3 4 5 6 7"
        )
    );
    assert!(!decoded.contains("[DELAY] 30"));
    let removed = encode_binary_ani(&edited, "[FRAME000]\n[DELAY] 42\n").unwrap();
    let decoded = decode_binary_ani(&removed).unwrap();
    assert!(decoded.contains("[FRAME MAX] 1"));
    assert!(!decoded.contains("BOX]") && !decoded.contains("[PLAY SOUND]"));
    assert!(!decoded.contains("[PRELOAD]"));
    assert!(removed.windows(6).any(|w| w == [23, 0, 2, 9, 8, 7]));
    let empty = encode_binary_ani(&removed, "[FRAME MAX] 0").unwrap();
    assert!(decode_binary_ani(&empty).unwrap().contains("[FRAME MAX] 0"));
    for bad in [
        "",
        "[FRAME000]",
        "[FRAME4096]\n[DELAY] 0",
        "[FRAME000]\n[UNKNOWN] 0",
        "[FRAME000]\n[DELAY] 1\n[delay] 2",
        "[FRAME000]\n[ATTACK BOX] 1 2",
        "[FRAME000]\n[PRELOAD] 2",
        "[FRAME000]\n[PLAY SOUND] `missing",
    ] {
        assert!(encode_binary_ani(&raw, bad).is_err(), "{bad}");
    }
}

#[test]
fn compiled_ani_structural_import_is_atomic_undoable_and_reopens_as_binary() {
    use arad_forge::service::WorkspaceSession;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("edited.ani");
    let output = dir.path().join("copy.pvf");
    let path = "animation/new.ani";
    let raw = [0; 6];
    let mut pack = crate::fixtures::build_test_pack();
    pack.upsert_file_by_path(path, &raw);
    let mut session = WorkspaceSession::for_cli(Source::Classic(pack), false);
    session.select_file(path).unwrap();
    let text = "// header\n#PVF_File\n[FRAME MAX] 1\n[FRAME000]\n[IMAGE]\n`tile.img` 2\n[DELAY] 55\n[PLAY SOUND] `hit`";
    std::fs::write(&input, format!("{text}\n[DELAY] 19")).unwrap();
    assert!(session.import_raw_bytes(&input).is_err());
    assert_eq!(session.history.cursor, 0);
    assert_eq!(session.selected_raw, raw);
    std::fs::write(&input, text).unwrap();
    session.import_raw_bytes(&input).unwrap();
    let changed = session.selected_raw.clone();
    session.checkout_history(0).unwrap();
    assert_eq!(session.selected_raw, raw);
    session.checkout_history(1).unwrap();
    session.save_verified_copy(&output).unwrap();
    let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
    let saved = reopened.read_file(path);
    assert_eq!(saved, changed);
    assert!(
        decode_binary_ani(&saved)
            .unwrap()
            .contains("[PLAY SOUND] `hit`")
    );
}

#[test]
fn compiled_ani_distinguishes_empty_headers_and_extended_effects() {
    let header = [0, 0, 0, 0, 1, 0, 1, 0, 0];
    assert_eq!(
        decode_binary_ani(&header).unwrap(),
        "[LOOP] 0\n[SHADOW] 0\n[FRAME MAX] 0\n"
    );
    assert!(parse_binary_ani(&header).is_none());
    let mut raw = vec![1, 0, 0, 0, 0, 0, 0, 0, 255, 255];
    raw.extend([0; 8]);
    raw.extend([2, 0, 11, 0, 6, 0, 2, 0, 50, 0, 12, 0, 80, 0, 0, 0]);
    let text = decode_binary_ani(&raw).unwrap();
    assert!(text.contains("[GRAPHIC EFFECT] 6 2 50\n[DELAY] 80"));
    let edited = encode_binary_ani(&raw, &text.replace("[DELAY] 80", "[DELAY] 90")).unwrap();
    let last = raw.len() - 4;
    raw[last] = 90;
    assert_eq!(edited, raw);
    assert!(decode_binary_ani(&raw[..last]).is_none());
}

#[test]
fn compiled_ani_preserves_string_encoding_and_rejects_ambiguous_edits() {
    let path = "雪.img\0".as_bytes();
    let mut raw = vec![1, 0, 1, 0];
    raw.extend((path.len() as u32).to_le_bytes());
    raw.extend(path);
    raw.extend([0; 8]);
    raw.extend([0; 8]);
    raw.extend([
        3, 0, 12, 0, 80, 0, 0, 0, 12, 0, 90, 0, 0, 0, 16, 0, 3, 0, 0, 0, b'B', b'G', 0,
    ]);
    let text = decode_binary_ani(&raw).unwrap();
    assert!(encode_binary_ani(&raw, &text.replace("[DELAY] 90", "[DELAY] 45")).is_err());
    let change = text.replace("雪.img", "雨.img").replace("`BG`", "`FX`");
    let encoded = encode_binary_ani(&raw, &change).unwrap();
    raw[8..8 + path.len()].copy_from_slice("雨.img\0".as_bytes());
    let pos = raw.len() - 3;
    raw[pos..].copy_from_slice(b"FX\0");
    assert_eq!(encoded, raw);
    assert_eq!(decode_binary_ani(&encoded).unwrap(), change);
    for end in 0..raw.len() {
        assert!(decode_binary_ani(&raw[..end]).is_none());
    }
}

#[test]
fn compiled_ani_search_only_matches_displayed_integer_fields() {
    use arad_forge::core::archive::{SearchKind, search::search_classic};
    let mut raw = vec![1, 0, 1, 0, 9, 0, 0, 0];
    raw.extend(b"a/987/b.x");
    raw.extend([0, 0, 0, 0, 0, 0, 54, 0]);
    raw.extend([0; 8]);
    raw.extend([
        4, 0, 11, 0, 6, 0, 2, 0, 50, 0, 12, 0, 80, 0, 0, 0, 16, 0, 5, 0, 0, 0,
    ]);
    raw.extend(b"S 654");
    raw.extend([23, 0, 66, 0, 0, 0]);
    let mut pack = crate::fixtures::build_test_pack();
    let path = "animation/number.ani";
    pack.upsert_file_by_path(path, &raw);
    let query = |n| {
        search_classic(
            &pack,
            SearchKind::Number,
            &format!("{n}"),
            false,
            false,
            100,
        )
        .hits
        .iter()
        .any(|h| h.path == path)
    };
    for n in [0, 1, 2, 6, 50, 54, 80, 255] {
        assert!(query(n), "missing {n}");
    }
    for n in [987, 654, 66, 12] {
        assert!(!query(n), "unexpected {n}");
    }
}

#[test]
fn compiled_ani_rate_edit_preserves_the_other_axis_and_small_rotations() {
    let mut raw = vec![1, 0, 0, 0, 0, 0, 0, 0, 255, 255];
    raw.extend([0; 8]);
    raw.extend([2, 0, 7, 0]);
    let offset = raw.len();
    raw.extend(1f32.to_le_bytes());
    raw.extend(0.12345678f32.to_le_bytes());
    raw.extend([8, 0]);
    raw.extend(0.00000001f32.to_le_bytes());
    let text = decode_binary_ani(&raw).unwrap();
    let edited = encode_binary_ani(
        &raw,
        &text.replace("[IMAGE RATE] 1.000000", "[IMAGE RATE] 2.000000"),
    )
    .unwrap();
    raw[offset..offset + 4].copy_from_slice(&2f32.to_le_bytes());
    assert_eq!(edited, raw);
    let parsed = parse_text_ani(&text).unwrap();
    assert_eq!(parsed.frames[0].rotate, 0.00000001);
    assert_eq!(parsed.frames[0].rate_y, 0.12345678);
}

#[test]
fn compiled_ani_reuses_path_slots_without_breaking_shared_references() {
    let mut raw = vec![3, 0, 1, 0, 5, 0, 0, 0];
    raw.extend(b"a.img");
    raw.extend([0, 0]);
    for index in [0, 1, 2] {
        raw.extend([0, 0, 0, 0, index, 0]);
        raw.extend([0; 10]);
    }
    let mut text = decode_binary_ani(&raw).unwrap();
    for i in 0..75 {
        let new = text.replacen(
            &format!(
                "[IMAGE] `{}` 0",
                if i == 0 {
                    "a.img".into()
                } else {
                    format!("{}.img", i - 1)
                }
            ),
            &format!("[IMAGE] `{i}.img` 0"),
            1,
        );
        raw = encode_binary_ani(&raw, &new).unwrap();
        text = decode_binary_ani(&raw).unwrap();
        assert_eq!(text, new);
        assert_eq!(raw[2], 2);
    }
    let swapped = text
        .replace("`a.img` 1", "`74.img` 1")
        .replace("`74.img` 0", "`a.img` 0");
    assert_eq!(
        decode_binary_ani(&encode_binary_ani(&raw, &swapped).unwrap()).unwrap(),
        swapped
    );
}

#[test]
fn compiled_ani_full_path_table_reuses_only_released_slots() {
    // The last frame shares path zero. Replacing only its first use would
    // require a 65th slot unless a different frame also releases a path.
    let mut raw = vec![65, 0, 64, 0];
    for i in 0..64 {
        let path = format!("{i}.img");
        raw.extend((path.len() as u32).to_le_bytes());
        raw.extend(path.as_bytes());
    }
    raw.extend([0, 0]);
    for i in 0..65u8 {
        raw.extend([0, 0, i % 64, 0, i, 0]);
        raw.extend([0; 10]);
    }
    let text = decode_binary_ani(&raw).unwrap();
    let overflow = text.replacen("`0.img` 0", "`new.img` 0", 1);
    assert!(encode_binary_ani(&raw, &overflow).is_err());

    let edited = overflow.replace("`63.img` 63", "`1.img` 63");
    let saved = encode_binary_ani(&raw, &edited).unwrap();
    assert_eq!(&saved[2..4], &64u16.to_le_bytes());
    assert_eq!(decode_binary_ani(&saved).unwrap(), edited);
    let frames = parse_binary_ani(&saved).unwrap().frames;
    assert_eq!(frames[0].image_path, "new.img");
    assert_eq!(frames[63].image_path, "1.img");
    assert_eq!(frames[64].image_path, "0.img");
}

#[test]
fn compiled_ani_keeps_unclamped_delays_missing_images_and_opaque_extensions() {
    let mut raw = vec![3, 0, 1, 0, 5, 0, 0, 0];
    raw.extend(b"a.img");
    raw.extend([1, 0, 28, 0, 7, 0]);
    for index in [Some(1), Some(2), None] {
        raw.extend([0, 0]);
        if let Some(i) = index {
            raw.extend([0, 0, i, 0]);
        } else {
            raw.extend([255, 255]);
        }
        raw.extend([0; 8]);
        raw.extend([3, 0, 23, 0, 1, 2, 3, 4, 11, 0, 5, 0, 0, 1, 2, 12, 0]);
        raw.extend(10000i32.to_le_bytes());
    }
    raw.resize(raw.len().next_multiple_of(4), 0xab);
    let text = decode_binary_ani(&raw).unwrap();
    assert!(text.contains("[IMAGE] `` 0"));
    assert!(
        parse_binary_ani(&raw).unwrap().frames[2]
            .image_path
            .is_empty()
    );
    assert!(text.contains("[GRAPHIC EFFECT] `MONOCHROME` 0 1 2\n[DELAY] 10000"));
    assert_eq!(
        encode_binary_ani(&raw, &text.replace('\n', "\r\n")).unwrap(),
        raw
    );
    let edited = text
        .replacen("`a.img` 1", "`B.img` 4", 1)
        .replacen("[LOOP] 0", "[LOOP] 1", 1)
        .replacen("[RGBA] 255", "[RGBA] 75", 1);
    let saved = encode_binary_ani(&raw, &edited).unwrap();
    assert_eq!(decode_binary_ani(&saved).unwrap(), edited);
    assert!(saved.windows(4).any(|w| w == [28, 0, 7, 0]));
    assert_eq!(
        saved
            .windows(6)
            .filter(|w| *w == [23, 0, 1, 2, 3, 4])
            .count(),
        3
    );
    for bad in [
        text.replace("255", "256"),
        text.replace("[FRAME000]", "[FRAME001]"),
        text.replace("`` 0", "`` 5"),
        text.replace("1.000000", "NaN"),
    ] {
        assert!(encode_binary_ani(&raw, &bad).is_err());
    }
}

#[test]
fn wide_img_decodes_with_canvas_offsets_and_bounded_area() {
    let blob = build_synthetic_v2_img_with_size(2475, 321);
    let doc = ImgDocument::parse(&blob).unwrap();
    let tight = doc.decode_frame_tight(&blob, 0, 0).unwrap();
    assert_eq!((tight.width, tight.height), (2475, 321));
    assert_eq!(&tight.rgba[..4], &[255, 0, 0, 255]);

    let canvas = doc.decode_frame_canvas(&blob, 1, 0).unwrap();
    assert_eq!((canvas.width, canvas.height), (2479, 325));
    let pixel = (2 * canvas.width as usize + 2) * 4;
    assert_eq!(&canvas.rgba[pixel..pixel + 4], &[255, 0, 0, 255]);

    // Mutate the first frame's height without allocating a large payload.
    let mut oversized_blob = blob.clone();
    oversized_blob[44..48].copy_from_slice(&8192i32.to_le_bytes());
    let oversized = ImgDocument::parse(&oversized_blob).unwrap();
    let error = oversized
        .decode_frame_tight(&oversized_blob, 0, 0)
        .unwrap_err();
    assert!(
        error.contains("尺寸无效") && error.contains("2475×8192"),
        "{error}"
    );

    let mut doc = doc;
    doc.frames[0].max_width = i32::MAX;
    doc.frames[0].key_x = i32::MAX;
    let clipped = doc.decode_frame_canvas(&blob, 1, 0).unwrap();
    assert_eq!((clipped.width, clipped.height), (2475, 325));
    assert!(clipped.rgba.iter().all(|&byte| byte == 0));
}

#[test]
fn wide_palette_img_decodes_raw_v4_and_v6_frames() {
    let width = 2050i32;
    for (version, expected_version, palette_index, expected_pixel) in [
        (4i32, ImgVersion::V4, 0, [255, 0, 0, 255]),
        (6i32, ImgVersion::V6, 1, [0, 255, 0, 255]),
    ] {
        // V4/V6 raw 1-byte/px Palette8 uses comp = 8.
        let mut blob = b"Neople Img File\0".to_vec();
        for field in [36, 0, version, 1] {
            blob.extend_from_slice(&field.to_le_bytes());
        }
        if version == 6 {
            blob.extend_from_slice(&2i32.to_le_bytes());
        }
        blob.extend_from_slice(&1i32.to_le_bytes());
        blob.extend_from_slice(&[255, 0, 0, 255]);
        if version == 6 {
            blob.extend_from_slice(&1i32.to_le_bytes());
            blob.extend_from_slice(&[0, 255, 0, 255]);
        }
        for field in [0x0E, 8, width, 1, width, 0, 0, width, 1] {
            blob.extend_from_slice(&field.to_le_bytes());
        }
        blob.resize(blob.len() + width as usize, 0);

        let img = ImgDocument::parse(&blob).unwrap();
        assert_eq!(img.version, expected_version);
        let frame = img.decode_frame_tight(&blob, 0, palette_index).unwrap();
        assert_eq!((frame.width, frame.height), (width as u32, 1));
        assert_eq!(frame.rgba.len(), width as usize * 4);
        assert!(
            frame
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == expected_pixel)
        );

        // V4/V6 0x0E with comp = 5 is always 2-byte/px raw ARGB1555 even when palettes exist.
        let mut raw_1555 = b"Neople Img File\0".to_vec();
        for field in [36, 0, version, 1] {
            raw_1555.extend_from_slice(&field.to_le_bytes());
        }
        if version == 6 {
            raw_1555.extend_from_slice(&1i32.to_le_bytes());
        }
        raw_1555.extend_from_slice(&1i32.to_le_bytes());
        raw_1555.extend_from_slice(&[0, 0, 255, 255]);
        for field in [0x0E, 5, width, 1, width * 2, 0, 0, width, 1] {
            raw_1555.extend_from_slice(&field.to_le_bytes());
        }
        // ARGB1555 opaque red: a=1, r=31, g=0, b=0 -> 0xFC00.
        for _ in 0..width {
            raw_1555.extend_from_slice(&0xFC00u16.to_le_bytes());
        }
        let img_1555 = ImgDocument::parse(&raw_1555).unwrap();
        assert_eq!(img_1555.version, expected_version);
        let frame_1555 = img_1555.decode_frame_tight(&raw_1555, 0, 0).unwrap();
        assert_eq!((frame_1555.width, frame_1555.height), (width as u32, 1));
        assert!(
            frame_1555
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [255, 0, 0, 255])
        );
    }
}

#[test]
fn rgba_surface_tinted_blit_nearest_scale_and_checkerboard() {
    let mut dst_buf = vec![0u8; 4 * 4 * 4];
    let src_buf = [200u8, 100, 50, 255]; // 1x1 pixel
    blit_rgba_tinted(
        &mut RgbaSurfaceMut {
            rgba: &mut dst_buf,
            width: 4,
            height: 4,
        },
        RgbaSurface {
            rgba: &src_buf,
            width: 1,
            height: 1,
        },
        (2, 1),
        [255, 128, 255, 255],
    );
    let px_off = (4 + 2) * 4;
    assert_eq!(dst_buf[px_off], 200);
    assert!((dst_buf[px_off + 1] as i32 - 50).abs() <= 1);
    assert_eq!(dst_buf[px_off + 2], 50);
    assert_eq!(dst_buf[px_off + 3], 255);

    let (uw, uh, up) = scale_nearest(4, 4, &dst_buf, 2);
    assert_eq!((uw, uh), (8, 8));
    assert_eq!(up.len(), 8 * 8 * 4);

    let comp = composite_checkerboard(uw, uh, &up, true, 4);
    assert_eq!(comp.len(), 8 * 8 * 4);
    assert_eq!(comp[3], 255);
}

#[test]
#[ignore]
fn real_clients_npk_img_ani_decode_matrix() {
    let jps2 = super::fixtures::local_corpus_path("JPS2");
    if jps2.is_file() {
        let lib = ImagePackLibrary::discover_near(&jps2).expect("JPS2 ImagePacks2");
        let balam = lib
            .decode_img_frame("Creature/Balam/Balam.img", 25, true)
            .expect("decode JPS2 Balam.img #25");
        assert!(balam.image.width > 0 && balam.image.height > 0);

        let src = Source::open(&jps2, EncodingChoice::Auto).expect("open JPS2 PVF");
        let raw = src.read_file("creature/balam/animation/response.ani");
        let txt = match src.render(
            "creature/balam/animation/response.ani",
            DecompileMode::Structured,
            false,
        ) {
            Rendered::Script { text, .. } | Rendered::Text { text, .. } => text,
            _ => panic!("expected text/script response.ani"),
        };
        let ani = parse_ani(&raw, Some(&txt)).expect("parse JPS2 response.ani");
        let rendered = render_ani_frames(&ani, &lib, 32).expect("render JPS2 response.ani");
        assert!(rendered.frames.len() >= 2);
    }

    let us60_pvf = super::fixtures::local_corpus_path("US60-CN");
    let us60_packs = us60_pvf.parent().expect("PVF parent").join("ImagePacks2");
    if us60_packs.is_dir() {
        let npk_path = us60_packs.join("sprite_item.NPK");
        if npk_path.is_file() {
            let arc = NpkArchive::open(&npk_path).expect("open 60US sprite_item.NPK");
            let mut decoded_ok = 0usize;
            for entry in arc.entries.iter().take(20) {
                if let Some(blob) = arc.read_slice(&entry.path_lower)
                    && let Ok(doc) = ImgDocument::parse(blob)
                    && doc.decode_frame_tight(blob, 0, 0).is_ok()
                {
                    decoded_ok += 1;
                }
            }
            assert!(decoded_ok > 0);
        }
    }
}

#[test]
#[ignore = "requires ARAD_FORGE_NPK_ROOTS listing real ImagePacks2 directories"]
fn real_client_npk_headers_and_img_frames() {
    use std::{collections::BTreeMap, fs::File, io::Read};

    let configured = std::env::var_os("ARAD_FORGE_NPK_ROOTS").expect("NPK directories");
    let roots: Vec<_> = std::env::split_paths(&configured).collect();
    assert!(!roots.is_empty());
    let mut failed = Vec::new();
    for root in roots {
        let mut paths: Vec<_> = std::fs::read_dir(&root)
            .unwrap_or_else(|err| panic!("{}: {err}", root.display()))
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("npk"))
            })
            .collect();
        paths.sort_unstable();
        assert!(!paths.is_empty(), "empty ImagePacks2 at {}", root.display());
        let mut indexed = 0;
        let mut declared_rows = 0usize;
        let mut indexed_rows = 0usize;
        let mut empty_rows = 0;
        let mut samples = 0;
        let mut frames = 0;
        let mut headers = BTreeMap::new();
        let mut errors = BTreeMap::new();
        let mut examples = BTreeMap::new();
        for path in &paths {
            let mut record_error = |kind: &'static str, detail: &str| {
                let count = errors.entry(kind).or_insert(0);
                *count += 1;
                if *count <= 32 {
                    examples
                        .entry(kind)
                        .or_insert_with(Vec::new)
                        .push(format!("{}: {detail}", path.display()));
                }
            };
            let mut header = [0u8; 20];
            if let Err(error) = File::open(path).and_then(|mut file| file.read_exact(&mut header)) {
                record_error("npk-header", &error.to_string());
                continue;
            }
            let count = u32::from_le_bytes(header[16..20].try_into().unwrap()) as usize;
            declared_rows += count;
            let index = match NpkArchive::read_index_only(path) {
                Ok(index) => index,
                Err(error) => {
                    record_error("npk-index-only", &error);
                    continue;
                }
            };
            let pack = match NpkArchive::open(path) {
                Ok(pack) => pack,
                Err(error) => {
                    record_error("npk-mapped", &error);
                    continue;
                }
            };
            if index.len() != pack.entries.len()
                || index.iter().zip(&pack.entries).any(|(a, b)| {
                    a.path_lower != b.path_lower || a.offset != b.offset || a.size != b.size
                })
            {
                record_error("index", "index-only and mapped entries differ");
                continue;
            }
            indexed_rows += index.len();
            empty_rows += index.iter().filter(|entry| entry.size == 0).count();
            if index.len() > count || (count > 0 && index.is_empty()) {
                record_error(
                    "index-count",
                    &format!("{} indexed rows out of {count}", index.len()),
                );
                continue;
            }
            indexed += 1;
            let images: Vec<_> = index
                .iter()
                .filter(|entry| entry.size != 0 && entry.path_lower.ends_with(".img"))
                .collect();
            if images.is_empty() {
                continue;
            }
            let candidates = [0, images.len() / 2, images.len() - 1];
            for (position, entry) in images.into_iter().enumerate() {
                if !candidates.contains(&position) && entry.path_lower.is_ascii() {
                    continue;
                }
                samples += 1;
                let Some(data) = pack.read_slice(&entry.path_lower) else {
                    record_error("lookup", &entry.path_lower);
                    continue;
                };
                let version = data
                    .get(24..28)
                    .map(|bytes| i32::from_le_bytes(bytes.try_into().unwrap()));
                *headers.entry(version).or_insert(0) += 1;
                let img = match ImgDocument::parse(data) {
                    Ok(img) => img,
                    Err(error) => {
                        let kind = match version {
                            Some(1 | 2 | 4..=7) => "img-parse",
                            _ => "unknown-img-header",
                        };
                        record_error(
                            kind,
                            &format!("{} version={version:?}: {error}", entry.path_lower),
                        );
                        continue;
                    }
                };
                for frame in [0, img.frame_count().saturating_sub(1)]
                    .into_iter()
                    .take(img.frame_count().min(2))
                {
                    match img.decode_frame_tight(data, frame, 0) {
                        Ok(image) => {
                            assert_eq!(
                                image.rgba.len(),
                                image.width as usize * image.height as usize * 4
                            );
                            frames += 1;
                        }
                        Err(error) => record_error(
                            "img-frame",
                            &format!("{} version={version:?} #{frame}: {error}", entry.path_lower),
                        ),
                    }
                }
            }
        }
        println!(
            "MEDIA {} npk={indexed}/{} indexed_rows={indexed_rows}/{declared_rows} empty_rows={empty_rows} img_samples={samples} decoded_frames={frames} headers={headers:?} errors={errors:?}",
            root.display(),
            paths.len()
        );
        for (kind, details) in examples {
            for detail in &details {
                println!("  {kind}: {detail}");
            }
            if errors[kind] > details.len() {
                println!(
                    "  {kind}: {} additional failures",
                    errors[kind] - details.len()
                );
            }
        }
        if frames == 0 || !errors.is_empty() {
            failed.push(format!("{} {errors:?}", root.display()));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

fn long_animation_fixture() -> (tempfile::TempDir, std::path::PathBuf, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sprite_item.npk");
    let img = build_synthetic_v2_img_with_size(128, 96);
    let mut text = String::from("[LOOP] 0\n");
    for i in 0..150 {
        let offset = if i == 149 { 10 } else { 0 };
        text.push_str(&format!("[FRAME{i:03}]\n[IMAGE] `sprite/item/sample.img` 0\n[IMAGE POS] {offset} 0\n[DELAY] 200\n"));
    }
    std::fs::write(
        &file,
        build_synthetic_npk(&[
            ("sprite/item/sample.img", &img),
            ("sprite/item/long.ani", text.as_bytes()),
        ]),
    )
    .unwrap();
    (dir, file, text)
}

#[test]
fn full_viewer_plan_includes_last_placement_while_hover_labels_its_prefix() {
    use arad_forge::service::{MediaPreview, MediaPreviewService};
    let (_dir, file, text) = long_animation_fixture();
    let mut service = MediaPreviewService::default();
    service.auto_mount(Some(&file), None).unwrap();
    let ani = parse_text_ani(&text).unwrap();
    let plan = service.render_ani_for_viewer(&ani).unwrap();
    assert_eq!((plan.frames.len(), plan.total_declared_frames), (150, 150));
    assert_eq!((plan.width, plan.height), (138, 96));
    assert!(!plan.is_loop);
    let last = plan.frames[149].rgba.acquire();
    assert_eq!(&last[40..44], &[255, 0, 0, 255]);
    let preview = service.preview_ani("long.ani", None, Some(text.as_bytes()), Some(&text));
    let MediaPreview::Ready {
        frames,
        subtitle,
        is_loop,
        ..
    } = preview.as_ref()
    else {
        panic!("missing preview")
    };
    assert_eq!(frames.len(), 48);
    assert!(!is_loop);
    assert!(subtitle.contains("仅预览前 48 帧 / 共 150 帧"));
}

#[cfg(feature = "gui")]
#[test]
fn offscreen_long_ani_paused_in_last_frame_resumes_before_replay() {
    use super::ui_cash_shop::click;
    use arad_forge::ui::AradForgeApp;
    use cpui::{Context, Offscreen};
    use std::time::{Duration, Instant};

    let (_dir, file, _) = long_animation_fixture();
    let mut app = AradForgeApp::with_prefs(Default::default());
    app.load_source_sync(Source::open(&file, EncodingChoice::Auto).unwrap());
    app.set_layout_preset(false, false);
    app.select_file("sprite/item/long.ani");
    app.active_tab = usize::from(matches!(
        app.session.rendered,
        Some(Rendered::Text { .. } | Rendered::Script { .. })
    ));
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 680.0, 1.0).unwrap();
    let start = Instant::now();
    let show = |ctx: &Context, label: &str| {
        assert!(
            ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, node)| { node.label() == Some(label) || node.value() == Some(label) }),
            "missing {label}"
        );
    };
    ctx.input.time = Some(start);
    ctx.frame(&mut target, &mut app);
    ctx.input.time = Some(start + Duration::from_millis(29_900));
    ctx.frame(&mut target, &mut app);
    show(&ctx, "帧 #149 / 共 150 帧");
    click(&mut ctx, &mut target, &mut app, "暂停");
    let resume = start + Duration::from_secs(40);
    ctx.input.time = Some(resume);
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "播放");
    ctx.frame(&mut target, &mut app);
    show(&ctx, "帧 #149 / 共 150 帧");
    show(&ctx, "暂停");
    ctx.input.time = Some(resume + Duration::from_millis(100));
    ctx.frame(&mut target, &mut app);
    show(&ctx, "播放");
    click(&mut ctx, &mut target, &mut app, "播放");
    ctx.frame(&mut target, &mut app);
    show(&ctx, "帧 #0 / 共 150 帧");
}

#[cfg(feature = "gui")]
#[test]
fn offscreen_long_ani_jump_and_batch_export_survive_document_change() {
    use super::ui_cash_shop::click;
    use arad_forge::service::UserPrefs;
    use arad_forge::ui::AradForgeApp;
    use cpui::{Context, Offscreen};
    let (dir, file, _) = long_animation_fixture();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.load_source_sync(Source::open(&file, EncodingChoice::Auto).unwrap());
    app.set_layout_preset(false, false);
    app.select_file("sprite/item/long.ani");
    app.active_tab = usize::from(matches!(
        app.session.rendered,
        Some(Rendered::Text { .. } | Rendered::Script { .. })
    ));
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 680.0, 1.0).unwrap();
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    let bounds = |ctx: &Context, label: &str| {
        ctx.accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label) || node.value() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("missing {label}"))
    };
    for label in ["循环播放", "播放倍率", "帧时间轴", "批量导出 PNG"] {
        let rect = bounds(&ctx, label);
        assert!(
            rect.x0 >= 0.0 && rect.x1 <= 960.0 && rect.y1 <= 680.0,
            "{label}: {rect:?}"
        );
    }
    click(&mut ctx, &mut target, &mut app, "跳转帧号");
    ctx.input.text.push_str("149");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "跳帧");
    ctx.frame(&mut target, &mut app);
    bounds(&ctx, "帧 #149 / 共 150 帧");
    bounds(&ctx, "播放");
    click(&mut ctx, &mut target, &mut app, "加入当前帧");
    let rect = bounds(&ctx, "批量导出 PNG");
    ctx.input.pointer = Some(((rect.x0 + 8.0) as f32, (rect.y0 + 8.0) as f32));
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    let (key, dialog) = ctx.frame(&mut target, &mut app).file_dialog.unwrap();
    assert_eq!(dialog.kind, cpui::FileDialogKind::OpenFolder);
    let plan = app.session.selected_ani_rendered.as_ref().unwrap();
    let expected =
        encode_rgba_png(plan.width, plan.height, &plan.frames[149].rgba.acquire()).unwrap();
    app.select_file("sprite/item/sample.img");
    ctx.input.file_dialog = Some((key, vec![dir.path().to_owned()]));
    let out = dir.path().join("long_f0149.png");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !out.exists() && std::time::Instant::now() < deadline {
        ctx.frame(&mut target, &mut app);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(std::fs::read(out).unwrap(), expected);
    assert!(!dir.path().join("long_f0000.png").exists());
}
