// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Classic PVF pack roundtrip, `0x0B` `#include` compilation,
//! crypto AVX2-vs-scalar parity, CRC32 seeding, StringView, NKPI LCG parallel jump,
//! pure-Rust FIPS-197 AES-256 & PKCS#8 RSA-PKCS1v15 Protected PVF key derivation, and TreeIndex.

use std::sync::atomic::{AtomicU32, Ordering};

use arad_forge::core::archive::classic::ClassicPack;
use arad_forge::core::archive::classic::compiler::{compile, decompile_compat};
use arad_forge::core::archive::classic::tables::StringTable;
use arad_forge::core::archive::crypto::{
    CLASSIC_XOR_KEY, crc32_seeded, create_buff_key, decrypt_classic_scalar,
    decrypt_classic_with_key, encrypt_classic_scalar, encrypt_classic_with_key,
};
use arad_forge::core::archive::lcg;
use arad_forge::core::archive::protected::{
    aes256_cbc_decrypt_zero_iv, aes256_encrypt_block, derive_segment_keys_from_bytes,
    extract_client_keys_from_bytes,
};
use arad_forge::core::archive::{SearchKind, SearchRequest, Source, TreeIndex};
use arad_forge::core::text::{EncodingChoice, TextEncoding};

use crate::fixtures::build_test_pack;

#[test]
fn greed_uses_the_client_grid_alphabet_and_preserves_binary_storage() {
    use arad_forge::core::archive::{DecompileMode, Rendered};
    use arad_forge::service::{EditOutcome, WorkspaceSession};

    let path = "dungeon/example.dgn";
    let initial = b"\xa6\xda\xa6\xe2\r\n \xa6\xc0\xa6\xb6";
    let changed = b"\xa6\xdb\xa6\xe2\r\n \xa6\xc0\xa6\xb6";
    let entries: &[&[u8]] = &[b"[greed]", initial, b"[name]"];
    let mut strings = (entries.len() as u32).to_le_bytes().to_vec();
    let mut offset = 4 * (entries.len() + 1) as u32;
    for entry in entries {
        strings.extend(offset.to_le_bytes());
        offset += entry.len() as u32;
    }
    strings.extend(offset.to_le_bytes());
    for entry in entries {
        strings.extend_from_slice(entry);
    }
    // Reuse the same legacy string ID outside [greed], where it stays ordinary text.
    let script = [
        0xb0, 0xd0, 5, 0, 0, 0, 0, 7, 1, 0, 0, 0, 5, 2, 0, 0, 0, 7, 1, 0, 0, 0,
    ];
    let pack = ClassicPack::from_memory_files(
        vec![b'G'; 16],
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::KR,
        &[("stringtable.bin", &strings), (path, &script)],
    );
    let source = Source::Classic(pack);
    for mode in [DecompileMode::Structured, DecompileMode::Compatible] {
        let Rendered::Script { text, .. } = source.render(path, mode, false) else {
            panic!("missing script")
        };
        assert_eq!(text.matches("`BBNN\r\n KKPP`").count(), 1);
    }

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(source);
    let doc = session.select_file(path).unwrap();
    let invalid = doc.text.replacen("BBNN", "ZZNN", 1);
    assert!(matches!(
        session.apply_edit(&invalid),
        EditOutcome::CompileFailed { .. }
    ));
    let edited = doc.text.replacen("BBNN", "CCNN", 1);
    assert!(matches!(
        session.apply_edit(&edited),
        EditOutcome::Applied { .. }
    ));
    let saved = tempfile::tempdir().unwrap();
    let dest = saved.path().join("roundtrip.pvf");
    let source = session.source_clone().unwrap();
    source
        .write()
        .unwrap()
        .save(&dest, &AtomicU32::new(0))
        .unwrap();
    let reopened = Source::open(&dest, EncodingChoice::Auto).unwrap();
    let Rendered::Script { text, .. } = reopened.render(path, DecompileMode::Structured, false)
    else {
        panic!("missing reopened script")
    };
    assert!(text.contains("`CCNN\r\n KKPP`"));
    let data = reopened.read_file(path);
    assert_eq!(&data[12..], &script[12..]);
    let id = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    let table = reopened.read_file("stringtable.bin");
    let offset =
        |i| 4 + u32::from_le_bytes(table[i * 4 + 4..i * 4 + 8].try_into().unwrap()) as usize;
    assert_eq!(&table[offset(id)..offset(id + 1)], changed);
    assert_eq!(&table[offset(1)..offset(2)], initial);

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_arad-forge"))
        .arg("recompile")
        .arg(&dest)
        .current_dir(saved.path())
        .env("APPDATA", saved.path())
        .env("XDG_CONFIG_HOME", saved.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("tested=1, exact=1"));
}

#[test]
fn greed_plain_text_roundtrips_both_alphabets_and_all_direction_masks() {
    use arad_forge::core::text::mixed::{
        TextCodec, decode_text_fast, decode_text_file, encode_text_file,
    };

    let codec = TextCodec {
        base: TextEncoding::JP,
        comment: TextEncoding::JP,
    };
    let path = "map/example.map";
    let raw = b"// [greed] `comment`\r\n[GrEeD]\r\n`\xa6\xab\xa6\xda\xa6\xdb\xa6\xde\xa6\xd9\xa6\xbb\xa6\xdd\xa6\xe1\r\n \xa6\xdc\xa6\xe0\xa6\xc0\xa6\xe4\xa6\xdf\xa6\xe2\xa6\xe3\xa6\xb6`\r\n[name]\r\n`\xa6\xab`\r\n";
    let shown = decode_text_file(path, raw, codec);
    assert!(
        shown
            .text
            .contains("`AABBCCDDEEFFGGHH\r\n IIJJKKLLMMNNOOPP`")
    );
    assert_eq!(shown.text, decode_text_fast(path, raw, codec));
    assert!(shown.roundtrip_ok);
    assert_eq!(
        encode_text_file(path, &shown.text, codec, raw).unwrap(),
        raw
    );
    let updated = shown.text.replacen("AABB", "PPBB", 1);
    let encoded = encode_text_file(path, &updated, codec, raw).unwrap();
    let first_cell = raw.windows(2).position(|pair| pair == b"\xa6\xab").unwrap();
    assert_eq!(&encoded[..first_cell], &raw[..first_cell]);
    assert_eq!(&encoded[first_cell..first_cell + 2], b"\xa6\xb6");
    assert_eq!(&encoded[first_cell + 2..], &raw[first_cell + 2..]);

    // Only the first quoted value after [greed] defines room connections.
    let raw = b"[greed]\n\x60\xa6\xab\x60\n\x60BB\x60\n[other]\n\x60\xa6\xab\x60\n";
    let shown = decode_text_file(path, raw, codec).text;
    let updated = shown.replacen("AA", "CC", 1);
    assert_eq!(
        encode_text_file(path, &updated, codec, raw).unwrap(),
        b"[greed]\n\x60\xa6\xdb\x60\n\x60BB\x60\n[other]\n\x60\xa6\xab\x60\n"
    );
    let invalid = shown.replacen("AA", "ZZ", 1);
    assert!(encode_text_file(path, &invalid, codec, raw).is_err());

    let raw = b"[greed]\n\x60\xa6\xab\x60\n[greed]\n\x60BD\x60\n[other]\n123\n";
    let shown = decode_text_file(path, raw, codec).text;
    let updated = shown.replace("123", "321");
    assert_eq!(
        encode_text_file(path, &updated, codec, raw).unwrap(),
        b"[greed]\n\x60\xa6\xab\x60\n[greed]\n\x60BD\x60\n[other]\n321\n"
    );
    assert!(encode_text_file(path, &shown.replace("BD", "DA"), codec, raw).is_err());

    // A Shift-JIS trail byte can have the same value as a closing backtick.
    let raw = b"[name]\n\x60\x83\x60\x60\n[greed]\n\x60\xa6\xab\x60\n";
    let shown = decode_text_file(path, raw, codec).text;
    assert!(shown.contains("[greed]\n\x60AA\x60"));
    assert_eq!(encode_text_file(path, &shown, codec, raw).unwrap(), raw);

    for grid in ["BBNN FF", "BN F", "AA?"] {
        let raw = format!("[greed]\n`{grid}`\n");
        assert_eq!(decode_text_file(path, raw.as_bytes(), codec).text, raw);
    }
}

