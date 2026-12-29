// SPDX-License-Identifier: GPL-3.0-only
//! Regressions for deferred review findings: edit preparation, encoding and scan boundaries.
use arad_forge::core::archive::classic::ClassicPack;
use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
use arad_forge::core::archive::search::search_classic;
use arad_forge::core::archive::{DecompileMode, Rendered, SearchKind, Source};
use arad_forge::core::catalog::ArchiveTagIndex;
use arad_forge::core::text::detect::decode_smart_slice;
use arad_forge::core::text::mixed::{
    TextCodec, decode_text_fast, decode_text_file, encode_text_file,
};
use arad_forge::core::text::{EncodingChoice, TextEncoding};
use arad_forge::service::session::FileOpKind;
use arad_forge::service::{BatchFileEdit, WorkspaceSession};

#[test]
fn preview_commit_share_diagnostics_bytes_and_atomicity() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(super::fixtures::build_test_pack()));
    let original = with_source(&session, |s| s.read_file("skill/swordman/ghostslash.skl")).unwrap();
    let st = with_source(&session, |s| match s {
        Source::Classic(p) => p.strtable.len(),
        _ => 0,
    })
    .unwrap();
    let valid = BatchFileEdit {
        op: FileOpKind::Edit,
        path: "skill/swordman/ghostslash.skl".into(),
        content: Some("#PVF_File\n[name]\n\t`new unique name`\n[consume MP]\n\t99\n".into()),
        edits: vec![],
    };
    let invalid = BatchFileEdit {
        op: FileOpKind::Create { clone_from: None },
        path: "skill/bad.skl".into(),
        content: Some("#PVF_File\n[consume MP] 99\n".into()),
        edits: vec![],
    };
    let batch = [valid.clone(), invalid];
    let preview = session.dry_run_ai_batch_edits(&batch, false).unwrap();
    assert!(preview[0].passed);
    assert!(!preview[1].passed);
    let error = session
        .apply_ai_batch_edits(&batch, false, "atomic regression")
        .err()
        .unwrap();
    assert!(error.contains(&preview[1].diagnostics[0].1));
    assert_eq!(session.history.cursor, 0);
    assert_eq!(
        with_source(&session, |s| s.read_file(&valid.path)).unwrap(),
        original
    );
    assert_eq!(
        with_source(&session, |s| match s {
            Source::Classic(p) => p.strtable.len(),
            _ => 0,
        })
        .unwrap(),
        st
    );
    let preview = session
        .dry_run_ai_batch_edits(std::slice::from_ref(&valid), false)
        .unwrap();
    let (committed, _) = session
        .apply_ai_batch_edits(&[valid], false, "valid regression")
        .unwrap();
    assert_eq!(preview[0].byte_len, committed[0].byte_len);
    assert_eq!(preview[0].summary, committed[0].summary);
    assert_eq!(preview[0].line0, committed[0].line0);
}

#[test]
fn korean_symbol_rows_with_hangul_and_big5_counterexamples() {
    let codec = TextCodec::mixed(TextEncoding::KR, TextEncoding::KR);
    let mut checked = [0usize; 5];
    for lead in 0xA5u8..=0xA9 {
        for trail in 0xA1u8..=0xFE {
            let bytes = [lead, trail];
            let (symbol, bad) = TextEncoding::KR
                .rs_encoding()
                .decode_without_bom_handling(&bytes);
            if bad || TextEncoding::KR.encode(&symbol) != bytes {
                continue;
            }
            let text = format!("공격력 증가 스킬 {symbol} 아이템 장비 설명");
            let raw = TextEncoding::KR.encode(&text);
            assert_eq!(
                decode_smart_slice(&raw, TextEncoding::KR, true),
                text,
                "row {lead:02x} {trail:02x}"
            );
            let decoded = decode_text_file("skill/test.skl", &raw, codec);
            assert_eq!(decoded.text, text, "mixed row {lead:02x} {trail:02x}");
            assert!(decoded.roundtrip_ok);
            checked[(lead - 0xA5) as usize] += 1;
        }
    }
    assert!(checked.iter().all(|n| *n > 0));
    println!("Korean symbol-row valid pairs checked: {checked:?}");
    for text in [
        "後跳",
        "受身蹲伏",
        "鋼筋鐵骨",
        "攻擊速度",
        "地下城與勇士",
        "瑪麗蓮玫瑰",
    ] {
        let raw = TextEncoding::TW.encode(text);
        assert_eq!(decode_smart_slice(&raw, TextEncoding::KR, true), text);
    }
}

