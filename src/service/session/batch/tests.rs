// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::{
    archive::{
        SearchKind, SearchRequest,
        classic::{ClassicPack, compiler::compile, tables::StringTable},
        crypto::CLASSIC_XOR_KEY,
    },
    text::TextEncoding,
};
use crate::service::HistoryActor;

fn source(files: &[(&str, &[u8])]) -> Source {
    Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        files,
    ))
}

fn query(kind: SearchKind, keyword: &str) -> SearchRequest {
    SearchRequest {
        kind,
        keyword: keyword.into(),
        start_match: false,
        use_like: false,
        max: 200,
    }
}

#[test]
fn cancelled_classic_path_search_does_not_return_matches() {
    let src = source(&[("equipment/item.equ", b"[name] `item`")]);
    let request = [query(SearchKind::Path, "equipment/")];
    let cancelled = std::sync::atomic::AtomicBool::new(true);
    let result = src.search_layers_with_cancel(&request, &[], &cancelled);
    assert!(result.hits.is_empty());
    assert_eq!(src.search_layers(&request, &[]).hits.len(), 1);
}

#[test]
fn explorer_title_fallback_matches_the_tree_and_respects_primary_names() {
    let mut table = StringTable::new(TextEncoding::UTF8);
    let secondary = compile(&mut table, "#PVF_File\n[name2]\n`Secondary`\n").unwrap();
    let both = compile(
        &mut table,
        "#PVF_File\n[name2]\n`Secondary`\n[name]\n`Primary`\n",
    )
    .unwrap();
    let src = source(&[
        ("a.mob", b"[name2]\n`Secondary`\n"),
        ("b.mob", &secondary),
        ("c.skl", &both),
        ("d.map", &secondary),
        ("stringtable.bin", &table.create_string_table()),
    ]);
    let found = src.search_layers(&[query(SearchKind::Name, "Secondary")], &[]);
    assert_eq!(
        found
            .hits
            .iter()
            .map(|h| h.path.as_str())
            .collect::<Vec<_>>(),
        ["a.mob", "b.mob"]
    );
    assert_eq!(src.script_name("c.skl").as_deref(), Some("Primary"));
    assert!(
        src.search_layers(&[query(SearchKind::Name, ".mob")], &["Secondary".into()])
            .hits
            .is_empty()
    );
}

#[test]
fn explorer_names_match_titles_and_leaf_names_once_without_widening_api_queries() {
    use crate::core::archive::jp2006::synthetic_script_pack_bytes;
    use crate::core::text::EncodingChoice;

    let files: &[(&str, &[u8])] = &[
        ("skill/gorecross.skl", "[name]\n`十字斩`\n".as_bytes()),
        (
            "skill/cancelgorecross.skl",
            "[name]\n`强制 十字斩`\n".as_bytes(),
        ),
        ("gorecross.skl/other.skl", b"[name]\n`other`\n"),
        ("other/both.skl", b"[name]\n`both.skl`\n"),
        ("gorecross.bin", b"\x00\xff"),
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.pvf");
    std::fs::write(&path, synthetic_script_pack_bytes(files, 0)).unwrap();
    let legacy = Source::open(&path, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    for src in [source(files), legacy] {
        let by_name = query(SearchKind::Name, "GoreCross.skl");
        assert!(src.search(&by_name).hits.is_empty());
        let hits = src.search_layers(std::slice::from_ref(&by_name), &[]).hits;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].name.as_deref(), Some("强制 十字斩"));
        assert_eq!(hits[1].name.as_deref(), Some("十字斩"));
        let search = |kind, text| src.search_layers(&[query(kind, text)], &[]).hits;
        assert_eq!(search(SearchKind::Name, "十字斩").len(), 2);
        assert_eq!(search(SearchKind::Name, "both.skl").len(), 1);
        assert_eq!(search(SearchKind::Name, "GoreCross").len(), 3);
        assert_eq!(search(SearchKind::Path, "GoreCross.skl").len(), 3);
        let filtered = src.search_layers(
            &[query(SearchKind::Path, "skill/"), by_name],
            &["强制".into()],
        );
        assert_eq!(filtered.hits.len(), 1);
        assert_eq!(filtered.hits[0].path, "skill/gorecross.skl");
    }
}

#[test]
fn explorer_intersects_complete_sets_and_matches_only_real_tags() {
    let paths: Vec<_> = (0..2100).map(|i| format!("equipment/{i:04}.equ")).collect();
    let mut files: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), "[name]\n`传承`\n".as_bytes()))
        .collect();
    files.extend([
        (
            "equipment/a.equ",
            "[name]\n`传承 战争`\n// [HP MAX]\n`[HP MAX]`".as_bytes(),
        ),
        (
            "equipment/b.equ",
            "[name]\n`传承 战争 不使用`\n[HP MAX]\n10".as_bytes(),
        ),
        (
            "equipment/z.equ",
            "[name]\n`传承 战争`\n[hp max]\t5".as_bytes(),
        ),
    ]);
    let src = source(&files);
    let layers = [
        query(SearchKind::Name, "传承"),
        query(SearchKind::String, "战争"),
        query(SearchKind::Script, "[HP MAX]"),
    ];
    assert_eq!(src.search(&layers[0]).hits.len(), 200);
    assert_eq!(src.search_layers(&layers[..1], &[]).hits.len(), 2103);
    let result = src.search_layers(&layers, &["不使用".into()]);
    assert!(!result.truncated);
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].path, "equipment/z.equ");
    let path = query(SearchKind::Path, "Z.EQU");
    for filters in [
        [path.clone(), layers[2].clone()],
        [layers[2].clone(), path.clone()],
        [query(SearchKind::Path, "equipment/"), path],
    ] {
        let result = src.search_layers(&filters, &[]);
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0].path, "equipment/z.equ");
    }
}

#[test]
fn compiled_tag_search_and_batch_round_trip() {
    let mut table = StringTable::new(TextEncoding::UTF8);
    let tagged = compile(&mut table, "#PVF_File\n[name]\n`sample`\n[HP MAX]\n30\n").unwrap();
    let literal = compile(&mut table, "#PVF_File\n[name]\n`[HP MAX]`\n").unwrap();
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[
        ("equipment/a.equ", &tagged),
        ("equipment/b.equ", &literal),
        ("stringtable.bin", &table.create_string_table()),
    ]));
    let src = session.source_clone().unwrap();
    let hits = src
        .read()
        .unwrap()
        .search(&query(SearchKind::Script, "[hp max]"))
        .hits;
    assert_eq!(hits.len(), 1);
    let plan = Rule {
        find: "[HP MAX]".into(),
        value: "45".into(),
        ..Default::default()
    }
    .prepare(
        &src,
        session.history.revision(),
        std::iter::once(hits[0].path.as_str()),
        &Cancellation::default(),
    )
    .unwrap();
    session
        .commit_batch(plan.batch.unwrap(), "test", HistoryActor::User)
        .unwrap();
    assert_eq!(
        src.read()
            .unwrap()
            .search(&query(SearchKind::Number, "45"))
            .hits
            .len(),
        1
    );
    session.checkout_history(0).unwrap();
    assert_eq!(src.read().unwrap().read_file("equipment/a.equ"), tagged);
}

#[test]
#[ignore = "requires ARAD_FORGE_EXTRA_PVFS with writable equipment archives"]
fn real_explorer_batch_preview_apply_and_undo() {
    use crate::core::text::EncodingChoice;
    let files = std::env::var_os("ARAD_FORGE_EXTRA_PVFS").unwrap();
    for (case, path) in std::env::split_paths(&files).enumerate() {
        let source = Source::open(&path, EncodingChoice::Auto).unwrap();
        let kind = source.kind_label();
        let results = source.search_layers(
            &[
                query(SearchKind::Script, "[HP MAX]"),
                query(SearchKind::Path, "equipment/character/"),
            ],
            &[],
        );
        assert!(
            !results.truncated && !results.hits.is_empty(),
            "case={case}"
        );
        let paths: Vec<_> = results.hits.into_iter().take(4).map(|h| h.path).collect();
        let before: Vec<_> = paths.iter().map(|p| source.read_file(p)).collect();
        let rule = if matches!(source, Source::Nkpi(_)) {
            // Match the actual section token as well as the following integer,
            // not an unrelated occurrence of the same number elsewhere.
            let entry = read_entry(&source, &paths[0]).unwrap();
            let text = editable(&entry).expect("editable token view");
            let mut lines = text.lines();
            let tag = lines
                .find(|l| l.to_ascii_lowercase().ends_with("\"[hp max]\""))
                .unwrap();
            let operand = lines.next().unwrap();
            let (op, old) = operand.split_once('\t').unwrap();
            assert!(matches!(op, "0" | "1"));
            let new = old.parse::<i32>().unwrap().saturating_add(1);
            Rule {
                operation: Operation::Replace,
                find: format!("{tag}\n{operand}\n"),
                value: format!("{tag}\n{op}\t{new}\n"),
                ..Default::default()
            }
        } else {
            Rule {
                find: "[HP MAX]".into(),
                value: "12345".into(),
                ..Default::default()
            }
        };
        let mut session = WorkspaceSession::for_cli(source, false);
        let shared = session.source_clone().unwrap();
        let read = || {
            let source = shared.read().unwrap();
            paths
                .iter()
                .map(|p| source.read_file(p))
                .collect::<Vec<_>>()
        };
        let plan = rule
            .prepare(
                &shared,
                session.history.revision(),
                paths.iter().map(String::as_str),
                &Cancellation::default(),
            )
            .unwrap();
        assert_eq!(plan.failed, 0, "case={case} {:?}", plan.rows);
        let count = plan.rows.len();
        assert_eq!(read(), before);
        assert_eq!(session.history.cursor, 0);
        session
            .commit_batch(plan.batch.unwrap(), "review", HistoryActor::User)
            .unwrap();
        let changed = read();
        assert!(count > 0);
        assert_eq!(
            changed.iter().zip(&before).filter(|(a, b)| a != b).count(),
            count
        );
        session
            .checkout_history(session.history.manual_undo_target())
            .unwrap();
        assert_eq!(read(), before);
        session
            .checkout_history(session.history.manual_redo_target())
            .unwrap();
        assert_eq!(read(), changed);
        eprintln!(
            "case={case} {kind} sampled={} changed={count} undo/redo=ok",
            paths.len()
        );
    }
}

#[test]
fn rules_keep_comments_quoted_tags_and_neighbors_intact() {
    let mut rule = Rule {
        find: "minimum level".into(),
        value: "45".into(),
        ..Default::default()
    };
    let text =
        "[name]\r\n`x\r\n[minimum level]`\r\n[minimum level]\t30 // old\r\n[weight]\r\n40\r\n";
    assert_eq!(
        rule.transform(text).unwrap().unwrap(),
        text.replace("30", "45")
    );
    assert!(rule.transform("[minimum level]\t10\t20").is_err());
    rule.operation = Operation::Add;
    assert!(rule.transform(text).unwrap().is_none());
    assert_eq!(
        rule.transform("[a]\n1").unwrap().unwrap(),
        "[a]\n1\n[minimum level]\n\t45\n"
    );
    rule.operation = Operation::Delete;
    assert_eq!(
        rule.transform(text).unwrap().unwrap(),
        text.replace("[minimum level]\t30", "")
    );
    assert!(
        rule.transform("[minimum level]\n[a]\n[/minimum level]")
            .is_err()
    );
    rule.operation = Operation::Replace;
    rule.find = "[weight]\r\n40".into();
    assert_eq!(
        rule.transform(text).unwrap().unwrap(),
        text.replace(&rule.find, "45")
    );
}

#[test]
fn batch_scalars_and_comments_are_safe_on_cr_only_and_crlf_scripts() {
    let mut rule = Rule {
        find: "power".into(),
        value: "+42".into(),
        ..Default::default()
    };
    assert_eq!(
        rule.transform("[power] +120 // old").unwrap().unwrap(),
        "[power] +42 // old"
    );
    rule.value = "-5".into();
    assert_eq!(
        rule.transform("[power] +1.5").unwrap().unwrap(),
        "[power] -5"
    );
    for value in [
        "+ 5",
        "++5",
        "1+2",
        "42 43",
        "unquoted",
        "<invalid::key>",
        "`a` `b`",
        "5 // more",
    ] {
        rule.value = value.into();
        assert!(rule.transform("[power] 5").is_err(), "{value}");
    }
    for nl in ["\r", "\n", "\r\n"] {
        let original = format!("// [power] 1{nl}[power] // retain{nl}\t5 // old{nl}[other] 3");
        rule.operation = Operation::Set;
        rule.value = "42".into();
        assert_eq!(
            rule.transform(&original).unwrap().unwrap(),
            original.replace("5 //", "42 //")
        );
        rule.operation = Operation::Delete;
        assert_eq!(
            rule.transform(&original).unwrap().unwrap(),
            format!("// [power] 1{nl} // retain{nl}\t // old{nl}[other] 3")
        );
        rule.operation = Operation::Add;
        let short = format!("[other] 3{nl}");
        assert_eq!(
            rule.transform(&short).unwrap().unwrap(),
            format!("{short}[power]{nl}\t42{nl}")
        );
    }
}