fn verify_pack_roundtrip(xor_key: u32, tag: &str) {
    let mut pack = build_test_pack();
    pack.xor_key = xor_key;
    let tmp = std::env::temp_dir().join(format!("arad-forge-int-classic-{tag}.pvf"));
    let progress = AtomicU32::new(0);
    pack.save(&tmp, &progress).expect("save pack");
    assert_eq!(progress.load(Ordering::Relaxed), 100);

    let mut reopened =
        ClassicPack::open(&tmp, EncodingChoice::Fixed(TextEncoding::UTF8)).expect("reopen pack");
    assert_eq!(reopened.xor_key, xor_key);
    assert_eq!(reopened.files.len(), pack.files.len());
    for (i, orig) in pack.files.iter().enumerate() {
        let key = orig.normalized_key();
        let loaded_idx = reopened.get_file_index(&key).expect("entry exists");
        assert_eq!(reopened.files[loaded_idx].data_len, orig.data_len);
        assert_eq!(
            reopened.file_data(loaded_idx).as_ref(),
            pack.file_data(i).as_ref()
        );
        assert_eq!(reopened.files[loaded_idx].checksum, orig.checksum);
    }

    let (tree_ok, ok, bad) = reopened.verify_all();
    assert!(tree_ok);
    assert_eq!(bad, 0);
    assert_eq!(ok, pack.files.len());

    let skl_idx = reopened
        .get_file_index("skill/swordman/ghostslash.skl")
        .unwrap();
    let skl_bytes = reopened.file_data(skl_idx).into_owned();
    let text = decompile_compat(
        &reopened.strtable,
        &reopened.strview,
        &skl_bytes,
        skl_bytes.len(),
        false,
    );
    let recompiled = compile(&mut reopened.strtable, &text).expect("recompile compat output");
    assert_eq!(recompiled, skl_bytes);

    drop(reopened);
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn classic_pack_roundtrip_standard_and_early_xor_keys() {
    verify_pack_roundtrip(CLASSIC_XOR_KEY, "std");
    verify_pack_roundtrip(0, "early");
}

#[test]
fn classic_noop_copy_is_exact_and_failed_validation_keeps_destination() {
    let root =
        std::env::temp_dir().join(format!("arad-forge-verified-copy-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let input = root.join("original.pvf");
    let dest = root.join("saved.pvf");
    let progress = AtomicU32::new(0);
    build_test_pack().save(&input, &progress).unwrap();
    let mut pack = ClassicPack::open(&input, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    pack.save(&dest, &progress).unwrap();
    let original = std::fs::read(&input).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), original);
    assert!(pack.save(&input, &progress).is_err());
    let index = pack
        .get_file_index("skill/swordman/ghostslash.skl")
        .unwrap();
    pack.files[index].checksum ^= 1;
    pack.files[index].modified = true;
    assert!(pack.save(&dest, &progress).unwrap_err().contains("校验"));
    assert_eq!(std::fs::read(&dest).unwrap(), original);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
    drop(pack);
    std::fs::remove_file(dest).unwrap();
    std::fs::remove_file(input).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn classic_compiler_rejects_lossy_new_strings_without_changing_the_table() {
    let mut table = StringTable::new(TextEncoding::KR);
    table.add("unchanged");
    let original = table.create_string_table();
    for invalid in [
        "`another string`\n`🚀`",
        "`another string`\n`unterminated",
        "`another string`\n<bad::key``>",
    ] {
        assert!(compile(&mut table, invalid).is_err(), "{invalid}");
        assert_eq!(table.create_string_table(), original);
    }
    compile(&mut table, "`another string`").unwrap();
    assert_eq!(table.len(), 2);
}

#[test]
fn recover_opaque_archive_with_matching_single_layer_reference() {
    verify_opaque_reference_roundtrip(0, "early");
    verify_opaque_reference_roundtrip(CLASSIC_XOR_KEY, "classic");
}

fn verify_opaque_reference_roundtrip(xor_key: u32, variant: &str) {
    use arad_forge::core::archive::classic::pack::ENDING_CONTENT;

    let root = std::env::temp_dir();
    let input = root.join(format!("arad-forge-int-opaque-recovery-{variant}.pvf"));
    let reference = input.with_extension("pvf.reference");
    let output = input.with_extension("edited.pvf");
    let progress = AtomicU32::new(0);
    let encoding = EncodingChoice::Fixed(TextEncoding::UTF8);
    let entry = "skill/example.skl";
    let mut pack = ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        77,
        xor_key,
        TextEncoding::UTF8,
        &[(entry, b"original"), ("data/other.txt", b"unchanged")],
    );
    pack.save(&reference, &progress).unwrap();
    let mut bytes = std::fs::read(&reference).unwrap();
    bytes.truncate(bytes.len() - ENDING_CONTENT.len());
    std::fs::write(&reference, &bytes).unwrap();
    let tree_size = u32::from_le_bytes(bytes[15..19].try_into().unwrap()) as usize;
    let mut opaque = vec![0xAB; 120];
    // The source superficially matches the Classic GUID probe, but its directory is invalid.
    opaque[..4].copy_from_slice(&7u32.to_le_bytes());
    opaque[4..11].copy_from_slice(b"Script/");
    opaque.extend_from_slice(&bytes[27 + tree_size..]);
    std::fs::write(&input, &opaque).unwrap();

    let mut recovered = Source::open(&input, encoding).unwrap();
    assert_eq!(recovered.source_path(), Some(&input));
    assert_eq!(recovered.read_file(entry), b"original");
    assert_eq!(recovered.verify().bad_count, 0);
    recovered.replace_entry(entry, b"edited").unwrap();
    assert!(recovered.save(&input, &progress).is_err());
    recovered.save(&output, &progress).unwrap();
    drop(recovered);

    let reopened = Source::open(&output, encoding).unwrap();
    assert_eq!(reopened.file_count(), 2);
    assert_eq!(reopened.read_file(entry), b"edited");
    assert_eq!(reopened.read_file("data/other.txt"), b"unchanged");
    assert_eq!(reopened.verify().bad_count, 0);
    assert!(!std::fs::read(&output).unwrap().ends_with(ENDING_CONTENT));
    assert_eq!(
        i32::from_le_bytes(std::fs::read(&output).unwrap()[11..15].try_into().unwrap()),
        77
    );
    assert_eq!(std::fs::read(&input).unwrap(), opaque);
    drop(reopened);

    *opaque.last_mut().unwrap() ^= 1;
    std::fs::write(&input, &opaque).unwrap();
    assert!(matches!(Source::open(&input, encoding), Err(e) if e.contains("正文不一致")));
    for path in [input, reference, output] {
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn classic_pack_preserves_masked_directory_crc_on_save() {
    let root = std::env::temp_dir();
    let input = root.join("arad-forge-int-masked-crc-input.pvf");
    let output = root.join("arad-forge-int-masked-crc-output.pvf");
    let progress = AtomicU32::new(0);
    let encoding = EncodingChoice::Fixed(TextEncoding::UTF8);
    build_test_pack().save(&input, &progress).unwrap();

    let mut bytes = std::fs::read(&input).unwrap();
    let guid_size = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let crc_offset = guid_size + 12;
    let original_crc = bytes[crc_offset..crc_offset + 4].to_vec();
    for byte in &mut bytes[crc_offset..crc_offset + 4] {
        *byte ^= 0x55;
    }
    std::fs::write(&input, &bytes).unwrap();

    let mut pack = Source::open(&input, encoding).unwrap();
    let path = "skill/swordman/ghostslash.skl";
    pack.replace_entry(path, b"changed").unwrap();
    pack.save(&output, &progress).unwrap();
    let reopened = Source::open(&output, encoding).unwrap();
    assert_eq!(reopened.read_file(path), b"changed");
    assert_eq!(reopened.verify().bad_count, 0);

    let mut saved = std::fs::read(&output).unwrap();
    for byte in &mut saved[crc_offset..crc_offset + 4] {
        *byte ^= 0x55;
    }
    assert_ne!(&saved[crc_offset..crc_offset + 4], &original_crc);
    drop(reopened);
    std::fs::write(&output, &saved).unwrap();
    assert_eq!(
        Source::open(&output, encoding).unwrap().verify().bad_count,
        0
    );
    drop(pack);
    std::fs::remove_file(input).unwrap();
    std::fs::remove_file(output).unwrap();
}

fn legacy_script_pack(key: u32, offset: u32, count: u32) -> Vec<u8> {
    let mut data = *b"foo\0";
    let data_crc = crc32_seeded(&data, offset);
    encrypt_classic_with_key(&mut data, data_crc, key);
    let mut tree = Vec::new();
    for field in [0, offset, 3, data_crc, 5] {
        tree.extend(field.to_le_bytes());
    }
    tree.extend_from_slice(b"a.txt");
    tree.resize(tree.len().next_multiple_of(4), 0);
    let tree_crc = crc32_seeded(&tree, count);
    encrypt_classic_with_key(&mut tree, tree_crc, key);
    let mut bytes = b"DNF_SCRIPT_PACK".to_vec();
    for field in [tree.len() as u32, tree_crc, count] {
        bytes.extend(field.to_le_bytes());
    }
    bytes.extend(tree);
    bytes.extend(data);
    bytes
}

pub(super) fn legacy_text_pack(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tree = Vec::new();
    let mut payload = Vec::new();
    for &(path, raw) in files {
        let offset = payload.len() as u32;
        let mut data = raw.to_vec();
        data.resize(data.len().next_multiple_of(4), 0);
        let crc = crc32_seeded(&data, offset);
        encrypt_classic_with_key(&mut data, crc, 0);
        for field in [0, offset, raw.len() as u32, crc, path.len() as u32] {
            tree.extend(field.to_le_bytes());
        }
        tree.extend(path.as_bytes());
        payload.extend(data);
    }
    tree.resize(tree.len().next_multiple_of(4), 0);
    let count = files.len() as u32;
    let crc = crc32_seeded(&tree, count);
    encrypt_classic_with_key(&mut tree, crc, 0);
    let mut archive = b"DNF_SCRIPT_PACK".to_vec();
    for field in [tree.len() as u32, crc, count] {
        archive.extend(field.to_le_bytes());
    }
    archive.extend(tree);
    archive.extend(payload);
    archive
}

#[test]
fn legacy_numeric_search_reads_values_instead_of_filenames() {
    use arad_forge::core::archive::{SearchKind, SearchRequest};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("sample.pvf");
    std::fs::write(
        &input,
        legacy_text_pack(&[
            (
                "equipment/42.equ",
                b"[price] 142 // 42\r[name] `text\r42`\r[bonus 42] 42.2\r<42::key>\r",
            ),
            (
                "equipment/actual.equ",
                b"// [fake]\r[name] `a//b` [price] +42\r",
            ),
        ]),
    )
    .unwrap();
    let source = Source::open(&input, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    let search = |kind, word: &str| {
        source.search(&SearchRequest {
            kind,
            keyword: word.into(),
            start_match: false,
            use_like: false,
            max: 10,
        })
    };
    let result = search(SearchKind::Number, "42");
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].path, "equipment/actual.equ");
    assert!(!search(SearchKind::Number, "oops").message.is_empty());
    assert_eq!(search(SearchKind::Script, "[price]").hits.len(), 2);
    assert!(search(SearchKind::Script, "[fake]").hits.is_empty());
}

#[test]
fn legacy_skill_preview_resolves_current_string_table() {
    use arad_forge::core::game_data::SkillPreview;

    let skill = "skill/fighter/strike.skl";
    let strings = "skill/skill.chn.str";
    let input =
        std::env::temp_dir().join(format!("arad-forge-int-skill-{}.pvf", std::process::id()));
    let archive = legacy_text_pack(&[
        (
            skill,
            b"[name]\n<12::strike>\n[icon]\n`Character/Fighter/SkillIcon.img`\t3\n",
        ),
        (strings, "strike>连击\n".as_bytes()),
    ]);
    std::fs::write(&input, archive).unwrap();

    let mut source = Source::open(&input, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    let read = |source: &Source| {
        SkillPreview::from_bytes(source, skill, &source.read_file(skill)).unwrap()
    };
    let preview = read(&source);
    assert_eq!(preview.name, "连击");
    assert_eq!(preview.icon.unwrap().frame, 3);
    assert_eq!(source.script_name(skill).as_deref(), Some("连击"));
    source
        .replace_entry(strings, "strike>连续打击\n".as_bytes())
        .unwrap();
    assert_eq!(read(&source).name, "连续打击");
    assert_named_search(&source, skill, "连续打击");
    source
        .replace_entry(strings, "strike>连击\n".as_bytes())
        .unwrap();
    assert_eq!(read(&source).name, "连击");
    assert_named_search(&source, skill, "连击");
    drop(source);
    std::fs::remove_file(input).unwrap();
}

#[test]
fn mixed_item_names_match_the_editor_and_inventory_index() {
    use arad_forge::core::archive::{DecompileMode, Rendered};
    use arad_forge::core::game_data::GameIndex;

    let item = "stackable/material/bone.stk";
    let korean_item = "stackable/material/fabric.stk";
    let chinese = "哥布林手骨";
    let korean = "고블린 뼈조각";
    let raw = TextEncoding::CN.encode(&format!("[name] `{chinese}`\r\n"));
    let korean_raw = TextEncoding::KR.encode(&format!("[name]\r\n`{korean}`\r\n"));
    let files: &[(&str, &[u8])] = &[
        (
            "stackable/stackable.lst",
            b"1\t`material/bone.stk`\n2\t`material/fabric.stk`\n",
        ),
        (item, &raw),
        (korean_item, &korean_raw),
    ];
    let input = std::env::temp_dir().join(format!(
        "arad-forge-int-item-names-{}.pvf",
        std::process::id()
    ));
    std::fs::write(&input, legacy_text_pack(files)).unwrap();
    let sources = [
        Source::open(&input, EncodingChoice::Fixed(TextEncoding::KR)).unwrap(),
        Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::KR,
            files,
        )),
    ];
    for mut source in sources {
        let mut index = GameIndex::build(&source);
        for (id, path, expected) in [(1, item, chinese), (2, korean_item, korean)] {
            assert_eq!(source.script_name(path).as_deref(), Some(expected));
            let Rendered::Text { text, .. } = source.render(path, DecompileMode::Compatible, false)
            else {
                panic!("expected text item");
            };
            assert!(text.contains(expected));
            assert_eq!(index.item_name(index.item(id).unwrap()), expected);
            assert_named_search(&source, path, expected);
        }
        assert_eq!(source.read_file(item), raw);
        source
            .replace_entry(item, b"[name] `Updated material`\r\n")
            .unwrap();
        assert!(index.refresh_entry(&source, item));
        assert_eq!(index.item_name(index.item(1).unwrap()), "Updated material");
        assert_eq!(index.item_name(index.item(2).unwrap()), korean);
    }
    std::fs::remove_file(input).unwrap();
}

fn assert_named_search(source: &Source, path: &str, expected: &str) {
    for (kind, keyword) in [
        (SearchKind::Name, expected),
        (SearchKind::String, expected),
        (SearchKind::Path, path),
    ] {
        let found = source.search(&SearchRequest {
            kind,
            keyword: keyword.into(),
            start_match: true,
            use_like: false,
            max: 10,
        });
        let hit = found.hits.iter().find(|hit| hit.path == path);
        assert_eq!(
            hit.and_then(|hit| hit.name.as_deref()),
            Some(expected),
            "{kind:?}: {path}",
        );
    }
}

#[test]
fn classic_and_legacy_map_titles_prefer_the_map_tag_and_resolve_links() {
    let path = "map/harbor.map";
    let unrelated = "dungeon/harbor.dgn";
    let mut table = StringTable::new(TextEncoding::UTF8);
    let script = "#PVF_File\n[name]\n\x60Fallback\x60\n[map name]\n<13::map_title\x60\x60>\n";
    let binary = compile(&mut table, script).unwrap();
    let strtable = table.create_string_table();
    let strings = ("map/map.str", b"map_title>Harbor lookout\n".as_slice());
    let links = ("n_string.lst", b"13 \x60map/map.str\x60\n".as_slice());
    let classic = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (path, &binary),
            (unrelated, &binary),
            ("stringtable.bin", &strtable),
            strings,
            links,
        ],
    ));
    let legacy_map = format!(
        "[name] \x60Fallback\x60\n{}[map name] <13::map_title>\n",
        "// placement data\n".repeat(400)
    );
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("map.pvf");
    std::fs::write(
        &archive,
        legacy_text_pack(&[
            (path, legacy_map.as_bytes()),
            (unrelated, script.as_bytes()),
            (
                "map/old.map",
                b"[name] \x60Old map\x60\n[map name] <13::missing>\n",
            ),
            strings,
            links,
        ]),
    )
    .unwrap();
    let legacy = Source::open(&archive, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
    assert_eq!(
        legacy.script_name("map/old.map").as_deref(),
        Some("Old map")
    );
    for source in [classic, legacy] {
        assert_eq!(source.script_name(path).as_deref(), Some("Harbor lookout"));
        assert_eq!(source.script_name(unrelated).as_deref(), Some("Fallback"));
        let found = source.search(&SearchRequest {
            kind: SearchKind::Name,
            keyword: "Harbor lookout".into(),
            max: 10,
            start_match: true,
            use_like: false,
        });
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].path, path);
        assert_eq!(found.hits[0].name.as_deref(), Some("Harbor lookout"));
    }
}