#[test]
fn mislabeled_str_profile_agrees_between_editor_and_links() {
    for enc in [
        TextEncoding::TW,
        TextEncoding::CN,
        TextEncoding::KR,
        TextEncoding::JP,
    ] {
        let phrase = match enc {
            TextEncoding::TW => "攻擊速度 釋放速度 裝備強化 傷害增加",
            TextEncoding::CN => "攻击速度 释放速度 装备强化 伤害增加",
            TextEncoding::KR => "공격력 증가 스킬 아이템 장비 설명",
            _ => "ダンジョンに入場するためのアイテム",
        };
        let body = (0..40)
            .map(|i| format!("key{i}>{phrase}\r\n"))
            .collect::<String>();
        let raw = enc.encode(&body);
        let mut pack = ClassicPack::from_memory_files(
            b"review-str".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::KR,
            &[
                ("n_string.lst", b"0\t`string/test.kor.str`\n"),
                ("string/test.kor.str", &raw),
            ],
        );
        pack.encoding_auto = true;
        pack.load_tables();
        let decoded = decode_text_file("string/test.kor.str", &raw, pack.text_codec());
        assert_eq!(decoded.text, body, "editor {enc:?}");
        assert_eq!(pack.strview.get_str_text(0, "key0"), phrase, "link {enc:?}");
        assert_eq!(
            encode_text_file(
                "string/test.kor.str",
                &decoded.text,
                pack.text_codec(),
                &raw
            )
            .unwrap(),
            raw
        );
    }
}

#[test]
fn localized_str_keeps_gbk_values_korean_comments_and_original_question_marks() {
    let path = "string/test.chn.str";
    let header = "  // ★ 한국어 문자열 설명\r";
    let values = "short>骸骨堆\rname>跨栏 1\rplace>悬空城\r";
    let rest = (0..12)
        .map(|i| format!("key{i}>攻击速度 装备强化 伤害增加\r"))
        .collect::<String>();
    let body = format!("// ★ ???? ???\r{values}literal>id??????\r{rest}");
    let raw = [
        TextEncoding::KR.encode(header),
        TextEncoding::CN.encode(&body),
    ]
    .concat();
    let mut pack = ClassicPack::from_memory_files(
        b"localized-str".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::KR,
        &[
            ("n_string.lst", b"0\t`string/test.chn.str`\n"),
            (path, &raw),
        ],
    );
    pack.encoding_auto = true;
    pack.load_tables();
    pack.comment_encoding = TextEncoding::KR;
    assert_eq!(pack.strview.get_str_text(0, "short"), "骸骨堆");
    assert_eq!(pack.strview.get_str_text(0, "place"), "悬空城");
    assert_eq!(pack.strview.get_str_text(0, "literal"), "id??????");

    let source = Source::Classic(pack);
    let codec = source.text_codec();
    let Rendered::Text {
        text,
        lossless,
        note,
    } = source.render(path, DecompileMode::Structured, false)
    else {
        panic!("expected a text preview");
    };
    assert_eq!(text, format!("{header}{body}"));
    assert!(lossless);
    assert!(note.unwrap().contains("原文含连续半角问号"));
    assert_eq!(decode_text_fast(path, &raw, codec), text);
    assert_eq!(encode_text_file(path, &text, codec, &raw).unwrap(), raw);

    let edited = text.replace("★ ???? ???", "☆ ???? ???");
    let expected = [
        TextEncoding::KR.encode(header),
        TextEncoding::CN.encode(&body.replace('★', "☆")),
    ]
    .concat();
    let encoded = encode_text_file(path, &edited, codec, &raw).unwrap();
    assert_eq!(encoded, expected);
    assert_eq!(decode_text_fast(path, &encoded, codec), edited);
}