#[test]
fn import_never_redirects_paths_or_overwrites_lossy_text_as_binary() {
    let original = b"\xff\xfea\0\xff";
    let src = Arc::new(RwLock::new(source(&[("note.txt", original)])));
    assert!(read_entry(&src.read().unwrap(), " note.txt").is_err());
    let dir = tempfile::tempdir().unwrap();
    let transfer = Transfer {
        folder: None,
        paths: vec!["note.txt".into()],
        dest: dir.path().join("note.txt"),
    };
    transfer.export(&src, &Cancellation::default()).unwrap();
    assert_eq!(std::fs::read(&transfer.dest).unwrap(), original);
    std::fs::write(&transfer.dest, "replacement").unwrap();
    let Err(reason) = transfer.import(&src, 0, &Cancellation::default()) else {
        panic!("lossy text cannot be replaced")
    };
    assert!(reason.contains("无法无损编辑"), "{reason}");
    assert_eq!(src.read().unwrap().read_file("note.txt"), original);
}

#[test]
fn compiled_ani_batch_transfer_previews_text_and_keeps_binary() {
    use crate::core::media::ani::decode_binary_ani;

    let dir = tempfile::tempdir().unwrap();
    let path = "animation/one.ani";
    let other = "animation/two.ani";
    let mut raw = vec![1, 0, 1, 0, 5, 0, 0, 0];
    raw.extend(b"a.img");
    raw.extend([0; 18]);
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[(path, &raw), (other, &raw)]));
    let src = session.source_clone().unwrap();
    let transfer = Transfer {
        dest: dir.path().to_path_buf(),
        folder: Some("animation".into()),
        paths: vec![path.into(), other.into()],
    };
    let stop = Cancellation::default();
    transfer.export(&src, &stop).unwrap();
    let first_file = dir.path().join("one.ani");
    let second_file = dir.path().join("two.ani");
    let text = std::fs::read_to_string(&first_file).unwrap();
    assert_eq!(decode_binary_ani(&raw).unwrap(), text);
    let edited = format!(
        "{}[PLAY SOUND] `event`\n[PRELOAD] 1\n",
        text.replace("a.img", "b.img")
    );
    std::fs::write(
        &first_file,
        format!("\u{feff}{}", edited.replace('\n', "\r\n")),
    )
    .unwrap();
    let rev = session.history.revision();
    std::fs::write(&second_file, text.replace("[RGBA] 255", "[RGBA] 256")).unwrap();
    let failed = transfer.import(&src, rev, &stop).unwrap();
    assert_eq!(failed.failed, 1);
    assert!(failed.batch.is_none());
    assert_eq!(src.read().unwrap().read_file(path), raw);

    // Unchanged exports are skipped even if a text editor changes line endings.
    std::fs::write(&second_file, text.replace('\n', "\r\n")).unwrap();
    let preview = transfer.import(&src, rev, &stop).unwrap();
    assert_eq!((preview.rows.len(), preview.skipped), (1, 1));
    assert_eq!(preview.diffs[path].before, text);
    session
        .commit_batch(preview.batch.unwrap(), "import", HistoryActor::User)
        .unwrap();
    assert_eq!(
        decode_binary_ani(&src.read().unwrap().read_file(path)).unwrap(),
        edited
    );

    // Replacing an existing entry with a valid binary file still works.
    std::fs::write(&first_file, &raw).unwrap();
    let preview = transfer
        .import(&src, session.history.revision(), &stop)
        .unwrap();
    session
        .commit_batch(preview.batch.unwrap(), "import", HistoryActor::User)
        .unwrap();
    assert_eq!(src.read().unwrap().read_file(path), raw);
}

#[test]
fn opaque_classic_ani_batch_import_keeps_raw_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("opaque.ani");
    let path = "animation/opaque.ani";
    let raw = [1, 0, 0];
    let replacement = [2, 0, 0];
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[(path, &raw)]));
    let src = session.source_clone().unwrap();
    let transfer = Transfer {
        dest: file.clone(),
        folder: None,
        paths: vec![path.into()],
    };
    let stop = Cancellation::default();
    transfer.export(&src, &stop).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), raw);
    std::fs::write(&file, replacement).unwrap();
    let plan = transfer
        .import(&src, session.history.revision(), &stop)
        .unwrap();
    session
        .commit_batch(plan.batch.unwrap(), "import", HistoryActor::User)
        .unwrap();
    assert_eq!(src.read().unwrap().read_file(path), replacement);
}

#[test]
fn folder_roundtrip_is_atomic_undoable_and_rejects_stale_plans() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[
        ("a/b/one.equ", b"[name]\n`A`\n"),
        ("a/two.bin", &[0, 255, 0, 243, 0]),
        ("a/three.stk", b"[name]\n`C`\n"),
    ]));
    let src = session.source_clone().unwrap();
    let transfer = Transfer {
        dest: dir.path().to_path_buf(),
        folder: Some("a".into()),
        paths: vec![
            "a/b/one.equ".into(),
            "a/two.bin".into(),
            "a/three.stk".into(),
        ],
    };
    transfer.export(&src, &Cancellation::default()).unwrap();
    assert!(transfer.export(&src, &Cancellation::default()).is_err());
    let rev = session.history.revision();
    assert!(
        transfer
            .import(&src, rev, &Cancellation::default())
            .is_err()
    );
    std::fs::write(dir.path().join("b/one.equ"), "[name]\n`B`\n").unwrap();
    std::fs::write(dir.path().join("two.bin"), [0, 1, 2, 3]).unwrap();
    let preview = transfer
        .import(&src, rev, &Cancellation::default())
        .unwrap();
    let stale = transfer
        .import(&src, rev, &Cancellation::default())
        .unwrap();
    assert_eq!((preview.rows.len(), preview.skipped), (2, 1));
    assert_eq!(
        src.read().unwrap().script_name("a/b/one.equ").as_deref(),
        Some("A")
    );
    session
        .commit_batch(preview.batch.unwrap(), "import", HistoryActor::User)
        .unwrap();
    assert_eq!(session.history.active_ai_steps(), 0);
    assert_eq!(
        src.read().unwrap().script_name("a/b/one.equ").as_deref(),
        Some("B")
    );
    assert_eq!(src.read().unwrap().read_file("a/two.bin"), [0, 1, 2, 3]);
    assert!(
        session
            .commit_batch(stale.batch.unwrap(), "stale", HistoryActor::User)
            .is_err()
    );
    assert_eq!(session.history.manual_undo_target(), 0);
    session
        .checkout_history(session.history.manual_undo_target())
        .unwrap();
    assert_eq!(
        src.read().unwrap().read_file("a/two.bin"),
        [0, 255, 0, 243, 0]
    );
    assert_eq!(session.history.manual_redo_target(), 2);
    session.checkout_history(2).unwrap();
    assert_eq!(src.read().unwrap().read_file("a/two.bin"), [0, 1, 2, 3]);
}

#[test]
#[ignore = "release benchmark; set ARAD_FORGE_BENCH_PVF and ARAD_FORGE_BENCH_TITLE"]
fn measure_explorer_cancellation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let path = std::env::var_os("ARAD_FORGE_BENCH_PVF").expect("archive");
    let term = std::env::var("ARAD_FORGE_BENCH_TITLE").expect("known matching title");
    assert!(!term.trim().is_empty());
    let open = || {
        Source::open(
            std::path::Path::new(&path),
            crate::core::text::EncodingChoice::Auto,
        )
        .unwrap()
    };
    let names = [query(SearchKind::Name, &term)];
    let paths = [query(SearchKind::Path, "equipment/")];
    let full = |source: &Source| {
        let start = Instant::now();
        let out = source.search_layers(&names, &[]);
        println!(
            "full_us={} hits={}",
            start.elapsed().as_micros(),
            out.hits.len()
        );
        assert!(!out.truncated && !out.hits.is_empty());
        out.hits
            .into_iter()
            .map(|h| (h.path, h.name, h.size))
            .collect::<Vec<_>>()
    };
    // A fresh archive must give the same results as one whose lazy caches
    // were interrupted. Do not include the timer thread join in the latency.
    let expected = full(&open());
    let source = open();
    for (phase, request) in [("cold_start", &names), ("warm", &names), ("path", &paths)] {
        let delays: &[u64] = if request[0].kind == SearchKind::Path {
            &[10, 20, 30, 40, 50, 50, 50, 50, 50, 60, 70, 100]
        } else {
            &[50, 50, 50, 50, 50, 100, 200, 400]
        };
        for &delay in delays {
            let flag = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let timer = scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(delay));
                    let sent = Instant::now();
                    flag.store(true, Ordering::Relaxed);
                    (sent, Instant::now())
                });
                let (_out, timeline) = crate::core::archive::search::timing::measure(|| {
                    source.search_layers_with_cancel(request, &[], &flag)
                });
                let (sent, confirmed) = timer.join().unwrap();
                println!(
                    "{phase} delay_ms={delay} {}",
                    timeline.report(sent, confirmed)
                );
            });
        }
        assert!(full(&source) == expected, "results changed after {phase}");
    }
}

#[test]
#[ignore = "release benchmark; set ARAD_FORGE_BENCH_PVF for real searches"]
fn measure_explorer_workloads() {
    use crate::core::text::EncodingChoice;
    use std::time::Instant;
    let Some(path) = std::env::var_os("ARAD_FORGE_BENCH_PVF") else {
        let text = "[power] 10 20 30 40 50 60 70 80 90 100\r\n".repeat(300_000);
        let rule = Rule {
            operation: Operation::Delete,
            find: "power".into(),
            ..Default::default()
        };
        let start = Instant::now();
        let output = rule.transform(&text).unwrap().unwrap();
        let us = start.elapsed().as_micros();
        assert_eq!(output, "");
        println!("measure delete {us} {} {}", text.len(), output.len());
        return;
    };
    let source = Source::open(std::path::Path::new(&path), EncodingChoice::Auto).unwrap();
    let path = query(SearchKind::Path, "equipment/character/");
    let tag = query(SearchKind::Script, "[HP MAX]");
    let broad = query(SearchKind::Path, "equipment/");
    for (case, layers, exclude) in [
        (
            "filename",
            vec![query(SearchKind::Name, "GoreCross.skl")],
            vec![],
        ),
        (
            "display_name",
            vec![query(SearchKind::Name, "十字斩")],
            vec![],
        ),
        (
            "path",
            vec![query(SearchKind::Path, "GoreCross.skl")],
            vec![],
        ),
        ("tag", vec![tag.clone(), path.clone()], vec![]),
        (
            "and",
            vec![query(SearchKind::Script, "[name]"), tag, path],
            vec![],
        ),
        (
            "exclude",
            vec![broad.clone()],
            vec!["equipment/character/".into()],
        ),
        ("all_excluded", vec![broad], vec!["equipment/".into()]),
    ] {
        let start = Instant::now();
        let result = source.search_layers(&layers, &exclude);
        let us = start.elapsed().as_micros();
        assert!(!result.truncated && result.message.is_empty());
        let mut crc = crc32fast::Hasher::new();
        for h in &result.hits {
            crc.update(h.path.as_bytes());
            crc.update(&h.size.to_le_bytes());
            crc.update(&[u8::from(h.name.is_some())]);
            crc.update(h.name.as_deref().unwrap_or_default().as_bytes());
        }
        println!(
            "measure {case} {us} {} {}",
            result.hits.len(),
            crc.finalize()
        );
    }
}

#[test]
fn batch_rules_refuse_ambiguous_sections_and_invalid_operands() {
    let mut rule = Rule {
        find: "power".into(),
        value: "42".into(),
        ..Default::default()
    };
    for text in [
        "[power] 1 [child] 2 [/POWER]",
        "[power] <bad::value>",
        "[power] <7::>",
    ] {
        assert!(rule.transform(text).is_err(), "{text}");
    }
    for value in [
        "2147483648",
        "-2147483649",
        "999999999999999999999999999999999999999999.0",
    ] {
        rule.value = value.into();
        assert!(rule.transform("[power] 1").is_err(), "{value}");
    }
    rule.operation = Operation::Add;
    rule.value = "1".into();
    assert!(rule.transform("[/power]").is_err());
    rule.operation = Operation::Delete;
    assert!(rule.transform("[power] <bad::key>").is_err());
}