#[test]
fn plain_script_names_match_the_editor_for_boms_cr_and_gbk_markers() {
    use arad_forge::core::archive::{DecompileMode, Rendered};

    let marked = TextEncoding::CN.encode("[name] `@GBK936@哥布林手骨`\r");
    let wide: Vec<u8> = [0xfe, 0xff]
        .into_iter()
        .chain(
            "[name] // heading\r`白色护腕`\r"
                .encode_utf16()
                .flat_map(u16::to_be_bytes),
        )
        .collect();
    let comment = TextEncoding::CN.encode("[npc] `npc//id` 0 // 哥布林手骨\r");
    let long = format!("[npc] 0 // {}", "很".repeat(4096));
    let files: &[(&str, &[u8])] = &[
        ("stackable/marked.stk", &marked),
        ("equipment/wide.equ", &wide),
        (
            "stackable/utf8.stk",
            "\u{feff}[name] `魔法药水`\r".as_bytes(),
        ),
        ("npc/test.npc", &comment),
        ("npc/long.npc", long.as_bytes()),
    ];
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::KR,
        files,
    ));
    for (path, name) in [
        ("stackable/marked.stk", "哥布林手骨"),
        ("equipment/wide.equ", "白色护腕"),
        ("stackable/utf8.stk", "魔法药水"),
        ("npc/test.npc", "哥布林手骨"),
    ] {
        let Rendered::Text { text, .. } = source.render(path, DecompileMode::Compatible, false)
        else {
            panic!("expected text: {path}");
        };
        assert!(text.contains(name), "{path}: {text}");
        assert_eq!(source.script_name(path).as_deref(), Some(name));
    }
    assert_eq!(source.script_name("npc/long.npc"), None);
}

#[test]
fn script_names_ignore_tags_inside_literals_and_preserve_multiline_titles() {
    use arad_forge::core::game_data::SkillPreview;

    let skill = "skill/manual.skl";
    let alt_skill = "skill/alternate.skl";
    let item = "stackable/wrap.stk";
    let files: &[(&str, &[u8])] = &[
        (
            skill,
            b"[explain]\r\n`Description\r\n[name]\r\n<13::fake>\r\n`\r\n[name2] `Alternate`\r\n[name]\r\n`Real skill\r\nMore text`\r\n",
        ),
        (alt_skill, "[영문 이름] `Alternate only`\n".as_bytes()),
        (
            item,
            b"[explain]\n`Description\n[name] ignored\n`\n[ name ] `Real item\nSecond line`\n",
        ),
        (
            "n_string.lst",
            b"13 `stackable/stackable.str`\n",
        ),
        ("stackable/stackable.str", b"fake>Fake name\n"),
    ];
    let source = Source::Classic(ClassicPack::from_memory_files(
        b"Script/".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::KR,
        files,
    ));
    for (path, name) in [
        (skill, "Real skill"),
        (alt_skill, "Alternate only"),
        (item, "Real item"),
    ] {
        assert_eq!(source.script_name(path).as_deref(), Some(name));
        assert_named_search(&source, path, name);
        if let Some(preview) = SkillPreview::from_bytes(&source, path, &source.read_file(path)) {
            assert_eq!(preview.name.lines().next(), Some(name));
        }
    }
    let found = source.search(&SearchRequest {
        kind: SearchKind::String,
        keyword: "Fake name".into(),
        start_match: true,
        use_like: false,
        max: 10,
    });
    assert!(found.hits.iter().all(|hit| hit.path != skill));
}

#[test]
fn string_link_names_follow_edit_and_history_in_both_plain_archives() {
    for table in ["stackable/stackable.chn.str", "stackable/localized.txt"] {
        check_link_name_history(table);
    }
}

fn check_link_name_history(table: &str) {
    use arad_forge::core::catalog::annotations::FileNoteSource;
    use arad_forge::service::{EditOutcome, WorkspaceSession};

    let item = "stackable/bone.stk";
    let list = format!("\u{feff}13 `{table}`\r");
    let files: &[(&str, &[u8])] = &[
        (item, b"[name]\r<13::bone>\r[explain] <13::desc>\r"),
        ("n_string.lst", list.as_bytes()),
        (table, "\u{feff}bone>哥布林手骨\rdesc>材料说明\r".as_bytes()),
    ];
    let input = std::env::temp_dir().join(format!(
        "arad-forge-int-link-names-{}.pvf",
        std::process::id()
    ));
    std::fs::write(&input, legacy_text_pack(files)).unwrap();
    for source in [
        Source::open(&input, EncodingChoice::Fixed(TextEncoding::KR)).unwrap(),
        Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::KR,
            files,
        )),
    ] {
        let mut session = WorkspaceSession::new_ephemeral();
        session.load_source_sync(source);
        session.annotations.left.show_file_notes = true;
        session.annotations.left.file_note_source = FileNoteSource::NativeOnly;
        let check = |session: &mut WorkspaceSession, name: &str| {
            let (note, _) = session.resolve_tree_file_note(item, &mut 1);
            assert_eq!(note.as_deref(), Some(name));
            assert_eq!(
                session.resolve_string_link(13, "bone").as_deref(),
                Some(name)
            );
            let source = session.source_clone().unwrap();
            let source = source.read().unwrap();
            assert_eq!(source.script_name(item).as_deref(), Some(name));
            // Classic string search resolves links through its string index.
            assert_named_search(&source, item, name);
        };
        check(&mut session, "哥布林手骨");
        let source = session.source_clone().unwrap();
        let description_hits = source.read().unwrap().search(&SearchRequest {
            kind: SearchKind::String,
            keyword: "材料说明".into(),
            start_match: true,
            use_like: false,
            max: 10,
        });
        assert!(description_hits.hits.iter().any(|hit| hit.path == item));
        session.select_file(table).unwrap();
        assert!(matches!(
            session.apply_edit("\u{feff}bone>白色护腕\rdesc>材料说明\r"),
            EditOutcome::Applied { .. }
        ));
        check(&mut session, "白色护腕");
        session.checkout_history(0).unwrap();
        check(&mut session, "哥布林手骨");
        session.checkout_history(1).unwrap();
        check(&mut session, "白色护腕");
    }
    std::fs::remove_file(input).unwrap();
}