#[test]
fn localized_str_still_detects_a_second_encoding_late_in_the_table() {
    let chinese = (0..520)
        .map(|i| format!("cn{i}>攻击速度 装备强化 伤害增加\r\n"))
        .collect::<String>();
    let korean = (0..120)
        .map(|i| format!("kr{i}>공격력 증가 스킬 아이템 장비 설명\r\n"))
        .collect::<String>();
    let raw = [
        TextEncoding::CN.encode(&chinese),
        TextEncoding::KR.encode(&korean),
    ]
    .concat();
    let codec = TextCodec::mixed(TextEncoding::KR, TextEncoding::KR);
    assert_eq!(
        decode_text_fast("mixed.chn.str", &raw, codec),
        format!("{chinese}{korean}")
    );
}

#[test]
fn damaged_shift_jis_literal_keeps_readable_kana_and_original_bytes() {
    let codec = TextCodec::mixed(TextEncoding::KR, TextEncoding::KR);
    let mut raw = b"[name] `".to_vec();
    raw.extend(TextEncoding::JP.encode("ブルマァ"));
    raw.extend([0x83, 0x7f]);
    raw.extend(TextEncoding::JP.encode("ポィジゾ〇デヲピ"));
    raw.extend([0x83, b'?']);
    raw.extend(TextEncoding::JP.encode("〇"));
    raw.extend_from_slice(b"`\r\n");
    let path = "equipment/test.equ";
    let decoded = decode_text_file(path, &raw, codec);
    assert!(
        decoded
            .text
            .contains("ブルマァ\u{f783}\u{7f}ポィジゾ〇デヲピ\u{f783}?〇")
    );
    assert_eq!(decoded.escaped_bytes, 2);
    assert!(decoded.roundtrip_ok);
    assert_eq!(
        encode_text_file(path, &decoded.text, codec, &raw).unwrap(),
        raw
    );
}