#[test]
fn explorer_only_matches_the_row_that_would_be_edited() {
    let src = source(&[("etc/a.etc", b"[power] 10"), ("Etc/A.etc", b"[weight] 20")]);
    assert_eq!(src.read_file("etc/a.etc"), b"[weight] 20");
    let hidden = query(SearchKind::Script, "[power]");
    let visible = query(SearchKind::Script, "[weight]");
    assert!(
        src.search_layers(std::slice::from_ref(&hidden), &[])
            .hits
            .is_empty()
    );
    assert!(
        src.search_layers(&[hidden, visible.clone()], &[])
            .hits
            .is_empty()
    );
    assert_eq!(src.search_layers(&[visible], &[]).hits.len(), 1);
    assert_eq!(
        src.search_layers(&[query(SearchKind::Path, "etc/")], &[])
            .hits
            .len(),
        1
    );
    assert!(src.search_layers(&[], &[]).hits.is_empty());
}

#[test]
fn cancelled_previews_and_exports_leave_no_pending_writes() {
    let src = Arc::new(RwLock::new(source(&[("a.equ", b"[power] 1")])));
    let dir = tempfile::tempdir().unwrap();
    let transfer = Transfer {
        folder: None,
        paths: vec!["a.equ".into()],
        dest: dir.path().join("a.equ"),
    };
    let stop = Cancellation::default();
    stop.cancel();
    assert!(transfer.export(&src, &stop).is_err());
    assert!(!transfer.dest.exists());
    let rule = Rule {
        find: "power".into(),
        value: "2".into(),
        ..Default::default()
    };
    assert!(
        rule.prepare(&src, 0, std::iter::once("a.equ"), &stop)
            .is_err()
    );
    assert_eq!(src.read().unwrap().read_file("a.equ"), b"[power] 1");
}

#[test]
fn cancelled_compilation_rolls_back_temporary_string_table_entries() {
    let mut table = StringTable::new(TextEncoding::UTF8);
    let data = compile(&mut table, "#PVF_File\n[name]\n`before`\n").unwrap();
    let src = Arc::new(RwLock::new(source(&[
        ("a.equ", &data),
        ("b.equ", &data),
        ("stringtable.bin", &table.create_string_table()),
    ])));
    let edits = ["a.equ", "b.equ"].map(|path| BatchFileEdit {
        path: path.into(),
        op: FileOpKind::Edit,
        content: Some("#PVF_File\n[name]\n`after`\n".into()),
        edits: Vec::new(),
    });
    let checks = std::cell::Cell::new(0);
    let result = WorkspaceSession::prepare_batch(
        &src,
        0,
        None,
        &edits,
        BatchInput::Import,
        Vec::new(),
        || {
            checks.set(checks.get() + 1);
            // Both paths validated and rendered, first script already compiled.
            if checks.get() == 6 {
                Err("cancel".into())
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(result, Err(msg) if msg == "cancel"));
    let guard = src.read().unwrap();
    let Source::Classic(pack) = &*guard else {
        unreachable!()
    };
    assert_eq!(
        pack.strtable.create_string_table(),
        table.create_string_table()
    );
    assert_eq!(guard.read_file("a.equ"), data);
}

#[test]
fn rules_bound_expansion_and_reject_partial_edits() {
    let mut rule = Rule {
        find: "power".into(),
        value: "12".into(),
        ..Default::default()
    };
    assert!(rule.transform("[power] 1 [power] 2 3").is_err());
    assert!(rule.transform("[power] 1 [power]").is_err());
    assert_eq!(
        rule.transform("[power] 1 [power] 2").unwrap().unwrap(),
        "[power] 12 [power] 12"
    );
    rule.operation = Operation::Delete;
    assert!(rule.transform("[power] `abc\nxyz`").is_err());
    rule.operation = Operation::Add;
    assert!(rule.transform("[power] 1 [weight] 2").unwrap().is_none());
    assert_eq!(rule.transform("").unwrap().unwrap(), "[power]\n\t12\n");
    rule.operation = Operation::Replace;
    rule.find = "a".into();
    rule.value = "b".repeat(8192);
    assert!(rule.transform(&"a".repeat(2049)).is_err());
}

#[test]
fn script_search_tag_values_and_negation_across_plain_and_binary() {
    use crate::core::archive::search::extract_query_tag;

    assert_eq!(extract_query_tag("[HP MAX]"), Some(("[HP MAX]", false)));
    assert_eq!(
        extract_query_tag("![cool time]"),
        Some(("[cool time]", true))
    );
    assert_eq!(
        extract_query_tag("[minimum level] >= 50"),
        Some(("[minimum level]", false))
    );
    assert_eq!(extract_query_tag("plain text"), None);

    // Plain-text scripts (including string links and floats)
    let plain_src = source(&[
        (
            "equipment/low.equ",
            b"[name]\n`Low Sword`\n[minimum level]\n\t20\n[attach type]\n\t`[free]`\n[cool time]\n\t1000\n",
        ),
        (
            "equipment/high.equ",
            b"[name]\n`High Slayer`\n[minimum level]\n\t55\n[HP MAX]\n\t350\n[attach type]\n\t`[sealing]`\n",
        ),
        (
            "equipment/mid.equ",
            b"[name]\n`Mid Axe`\n[minimum level]\n\t40\n[HP MAX]\n\t120\n[attach type]\n\t`[free]`\n",
        ),
    ]);
    let hits = |q: &str| -> Vec<String> {
        let mut h: Vec<_> = plain_src
            .search_layers(&[query(SearchKind::Script, q)], &[])
            .hits
            .into_iter()
            .map(|x| x.path)
            .collect();
        h.sort();
        h
    };
    assert_eq!(
        hits("[minimum level] >= 40"),
        vec!["equipment/high.equ", "equipment/mid.equ"]
    );
    assert_eq!(hits("[minimum level] = 40"), vec!["equipment/mid.equ"]);
    assert_eq!(hits("[minimum level] 25..50"), vec!["equipment/mid.equ"]);
    assert_eq!(
        hits("[minimum level] != 40"),
        vec!["equipment/high.equ", "equipment/low.equ"]
    );
    assert_eq!(hits("[HP MAX] > 200"), vec!["equipment/high.equ"]);
    assert_eq!(
        hits("[attach type] = [free]"),
        vec!["equipment/low.equ", "equipment/mid.equ"]
    );
    assert_eq!(hits("[attach type] != [free]"), vec!["equipment/high.equ"]);
    assert_eq!(hits("[name] ~ Slayer"), vec!["equipment/high.equ"]);
    assert_eq!(
        hits("![cool time]"),
        vec!["equipment/high.equ", "equipment/mid.equ"]
    );
    assert_eq!(
        hits("![totally_missing_tag]"),
        vec![
            "equipment/high.equ",
            "equipment/low.equ",
            "equipment/mid.equ"
        ]
    );

    // Compiled Classic binary scripts
    let mut table = StringTable::new(TextEncoding::UTF8);
    let b1 = compile(
        &mut table,
        "#PVF_File\n[name]\n\t`Binary A`\n[minimum level]\n\t30\n[attach type]\n\t`[free]`\n",
    )
    .unwrap();
    let b2 = compile(
        &mut table,
        "#PVF_File\n[name]\n\t`Binary B`\n[minimum level]\n\t60\n[attach type]\n\t`[trade]`\n[cool time]\n\t500\n",
    )
    .unwrap();
    let bin_src = source(&[
        ("equipment/a.equ", &b1),
        ("equipment/b.equ", &b2),
        ("stringtable.bin", &table.create_string_table()),
    ]);
    let bhits = |q: &str| -> Vec<String> {
        let mut h: Vec<_> = bin_src
            .search_layers(&[query(SearchKind::Script, q)], &[])
            .hits
            .into_iter()
            .map(|x| x.path)
            .collect();
        h.sort();
        h
    };
    assert_eq!(bhits("[minimum level] >= 50"), vec!["equipment/b.equ"]);
    assert_eq!(bhits("[minimum level] < 50"), vec!["equipment/a.equ"]);
    assert_eq!(bhits("[attach type] = [free]"), vec!["equipment/a.equ"]);
    assert_eq!(bhits("[attach type] != [free]"), vec!["equipment/b.equ"]);
    assert_eq!(bhits("![cool time]"), vec!["equipment/a.equ"]);
    assert_eq!(
        bhits("![never_in_strtable]"),
        vec!["equipment/a.equ", "equipment/b.equ"]
    );
}

#[test]
fn math_rule_scales_adds_clamps_preserves_types_and_honors_conditions() {
    // Preserve `+` prefix across multi-operand values
    let mul = Rule {
        operation: Operation::Math,
        find: "[equipment magical defense]".into(),
        math_op: MathOp::Mul,
        value: "1.5".into(),
        rounding: RoundingMode::Round,
        ..Default::default()
    };
    assert_eq!(
        mul.transform("[equipment magical defense] +2560 +1280\n")
            .unwrap()
            .unwrap(),
        "[equipment magical defense] +3840 +1920\n"
    );

    // Target 2nd numeric operand only
    let mut second_only = mul;
    second_only.target_index = 2;
    assert_eq!(
        second_only
            .transform("[equipment magical defense]\n\t6480\t6080\n")
            .unwrap()
            .unwrap(),
        "[equipment magical defense]\n\t6480\t9120\n"
    );

    // Float preserves decimal point (Classic compiler requires `.0` for floats)
    let float_mul = Rule {
        operation: Operation::Math,
        find: "[active status]".into(),
        math_op: MathOp::Mul,
        value: "2".into(),
        ..Default::default()
    };
    assert_eq!(
        float_mul
            .transform("[active status]\t`[stun]`\t5.00\t3\n")
            .unwrap()
            .unwrap(),
        "[active status]\t`[stun]`\t10.0\t6\n"
    );

    // Floor, Ceil, Clamp, Condition
    let clamp_rule = Rule {
        operation: Operation::Math,
        find: "[minimum level]".into(),
        math_op: MathOp::Clamp,
        min_clamp: "10".into(),
        max_clamp: "60".into(),
        ..Default::default()
    };
    assert_eq!(
        clamp_rule
            .transform("[minimum level]\n\t85\n")
            .unwrap()
            .unwrap(),
        "[minimum level]\n\t60\n"
    );
    assert_eq!(
        clamp_rule
            .transform("[minimum level]\n\t1\n")
            .unwrap()
            .unwrap(),
        "[minimum level]\n\t10\n"
    );

    let floor_div = Rule {
        operation: Operation::Math,
        find: "[HP MAX]".into(),
        math_op: MathOp::Div,
        value: "2".into(),
        rounding: RoundingMode::Floor,
        condition: RuleCondition {
            kind: ConditionKind::Gt,
            value: "100".into(),
            max_value: String::new(),
        },
        ..Default::default()
    };
    assert!(floor_div.transform("[HP MAX]\t50\n").unwrap().is_none());
    assert_eq!(
        floor_div.transform("[HP MAX]\t105\n").unwrap().unwrap(),
        "[HP MAX]\t52\n"
    );

    // Division by zero & overflow rejected
    let div_zero = Rule {
        operation: Operation::Math,
        find: "[HP MAX]".into(),
        math_op: MathOp::Div,
        value: "0".into(),
        ..Default::default()
    };
    assert!(div_zero.transform("[HP MAX]\t10\n").is_err());

    let overflow = Rule {
        operation: Operation::Math,
        find: "[HP MAX]".into(),
        math_op: MathOp::Mul,
        value: "100000".into(),
        ..Default::default()
    };
    assert!(overflow.transform("[HP MAX]\t100000\n").is_err());
}

#[test]
fn set_rule_modes_conditions_and_explicit_tokens() {
    // Operand mode on multi-value tag
    let op_rule = Rule {
        operation: Operation::Set,
        set_mode: SetMode::Operand,
        target_index: 2,
        find: "[equipment physical defense]".into(),
        value: "9999".into(),
        ..Default::default()
    };
    assert_eq!(
        op_rule
            .transform("[equipment physical defense]\n\t6480\t6080\n")
            .unwrap()
            .unwrap(),
        "[equipment physical defense]\n\t6480\t9999\n"
    );

    // SectionBody mode on paired section
    let paired_rule = Rule {
        operation: Operation::Set,
        set_mode: SetMode::SectionBody,
        allow_paired: true,
        find: "[usable job]".into(),
        value: "`[all]`".into(),
        ..Default::default()
    };
    assert_eq!(
        paired_rule
            .transform("[usable job]\n\t`[swordman]`\n\t`[fighter]`\n[/usable job]\n")
            .unwrap()
            .unwrap(),
        "[usable job]\n\t`[all]`\n[/usable job]\n"
    );

    // Condition filtering
    let cond_set = Rule {
        operation: Operation::Set,
        find: "[attach type]".into(),
        value: "`[free]`".into(),
        condition: RuleCondition {
            kind: ConditionKind::Eq,
            value: "`[sealing]`".into(),
            max_value: String::new(),
        },
        ..Default::default()
    };
    assert!(
        cond_set
            .transform("[attach type]\n\t`[trade]`\n")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        cond_set
            .transform("[attach type]\n\t`[sealing]`\n")
            .unwrap()
            .unwrap(),
        "[attach type]\n\t`[free]`\n"
    );

    // Explicit Classic binary token syntax
    let explicit = Rule {
        operation: Operation::Set,
        find: "[custom]".into(),
        value: "{3=`123`}".into(),
        ..Default::default()
    };
    assert_eq!(
        explicit.transform("[custom]\t{3=`45`}\n").unwrap().unwrap(),
        "[custom]\t{3=`123`}\n"
    );
}

#[test]
fn add_rule_policies_positions_paired_flag_and_raw_snippet() {
    // Flag tag (empty value)
    let flag = Rule {
        operation: Operation::Add,
        find: "[possible kiri protect]".into(),
        value: String::new(),
        ..Default::default()
    };
    assert_eq!(
        flag.transform("[name]\n\t`A`\n").unwrap().unwrap(),
        "[name]\n\t`A`\n[possible kiri protect]\n"
    );

    // ReplaceExisting policy
    let replace_existing = Rule {
        operation: Operation::Add,
        find: "[HP MAX]".into(),
        value: "900".into(),
        add_policy: AddPolicy::ReplaceExisting,
        ..Default::default()
    };
    assert_eq!(
        replace_existing
            .transform("[HP MAX]\n\t100\n[weight]\n\t50\n")
            .unwrap()
            .unwrap(),
        "[HP MAX]\n\t900\n[weight]\n\t50\n"
    );

    // InsertPos::AfterTag and BeforeTag
    let after = Rule {
        operation: Operation::Add,
        find: "[HP MAX]".into(),
        value: "500".into(),
        insert_pos: InsertPos::AfterTag,
        anchor_tag: "[minimum level]".into(),
        ..Default::default()
    };
    assert_eq!(
        after
            .transform("[name]\n\t`A`\n[minimum level]\n\t30\n[weight]\n\t10\n")
            .unwrap()
            .unwrap(),
        "[name]\n\t`A`\n[minimum level]\n\t30\n[HP MAX]\n\t500\n[weight]\n\t10\n"
    );

    let before = Rule {
        operation: Operation::Add,
        find: "[HP MAX]".into(),
        value: "500".into(),
        insert_pos: InsertPos::BeforeTag,
        anchor_tag: "[weight]".into(),
        anchor_fallback_eof: false,
        ..Default::default()
    };
    assert!(before.transform("[name]\n\t`A`\n").unwrap().is_none());
    assert_eq!(
        before
            .transform("[name]\n\t`A`\n[weight]\n\t10\n")
            .unwrap()
            .unwrap(),
        "[name]\n\t`A`\n[HP MAX]\n\t500\n[weight]\n\t10\n"
    );

    // Paired close tag
    let paired = Rule {
        operation: Operation::Add,
        find: "[usable job]".into(),
        value: "`[all]`".into(),
        paired_close: true,
        ..Default::default()
    };
    assert_eq!(
        paired.transform("[name]\n\t`A`\n").unwrap().unwrap(),
        "[name]\n\t`A`\n[usable job]\n\t`[all]`\n[/usable job]\n"
    );

    // Raw multi-tag snippet
    let raw = Rule {
        operation: Operation::Add,
        raw_snippet: true,
        value: "[HP MAX]\n\t500\n[MP MAX]\n\t500".into(),
        ..Default::default()
    };
    assert_eq!(
        raw.transform("[name]\n\t`A`\n").unwrap().unwrap(),
        "[name]\n\t`A`\n[HP MAX]\n\t500\n[MP MAX]\n\t500\n"
    );
}

#[test]
fn delete_rule_multi_tag_paired_nesting_and_clean_lines() {
    let del = Rule {
        operation: Operation::Delete,
        find: "[cool time]; [usable job]\n[price]".into(),
        allow_paired: true,
        ..Default::default()
    };
    let script = "[name]\n\t`Sword`\n[cool time]\n\t1000\n[usable job]\n\t`[swordman]`\n\t[sub]\n\t\t1\n\t[/sub]\n[/usable job]\n[price]\n\t5000\n[weight]\n\t300\n";
    assert_eq!(
        del.transform(script).unwrap().unwrap(),
        "[name]\n\t`Sword`\n[weight]\n\t300\n"
    );

    // Conditional delete
    let cond_del = Rule {
        operation: Operation::Delete,
        find: "[minimum level]".into(),
        condition: RuleCondition {
            kind: ConditionKind::Lt,
            value: "30".into(),
            max_value: String::new(),
        },
        ..Default::default()
    };
    assert!(
        cond_del
            .transform("[minimum level]\n\t50\n")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        cond_del
            .transform("[name]\n\t`Low`\n[minimum level]\n\t15\n")
            .unwrap()
            .unwrap(),
        "[name]\n\t`Low`\n"
    );
}

#[test]
fn replace_rule_case_whole_word_regex_and_line_endings() {
    // CRLF normalization + preservation
    let multiline = Rule {
        operation: Operation::Replace,
        find: "[minimum level]\n\t30".into(),
        value: "[minimum level]\n\t45".into(),
        ..Default::default()
    };
    assert_eq!(
        multiline
            .transform("[name]\r\n\t`A`\r\n[minimum level]\r\n\t30\r\n")
            .unwrap()
            .unwrap(),
        "[name]\r\n\t`A`\r\n[minimum level]\r\n\t45\r\n"
    );

    // Case-insensitive + whole-word
    let ww = Rule {
        operation: Operation::Replace,
        find: "sword".into(),
        value: "blade".into(),
        case_sensitive: false,
        whole_word: true,
        ..Default::default()
    };
    assert_eq!(
        ww.transform("Sword swordman SWORD").unwrap().unwrap(),
        "blade swordman blade"
    );

    // Regex with capture group
    let re = Rule {
        operation: Operation::Replace,
        find: r"(\[HP MAX\]\n\t)(\d+)".into(),
        value: "${1}999".into(),
        regex: true,
        ..Default::default()
    };
    assert_eq!(
        re.transform("[HP MAX]\r\n\t123\r\n").unwrap().unwrap(),
        "[HP MAX]\r\n\t999\r\n"
    );
}

#[test]
fn pipeline_multi_step_ext_filter_failures_and_presets_roundtrip() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[
        (
            "equipment/good.equ",
            b"[name]\n\t`Good`\n[minimum level]\n\t50\n[HP MAX]\n\t100\n[cool time]\n\t500\n",
        ),
        (
            "equipment/bad.equ",
            b"[name]\n\t`Bad`\n[minimum level]\n\t10\t20\n[HP MAX]\n\t100\n",
        ),
        (
            "stackable/potion.stk",
            b"[name]\n\t`Potion`\n[minimum level]\n\t50\n[HP MAX]\n\t100\n",
        ),
    ]));
    let src = session.source_clone().unwrap();

    // Multi-step pipeline with Keep=equ filter; bad.equ has 2 operands so strict Single Set reports failure
    let pipe = Pipeline {
        extensions: "equ".into(),
        ext_mode: ExtFilterMode::Keep,
        steps: vec![
            Rule {
                operation: Operation::Set,
                find: "[minimum level]".into(),
                value: "1".into(),
                ..Default::default()
            },
            Rule {
                operation: Operation::Math,
                find: "[HP MAX]".into(),
                math_op: MathOp::Mul,
                value: "2".into(),
                ..Default::default()
            },
            Rule {
                operation: Operation::Delete,
                find: "[cool time]".into(),
                ..Default::default()
            },
            Rule {
                operation: Operation::Add,
                find: "[possible kiri protect]".into(),
                value: String::new(),
                ..Default::default()
            },
        ],
    };
    let all_paths = [
        "equipment/good.equ",
        "equipment/bad.equ",
        "stackable/potion.stk",
    ];
    let plan = pipe
        .prepare(
            &src,
            session.history.revision(),
            all_paths.into_iter(),
            &Cancellation::default(),
            None,
        )
        .unwrap();
    assert_eq!(plan.failed, 1);
    assert_eq!(plan.failed_paths(), vec!["equipment/bad.equ"]);
    assert!(plan.batch.is_none());
    assert!(plan.diffs.contains_key("equipment/good.equ"));

    // Exclude failed file and apply atomically + undo/redo
    let clean_plan = pipe
        .prepare(
            &src,
            session.history.revision(),
            ["equipment/good.equ", "stackable/potion.stk"].into_iter(),
            &Cancellation::default(),
            None,
        )
        .unwrap();
    assert_eq!(clean_plan.failed, 0);
    assert_eq!(clean_plan.rows.len(), 1);
    session
        .commit_batch(
            clean_plan.batch.unwrap(),
            &pipe.describe(),
            HistoryActor::User,
        )
        .unwrap();
    assert_eq!(
        src.read().unwrap().read_file("equipment/good.equ"),
        b"[name]\n\t`Good`\n[minimum level]\n\t1\n[HP MAX]\n\t200\n[possible kiri protect]\n"
    );
    // stackable/potion.stk skipped by extension filter
    assert_eq!(
        src.read().unwrap().read_file("stackable/potion.stk"),
        b"[name]\n\t`Potion`\n[minimum level]\n\t50\n[HP MAX]\n\t100\n"
    );

    // Exclude extension mode
    let excl = Pipeline {
        extensions: "equ".into(),
        ext_mode: ExtFilterMode::Exclude,
        steps: vec![Rule {
            operation: Operation::Set,
            find: "[minimum level]".into(),
            value: "5".into(),
            ..Default::default()
        }],
    };
    let excl_plan = excl
        .prepare(
            &src,
            session.history.revision(),
            ["equipment/good.equ", "stackable/potion.stk"].into_iter(),
            &Cancellation::default(),
            None,
        )
        .unwrap();
    assert_eq!(excl_plan.rows.len(), 1);
    assert_eq!(excl_plan.rows[0].path, "stackable/potion.stk");

    // Presets JSON roundtrip
    let mut user_presets = presets::builtin_presets();
    for p in &mut user_presets {
        p.builtin = false;
    }
    let json = presets::serialize_presets_json(&user_presets);
    let parsed = presets::parse_presets_json(&json).unwrap();
    assert_eq!(parsed, user_presets);
}