#[test]
#[ignore = "requires ARAD_FORGE_NAME_PVF pointing to the original Legacy regression sample"]
fn real_legacy_mixed_item_name_matches_editor_inventory_and_search() {
    use arad_forge::core::archive::{DecompileMode, Rendered};
    use arad_forge::core::game_data::GameIndex;

    let path = std::env::var_os("ARAD_FORGE_NAME_PVF").expect("Legacy sample");
    let source = Source::open(path.as_ref(), EncodingChoice::Auto).unwrap();
    assert!(matches!(source, Source::Legacy(_)));
    let item = "stackable/material/animal_goblinskel.stk";
    let expected = "哥布林手骨";
    let Rendered::Text { text, .. } = source.render(item, DecompileMode::Compatible, false) else {
        panic!("expected text item");
    };
    assert!(text.contains(expected));
    assert_eq!(source.script_name(item).as_deref(), Some(expected));
    assert_named_search(&source, item, expected);
    let index = GameIndex::build(&source);
    let entry = index.items.iter().find(|entry| entry.path == item).unwrap();
    assert_eq!(index.item_name(entry), expected);
}

#[test]
fn legacy_script_pack_validates_records_and_roundtrips_both_keys() {
    let root = std::env::temp_dir();
    let input = root.join("arad-forge-int-legacy-input.pvf");
    let output = root.join("arad-forge-int-legacy-output.pvf");
    let encoding = EncodingChoice::Fixed(TextEncoding::UTF8);
    for (data, message) in [
        (legacy_script_pack(0, 0, 2), "不足以容纳"),
        (legacy_script_pack(0, 4, 1), "载荷越界"),
    ] {
        std::fs::write(&input, data).unwrap();
        assert!(
            Source::open(&input, encoding)
                .err()
                .unwrap()
                .contains(message)
        );
    }
    for key in [0, 0x45df_35ae] {
        std::fs::write(&input, legacy_script_pack(key, 0, 1)).unwrap();
        let mut source = Source::open(&input, encoding).unwrap();
        assert_eq!(source.read_file("a.txt"), b"foo");
        assert_eq!(source.verify().bad_count, 0);
        for edit in [b"edited script".as_slice(), b"".as_slice()] {
            source.replace_entry("a.txt", edit).unwrap();
            source.save(&output, &AtomicU32::new(0)).unwrap();
            let reopened = Source::open(&output, encoding).unwrap();
            assert_eq!(reopened.entry_size("a.txt"), Some(edit.len()));
            assert_eq!(reopened.read_file("a.txt"), edit);
            assert_eq!(reopened.verify().bad_count, 0);
        }
    }
    std::fs::remove_file(input).unwrap();
    std::fs::remove_file(output).unwrap();
}

#[test]
fn fixed_directory_keeps_distinct_logical_and_physical_orders() {
    let root = std::env::temp_dir();
    let input = root.join("arad-forge-int-fixed-input.pvf");
    let output = root.join("arad-forge-int-fixed-output.pvf");
    let encoding = EncodingChoice::Fixed(TextEncoding::UTF8);
    let body_offset = 16 + 2 * 1028;
    let physical_first = body_offset + 32;
    let physical_second = physical_first + 24 + 3;
    let mut bytes = vec![0; physical_first];
    bytes[..8].copy_from_slice(&[1, 0, 0, 0, 4, 4, 0, 0]);
    bytes[8..12].copy_from_slice(&(body_offset as u32).to_le_bytes());
    bytes[12..16].copy_from_slice(&2u32.to_le_bytes());
    bytes[16..20].copy_from_slice(&2u32.to_le_bytes());
    bytes[32..38].copy_from_slice(b"/a.txt");
    let second_row = 16 + 1028;
    bytes[second_row + 16..second_row + 22].copy_from_slice(b"/b.txt");
    bytes[second_row + 12..second_row + 16]
        .copy_from_slice(&(physical_second as u32).to_le_bytes());
    for (address, previous, data) in [
        (physical_first as u32, physical_first as u32, [110, 213, 99]),
        (
            physical_second as u32,
            physical_first as u32,
            [117, 220, 105],
        ),
    ] {
        for field in [1, 1, address, 3, 3, previous] {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend(data);
    }
    std::fs::write(&input, bytes).unwrap();
    let mut source = Source::open(&input, encoding).unwrap();
    assert_eq!(source.read_file("a.txt"), b"hii");
    assert_eq!(source.read_file("b.txt"), b"abc");
    let changed = [0xf0, 0xff, 0x10, 0x20, 0x42];
    source.replace_entry("b.txt", &changed).unwrap();
    source.save(&output, &AtomicU32::new(0)).unwrap();
    let saved = std::fs::read(&output).unwrap();
    assert_eq!(
        u32::from_le_bytes(saved[second_row + 12..second_row + 16].try_into().unwrap()) as usize,
        physical_first + 24 + changed.len()
    );
    let reopened = Source::open(&output, encoding).unwrap();
    assert_eq!(reopened.paths(), source.paths());
    assert_eq!(reopened.read_file("a.txt"), b"hii");
    assert_eq!(reopened.read_file("b.txt"), changed);
    drop(reopened);
    drop(source);
    std::fs::remove_file(input).unwrap();
    std::fs::remove_file(output).unwrap();
}

#[test]
fn legacy_channel_config_validates_and_roundtrips() {
    let root = std::env::temp_dir();
    let input = root.join(format!("arad-forge-int-channel-{}.pvf", std::process::id()));
    let output = input.with_extension("output.pvf");
    let encoding = EncodingChoice::Fixed(TextEncoding::UTF8);
    let mut key_header = [0u8; 32];
    key_header[..14].copy_from_slice(b"20060101000000");
    let mut bytes = Vec::new();
    for word in key_header.as_chunks::<4>().0 {
        bytes.extend((u32::from_le_bytes(*word).rotate_right(19) ^ 0x02A8_86AE).to_le_bytes());
    }
    bytes.extend([0; 16]);
    bytes.extend(32u32.to_le_bytes());
    bytes.extend([
        0x9c, 0x18, 0xf4, 0x5a, 0xf8, 0xfe, 0x13, 0x45, 0x16, 0xc1, 0x35, 0xcc, 0x95, 0xe1, 0x56,
        0xef, 0x24, 0x8f, 0xd5, 0x97, 0xb1, 0x8a, 0xc3, 0xa1, 0xc1, 0xfe, 0x49, 0x3f, 0x28, 0xaf,
        0x81, 0xff,
    ]);
    std::fs::write(&input, &bytes).unwrap();
    let mut source = Source::open(&input, encoding).unwrap();
    let path = "channel.txt";
    let original = b"[dungeon]\n[server]\n[/server]\n";
    let edited = b"[dungeon]\n[server]\n1\n[/server]\n";
    assert_eq!(source.read_file(path), original);
    assert!(source.replace_entry(path, b"[dungeon]").is_err());
    assert_eq!(source.read_file(path), original);
    source.replace_entry(path, edited).unwrap();
    source.save(&output, &AtomicU32::new(0)).unwrap();
    let reopened = Source::open(&output, encoding).unwrap();
    assert_eq!(reopened.read_file(path), edited);
    assert_eq!(reopened.verify().bad_count, 0);
    assert_eq!(std::fs::read(&input).unwrap(), bytes);
    drop(reopened);
    drop(source);
    std::fs::remove_file(input).unwrap();
    std::fs::remove_file(output).unwrap();
}

#[test]
fn compiled_script_import_does_not_replace_classic_bytecode_with_invalid_text() {
    use arad_forge::service::WorkspaceSession;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("edit.skl");
    let mut session =
        WorkspaceSession::for_cli(Source::Classic(crate::fixtures::build_test_pack()), false);
    session
        .select_file("skill/swordman/ghostslash.skl")
        .unwrap();
    let raw = session.selected_raw.clone();
    for invalid in [
        b"[name]\n`missing header`".as_slice(),
        b"#PVF_File\n[bad]\n\xff",
    ] {
        std::fs::write(&file, invalid).unwrap();
        assert!(session.import_raw_bytes(&file).is_err());
        assert_eq!(session.selected_raw, raw);
    }
    std::fs::write(&file, &raw).unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert_eq!(session.history.cursor, 0);
}

#[test]
fn nkpi_import_uses_the_file_dialect_and_keeps_preview_read_only() {
    use arad_forge::core::archive::DecompileMode;
    use arad_forge::service::{EditOutcome, WorkspaceSession};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.pvf");
    let file = dir.path().join("edit.skl");
    let path = "test.skl";
    let initial = [1, 7, 0, 0, 0];
    std::fs::write(
        &input,
        nkpi_fixture(
            false,
            true,
            [path, "neighbor.bin", "note.txt"],
            &initial,
            &[],
        ),
    )
    .unwrap();
    let mut session =
        WorkspaceSession::for_cli(Source::open(&input, EncodingChoice::Auto).unwrap(), false);
    session.decompile_mode = DecompileMode::NkpiTokens;
    let tokens = session.select_file(path).unwrap().text;
    std::fs::write(
        &file,
        "\u{feff}// comment\r\n#PVF_File\r\n[tag]\r\n\t42\r\n",
    )
    .unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert_eq!(session.decompile_mode, DecompileMode::NkpiTokens);
    assert_eq!(session.selected_raw.len(), 10);
    assert_eq!(session.selected_raw[0], 3);
    let changed = session.selected_raw.clone();
    session.decompile_mode = DecompileMode::Structured;
    assert!(session.refresh_selected_file().unwrap().read_only);
    assert!(matches!(
        session.apply_edit(&tokens),
        EditOutcome::NotEditable
    ));
    let export = dir.path().join("export.skl");
    session.export_selected(&export).unwrap();
    session.import_raw_bytes(&export).unwrap();
    assert_eq!(session.history.cursor, 1);
    std::fs::write(&file, tokens).unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert_eq!(session.selected_raw, initial);
    assert_eq!(session.decompile_mode, DecompileMode::Structured);
    assert!(!session.is_editable_file());
    session.checkout_history(1).unwrap();
    assert_eq!(session.selected_raw, changed);
    session.decompile_mode = DecompileMode::Compatible;
    session.refresh_selected_file().unwrap();
    assert!(matches!(
        session.apply_edit("#PVF_File\n"),
        EditOutcome::Applied { .. }
    ));
    assert!(session.selected_raw.is_empty());
    assert!(session.is_script_editable);
    assert!(matches!(
        session.apply_edit("#PVF_File\n[restored]\n\t10"),
        EditOutcome::Applied { .. }
    ));
    assert_eq!(session.selected_raw.len(), 10);
}

#[test]
fn empty_nkpi_script_in_structured_view_exports_and_reimports_as_script() {
    use arad_forge::core::archive::DecompileMode;
    use arad_forge::service::WorkspaceSession;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.pvf");
    let file = dir.path().join("edit.skl");
    let path = "test.skl";
    for prefix in [&[][..], &[0xb0, 0xd0][..]] {
        std::fs::write(
            &input,
            nkpi_fixture(false, true, [path, "neighbor.bin", "note.txt"], prefix, &[]),
        )
        .unwrap();
        let mut session =
            WorkspaceSession::for_cli(Source::open(&input, EncodingChoice::Auto).unwrap(), false);
        session.decompile_mode = DecompileMode::Structured;
        assert!(session.select_file(path).unwrap().read_only);
        session.export_selected(&file).unwrap();
        let mut text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.trim(), "#PVF_File");
        text.push_str("\n[tag]\n42\n");
        std::fs::write(&file, text).unwrap();
        session.import_raw_bytes(&file).unwrap();
        assert!(session.selected_raw.starts_with(prefix));
        assert_eq!(session.selected_raw.len(), prefix.len() + 10);
        assert!(!session.is_editable_file());
        session.checkout_history(0).unwrap();
        assert_eq!(session.selected_raw, prefix);
        std::fs::remove_file(&file).unwrap();
    }
}