#[test]
fn mixed_text_preserves_equal_lines_with_distinct_raw_bytes_when_edited() {
    let path = "equipment/test.equ";
    let codec = TextCodec::mixed(TextEncoding::KR, TextEncoding::KR);
    let line = "공격력 증가 스킬 아이템 장비 설명";
    let legacy = TextEncoding::KR.encode(line);
    let raw = [
        b"first\n".as_slice(),
        &legacy,
        b"\n",
        line.as_bytes(),
        b"\nlast\n",
    ]
    .concat();
    let decoded = decode_text_file(path, &raw, codec);
    assert_eq!(decoded.text, format!("first\n{line}\n{line}\nlast\n"));
    assert!(decoded.roundtrip_ok);
    assert!(decoded.has_ambiguous_bytes);
    assert_eq!(
        encode_text_file(path, &decoded.text, codec, &raw).unwrap(),
        raw
    );

    let inserted = format!("before\nfirst\n{line}\nbetween\n{line}\nlast\nafter\n");
    let expected = [
        b"before\nfirst\n".as_slice(),
        &legacy,
        b"\nbetween\n",
        line.as_bytes(),
        b"\nlast\nafter\n",
    ]
    .concat();
    assert_eq!(
        encode_text_file(path, &inserted, codec, &raw).unwrap(),
        expected
    );

    let new_line = line.replace("증가", "강화");
    for (edited, expected) in [
        (
            format!("first\n{new_line}\n{line}\nlast\n"),
            [
                b"first\n".as_slice(),
                &TextEncoding::KR.encode(&new_line),
                b"\n",
                line.as_bytes(),
                b"\nlast\n",
            ]
            .concat(),
        ),
        (
            format!("first\n{line}\n{new_line}\nlast\n"),
            [
                b"first\n".as_slice(),
                &legacy,
                b"\n",
                new_line.as_bytes(),
                b"\nlast\n",
            ]
            .concat(),
        ),
    ] {
        let encoded = encode_text_file(path, &edited, codec, &raw).unwrap();
        assert_eq!(encoded, expected);
        assert_eq!(decode_text_file(path, &encoded, codec).text, edited);
    }

    // In a text-only replacement, the surviving line has no identifying context.
    assert!(
        encode_text_file(path, &format!("first\n{line}\nlast\n"), codec, &raw)
            .unwrap_err()
            .contains("第 2 行")
    );

    // Moving and rewriting an unanchored line cannot choose an encoding merely
    // because both source byte sequences render the same segment.
    let moved = format!("first\nprefix\nmoved: {line}\nsuffix\nlast\n");
    assert!(
        encode_text_file(path, &moved, codec, &raw)
            .unwrap_err()
            .contains("第 3 行")
    );

    // Distinct preserved line endings identify the survivor when one line is removed.
    let mixed_endings = [legacy.as_slice(), b"\r\n", line.as_bytes(), b"\n"].concat();
    let retained = format!("{line}\n");
    assert_eq!(
        encode_text_file(path, &retained, codec, &mixed_endings).unwrap(),
        retained.as_bytes(),
    );
}
#[test]
fn mixed_text_keeps_literal_pua_distinct_from_escaped_bytes() {
    let path = "etc/example.txt";
    let codec = TextCodec::mixed(TextEncoding::JP, TextEncoding::KR);
    let utf8 = "다음 던전의 입장 조건을 확인하십시오 \u{f7ff}";
    let escaped = b"broken \xff and \x81\n";
    let raw = [utf8.as_bytes(), b"\r", escaped].concat();
    let decoded = decode_text_file(path, &raw, codec);
    assert_eq!(
        decoded.text,
        format!("{utf8}\rbroken \u{f7ff} and \u{f781}\n")
    );
    assert!(decoded.has_ambiguous_bytes);
    assert!(decoded.roundtrip_ok);

    let changed_utf8 = utf8.replace("다음", "이번");
    let edited = format!("{changed_utf8}\rbroken  and \u{f781}\n");
    let expected = [changed_utf8.as_bytes(), b"\rbroken  and \x81\n"].concat();
    assert_eq!(
        encode_text_file(path, &edited, codec, &raw).unwrap(),
        expected
    );
}
#[test]
fn str_gbk_marker_takes_priority_over_valid_utf8() {
    let path = "string/test.usa.str";
    let raw = TextEncoding::CN.encode("name>@GBK936@漏\rnext>ascii");
    assert!(std::str::from_utf8(&raw).unwrap().contains('©'));
    let mut pack = ClassicPack::from_memory_files(
        b"marked-table".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::KR,
        &[
            ("n_string.lst", b"0\t`string/test.usa.str`\n"),
            (path, &raw),
        ],
    );
    pack.encoding_auto = true;
    pack.load_tables();
    let codec = pack.text_codec();
    let decoded = decode_text_file(path, &raw, codec);
    assert_eq!(decoded.text, "name>@GBK936@漏\rnext>ascii");
    assert_eq!(decode_text_fast(path, &raw, codec), decoded.text);
    assert_eq!(pack.strview.get_str_text(0, "name"), "漏");
    assert_eq!(pack.strview.get_str_text(0, "next"), "ascii");
    assert!(decoded.roundtrip_ok);
    assert_eq!(
        encode_text_file(path, &decoded.text, codec, &raw).unwrap(),
        raw
    );
    let edited = decoded.text.replace('漏', "中文");
    assert_eq!(
        encode_text_file(path, &edited, codec, &raw).unwrap(),
        TextEncoding::CN.encode(&edited)
    );
    assert!(encode_text_file(path, &decoded.text.replace('漏', "한글"), codec, &raw).is_err());

    let utf8 = "//>@GBK936@©\rname>中文\rnext>日本語";
    assert_eq!(decode_text_file(path, utf8.as_bytes(), codec).text, utf8);
}