#[test]
#[ignore = "real corpus audit; set ARAD_FORGE_EXTRA_PVFS and/or ARAD_FORGE_PVF_ROOT"]
fn real_corpus_syntax_and_batch_compatibility_audit() {
    use crate::core::text::EncodingChoice;
    use std::path::PathBuf;

    let mut pvf_paths: Vec<PathBuf> = Vec::new();
    if let Some(extra) = std::env::var_os("ARAD_FORGE_EXTRA_PVFS") {
        pvf_paths.extend(std::env::split_paths(&extra));
    }
    if let Some(root) = std::env::var_os("ARAD_FORGE_PVF_ROOT") {
        fn collect_pvfs(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect_pvfs(&path, out);
                } else if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("pvf"))
                {
                    out.push(path);
                }
            }
        }
        collect_pvfs(std::path::Path::new(&root), &mut pvf_paths);
    }
    pvf_paths.sort();
    pvf_paths.dedup();
    assert!(
        !pvf_paths.is_empty(),
        "set ARAD_FORGE_EXTRA_PVFS or ARAD_FORGE_PVF_ROOT"
    );

    let verify_save = std::env::var("ARAD_FORGE_VERIFY_SAVE").ok().as_deref() == Some("1");
    let mut opened = 0usize;
    let mut open_failures = Vec::new();
    let mut batch_tested = 0usize;
    let mut batch_failures = Vec::new();

    for (idx, path) in pvf_paths.iter().enumerate() {
        let label = format!(
            "case#{idx:02} ({})",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("pvf")
        );
        let source = match Source::open(path, EncodingChoice::Auto) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[OPEN-ERR] {label}: {e}");
                open_failures.push(format!("{label}: {e}"));
                continue;
            }
        };
        opened += 1;
        let kind = source.kind_label();
        let file_count = source.file_count();
        let editable_arc = source.can_edit();

        // Exercise tag-value & negation search across all formats (including 2006 Korean tags).
        let (target_tag, lvl_hits) = {
            let en = source.search(&query(SearchKind::Script, "[minimum level] >= 1"));
            if !en.hits.is_empty() {
                ("[minimum level]", en)
            } else {
                let kr = source.search(&query(SearchKind::Script, "[최소레벨] >= 1"));
                ("[최소레벨]", kr)
            }
        };
        let neg_hits = source.search(&query(SearchKind::Script, "![__probe_nonexistent_tag__]"));

        // Pick up to 5 editable .equ/.stk scripts for batch compilation + undo/redo,
        // plus up to 16 mixed scripts (.equ/.stk/.skl/.qst) to stress-test PVF syntax tokenization.
        let sample_paths: Vec<String> = if !lvl_hits.hits.is_empty() {
            lvl_hits
                .hits
                .iter()
                .filter(|h| h.path.ends_with(".equ") || h.path.ends_with(".stk"))
                .take(5)
                .map(|h| h.path.clone())
                .collect()
        } else {
            source
                .paths()
                .into_iter()
                .filter(|p| p.ends_with(".equ") || p.ends_with(".stk"))
                .take(5)
                .collect()
        };
        let syntax_samples: Vec<String> = source
            .paths()
            .into_iter()
            .filter(|p| {
                p.ends_with(".equ")
                    || p.ends_with(".stk")
                    || p.ends_with(".skl")
                    || p.ends_with(".qst")
            })
            .step_by((file_count / 20).max(1))
            .take(20)
            .collect();
        let mut syntax_scanned = 0usize;
        let mut syntax_notes = Vec::new();
        if !matches!(source, Source::Nkpi(_)) {
            let probe = Rule {
                operation: Operation::Delete,
                find: "[__probe_nonexistent_tag__]".into(),
                allow_paired: true,
                ..Default::default()
            };
            for p in &syntax_samples {
                if let Ok(entry) = read_entry(&source, p)
                    && let Some(text) = editable(&entry)
                {
                    syntax_scanned += 1;
                    if let Err(err) = probe.transform(text) {
                        syntax_notes.push(format!("{p}: {err}"));
                    }
                }
            }
        }

        let mut session = WorkspaceSession::for_cli(source, false);
        let shared = session.source_clone().unwrap();
        let mut ops_summary = String::from("no-equ");

        if editable_arc && !sample_paths.is_empty() {
            batch_tested += 1;
            let before: Vec<_> = {
                let g = shared.read().unwrap();
                sample_paths.iter().map(|p| g.read_file(p)).collect()
            };
            // Multi-step pipeline: Math (+1) on level tag + optional paired Delete of cool time
            let cool_tag = if target_tag == "[최소레벨]" {
                "[쿨타임]"
            } else {
                "[cool time]"
            };
            let pipe = Pipeline {
                steps: vec![
                    Rule {
                        operation: Operation::Math,
                        find: target_tag.into(),
                        math_op: MathOp::Add,
                        value: "1".into(),
                        ..Default::default()
                    },
                    Rule {
                        operation: Operation::Delete,
                        find: cool_tag.into(),
                        allow_paired: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
            let prep = pipe.prepare(
                &shared,
                session.history.revision(),
                sample_paths.iter().map(String::as_str),
                &Cancellation::default(),
                None,
            );
            match prep {
                Ok(plan) => {
                    if plan.failed > 0 {
                        let msg = format!(
                            "{label} [{kind}] pipeline failed={}: {:?}",
                            plan.failed,
                            plan.rows
                                .iter()
                                .filter(|r| !r.passed)
                                .map(|r| (&r.path, &r.diagnostics))
                                .collect::<Vec<_>>()
                        );
                        eprintln!("[BATCH-ERR] {msg}");
                        batch_failures.push(msg);
                    } else if let Some(batch) = plan.batch {
                        let changed_n = plan.rows.len();
                        session
                            .commit_batch(batch, "audit", HistoryActor::User)
                            .unwrap();
                        if verify_save {
                            let tmp = tempfile::tempdir().unwrap();
                            let out = tmp.path().join("saved.pvf");
                            let save_res = shared.write().unwrap().save_verified_new(&out, &[]);
                            if let Err(e) = save_res {
                                batch_failures.push(format!("{label} [{kind}] save failed: {e}"));
                            }
                        }
                        session
                            .checkout_history(session.history.manual_undo_target())
                            .unwrap();
                        let restored: Vec<_> = {
                            let g = shared.read().unwrap();
                            sample_paths.iter().map(|p| g.read_file(p)).collect()
                        };
                        if restored != before {
                            batch_failures.push(format!("{label} [{kind}] undo mismatch"));
                        }
                        ops_summary =
                            format!("pipe-ok(tag={target_tag},changed={changed_n},undo=ok)");
                    }
                }
                Err(e) if e.contains("没有可应用的变更") => {
                    ops_summary = "no-match-skipped".into();
                }
                Err(e) => {
                    let msg = format!("{label} [{kind}] prepare err: {e}");
                    eprintln!("[BATCH-ERR] {msg}");
                    batch_failures.push(msg);
                }
            }
        }
        if !syntax_notes.is_empty() {
            eprintln!(
                "[SYNTAX-WARN] {label} | {} warnings: {:?}",
                syntax_notes.len(),
                syntax_notes
            );
        }
        eprintln!(
            "[OK] {label} | {kind} | files={file_count} | edit={editable_arc} | tag={target_tag} lvl={} neg={} | scanned={syntax_scanned} | {ops_summary}",
            lvl_hits.hits.len(),
            neg_hits.hits.len()
        );
    }

    eprintln!(
        "=== AUDIT SUMMARY: total={} opened={} open_err={} batch_tested={} batch_err={} ===",
        pvf_paths.len(),
        opened,
        open_failures.len(),
        batch_tested,
        batch_failures.len()
    );
    assert!(
        batch_failures.is_empty(),
        "batch failures:\n{}",
        batch_failures.join("\n")
    );
}

#[test]
fn quest_batch_operations_pipeline_and_presets_roundtrip() {
    use crate::core::game_data::{
        ConditionKind as QCond, Detail, Document, QuestConditionData, RewardItem, View,
    };

    let q1_text = concat!(
        "#PVF_File\n",
        "[grade]\n`[epic]`\n",
        "[npc index]\n7\n",
        "[level]\n25\t30\n",
        "[pre required quest]\n10\n[/pre required quest]\n",
        "[name]\n`Q1`\n",
        "[type]\n`[seeking]`\n",
        "[sub type]\n-1\n",
        "[int data]\n0\t500\t101\t15\n[/int data]\n",
        "[reward type]\n`[item]`\n",
        "[reward int data]\n0\t1000\t102\t1\n[/reward int data]\n",
        "[monster reward item]\n500\t-1\t-1\t101\t1\t20\t15\n[/monster reward item]\n",
    );
    let q2_text = concat!(
        "#PVF_File\n",
        "[grade]\n`[daily]`\n",
        "[npc index]\n9\n",
        "[level]\n40\t45\n",
        "[name]\n`Q2`\n",
        "[type]\n`[hunt monster]`\n",
        "[sub type]\n-1\n",
        "[int data]\n12\t-1\t500\t10\n[/int data]\n",
        "[reward type]\n`[item]`\n",
        "[reward int data]\n102\t2\n[/reward int data]\n",
    );

    let mut table = StringTable::new(TextEncoding::UTF8);
    let _ = compile(
        &mut table,
        "#PVF_File\n[type]\n`[seeking]`\t`[meet npc]`\t`[hunt monster]`\n[sub type]\n-1\n[pre required quest]\n-1\n[/pre required quest]\n",
    )
    .unwrap();
    let q1_bin = compile(&mut table, q1_text).unwrap();
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[
        ("quest/q1.qst", &q1_bin),
        ("quest/q2.qst", q2_text.as_bytes()),
        ("equipment/skip.equ", b"[minimum level]\n30\n"),
        ("stringtable.bin", &table.create_string_table()),
    ]));
    let shared = session.source_clone().unwrap();
    let before_q1 = shared.read().unwrap().read_file("quest/q1.qst");
    let before_q2 = shared.read().unwrap().read_file("quest/q2.qst");

    // Multi-step pipeline: DropRate 100% + GoalCount 1 + ClearPrerequisites + AddFixedReward + Set [level] min=1
    let pipeline = Pipeline {
        steps: vec![
            Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::DropRate,
                value: "100".into(),
                ..Default::default()
            },
            Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::GoalCount,
                value: "1".into(),
                ..Default::default()
            },
            Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::ClearPrerequisites,
                ..Default::default()
            },
            Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::AddFixedReward,
                find: "999".into(),
                value: "3".into(),
                add_policy: AddPolicy::SkipExisting,
                ..Default::default()
            },
            Rule {
                operation: Operation::Set,
                set_mode: SetMode::Operand,
                target_index: 1,
                find: "[level]".into(),
                value: "1".into(),
                ..Default::default()
            },
        ],
        extensions: "qst".into(),
        ext_mode: ExtFilterMode::Keep,
    };

    let targets = ["quest/q1.qst", "quest/q2.qst", "equipment/skip.equ"];
    let plan = pipeline
        .prepare(
            &shared,
            session.history.revision(),
            targets.into_iter(),
            &Cancellation::default(),
            None,
        )
        .unwrap();
    assert_eq!(plan.failed, 0, "{:?}", plan.rows);
    assert_eq!(plan.rows.len(), 2);
    assert!(plan.diffs.contains_key("quest/q1.qst"));
    assert!(plan.diffs.contains_key("quest/q2.qst"));

    session
        .commit_batch(plan.batch.unwrap(), "quest batch", HistoryActor::User)
        .unwrap();
    {
        let g = shared.read().unwrap();
        let Detail::Quest(q1) = Document::load(&g, "quest/q1.qst", View::Quest)
            .unwrap()
            .detail
        else {
            panic!()
        };
        assert_eq!(q1.drops[0].rate, 100);
        assert!(q1.prerequisites.is_empty());
        assert_eq!(q1.min_level, Some(1));
        assert_eq!(q1.max_level, Some(30));
        // Gold requirement (item_id == 0) preserved at 500, item count set to 1.
        assert_eq!(
            q1.condition.data,
            QuestConditionData::Seeking(vec![
                crate::core::game_data::SeekingGoal {
                    item_id: 0,
                    count: 500
                },
                crate::core::game_data::SeekingGoal {
                    item_id: 101,
                    count: 1
                },
            ])
        );
        assert!(
            q1.rewards
                .fixed
                .contains(&RewardItem::Item { id: 999, count: 3 })
        );

        let Detail::Quest(q2) = Document::load(&g, "quest/q2.qst", View::Quest)
            .unwrap()
            .detail
        else {
            panic!()
        };
        assert_eq!(q2.min_level, Some(1));
        match &q2.condition.data {
            QuestConditionData::HuntMonster(goals) => assert_eq!(goals[0].count, 1),
            other => panic!("unexpected {other:?}"),
        }
    }

    // Also verify ConvertToMeetNpc
    let meet_plan = Rule {
        operation: Operation::Quest,
        quest_op: QuestBatchOp::ConvertToMeetNpc,
        ..Default::default()
    }
    .prepare(
        &shared,
        session.history.revision(),
        ["quest/q1.qst", "quest/q2.qst"].into_iter(),
        &Cancellation::default(),
    )
    .unwrap();
    assert_eq!(meet_plan.failed, 0);
    assert_eq!(meet_plan.rows.len(), 2);
    session
        .commit_batch(meet_plan.batch.unwrap(), "meet npc", HistoryActor::User)
        .unwrap();
    {
        let g = shared.read().unwrap();
        let Detail::Quest(q1) = Document::load(&g, "quest/q1.qst", View::Quest)
            .unwrap()
            .detail
        else {
            panic!()
        };
        assert_eq!(q1.condition.kind, QCond::MeetNpc);
        assert_eq!(
            q1.condition.data,
            QuestConditionData::MeetNpc {
                npc_id: 7,
                extra: None
            }
        );
    }

    // Undo back to 0 restores both binary and text files byte-for-byte
    session.checkout_history(0).unwrap();
    assert_eq!(shared.read().unwrap().read_file("quest/q1.qst"), before_q1);
    assert_eq!(shared.read().unwrap().read_file("quest/q2.qst"), before_q2);

    // Preset JSON roundtrip with Quest operation
    let preset = BatchPreset {
        name: "自定义任务宏".into(),
        builtin: false,
        extensions: "qst".into(),
        ext_mode: ExtFilterMode::Keep,
        steps: pipeline.steps,
    };
    let json = presets::serialize_presets_json(std::slice::from_ref(&preset));
    let parsed = presets::parse_presets_json(&json).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, preset.name);
    assert_eq!(parsed[0].steps.len(), preset.steps.len());
    assert_eq!(parsed[0].steps[0].operation, Operation::Quest);
    assert_eq!(parsed[0].steps[0].quest_op, QuestBatchOp::DropRate);
    assert_eq!(parsed[0].steps[3].quest_op, QuestBatchOp::AddFixedReward);
}