#[test]
fn nkpi_default_script_edit_and_import_preserve_types_preview_and_history() {
    use arad_forge::core::archive::DecompileMode;
    use arad_forge::service::{EditOutcome, WorkspaceSession};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.pvf");
    let output = dir.path().join("copy.pvf");
    let file = dir.path().join("edit.ani");
    let path = "test.ani";
    let initial = [0xb0, 0xd0, 1, 7, 0, 0, 0];
    std::fs::write(
        &input,
        nkpi_fixture(
            false,
            true,
            [path, "neighbor.bin", "note.txt"],
            &initial,
            &[],
        ),
    )
    .unwrap();
    let mut session =
        WorkspaceSession::for_cli(Source::open(&input, EncodingChoice::Auto).unwrap(), false);
    let original = session.select_file(path).unwrap();
    assert!(!original.read_only && original.text.starts_with("#PVF_File"));
    session.export_selected(&file).unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert_eq!(session.history.cursor, 0);
    let script = format!(
        "{}\n[FRAME MAX]\n1\n[FRAME000]\n[IMAGE]\n{{6=`sprite/a.img`}}\n4\n[DELAY]\n56\n",
        original.text
    );
    std::fs::write(&file, format!("\u{feff}{}", script.replace('\n', "\r\n"))).unwrap();
    session.import_raw_bytes(&file).unwrap();
    assert!(session.selected_raw.starts_with(&initial));
    let frame = &session.selected_ani.as_ref().unwrap().frames[0];
    assert_eq!(frame.image_path, "sprite/a.img");
    assert_eq!(frame.frame_index, 4);
    let changed = session.selected_raw.clone();
    std::fs::write(&file, format!("{script}\n[bad")).unwrap();
    assert!(session.import_raw_bytes(&file).is_err());
    assert_eq!(session.history.cursor, 1);
    assert_eq!(session.selected_raw, changed);
    session.checkout_history(0).unwrap();
    assert_eq!(session.selected_raw, initial);
    session.checkout_history(1).unwrap();
    session.decompile_mode = DecompileMode::Structured;
    assert!(session.refresh_selected_file().unwrap().read_only);
    let export = dir.path().join("compatible.ani");
    session.export_selected(&export).unwrap();
    assert!(
        std::fs::read_to_string(export)
            .unwrap()
            .contains("{6=`sprite/a.img`}")
    );
    session.save_verified_copy(&output).unwrap();
    let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
    assert_eq!(reopened.read_file(path), changed);
    assert_eq!(reopened.read_file("neighbor.bin"), b"keep");
    let mut session = WorkspaceSession::for_cli(reopened, false);
    session.select_file(path).unwrap();
    assert!(matches!(
        session.apply_edit(&original.text),
        EditOutcome::Applied { .. }
    ));
    assert_eq!(session.selected_raw, initial);
}

pub(super) fn nkpi_edit_fixture(alternate: bool, guarded: bool) -> Vec<u8> {
    nkpi_fixture(
        alternate,
        guarded,
        ["script.skl", "neighbor.bin", "note.txt"],
        &[1, 7, 0, 0, 0],
        &[0xff, 0xfe, b'a', 0, 0, 0],
    )
}

fn nkpi_fixture(
    alternate: bool,
    guarded: bool,
    [name, neighbor, text_name]: [&str; 3],
    tokens: &[u8],
    text: &[u8],
) -> Vec<u8> {
    use std::io::Write;

    use arad_forge::core::archive::lcg;
    use flate2::{Compression, write::ZlibEncoder};

    let transform = |data: &[u8], standard, other, constant| {
        let seed = if alternate {
            lcg::seed_from_key_alt(other)
        } else {
            lcg::seed_from_key(standard)
        };
        lcg::transform(data, constant, seed)
    };
    let compress = |plain: &[u8]| {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(plain).unwrap();
        encoder.finish().unwrap()
    };
    let mut pool = Vec::new();
    let name_ids = [name, neighbor, text_name, "other.bin", ""].map(|name| {
        let id = pool.len() as u32 * 2;
        pool.extend_from_slice(name.as_bytes());
        pool.push(0);
        id
    });
    let pool = transform(&compress(&pool), "sTrA", "StRa", lcg::MAGIC_ALT);
    let mut names = [
        0x9A82_F037u32,
        0xAA74_472E,
        pool.len() as u32 ^ 0xAA74_472E,
        0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect::<Vec<_>>();
    names.extend(pool);
    let group = [b"gap".as_slice(), tokens, b"keep", text].concat();
    let body = transform(&compress(&group), "BodY", "bODy", lcg::MAGIC_MAIN);
    let other = transform(&compress(b"another"), "BodY", "bODy", lcg::MAGIC_MAIN);
    let grpi = [
        body.len() as u32,
        group.len() as u32,
        (body.len() + other.len()) as u32,
        7,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect::<Vec<_>>();
    let mut header = [0; 48];
    header[..4].copy_from_slice(b"nkpi");
    let count = if guarded { 4u32 ^ 0x5555_5555 } else { 4 };
    for (offset, value) in [
        (24, count),
        (32, (body.len() + other.len()) as u32),
        (36, 2),
        (44, names.len() as u32),
    ] {
        header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut file = transform(&header, "HeaD", "hEAd", lcg::MAGIC_MAIN);
    for (i, group, offset, size, kind) in [
        (0, 0, 3, tokens.len() as u32, 1),
        (1, 0, 3 + tokens.len() as u32, 4, 0),
        (2, 0, 7 + tokens.len() as u32, text.len() as u32, 3),
        (3, 1, 0, 7, 0),
    ] {
        for field in [name_ids[i], name_ids[4], group, offset, size, kind] {
            file.extend_from_slice(&field.to_le_bytes());
        }
    }
    file.extend(names);
    file.extend(transform(&grpi, "GRPI", "grpi", lcg::MAGIC_MAIN));
    file.extend(body);
    file.extend(other);
    file
}

#[test]
fn nkpi_animation_hover_matches_viewer_for_headerless_tokens_and_utf16_text() {
    use arad_forge::service::{WorkspaceSession, media::MediaPreview};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("motion.pvf");
    let text: Vec<u8> = "[FRAME000]\n[DELAY] 80\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    // The section token references the label immediately after the first name.
    let script = "walk.ani";
    let token = [3, ((script.len() + 1) * 2) as u8, 0, 0, 0];
    let bytes = nkpi_fixture(
        false,
        false,
        [script, "[FRAME000]", "text.ani"],
        &token,
        &text,
    );
    std::fs::write(&path, bytes).unwrap();
    let source = Source::open(&path, EncodingChoice::Auto).unwrap();
    let mut session = WorkspaceSession::for_cli(source, false);
    for name in [script, "text.ani"] {
        session.select_file(name).unwrap();
        assert_eq!(session.selected_ani.as_ref().unwrap().frames.len(), 1);
        assert!(
            matches!(
                &*session.resolve_media_hover(name, None),
                MediaPreview::NeedsImagePacks { .. }
            ),
            "{name}"
        );
    }
}

#[test]
fn nkpi_map_title_search_matches_compiled_and_utf16_entries() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("map.pvf");
    let token_path = "room.map";
    let tag = "[map name]";
    let tag_id = ((token_path.len() + 1) * 2) as u8;
    let title_id = tag_id + ((tag.len() + 1) * 2) as u8;
    let tokens = [3, tag_id, 0, 0, 0, 5, title_id, 0, 0, 0];
    let text: Vec<u8> = "[name] \x60Fallback\x60\n[map name] \x60Harbor lookout\x60\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(
        &archive,
        nkpi_fixture(false, false, [token_path, tag, "other.map"], &tokens, &text),
    )
    .unwrap();
    let source = Source::open(&archive, EncodingChoice::Auto).unwrap();
    for (path, title) in [(token_path, "other.map"), ("other.map", "Harbor lookout")] {
        assert_eq!(source.script_name(path).as_deref(), Some(title));
        let found = source.search(&SearchRequest {
            kind: SearchKind::Name,
            keyword: title.into(),
            max: 10,
            start_match: true,
            use_like: false,
        });
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].path, path);
        assert_eq!(found.hits[0].name.as_deref(), Some(title));
    }
}