#[test]
fn preview_reports_utf8_replacement_character_already_in_source() {
    let path = "quest/test.qst";
    let raw = "[npc index] 27 //�˺���Ʈ\r\n".as_bytes();
    let pack = ClassicPack::from_memory_files(
        b"source-replacement".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::KR,
        &[(path, raw)],
    );
    let source = Source::Classic(pack);
    let Rendered::Text {
        text,
        lossless,
        note,
    } = source.render(path, DecompileMode::Structured, false)
    else {
        panic!("expected a text preview");
    };
    assert_eq!(text.as_bytes(), raw);
    assert!(lossless);
    assert!(note.unwrap().contains("原文已含 UTF-8 替换字符"));
}

#[test]
fn search_and_collector_share_two_mib_boundary_and_skip_binary_prefix() {
    let mut pack = super::fixtures::build_test_pack();
    let mut body = b"[review boundary]\n[name]\n\t`reviewneedle`\n".to_vec();
    body.resize(2 * 1024 * 1024, b' ');
    pack.upsert_file_by_path("etc/boundary.etc", &body);
    body.push(b' ');
    pack.upsert_file_by_path("etc/oversized.etc", &body);
    pack.upsert_file_by_path(
        "animation/binary.ani",
        b"\0\x01\x02\x03[false binary tag]\n",
    );
    let source = Source::Classic(pack);
    let tags = ArchiveTagIndex::build(&source);
    assert!(tags.present_tags.iter().any(|t| t == "review boundary"));
    assert!(!tags.present_tags.iter().any(|t| t == "false binary tag"));
    let Source::Classic(mut pack) = source else {
        unreachable!()
    };
    let hits = search_classic(&pack, SearchKind::String, "reviewneedle", false, false, 100);
    assert!(hits.hits.iter().any(|h| h.path == "etc/boundary.etc"));
    assert!(!hits.hits.iter().any(|h| h.path == "etc/oversized.etc"));
    let bin = pack.get_file_index("animation/binary.ani").unwrap();
    let plain = pack.get_file_index("etc/boundary.etc").unwrap();
    assert!(!pack.has_plain_text_prefix(bin));
    assert!(pack.has_plain_text_prefix(plain));
    let tmp = std::env::temp_dir().join("arad-review-prefix.pvf");
    pack.save(&tmp, &std::sync::atomic::AtomicU32::new(0))
        .unwrap();
    let lazy = ClassicPack::open(&tmp, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert!(!lazy.has_plain_text_prefix(lazy.get_file_index("animation/binary.ani").unwrap()));
    assert!(lazy.has_plain_text_prefix(lazy.get_file_index("etc/boundary.etc").unwrap()));
    drop(lazy);
    std::fs::remove_file(tmp).unwrap();
}

fn with_source<R>(session: &WorkspaceSession, f: impl FnOnce(&Source) -> R) -> Option<R> {
    session.source.as_ref().map(|arc| f(&arc.read().unwrap()))
}

#[test]
fn etc_preview_distinguishes_literal_question_runs_from_decode_errors() {
    let path = "etc/catalog.etc";
    let ordinary_path = "etc/ordinary.etc";
    let text = "[avatar]\n120000\t39032\t//\t한글\t金色????\n";
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"catalog".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[(path, text.as_bytes()), (ordinary_path, b"// ready?\n")],
    ));

    let Rendered::Text {
        text: preview,
        lossless,
        note,
    } = source.render(path, DecompileMode::Structured, false)
    else {
        panic!("expected a text preview");
    };
    assert_eq!(preview, text);
    assert!(lossless);
    assert!(note.unwrap().contains("原文含连续半角问号"));
    assert!(matches!(
        source.render(ordinary_path, DecompileMode::Structured, false),
        Rendered::Text { note: None, .. }
    ));
}