#[test]
#[ignore = "requires ARAD_FORGE_BENCH_PVFS (path-separated PVF list)"]
fn real_corpus_perf_benchmark() {
    use crate::core::{game_data::GameIndex, text::EncodingChoice};
    use std::time::Instant;

    let raw = std::env::var_os("ARAD_FORGE_BENCH_PVFS").expect("set ARAD_FORGE_BENCH_PVFS");
    let paths: Vec<std::path::PathBuf> = std::env::split_paths(&raw).collect();
    assert!(!paths.is_empty());

    for (idx, pvf) in paths.iter().enumerate() {
        let name = pvf
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("pvf");
        let fname = pvf.file_name().and_then(|n| n.to_str()).unwrap_or("pvf");
        let t_open = Instant::now();
        let source = Source::open(pvf, EncodingChoice::Auto).unwrap();
        let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
        let kind = source.kind_label();

        let t_idx = Instant::now();
        let index = GameIndex::build(&source);
        let idx_ms = t_idx.elapsed().as_secs_f64() * 1000.0;

        let equ_paths: Vec<String> = source
            .paths()
            .into_iter()
            .filter(|p| p.ends_with(".equ"))
            .take(5000)
            .collect();
        let qst_paths: Vec<String> = source
            .paths()
            .into_iter()
            .filter(|p| p.ends_with(".qst"))
            .collect();

        let session = WorkspaceSession::for_cli(source, false);
        let shared = session.source_clone().unwrap();
        let rev = session.history.revision();

        // Bench 1: single-step Set on up to 5000 .equ
        let set_pipe = Pipeline {
            steps: vec![Rule {
                operation: Operation::Set,
                find: "[attach type]".into(),
                value: "`[free]`".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let t1 = Instant::now();
        let p1 = set_pipe
            .prepare(
                &shared,
                rev,
                equ_paths.iter().map(String::as_str),
                &Cancellation::default(),
                None,
            )
            .unwrap();
        let ms1 = t1.elapsed().as_secs_f64() * 1000.0;

        // Bench 2: 3-step equipment macro on up to 5000 .equ
        let eq_macro = Pipeline {
            steps: vec![
                Rule {
                    operation: Operation::Set,
                    find: "[attach type]".into(),
                    value: "`[free]`".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Math,
                    find: "[minimum level]".into(),
                    math_op: MathOp::Add,
                    value: "1".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Add,
                    find: "[usable job]".into(),
                    value: "`[all]`".into(),
                    add_policy: AddPolicy::SkipExisting,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let t2 = Instant::now();
        let p2 = eq_macro
            .prepare(
                &shared,
                rev,
                equ_paths.iter().map(String::as_str),
                &Cancellation::default(),
                None,
            )
            .unwrap();
        let ms2 = t2.elapsed().as_secs_f64() * 1000.0;

        // Bench 3: 3-step quest macro on all .qst
        let q_macro = Pipeline {
            steps: vec![
                Rule {
                    operation: Operation::Quest,
                    quest_op: QuestBatchOp::DropRate,
                    value: "100".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Quest,
                    quest_op: QuestBatchOp::GoalCount,
                    value: "1".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Quest,
                    quest_op: QuestBatchOp::ClearPrerequisites,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let t3 = Instant::now();
        let p3 = q_macro
            .prepare(
                &shared,
                rev,
                qst_paths.iter().map(String::as_str),
                &Cancellation::default(),
                None,
            )
            .unwrap();
        let ms3 = t3.elapsed().as_secs_f64() * 1000.0;

        println!(
            "BENCH[{idx}] {name}/{fname} ({kind}): open={open_ms:.1}ms index={idx_ms:.1}ms (items={} quests={} shops={}) | set_equ({}): {ms1:.1}ms (mod={} skip={} fail={}) | eq3({}): {ms2:.1}ms (mod={} skip={} fail={}) | qst3({}): {ms3:.1}ms (mod={} skip={} fail={})",
            index.items.len(),
            index.quests.len(),
            index.shops.len(),
            equ_paths.len(),
            p1.rows.len(),
            p1.skipped,
            p1.failed,
            equ_paths.len(),
            p2.rows.len(),
            p2.skipped,
            p2.failed,
            qst_paths.len(),
            p3.rows.len(),
            p3.skipped,
            p3.failed,
        );
    }
}

#[test]
#[ignore = "requires ARAD_FORGE_BENCH_PVFS (path-separated PVF list)"]
fn real_corpus_partial_quest_diagnostic() {
    use crate::core::{
        archive::DecompileMode,
        game_data::{Detail, Document, GameIndex, View},
        text::EncodingChoice,
    };
    use std::collections::BTreeMap;

    let raw = std::env::var_os("ARAD_FORGE_BENCH_PVFS").expect("set ARAD_FORGE_BENCH_PVFS");
    let paths: Vec<std::path::PathBuf> = std::env::split_paths(&raw).collect();

    for (idx, pvf) in paths.iter().enumerate() {
        let fname = pvf.file_name().and_then(|n| n.to_str()).unwrap_or("pvf");
        let source = Source::open(pvf, EncodingChoice::Auto).unwrap();
        let index = GameIndex::build(&source);
        let mut total = 0usize;
        let mut partial = 0usize;
        let mut by_key: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for e in &index.quests {
            if source.entry_size(&e.path) == Some(0) {
                continue;
            }
            let Ok(doc) = Document::load(&source, &e.path, View::Quest) else {
                continue;
            };
            let Detail::Quest(q) = doc.detail else {
                continue;
            };
            total += 1;
            if !q.partial {
                continue;
            }
            partial += 1;
            let key = format!(
                "cond={:?}(raw='{}',edit={}) rew={:?}(raw='{}',edit={}) grade='{}'",
                q.condition.kind,
                q.condition.raw_type,
                q.condition.editable,
                q.rewards.kind,
                q.rewards.raw_type,
                q.rewards.editable,
                q.grade,
            );
            by_key
                .entry(key)
                .and_modify(|(c, _)| *c += 1)
                .or_insert_with(|| {
                    let snippet = match source.render(&e.path, DecompileMode::Structured, false) {
                        Rendered::Script { text, .. } | Rendered::Text { text, .. } => text
                            .lines()
                            .filter(|l| {
                                let t = l.trim();
                                t.starts_with('[')
                                    || t.starts_with('`')
                                    || t.chars()
                                        .next()
                                        .is_some_and(|c| c.is_ascii_digit() || c == '-')
                            })
                            .take(18)
                            .collect::<Vec<_>>()
                            .join(" | "),
                        _ => String::new(),
                    };
                    (1, format!("{} :: {}", e.path, snippet))
                });
        }
        println!("PARTIAL[{idx}] {fname}: partial={partial}/{total}");
        let mut sorted: Vec<_> = by_key.into_iter().collect();
        sorted.sort_by_key(|a| std::cmp::Reverse(a.1.0));
        for (k, (cnt, sample)) in sorted.into_iter().take(15) {
            println!("  x{cnt:<4} {k}");
            println!("       sample: {sample}");
        }
    }
}

#[test]
fn batch_review_regressions_rules_and_multistep_pipeline() {
    use crate::core::archive::classic::ClassicPack;
    use crate::core::text::TextEncoding;
    use crate::service::HistoryKind;

    // 1. Reject non-integer inside explicit numeric token `{3=`abc`}`.
    let bad_explicit = Rule {
        operation: Operation::Set,
        find: "[custom]".into(),
        value: "{3=`abc`}".into(),
        ..Default::default()
    };
    assert!(bad_explicit.compile().is_err());

    // 2. Scientific notation float Math (`1e-5` * 2 = `0.00002` / `2e-5`).
    let sci_math = Rule {
        operation: Operation::Math,
        find: "[rate]".into(),
        math_op: MathOp::Mul,
        value: "2".into(),
        ..Default::default()
    };
    let sci_out = sci_math
        .transform("[rate]\n\t1e-5\n")
        .unwrap()
        .expect("scientific float should be transformed");
    assert!(sci_out.contains("0.00002") || sci_out.contains("2e-5"));

    // 3. Quote-aware `indent_multiline`: continuation line inside backtick string must NOT be indented.
    let add_multi = Rule {
        operation: Operation::Add,
        find: "[explain]".into(),
        value: "`line1\nline2`".into(),
        ..Default::default()
    };
    let added = add_multi.transform("[name]\n\t`A`\n").unwrap().unwrap();
    assert!(added.contains("\t`line1\nline2`\n"), "got: {added:?}");

    // 4. Nested child tag `Math` must not mutate child tag operands, and paired `Delete` (`!clean_block`)
    // must delete the whole `[outer]...[/outer]` range without orphaning `[child]`.
    let nested_src = "[outer]\n\t10\n\t[child]\n\t\t20\n\t[/child]\n[/outer] // note\n";
    let math_outer = Rule {
        operation: Operation::Math,
        find: "[outer]".into(),
        math_op: MathOp::Add,
        value: "5".into(),
        allow_paired: true,
        ..Default::default()
    };
    let math_res = math_outer.transform(nested_src).unwrap().unwrap();
    assert!(math_res.contains("\t15\n") && math_res.contains("\t\t20\n"));

    let del_outer = Rule {
        operation: Operation::Delete,
        find: "[outer]".into(),
        allow_paired: true,
        ..Default::default()
    };
    let del_res = del_outer.transform(nested_src).unwrap().unwrap();
    assert!(!del_res.contains("[child]") && del_res.contains("// note"));

    // 5. `ReplaceRule` CRLF pattern matches LF file, and preserves untouched mixed EOLs.
    let crlf_find = Rule {
        operation: Operation::Replace,
        find: "a\r\nb".into(),
        value: "x\r\ny".into(),
        case_sensitive: true,
        ..Default::default()
    };
    assert_eq!(crlf_find.transform("a\nb\n").unwrap().unwrap(), "x\ny\n");
    let mixed_target = "keep1\r\na\nb\nkeep2\n";
    let mixed_out = crlf_find.transform(mixed_target).unwrap().unwrap();
    assert!(mixed_out.starts_with("keep1\r\n") && mixed_out.ends_with("\nkeep2\n"));

    // 6. `!=` condition uses SectionEval (all typed values must satisfy `!=`, not `.any`).
    let del_ne = Rule {
        operation: Operation::Delete,
        find: "[usable job]".into(),
        allow_paired: true,
        condition: RuleCondition {
            kind: ConditionKind::Ne,
            value: "`[swordman]`".into(),
            max_value: String::new(),
        },
        ..Default::default()
    };
    assert!(
        del_ne
            .transform("[usable job]\n\t`[swordman]`\n\t`[fighter]`\n[/usable job]\n")
            .unwrap()
            .is_none()
    );

    // 7. Multi-step `Text -> SkippedQuest -> ActiveQuest` pipeline + `ScriptEdit` history kind.
    let q_src = concat!(
        "[grade]\n\t`[epic]`\n",
        "[npc index]\n\t7\n",
        "[level]\n\t10\t99\n",
        "[pre required quest]\n\t11\n[/pre required quest]\n",
        "[type]\n\t`[seeking]`\n",
        "[int data]\n\t101\t5\n[/int data]\n",
        "[reward type]\n\t`[item]`\n",
        "[reward int data]\n\t102\t1\n[/reward int data]\n",
    );
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        0x81a7_9011,
        TextEncoding::UTF8,
        &[
            ("quest/quest.lst", b"1 `q1.qst`\n"),
            ("quest/q1.qst", q_src.as_bytes()),
        ],
    )));
    let shared = session.source_clone().unwrap();
    let pipe = Pipeline {
        steps: vec![
            Rule {
                operation: Operation::Set,
                find: "[npc index]".into(),
                value: "8".into(),
                ..Default::default()
            },
            // Skipped quest step (no drops present)
            Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::DropRate,
                value: "100".into(),
                ..Default::default()
            },
            // Active quest step
            Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::GoalCount,
                value: "1".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let plan = pipe
        .prepare(
            &shared,
            session.history.revision(),
            ["quest/q1.qst"].into_iter(),
            &Cancellation::default(),
            None,
        )
        .unwrap();
    assert_eq!(plan.failed, 0);
    assert_eq!(plan.rows.len(), 1);
    assert_ne!(plan.rows[0].kind, HistoryKind::RawImport);
    session
        .commit_batch(plan.batch.unwrap(), "multi-step quest", HistoryActor::User)
        .unwrap();
    let updated = String::from_utf8(shared.read().unwrap().read_file("quest/q1.qst")).unwrap();
    assert!(updated.contains("\t8\n") && updated.contains("101\t1"));
}

#[test]
fn nkpi_batch_handles_i64_pairs_and_new_string_literals() {
    use super::nkpi::{NkpiLookup, NkpiPoolSource, apply_nkpi_rule};

    struct MockPool(Vec<String>);
    impl NkpiPoolSource for MockPool {
        fn resolve_string(&self, id: i32) -> String {
            self.0.get(id as usize).cloned().unwrap_or_default()
        }
        fn lookup_existing_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Option<i32>> {
            queries
                .iter()
                .map(|(q, ic)| {
                    self.0
                        .iter()
                        .position(|s| {
                            if *ic {
                                s.eq_ignore_ascii_case(q)
                            } else {
                                s == q
                            }
                        })
                        .map(|i| i as i32)
                })
                .collect()
        }
        fn lookup_all_matching_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Vec<i32>> {
            queries
                .iter()
                .map(|(q, ic)| {
                    self.0
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| {
                            if *ic {
                                s.eq_ignore_ascii_case(q)
                            } else {
                                s == q
                            }
                        })
                        .map(|(i, _)| i as i32)
                        .collect()
                })
                .collect()
        }
    }

    let pool = MockPool(vec!["[price]".into(), "[name]".into(), "old".into()]);
    let big: i64 = 5_000_000_000;
    let hi = (big >> 32) as i32;
    let lo = big as i32;
    let src = format!("#NKPI_Tokens none\n3\t0\n9\t{hi}\n9\t{lo}\n3\t1\n6\t2\n");

    // 1. Math Add on i64 pair preserves 64-bit precision
    let math_rule = Rule {
        operation: Operation::Math,
        find: "[price]".into(),
        math_op: MathOp::Add,
        value: "100".into(),
        ..Default::default()
    }
    .compile()
    .unwrap();
    let cache = NkpiLookup::prewarm(&pool, std::slice::from_ref(&math_rule));
    let mut lookup = NkpiLookup::new_shared(&pool, &cache);
    let after_math = apply_nkpi_rule(&math_rule, &src, &mut lookup)
        .unwrap()
        .unwrap();
    assert!(after_math.contains("i64=5000000100"), "got: {after_math}");

    // 2. Set Single on i64 pair replaces both slots without orphaning op 9
    let set_i64 = Rule {
        operation: Operation::Set,
        find: "[price]".into(),
        value: "123456".into(),
        ..Default::default()
    }
    .compile()
    .unwrap();
    let cache2 = NkpiLookup::prewarm(&pool, std::slice::from_ref(&set_i64));
    let mut lookup2 = NkpiLookup::new_shared(&pool, &cache2);
    let after_set = apply_nkpi_rule(&set_i64, &src, &mut lookup2)
        .unwrap()
        .unwrap();
    assert!(after_set.contains("i64=123456"), "got: {after_set}");

    // 3. Set with a new string not in pool emits a quoted literal for compiler interning
    let set_new_str = Rule {
        operation: Operation::Set,
        find: "[name]".into(),
        value: "`brand_new_name`".into(),
        ..Default::default()
    }
    .compile()
    .unwrap();
    let cache3 = NkpiLookup::prewarm(&pool, std::slice::from_ref(&set_new_str));
    let mut lookup3 = NkpiLookup::new_shared(&pool, &cache3);
    let after_str = apply_nkpi_rule(&set_new_str, &src, &mut lookup3)
        .unwrap()
        .unwrap();
    assert!(
        after_str.contains("6\t\"brand_new_name\""),
        "got: {after_str}"
    );
}

#[test]
fn dir_import_creates_missing_ui_scripts_binary_files_and_updates_existing_atomically() {
    use crate::core::catalog::dict::is_classic_script_magic;
    use crate::service::HistoryKind;

    let mut table = StringTable::new(TextEncoding::UTF8);
    let benefit = compile(&mut table, "#PVF_File\n[name]\n\t`Benefit`\n").unwrap();
    let playtime = compile(&mut table, "#PVF_File\n[name]\n\t`Playtime`\n").unwrap();
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[
        ("ui/event/pcbang/pcbangbenefitlist.ui", &benefit),
        ("ui/event/pcbang/pcbangdata_evt_playtime.ui", &playtime),
        ("stringtable.bin", &table.create_string_table()),
    ]));
    let src = session.source_clone().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let missing_ui = dir.path().join("PCBangData_Evt_Daily_Reward.ui");
    std::fs::write(
        &missing_ui,
        "\u{feff}#PVF_File\r\n[name]\r\n\t`Daily Reward`\r\n",
    )
    .unwrap();
    let plain_ui = dir.path().join("plain_note.ui");
    std::fs::write(&plain_ui, "[ui controls]\n\t`banner`\n").unwrap();
    let raw_bin = dir.path().join("extra.bin");
    std::fs::write(&raw_bin, [0x00, 0xFF, 0x10, 0x20]).unwrap();
    let existing_ui = dir.path().join("pcbangdata_evt_playtime.ui");
    std::fs::write(
        &existing_ui,
        "#PVF_File\r\n[name]\r\n\t`Updated Playtime`\r\n",
    )
    .unwrap();

    let import = DirImport {
        dir: "ui/event/pcbang".into(),
        files: vec![missing_ui, plain_ui, raw_bin, existing_ui],
    };
    let rev = session.history.revision();
    let plan = import.import(&src, rev, &Cancellation::default()).unwrap();
    assert_eq!((plan.failed, plan.skipped, plan.rows.len()), (0, 0, 4));
    assert_eq!(
        plan.rows
            .iter()
            .filter(|r| r.kind == HistoryKind::FileCreate)
            .count(),
        3
    );
    assert!(
        plan.diffs
            .contains_key("ui/event/pcbang/pcbangdata_evt_daily_reward.ui")
    );
    assert!(
        src.read()
            .unwrap()
            .entry_size("ui/event/pcbang/pcbangdata_evt_daily_reward.ui")
            .is_none()
    );

    session
        .commit_batch(plan.batch.unwrap(), "导入预览", HistoryActor::User)
        .unwrap();

    {
        let guard = src.read().unwrap();
        let compiled_bytes = guard.read_file("ui/event/pcbang/pcbangdata_evt_daily_reward.ui");
        assert!(
            is_classic_script_magic(&compiled_bytes),
            "compiled .ui with #PVF_File header must store Classic binary script bytes"
        );
        let Rendered::Script { text, .. } = guard.render(
            "ui/event/pcbang/pcbangdata_evt_daily_reward.ui",
            DecompileMode::Structured,
            false,
        ) else {
            panic!("expected compiled script rendering for imported .ui");
        };
        assert!(text.contains("Daily Reward"), "{text}");

        assert_eq!(
            guard.read_file("ui/event/pcbang/plain_note.ui"),
            b"[ui controls]\n\t`banner`\n"
        );
        assert_eq!(
            guard.read_file("ui/event/pcbang/extra.bin"),
            [0x00, 0xFF, 0x10, 0x20]
        );
        assert_eq!(
            guard
                .script_name("ui/event/pcbang/pcbangdata_evt_playtime.ui")
                .as_deref(),
            Some("Updated Playtime")
        );
    }
    assert_eq!(
        session
            .tree
            .as_ref()
            .and_then(|t| t.recursive_file_count("ui/event/pcbang")),
        Some(5)
    );

    // Undo restores the folder back to 2 files and original playtime bytes.
    session
        .checkout_history(session.history.manual_undo_target())
        .unwrap();
    {
        let guard = src.read().unwrap();
        assert!(
            guard
                .entry_size("ui/event/pcbang/pcbangdata_evt_daily_reward.ui")
                .is_none()
        );
        assert!(guard.entry_size("ui/event/pcbang/plain_note.ui").is_none());
        assert!(guard.entry_size("ui/event/pcbang/extra.bin").is_none());
        assert_eq!(
            guard.read_file("ui/event/pcbang/pcbangdata_evt_playtime.ui"),
            playtime
        );
    }
    assert_eq!(
        session
            .tree
            .as_ref()
            .and_then(|t| t.recursive_file_count("ui/event/pcbang")),
        Some(2)
    );

    // Redo restores all newly created and updated files.
    session
        .checkout_history(session.history.manual_redo_target())
        .unwrap();
    assert_eq!(
        session
            .tree
            .as_ref()
            .and_then(|t| t.recursive_file_count("ui/event/pcbang")),
        Some(5)
    );
    assert!(
        src.read()
            .unwrap()
            .entry_size("ui/event/pcbang/pcbangdata_evt_daily_reward.ui")
            .is_some()
    );
}

#[test]
fn dir_import_rejects_empty_duplicate_and_reserved_targets() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[("pcbang/a.ui", b"[ui]\n"), ("a.ui", b"[ui]\n")]));
    let src = session.source_clone().unwrap();
    let rev = session.history.revision();

    let empty = DirImport {
        dir: "pcbang".into(),
        files: Vec::new(),
    };
    assert!(empty.import(&src, rev, &Cancellation::default()).is_err());

    let dir = tempfile::tempdir().unwrap();
    let sub1 = dir.path().join("s1");
    let sub2 = dir.path().join("s2");
    std::fs::create_dir_all(&sub1).unwrap();
    std::fs::create_dir_all(&sub2).unwrap();
    let f1 = sub1.join("Dup.ui");
    let f2 = sub2.join("dup.ui");
    std::fs::write(&f1, "[ui]\n1\n").unwrap();
    std::fs::write(&f2, "[ui]\n2\n").unwrap();
    let dup = DirImport {
        dir: "pcbang".into(),
        files: vec![f1, f2],
    };
    let err = dup
        .import(&src, rev, &Cancellation::default())
        .err()
        .unwrap();
    assert!(err.contains("同名目标路径"), "{err}");

    let reserved = dir.path().join("stringtable.bin");
    std::fs::write(&reserved, [1, 2, 3]).unwrap();
    let root_import = DirImport {
        dir: String::new(),
        files: vec![reserved],
    };
    let err = root_import
        .import(&src, rev, &Cancellation::default())
        .err()
        .unwrap();
    assert!(err.contains("stringtable.bin"), "{err}");

    let padded = dir.path().join(" a.ui");
    std::fs::write(&padded, "[ui]\n3\n").unwrap();
    let err = DirImport {
        dir: String::new(),
        files: vec![padded],
    }
    .import(&src, rev, &Cancellation::default())
    .err()
    .unwrap();
    assert!(err.contains("首尾空白"), "{err}");
    assert_eq!(src.read().unwrap().read_file("a.ui"), b"[ui]\n");
}

#[test]
fn dir_import_plain_classic_without_stringtable_keeps_plain_text_and_saves() {
    use crate::core::catalog::dict::is_classic_script_magic;
    use crate::core::text::EncodingChoice;

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source(&[("pcbang/exist.ui", b"[name]\r\n`Exist`\r\n")]));
    let src = session.source_clone().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let new_ui = dir.path().join("daily.ui");
    std::fs::write(&new_ui, "#PVF_File\r\n[name]\r\n\t`Daily`\r\n").unwrap();

    let import = DirImport {
        dir: "pcbang".into(),
        files: vec![new_ui],
    };
    let plan = import
        .import(&src, session.history.revision(), &Cancellation::default())
        .unwrap();
    session
        .commit_batch(plan.batch.unwrap(), "导入预览", HistoryActor::User)
        .unwrap();

    let out = dir.path().join("plain_saved.pvf");
    {
        let mut guard = src.write().unwrap();
        let bytes = guard.read_file("pcbang/daily.ui");
        assert!(
            !is_classic_script_magic(&bytes),
            "plain-text Classic PVF without stringtable.bin must not emit 0xB0 0xD0 compiled bytes"
        );
        assert_eq!(bytes, b"#PVF_File\r\n[name]\r\n\t`Daily`\r\n");
        if let Source::Classic(pack) = &*guard {
            assert!(!pack.strtable.updated);
        }
        guard.save_verified_new(&out, &[]).unwrap();
    }
    let reopened = Source::open(&out, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert_eq!(
        reopened.read_file("pcbang/daily.ui"),
        b"#PVF_File\r\n[name]\r\n\t`Daily`\r\n"
    );
}

#[test]
fn dir_import_supports_legacy_script_pack_create_update_save_and_undo() {
    use crate::core::archive::jp2006::synthetic_script_pack_bytes;
    use crate::core::text::EncodingChoice;

    let dir = tempfile::tempdir().unwrap();
    let in_pvf = dir.path().join("legacy.pvf");
    let out_pvf = dir.path().join("legacy_out.pvf");
    std::fs::write(
        &in_pvf,
        synthetic_script_pack_bytes(&[("pcbang/exist.ui", b"[name]\r\n`Old`\r\n")], 0),
    )
    .unwrap();

    let opened = Source::open(&in_pvf, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert!(opened.can_edit_tree());
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(opened);
    let src = session.source_clone().unwrap();

    let updated = dir.path().join("exist.ui");
    let created = dir.path().join("missing.ui");
    std::fs::write(&updated, "[name]\r\n`New`\r\n").unwrap();
    std::fs::write(&created, "[ui controls]\r\n\t`daily`\r\n").unwrap();

    let import = DirImport {
        dir: "pcbang".into(),
        files: vec![updated, created],
    };
    let plan = import
        .import(&src, session.history.revision(), &Cancellation::default())
        .unwrap();
    assert_eq!((plan.failed, plan.rows.len()), (0, 2));
    session
        .commit_batch(plan.batch.unwrap(), "导入预览", HistoryActor::User)
        .unwrap();
    assert_eq!(
        src.read().unwrap().read_file("pcbang/exist.ui"),
        b"[name]\r\n`New`\r\n"
    );
    assert_eq!(
        src.read().unwrap().read_file("pcbang/missing.ui"),
        b"[ui controls]\r\n\t`daily`\r\n"
    );

    src.write()
        .unwrap()
        .save_verified_new(&out_pvf, &[])
        .unwrap();
    let reopened = Source::open(&out_pvf, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert_eq!(
        reopened.read_file("pcbang/missing.ui"),
        b"[ui controls]\r\n\t`daily`\r\n"
    );

    session
        .checkout_history(session.history.manual_undo_target())
        .unwrap();
    assert!(
        src.read()
            .unwrap()
            .entry_size("pcbang/missing.ui")
            .is_none()
    );
    assert_eq!(
        src.read().unwrap().read_file("pcbang/exist.ui"),
        b"[name]\r\n`Old`\r\n"
    );
}

#[test]
fn dir_import_on_nkpi_creates_missing_and_updates_existing_with_hash_save_and_undo() {
    use std::io::Write;

    use flate2::{Compression, write::ZlibEncoder};

    use crate::core::archive::lcg;
    use crate::core::archive::nkpi::archive::build_nkpi_hash_block;
    use crate::core::archive::nkpi::wide_pool::WideStringPool;
    use crate::core::text::EncodingChoice;

    fn compress(raw: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        encoder.finish().unwrap()
    }
    // Keep a pre-existing, noncanonical .lst path. Only newly introduced
    // bad paths should be rejected when importing a compatible script.
    let mut str_a = b"\0pcbang\0".to_vec();
    let dir_id = 2i32;
    let legacy_id = (str_a.len() * 2) as i32;
    str_a.extend_from_slice(b"pcbang/legacy.ui\0");
    let mut registry = vec![5];
    registry.extend(legacy_id.to_le_bytes());
    let files: &[(&str, &str, u32, &[u8])] = &[
        ("pcbang", "index.lst", 1, &registry),
        ("pcbang", "play.ui", 1, &[1, 7, 0, 0, 0]),
        ("pcbang", "note.txt", 3, &[255, 254, b'a', 0, 0, 0]),
    ];
    let mut rows = Vec::new();
    let mut group = Vec::new();
    let mut hash_pairs = Vec::new();
    for &(_, name, kind, bytes) in files {
        let name_id = (str_a.len() * 2) as i32;
        str_a.extend_from_slice(name.as_bytes());
        str_a.push(0);
        hash_pairs.push((name_id, dir_id));
        for field in [
            name_id as u32,
            dir_id as u32,
            0,
            group.len() as u32,
            bytes.len() as u32,
            kind,
        ] {
            rows.extend(field.to_le_bytes());
        }
        group.extend_from_slice(bytes);
    }
    let hash_block = build_nkpi_hash_block(
        &hash_pairs,
        &str_a,
        &WideStringPool::empty(),
        TextEncoding::UTF8,
        |buf| {
            lcg::core(buf, lcg::MAGIC_MAIN, lcg::seed_from_key("HASH"));
        },
    )
    .unwrap();
    let pool = lcg::transform(
        &compress(&str_a),
        lcg::MAGIC_ALT,
        lcg::seed_from_key("sTrA"),
    );
    let body = lcg::transform(
        &compress(&group),
        lcg::MAGIC_MAIN,
        lcg::seed_from_key("BodY"),
    );
    let mut header = [0; 48];
    header[..4].copy_from_slice(b"nkpi");
    for (offset, size) in [
        (24, files.len()),
        (32, body.len()),
        (36, 1),
        (40, hash_block.len()),
        (44, pool.len() + 16),
    ] {
        header[offset..offset + 4].copy_from_slice(&(size as u32).to_le_bytes());
    }
    let mut raw = lcg::transform(&header, lcg::MAGIC_MAIN, lcg::seed_from_key("HeaD"));
    raw.extend(rows);
    raw.extend(hash_block);
    let mask = 0xaa74_472e;
    for word in [
        0x9a82_f037,
        mask,
        mask ^ pool.len() as u32,
        pool.len() as u32 ^ str_a.len() as u32,
    ] {
        raw.extend(word.to_le_bytes());
    }
    raw.extend(pool);
    let sizes = [
        (body.len() as u32).to_le_bytes(),
        (group.len() as u32).to_le_bytes(),
    ]
    .concat();
    raw.extend(lcg::transform(
        &sizes,
        lcg::MAGIC_MAIN,
        lcg::seed_from_key("GRPI"),
    ));
    raw.extend(body);

    let dir = tempfile::tempdir().unwrap();
    let pvf = dir.path().join("nkpi.pvf");
    let out_pvf = dir.path().join("nkpi_saved.pvf");
    std::fs::write(&pvf, raw).unwrap();
    let opened = Source::open(&pvf, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert!(opened.can_edit());
    assert!(opened.can_edit_tree());
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(opened);
    let src = session.source_clone().unwrap();

    let path = "pcbang/index.lst";
    let file = dir.path().join("index.lst");
    let before = session.select_file(path).unwrap().text;
    let import = DirImport {
        dir: "pcbang".into(),
        files: vec![file.clone()],
    };
    std::fs::write(&file, format!("\u{feff}{before}\r\n[extra]\r\n42")).unwrap();
    let plan = import
        .import(&src, session.history.revision(), &Cancellation::default())
        .unwrap();
    assert_eq!(plan.diffs[path].before, before);
    assert_eq!(plan.failed, 0, "{:?}", plan.rows[0].diagnostics);
    session
        .commit_batch(plan.batch.unwrap(), "import", HistoryActor::User)
        .unwrap();
    assert!(
        session
            .refresh_selected_file()
            .unwrap()
            .text
            .contains("[extra]")
    );
    session.checkout_history(0).unwrap();
    assert_eq!(src.read().unwrap().read_file(path), registry);
    std::fs::write(&file, format!("{before}\n`pcbang/invalid.ui`\n")).unwrap();
    let invalid = import
        .import(&src, session.history.revision(), &Cancellation::default())
        .unwrap();
    assert_eq!(invalid.failed, 1);
    assert_eq!(src.read().unwrap().read_file(path), registry);

    // Import BOTH new files (#NKPI_Tokens, #PVF_File with BOM & string literal, UTF-8 text)
    // AND updated existing files (#NKPI_Tokens with BOM + UTF-16LE text) in one batch.
    let daily = dir.path().join("daily.ui");
    let compat = dir.path().join("compat.ui");
    let readme = dir.path().join("readme.txt");
    let play = dir.path().join("play.ui");
    let note = dir.path().join("note.txt");
    std::fs::write(&daily, "#NKPI_Tokens none\n1\t9\n").unwrap();
    std::fs::write(&compat, "\u{feff}#PVF_File\n[name]\n\t`DailyEvent`\n").unwrap();
    std::fs::write(&readme, "new note").unwrap();
    std::fs::write(&play, "\u{feff}#NKPI_Tokens none\n1\t42\n").unwrap();
    std::fs::write(&note, "updated").unwrap();

    let plan = DirImport {
        dir: "pcbang".into(),
        files: vec![daily, compat, readme, play, note],
    }
    .import(&src, session.history.revision(), &Cancellation::default())
    .unwrap();
    assert_eq!((plan.failed, plan.rows.len()), (0, 5));
    session
        .commit_batch(plan.batch.unwrap(), "导入预览", HistoryActor::User)
        .unwrap();
    assert_eq!(
        src.read().unwrap().read_file("pcbang/daily.ui"),
        [1, 9, 0, 0, 0]
    );
    assert_eq!(
        src.read().unwrap().read_file("pcbang/play.ui"),
        [1, 42, 0, 0, 0]
    );
    assert_eq!(
        src.read().unwrap().entry_nkpi_data_type("pcbang/compat.ui"),
        Some(1)
    );
    assert_eq!(
        src.read()
            .unwrap()
            .entry_nkpi_data_type("pcbang/readme.txt"),
        Some(3)
    );

    // Save verified copy to disk, reopen, verify rebuilt HASH block & all entries.
    let summary = src
        .write()
        .unwrap()
        .save_verified_new(&out_pvf, &[])
        .unwrap();
    assert!(summary.contains("bad=0"), "{summary}");
    let reopened = Source::open(&out_pvf, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert!(reopened.can_edit_tree());
    assert_eq!(reopened.file_count(), 6);
    assert_eq!(reopened.verify().bad_count, 0);
    assert_eq!(reopened.read_file("pcbang/daily.ui"), [1, 9, 0, 0, 0]);
    match reopened.render(
        "pcbang/compat.ui",
        crate::core::archive::DecompileMode::Compatible,
        false,
    ) {
        crate::core::archive::Rendered::Script { text, .. } => {
            assert!(text.contains("`DailyEvent`"), "{text}");
        }
        _ => panic!("expected compiled compat script"),
    }
    match reopened.render(
        "pcbang/readme.txt",
        crate::core::archive::DecompileMode::Structured,
        false,
    ) {
        crate::core::archive::Rendered::Text { text, .. } => {
            assert_eq!(text, "new note");
        }
        _ => panic!("expected utf16 text"),
    }

    // Undo and Redo roundtrip cleanly (including wide string pool delta).
    let committed_cursor = session.history.cursor;
    session
        .checkout_history(session.history.manual_undo_target())
        .unwrap();
    assert_eq!(
        src.read().unwrap().read_file("pcbang/play.ui"),
        [1, 7, 0, 0, 0]
    );
    assert!(src.read().unwrap().entry_size("pcbang/daily.ui").is_none());
    assert!(src.read().unwrap().entry_size("pcbang/compat.ui").is_none());
    session.checkout_history(committed_cursor).unwrap();
    assert_eq!(
        src.read().unwrap().read_file("pcbang/daily.ui"),
        [1, 9, 0, 0, 0]
    );
    assert!(src.read().unwrap().entry_size("pcbang/compat.ui").is_some());

    // Multi-record non-adjacent mixed-order take/restore regression test (direct + session undo).
    {
        let mut guard = src.write().unwrap();
        let Source::Nkpi(pack) = &mut *guard else {
            unreachable!()
        };
        let before_paths = pack.path_index().all_paths();
        let removed = pack.take_files(["pcbang/readme.txt", "pcbang/play.ui", "pcbang/compat.ui"]);
        assert_eq!(removed.len(), 3);
        pack.restore_files(removed.iter().rev());
        assert_eq!(pack.path_index().all_paths(), before_paths);
        assert_eq!(pack.read_by_path("pcbang/play.ui"), [1, 42, 0, 0, 0]);
    }
    let before_dir_delete = src.read().unwrap().paths();
    session
        .delete_tree_entries(true, "pcbang", &[], &[])
        .unwrap();
    assert!(src.read().unwrap().entry_size("pcbang/daily.ui").is_none());
    assert!(src.read().unwrap().entry_size("pcbang/play.ui").is_none());
    session
        .checkout_history(session.history.manual_undo_target())
        .unwrap();
    assert_eq!(src.read().unwrap().paths(), before_dir_delete);
    assert_eq!(
        src.read().unwrap().read_file("pcbang/play.ui"),
        [1, 42, 0, 0, 0]
    );
}

#[test]
#[ignore = "requires local NKPI/Protected PVF files via ARAD_FORGE_NKPI_CORPUS"]
fn nkpi_corpus_hash_block_compatible() {
    let raw = std::env::var_os("ARAD_FORGE_NKPI_CORPUS").expect("set ARAD_FORGE_NKPI_CORPUS");
    let mut checked = 0usize;
    let mut failures = Vec::new();
    for path in std::env::split_paths(&raw) {
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive");
        let source = match Source::open(&path, crate::core::text::EncodingChoice::Auto) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("[skip] {label}: open failed: {err}");
                continue;
            }
        };
        match &source {
            Source::Nkpi(pack) => {
                checked += 1;
                let res = pack.check_hash_block_compatible();
                eprintln!(
                    "[NKPI] label={label} kind={} supports_tree_ops={} entries={} groups={} compat={:?}",
                    source.kind_label(),
                    pack.supports_tree_ops(),
                    pack.entries.len(),
                    pack.group_count,
                    res
                );
                if pack.supports_tree_ops() && res.is_err() {
                    eprintln!("{}", pack.hash_block_diagnostics());
                    failures.push(format!("NKPI {label}: {:?}", res.err()));
                }
            }
            Source::Protected(pack) => {
                checked += 1;
                let res = pack.check_hash_block_compatible();
                eprintln!(
                    "[Protected] label={label} kind={} supports_tree_ops={} entries={} groups={} compat={:?}",
                    source.kind_label(),
                    pack.supports_tree_ops(),
                    pack.records.len(),
                    pack.group_count,
                    res
                );
                if pack.supports_tree_ops() && res.is_err() {
                    eprintln!("{}", pack.hash_block_diagnostics());
                    failures.push(format!("Protected {label}: {:?}", res.err()));
                }
            }
            _ => {
                eprintln!(
                    "[skip] {label}: kind={} (not NKPI/Protected)",
                    source.kind_label()
                );
            }
        }
    }
    assert!(checked > 0, "no NKPI/Protected archives found in corpus");
    assert!(
        failures.is_empty(),
        "hash block compatibility failures:\n{}",
        failures.join("\n")
    );
}