#[test]
fn nkpi_name_search_accepts_legacy_tag_offsets_inside_pool_strings() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("items.pvf");
    let item = "item.equ";
    let prefix = "prefix";
    let pool_entry = "prefix[NAME]";
    let title = "Harbor blade";
    let tag_id = ((item.len() + 1 + prefix.len()) * 2) as u8;
    let title_id = ((item.len() + 1 + pool_entry.len() + 1) * 2) as u8;
    let tokens = [3, tag_id, 0, 0, 0, 5, title_id, 0, 0, 0];
    std::fs::write(
        &archive,
        nkpi_fixture(false, false, [item, pool_entry, title], &tokens, &[]),
    )
    .unwrap();
    let source = Source::open(&archive, EncodingChoice::Auto).unwrap();
    let found = source.search(&SearchRequest {
        kind: SearchKind::Name,
        keyword: title.into(),
        max: 10,
        start_match: true,
        use_like: false,
    });
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].path, item);
    assert_eq!(found.hits[0].name.as_deref(), Some(title));
}

#[test]
fn compact_nkpi_path_index_resolves_first_duplicate_and_checks_the_full_name() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("duplicates.pvf");
    let mut fixture = nkpi_edit_fixture(false, false);
    // Point the second row at the same name and directory as the first.
    fixture.copy_within(48..56, 48 + 24);
    std::fs::write(&path, fixture).unwrap();
    let Source::Nkpi(pack) = Source::open(&path, EncodingChoice::Auto).unwrap() else {
        panic!("expected NKPI");
    };
    assert_eq!(pack.find("SCRIPT.SKL").unwrap().index, 0);
    assert_eq!(pack.find("note.txt").unwrap().index, 2);
    assert!(pack.find("neighbor.bin").is_none());
    assert!(pack.find("script.skl.bak").is_none());
}

#[test]
fn nkpi_verified_copy_preserves_untouched_payload_issues_after_edit_and_undo() {
    use crate::fixtures::drain_until_idle;
    use arad_forge::service::{AppEvent, EditOutcome, JobRunner, WorkspaceSession};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.pvf");
    let unchanged = dir.path().join("unchanged.pvf");
    let edited = dir.path().join("edited.pvf");
    let background = dir.path().join("background.pvf");
    let rebuilt = dir.path().join("rebuilt.pvf");
    let script = [5, 0xff, 0xff, 0xff, 0xff, 9, 1, 0, 0, 0];
    let mut original = nkpi_fixture(
        false,
        false,
        ["script.skl", "neighbor.bin", "note.txt"],
        &script,
        &[0xff, 0xfe, b'a', 0, 0, 0],
    );
    // Put the unchanged script after the row that will be deleted.
    let (first, rest) = original[48..96].split_at_mut(24);
    first.swap_with_slice(rest);
    std::fs::write(&input, &original).unwrap();
    let source = Source::open(&input, EncodingChoice::Auto).unwrap();
    assert_eq!(source.verify().bad_count, 2);

    let mut session = WorkspaceSession::for_cli(source, false);
    session.select_file("note.txt").unwrap();
    assert!(matches!(
        session.apply_edit("edited"),
        EditOutcome::Applied { .. }
    ));
    session.checkout_history(0).unwrap();
    let report = session.save_verified_copy(&unchanged).unwrap();
    assert!(report.contains("bad=2"), "{report}");
    assert_eq!(std::fs::read(&unchanged).unwrap(), original);

    session.checkout_history(1).unwrap();
    let report = session.save_verified_copy(&edited).unwrap();
    assert!(report.contains("bad=2"), "{report}");
    let mut reopened = Source::open(&edited, EncodingChoice::Auto).unwrap();
    assert_eq!(reopened.verify().bad_count, 2);
    assert_eq!(reopened.read_file("script.skl"), script);
    assert_eq!(reopened.read_file("neighbor.bin"), b"keep");
    assert_eq!(reopened.read_file("other.bin"), b"another");
    let edited_text: Vec<_> = [0xff, 0xfe]
        .into_iter()
        .chain("edited\0".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(reopened.read_file("note.txt"), edited_text);
    assert!(
        reopened
            .replace_entry("script.skl", &[5, 0xfe, 0xff, 0xff, 0xff])
            .is_err()
    );

    let mut jobs = JobRunner::new();
    assert!(jobs.spawn_save(session.source_clone().unwrap(), background.clone(), || {}));
    let events = drain_until_idle(&mut jobs);
    let [AppEvent::SaveFinished(Ok(saved))] = events.as_slice() else {
        panic!("expected one successful save result");
    };
    assert_eq!(saved.path, background);
    assert_eq!(saved.preserved_payload_issues, 2);
    let toast = session
        .apply_event(events.into_iter().next().unwrap())
        .unwrap();
    assert!(toast.contains("已有的 2 处异常"), "{toast}");

    session
        .delete_tree_entries(false, "neighbor.bin", &[], &[])
        .unwrap();
    session.save_verified_copy(&rebuilt).unwrap();
    let rebuilt = Source::open(&rebuilt, EncodingChoice::Auto).unwrap();
    assert_eq!(rebuilt.verify().bad_count, 2);
    assert_eq!(rebuilt.read_file("script.skl"), script);
    assert_eq!(rebuilt.read_file("note.txt"), edited_text);
    assert!(rebuilt.entry_size("neighbor.bin").is_none());
    assert_eq!(std::fs::read(&input).unwrap(), original);
}

#[test]
fn nkpi_edit_reopens_compact_groups_and_restores_history() {
    use std::sync::{Arc, RwLock};

    use arad_forge::core::archive::{DecompileMode, SearchKind};
    use arad_forge::service::{EditOutcome, HistoryKind, WorkspaceSession};

    let root = std::env::temp_dir();
    let input = root.join(format!("arad-forge-int-nkpi-{}.pvf", std::process::id()));
    let output = input.with_extension("output.pvf");
    let second = input.with_extension("second.pvf");
    let progress = AtomicU32::new(0);
    let encoding = EncodingChoice::Fixed(TextEncoding::UTF8);
    for (alternate, guarded) in [(false, true), (true, false)] {
        let mut malformed = nkpi_edit_fixture(alternate, guarded);
        malformed[60..64].copy_from_slice(&(-1i32).to_le_bytes());
        std::fs::write(&input, malformed).unwrap();
        assert!(Source::open(&input, encoding).is_err());

        let fixture = nkpi_edit_fixture(alternate, guarded);
        std::fs::write(&input, &fixture).unwrap();
        let source = Source::open(&input, encoding).unwrap();
        assert_eq!(source.verify().bad_count, 0);
        let mut session = WorkspaceSession::new_ephemeral();
        session.source = Some(Arc::new(RwLock::new(source)));
        session.decompile_mode = DecompileMode::NkpiTokens;
        let doc = session.select_file("script.skl").unwrap();
        assert!(!doc.read_only);
        assert!(doc.text.contains("1\t7"));
        let changed = [1, 42, 0, 0, 0, 1, 99, 0, 0, 0];
        assert!(matches!(
            session.apply_edit("#NKPI_Tokens none\n1 42\n1 99\n"),
            EditOutcome::Applied { .. }
        ));
        session.checkout_history(0).unwrap();
        assert_eq!(session.selected_raw, [1, 7, 0, 0, 0]);
        let handle = session.source_clone().unwrap();
        handle.write().unwrap().save(&output, &progress).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), fixture);
        session.checkout_history(1).unwrap();
        assert_eq!(session.selected_raw, changed);
        assert!(matches!(
            session.apply_edit("#NKPI_Tokens none\n"),
            EditOutcome::Applied { .. }
        ));
        assert!(!session.refresh_selected_file().unwrap().read_only);
        session.checkout_history(1).unwrap();

        let note = session.select_file("note.txt").unwrap();
        assert!(!note.read_only);
        assert_eq!(note.text, "a");
        assert!(matches!(
            session.apply_edit("水"),
            EditOutcome::Applied { .. }
        ));
        assert_eq!(session.selected_raw, [0xff, 0xfe, 0x34, 0x6c, 0, 0]);
        {
            let mut source = handle.write().unwrap();
            let Source::Nkpi(archive) = &*source else {
                unreachable!()
            };
            assert_eq!(
                archive
                    .search(SearchKind::Number, "42", false, 10)
                    .hits
                    .len(),
                1
            );
            source.save(&output, &progress).unwrap();
        }
        let mut reopened = Source::open(&output, encoding).unwrap();
        assert_eq!(reopened.verify().bad_count, 0);
        assert_eq!(reopened.read_file("script.skl"), changed);
        assert_eq!(reopened.read_file("neighbor.bin"), b"keep");
        assert_eq!(reopened.read_file("other.bin"), b"another");
        let Source::Nkpi(archive) = &reopened else {
            unreachable!()
        };
        assert_eq!(archive.has_guard, guarded);
        assert_eq!(archive.groups[0].1, 23);
        assert!(
            std::fs::read(&output)
                .unwrap()
                .ends_with(&fixture[fixture.len() - (archive.groups[1].0 - archive.groups[0].0)..])
        );
        reopened
            .replace_entry("script.skl", &[1, 2, 0, 0, 0])
            .unwrap();
        reopened.save(&second, &progress).unwrap();
        let Source::Nkpi(second_open) = Source::open(&second, encoding).unwrap() else {
            unreachable!()
        };
        assert_eq!(second_open.groups[0].1, 18);
        assert_eq!(second_open.read_by_path("script.skl"), [1, 2, 0, 0, 0]);

        session.history.push(
            "missing.bin".into(),
            HistoryKind::RawImport,
            String::new(),
            0,
            vec![],
            vec![],
        );
        session.history.push(
            "script.skl".into(),
            HistoryKind::RawImport,
            String::new(),
            0,
            vec![1, 0, 0, 0, 0],
            changed.to_vec(),
        );
        let cursor = session.history.cursor;
        assert!(session.checkout_history(0).is_err());
        assert_eq!(session.history.cursor, cursor);
        assert_eq!(handle.read().unwrap().read_file("script.skl"), changed);
    }
    for path in [input, output, second] {
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn classic_crypto_roundtrip_avx2_scalar_parity_and_seeded_crc32() {
    for &len in &[4usize, 16, 36, 128, 1024] {
        let orig: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let crc = crc32_seeded(&orig, 0x1234_5678);
        assert_eq!(crc, create_buff_key(&orig, orig.len(), 0x1234_5678));

        let mut fast = orig.clone();
        let mut scalar = orig.clone();
        encrypt_classic_with_key(&mut fast, crc, CLASSIC_XOR_KEY);
        encrypt_classic_scalar(&mut scalar, crc ^ CLASSIC_XOR_KEY);
        assert_eq!(fast, scalar, "encrypt parity failed at len={len}");
        assert_ne!(fast, orig);

        decrypt_classic_with_key(&mut fast, crc, CLASSIC_XOR_KEY);
        decrypt_classic_scalar(&mut scalar, crc ^ CLASSIC_XOR_KEY);
        assert_eq!(fast, orig, "decrypt fast roundtrip failed at len={len}");
        assert_eq!(scalar, orig, "decrypt scalar roundtrip failed at len={len}");
    }
}

#[test]
fn classic_op11_include_and_stringview_roundtrip() {
    let pack = build_test_pack();
    assert_eq!(
        pack.strview.get_str_text(0, "skill_name_ghostslash"),
        "鬼斩"
    );

    let mut st = StringTable::new(TextEncoding::UTF8);
    let src = "#PVF_File\r\n{11=`etc/base.etc`}\r\n[price]\r\n\t500\r\n";
    let bin = compile(&mut st, src).expect("compile op 11");
    assert!(bin.len() >= 12);
    assert_eq!(bin[0..2], [0xB0, 0xD0]);
    assert_eq!(bin[2], 0x0B, "expected 1-byte op 0x0B");

    let decomp = decompile_compat(&st, &pack.strview, &bin, bin.len(), false);
    assert!(decomp.contains("{11=`etc/base.etc`}"));
    let recompiled = compile(&mut st, &decomp).expect("recompile op 11");
    assert_eq!(recompiled, bin);
}

#[test]
fn nkpi_lcg_self_inverse_across_2mib_parallel_threshold() {
    let mut buf: Vec<u8> = (0..(2 * 1024 * 1024 + 13))
        .map(|i| (i * 17) as u8)
        .collect();
    let orig = buf.clone();
    lcg::decrypt("BodY", &mut buf);
    assert_ne!(buf, orig);
    lcg::decrypt("BodY", &mut buf);
    assert_eq!(buf, orig);
}

#[test]
fn pure_rust_aes256_fips197_c3_and_cbc_zero_iv() {
    // Official NIST FIPS-197 Appendix C.3 AES-256 test vector
    let key: [u8; 32] = std::array::from_fn(|i| i as u8);
    let pt: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    let expected_ct: [u8; 16] = [
        0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf, 0xea, 0xfc, 0x49, 0x90, 0x4b, 0x49, 0x60,
        0x89,
    ];
    assert_eq!(aes256_encrypt_block(&pt, &key), expected_ct);

    // Multi-block zero-IV AES-256-CBC roundtrip
    let mut plain = [0u8; 48];
    for (i, b) in plain.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(13).wrapping_add(7);
    }
    let mut cipher = [0u8; 48];
    let mut prev = [0u8; 16];
    for blk in 0..3 {
        let mut xored = [0u8; 16];
        for j in 0..16 {
            xored[j] = plain[blk * 16 + j] ^ prev[j];
        }
        let ct = aes256_encrypt_block(&xored, &key);
        cipher[blk * 16..(blk + 1) * 16].copy_from_slice(&ct);
        prev = ct;
    }
    let decrypted = aes256_cbc_decrypt_zero_iv(&cipher, &key);
    assert_eq!(decrypted.as_slice(), plain.as_slice());
}

#[test]
fn pure_rust_pkcs8_rsa_and_protected_client_key_derivation() {
    fn modmul(mut a: u128, mut b: u128, m: u128) -> u128 {
        a %= m;
        b %= m;
        let mut res = 0u128;
        while b > 0 {
            if b & 1 == 1 {
                res = if res >= m - a { res - (m - a) } else { res + a };
            }
            a = if a >= m - a { a - (m - a) } else { a + a };
            b >>= 1;
        }
        res
    }
    fn modpow(mut base: u128, mut exp: u128, m: u128) -> u128 {
        let mut res = 1u128;
        base %= m;
        while exp > 0 {
            if exp & 1 == 1 {
                res = modmul(res, base, m);
            }
            base = modmul(base, base, m);
            exp >>= 1;
        }
        res
    }
    fn modinv(a: u128, m: u128) -> u128 {
        let (mut t, mut new_t) = (0i128, 1i128);
        let (mut r, mut new_r) = (m as i128, a as i128);
        while new_r != 0 {
            let q = r / new_r;
            (t, new_t) = (new_t, t - q * new_t);
            (r, new_r) = (new_r, r - q * new_r);
        }
        assert_eq!(r, 1);
        if t < 0 {
            (t + m as i128) as u128
        } else {
            t as u128
        }
    }
    fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if body.len() < 128 {
            out.push(body.len() as u8);
        } else {
            out.push(0x81);
            out.push(body.len() as u8);
        }
        out.extend_from_slice(body);
        out
    }
    fn der_int(v: u128) -> Vec<u8> {
        let be = v.to_be_bytes();
        let first = be.iter().position(|&b| b != 0).unwrap_or(be.len() - 1);
        let mut body = Vec::new();
        if be[first] & 0x80 != 0 {
            body.push(0);
        }
        body.extend_from_slice(&be[first..]);
        der_tlv(0x02, &body)
    }
    fn b64_encode(data: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
            let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(T[((n >> 18) & 63) as usize] as char);
            out.push(T[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 {
                T[((n >> 6) & 63) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                T[(n & 63) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    // Two primes: M61 (61-bit) and largest 64-bit prime -> n is 125 bits (16 bytes >= 16)
    let p: u128 = (1u128 << 61) - 1;
    let q: u128 = u128::from(u64::MAX - 58);
    let n = p * q;
    let phi = (p - 1) * (q - 1);
    let e: u128 = 65537;
    let d = modinv(e, phi);

    // Build PKCS#1 RSAPrivateKey wrapped in PKCS#8 PrivateKeyInfo PEM
    let mut pkcs1_body = Vec::new();
    pkcs1_body.extend_from_slice(&der_int(0)); // version
    pkcs1_body.extend_from_slice(&der_int(n));
    pkcs1_body.extend_from_slice(&der_int(e));
    pkcs1_body.extend_from_slice(&der_int(d));
    let pkcs1 = der_tlv(0x30, &pkcs1_body);

    let alg_id = der_tlv(
        0x30,
        &[
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
        ],
    );
    let mut pkcs8_body = Vec::new();
    pkcs8_body.extend_from_slice(&der_int(0));
    pkcs8_body.extend_from_slice(&alg_id);
    pkcs8_body.extend_from_slice(&der_tlv(0x04, &pkcs1));
    let pkcs8_der = der_tlv(0x30, &pkcs8_body);
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----",
        b64_encode(&pkcs8_der)
    );

    // Embed 2 PEM blocks + 64-hex CONFIG_KEY in synthetic client exe bytes
    let cfg_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let mut fake_exe = Vec::new();
    fake_exe.extend_from_slice(b"MZ\x00\x00dummy");
    fake_exe.extend_from_slice(pem.as_bytes());
    fake_exe.extend_from_slice(b"\x00gap\x00");
    fake_exe.extend_from_slice(pem.as_bytes());
    fake_exe.extend_from_slice(b"\x00\x00key=");
    fake_exe.extend_from_slice(cfg_hex.as_bytes());
    fake_exe.extend_from_slice(b"\x00tail");

    let (extracted_pem, cfg_key) =
        extract_client_keys_from_bytes(&fake_exe).expect("extract client keys");
    assert_eq!(extracted_pem, pem);

    let first_pem_layout = format!(
        "MZ\0{pem}\0key={cfg_hex}\0-----BEGIN PRIVATE KEY-----\nplaceholder\n-----END PRIVATE KEY-----\0"
    );
    assert_eq!(
        extract_client_keys_from_bytes(first_pem_layout.as_bytes()).unwrap(),
        (pem.clone(), cfg_key)
    );

    // Prepare 256-byte segment key plaintext -> AES-256-CBC encrypt -> RSA PKCS#1 v1.5 encrypt in 4-byte chunks
    let expected_keys: Vec<u8> = (0..256).map(|i| (i * 29 + 3) as u8).collect();
    let mut aes_ct = vec![0u8; 256];
    let mut prev = [0u8; 16];
    for blk in 0..16 {
        let mut xored = [0u8; 16];
        for j in 0..16 {
            xored[j] = expected_keys[blk * 16 + j] ^ prev[j];
        }
        let ct = aes256_encrypt_block(&xored, &cfg_key);
        aes_ct[blk * 16..(blk + 1) * 16].copy_from_slice(&ct);
        prev = ct;
    }

    let mut sk_dat = Vec::new();
    for chunk in aes_ct.chunks(4) {
        // 16-byte PKCS#1 v1.5 block: 0x00 || 0x02 || 9 non-zero pad bytes || 0x00 || 4 msg bytes
        let mut em = [0u8; 16];
        em[1] = 0x02;
        for b in &mut em[2..11] {
            *b = 0x5A;
        }
        em[11] = 0x00;
        em[12..16].copy_from_slice(chunk);
        let m = u128::from_be_bytes(em);
        let c = modpow(m, e, n);
        sk_dat.extend_from_slice(&c.to_be_bytes());
    }

    let derived =
        derive_segment_keys_from_bytes(&extracted_pem, &sk_dat, &cfg_key).expect("derive sk.dat");
    assert_eq!(derived, expected_keys);
}

#[test]
fn shared_string_index_keeps_first_duplicate_and_roundtrips_raw_offsets() {
    let mut original = StringTable::new(TextEncoding::UTF8);
    original.add("[name]");
    for i in 0..4096 {
        original.add(if i % 2 == 0 { "同一条目" } else { "" });
    }
    let bytes = original.create_string_table();
    let mut table = StringTable::new(TextEncoding::UTF8);
    table.load(&bytes, TextEncoding::UTF8, false).unwrap();
    assert_eq!(table.name_label, Some(0));
    assert_eq!(table.get_index("同一条目"), Some(1));
    assert_eq!(table.get_index(""), Some(2));
    let mut invalid = bytes.clone();
    invalid[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    assert!(table.load(&invalid, TextEncoding::KR, false).is_err());
    assert_eq!(table.create_string_table(), bytes);
    let mut edited = table.clone();
    edited.add("new");
    assert_eq!(table.get_index("new"), None);
    assert_eq!(edited.get_index("new"), Some(4097));
}

#[test]
fn tree_index_counts_shared_prefixes_and_keeps_distinct_file_keys() {
    let tree = TreeIndex::build([
        r"Folder\Sub\图像.IMG",
        "folder/sub/b.img",
        "/folder/sub/b.img",
        "folder/subset/c.img",
        "folder/direct.img",
        "root.lst",
        "",
    ]);
    assert_eq!(tree.total_files, 6);
    assert_eq!(tree.recursive_file_count(""), Some(6));
    assert_eq!(tree.dir_subdirs(""), ["folder"]);
    assert_eq!(tree.dir_subdirs("folder"), ["sub", "subset"]);
    assert_eq!(tree.recursive_file_count("folder"), Some(5));
    assert_eq!(tree.recursive_file_count("folder/sub"), Some(3));
    assert_eq!(
        tree.dir_files_owned("folder/sub"),
        [
            ("b.img".into(), "/folder/sub/b.img".into()),
            ("b.img".into(), "folder/sub/b.img".into()),
            ("图像.img".into(), "folder/sub/图像.img".into()),
        ]
    );
    assert!(TreeIndex::build([""]).is_empty());
}

#[test]
fn tree_index_builds_and_expands_categories() {
    let tree = TreeIndex::build([
        "character/swordman/swordman.chr",
        "equipment/weapon/katana.equ",
        "stringtable.bin",
    ]);
    assert_eq!(tree.total_files, 3);
    let expanded = std::collections::HashSet::from(["character".to_owned()]);
    let rows = tree.visible_rows(&expanded);
    assert!(rows.iter().any(|r| r.full_path == "character/swordman"));
}

#[test]
#[ignore]
fn real_all_7_pvfs_tree_notes_and_string_links() {
    use arad_forge::core::archive::{DecompileMode, Rendered, Source};

    let cases = [
        "CN70", "JPS2", "CNS4", "JPNKPI", "US60-CN", "US23", "KRS2A5",
    ];
    for label in cases {
        let path = super::fixtures::local_corpus_path(label);
        let p = path.as_path();
        assert!(p.is_file(), "missing required corpus: {label}");
        let src = Source::open(p, EncodingChoice::Auto)
            .unwrap_or_else(|e| panic!("failed to open {label}: {e}"));
        let paths = src.paths();

        let mut samples: Vec<String> = Vec::new();
        for (prefix, ext, take_n) in [
            ("skill/", ".skl", 10usize),
            ("equipment/", ".equ", 6),
            ("monster/", ".mob", 4),
            ("itemshop/", ".shp", 3),
            ("creature/", ".cre", 3),
        ] {
            for fp in paths
                .iter()
                .filter(|x| x.starts_with(prefix) && x.ends_with(ext))
                .take(take_n)
            {
                samples.push(fp.clone());
            }
        }

        let mut named = 0usize;
        let mut bad_utf = 0usize;
        let mut link_oob = 0usize;
        for fp in &samples {
            if let Some(nm) = src.script_name(fp) {
                named += 1;
                if nm.contains('\u{FFFD}') || nm.contains("越界") {
                    bad_utf += 1;
                }
            }
            if let Source::Classic(ref pack) = src {
                let rendered = src.render(fp, DecompileMode::Structured, false);
                if let Rendered::Script { text, .. } | Rendered::Text { text, .. } = rendered {
                    let mut rest = text.as_str();
                    while let Some(lt) = rest.find('<') {
                        rest = &rest[lt + 1..];
                        let Some(gt) = rest.find('>') else { break };
                        let inner = &rest[..gt];
                        rest = &rest[gt + 1..];
                        if let Some((id_s, key)) = inner.split_once("::")
                            && let Ok(id) = id_s.trim().parse::<i32>()
                        {
                            let val = pack.strview.get_str_text(id, key.trim());
                            if val.contains("越界") || val.contains("未找到字符串组") {
                                link_oob += 1;
                            }
                        }
                    }
                }
            }
        }

        assert!(named > 0, "{label}: expected native [name] notes");
        assert_eq!(bad_utf, 0, "{label}: invalid utf in tree names");
        assert_eq!(link_oob, 0, "{label}: string-link OOB");
    }
}

#[test]
fn classic_creation_and_staged_readback_require_the_requested_logical_path() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("test.pvf");
    let mut pack = build_test_pack();
    let before = pack.paths();
    for path in ["etc/😀.txt", "etc/zero\0.txt", "etc/trailing.txt\0"] {
        assert!(
            pack.try_upsert_file_by_path(path, b"bad")
                .unwrap_err()
                .contains("CP949")
        );
        assert!(!pack.upsert_file_by_path(path, b"bad"));
        assert_eq!(pack.paths(), before);
        assert!(pack.get_file(path).is_none());
    }
    assert!(
        pack.try_upsert_file_by_path(r"Etc\한글.TXT", b"body")
            .unwrap()
    );
    pack.save_verified_new(&out, &[]).unwrap();
    let mut reopened = ClassicPack::open(&out, EncodingChoice::Auto).unwrap();
    assert_eq!(
        reopened.file_data_by_path("etc/한글.txt").unwrap().as_ref(),
        b"body"
    );

    // Raw directory bytes and CRCs still agree. Only the logical path differs.
    let other = dir.path().join("other.pvf");
    reopened.get_file_mut("etc/한글.txt").unwrap().name = "etc/wrong.txt".into();
    let err = reopened.save_verified_new(&other, &[]).unwrap_err();
    assert!(err.contains("逻辑路径"), "{err}");
    assert!(!other.exists());
    std::fs::write(&other, b"keep").unwrap();
    let entry = pack.get_file_mut("etc/한글.txt").unwrap();
    entry.name_bytes = b"etc/other.txt".to_vec();
    entry.name_hash = arad_forge::core::archive::crypto::filename_hash(&entry.name_bytes);
    entry.write_file_data(b"body");
    assert!(
        pack.save(&other, &AtomicU32::new(0))
            .unwrap_err()
            .contains("逻辑路径")
    );
    assert_eq!(std::fs::read(&other).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn classic_verification_rejects_a_stale_lookup_even_when_all_rows_match() {
    let dir = tempfile::tempdir().unwrap();
    let mut pack = build_test_pack();
    let out = dir.path().join("stale.pvf");
    let wrong = pack.get_file_index("stringtable.bin").unwrap();
    pack.index.insert("etc/empty.etc".into(), wrong);
    let err = pack.save_verified_new(&out, &[]).unwrap_err();
    assert!(err.contains("逻辑路径"), "{err}");
    assert!(!out.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn classic_exact_names_take_priority_and_invalid_renames_are_atomic() {
    use arad_forge::core::archive::classic::PvfFile;
    let mut pack = ClassicPack::from_memory_files(
        vec![b'G'; 16],
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[("note.txt", b"keep"), (" note.txt", b"old")],
    );
    assert!(!pack.try_upsert_file_by_path(" NOTE.TXT", b"new").unwrap());
    assert_eq!(
        pack.file_data_by_path("note.txt").unwrap().as_ref(),
        b"keep"
    );
    assert_eq!(
        pack.file_data_by_path(" note.txt").unwrap().as_ref(),
        b"new"
    );
    let mut row = PvfFile::new_empty("old.txt");
    let original = row.clone();
    for bad in ["etc/😀.txt", "etc/bad\0name", ""] {
        assert!(row.try_rename(bad).is_err());
        assert_eq!(row, original);
    }
    row.try_rename(r"Etc\한글.TXT").unwrap();
    assert_eq!(row.name, "etc/한글.txt");
    assert_eq!(row.checksum, row.name_hash);
    row.write_file_data(b"body");
    row.override_data = None;
    let mapped = row.clone();
    assert!(row.try_rename("other.txt").is_err());
    assert_eq!(row, mapped);
}

#[test]
fn classic_clearing_a_payload_resets_its_crc_but_preserves_untouched_empty_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut pack = build_test_pack();
    let path = "etc/clear.txt";
    assert!(pack.upsert_file_by_path(path, b"non-empty"));
    pack.get_file_mut("etc/empty.etc").unwrap().checksum = 42;
    assert!(pack.write_file_by_path(path, b""));
    let out = dir.path().join("empty.pvf");
    pack.save_verified_new(&out, &[]).unwrap();
    let reopened = ClassicPack::open(&out, EncodingChoice::Auto).unwrap();
    let row = reopened.get_file(path).unwrap();
    assert_eq!(row.data_len, 0);
    assert_eq!(row.checksum, crc32_seeded(&[], row.name_hash));
    assert_eq!(reopened.get_file("etc/empty.etc").unwrap().checksum, 42);
}

#[test]
fn decorated_legacy_direction_codes_keep_their_language_keys_and_inline_notes() {
    use arad_forge::core::script::{buffer::TextBuffer, dungeon, structure, syntax};
    use arad_forge::core::text::mixed::{TextCodec, decode_text_file, encode_text_file};
    let raw = b"[greed]\r\n`\xa1\xbaLan\xa1\xbbfor japan_12:\xa6\xbb \xa6\xda`\r\n[greed]\r\n`\xa6\xe0 \xa6\xda // note\r\n \xa6\xbb \xa6\xd9`\r\n[value] 1";
    let codec = TextCodec {
        base: TextEncoding::KR,
        comment: TextEncoding::KR,
    };
    let path = "example.map";
    let shown = decode_text_file(path, raw, codec).text;
    assert!(shown.contains("for japan_12:FF BB"));
    assert!(shown.contains("JJ BB // note"));
    let buf = TextBuffer::from_text(&shown);
    let lines = buf.lines();
    let doc = structure::analyze(lines, &syntax::line_string_states(lines));
    let layouts = dungeon::layouts(lines, &doc.sections);
    let first = &layouts[0].grid.as_ref().unwrap().rooms[0];
    assert_eq!(&lines[first.pos.line][first.pos.col..first.end().col], "FF");
    assert_eq!(layouts[1].grid.as_ref().unwrap().height, 2);
    assert_eq!(encode_text_file(path, &shown, codec, raw).unwrap(), raw);
    let edited = shown.replace("[value] 1", "[value] 2");
    let mut expected = raw.to_vec();
    *expected.last_mut().unwrap() = b'2';
    assert_eq!(
        encode_text_file(path, &edited, codec, raw).unwrap(),
        expected
    );
    assert!(encode_text_file(path, &shown.replace("FF BB", "AA AA"), codec, raw).is_err());
}
