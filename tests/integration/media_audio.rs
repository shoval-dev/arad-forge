// SPDX-License-Identifier: GPL-3.0-only
use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img};
use arad_forge::core::archive::npk::NpkArchive;
use arad_forge::core::media::audio::{AudioFormat, decode_audio};
use arad_forge::core::media::{ImagePackLibrary, ImgDocument};

pub fn pcm_wav() -> Vec<u8> {
    let mut b = b"RIFF\0\0\0\0WAVEJUNK\x01\0\0\0X\0fmt \x10\0\0\0".to_vec();
    b.extend_from_slice(&[1, 0, 1, 0]);
    b.extend_from_slice(&8000u32.to_le_bytes());
    b.extend_from_slice(&8000u32.to_le_bytes());
    b.extend_from_slice(&[1, 0, 8, 0]);
    b.extend_from_slice(b"data\x04\0\0\0\x00\x80\xff\x40");
    let len = b.len() as u32 - 8;
    b[4..8].copy_from_slice(&len.to_le_bytes());
    b
}

#[test]
fn wav_chunk_walk_unsigned_pcm_and_truncation() {
    let b = pcm_wav();
    let decoded = decode_audio(&b).unwrap();
    assert_eq!(decoded.samples, [-32768, 0, 32512, -16384]);
    assert_eq!((decoded.channels, decoded.sample_rate), (1, 8000));
    assert_eq!(decoded.format, AudioFormat::Wav);
    for n in 0..b.len() {
        assert!(decode_audio(&b[..n]).is_err(), "truncated {n}");
    }
    let mut bad = b;
    bad[30..34].copy_from_slice(&0u32.to_le_bytes()); // sample rate
    assert!(decode_audio(&bad).is_err());
    assert!(decode_audio(b"OggSgarbage").is_err());
}

#[test]
fn legacy_plaintext_and_xor_npk_keep_sprite_and_sound_paths() {
    let img = build_synthetic_v2_img();
    let wav = pcm_wav();
    let entries = [
        ("sprite/test.img", img.as_slice()),
        ("sounds/test.wav", wav.as_slice()),
        ("music/test.ogg", b"OggSinvalid".as_slice()),
    ];
    for plain in [true, false] {
        let mut bytes = build_synthetic_npk(&entries);
        if plain {
            for (i, (name, _)) in entries.iter().enumerate() {
                let slot = &mut bytes[20 + i * 264 + 8..20 + (i + 1) * 264];
                slot.fill(0);
                slot[..name.len()].copy_from_slice(name.as_bytes());
            }
        }
        let path =
            std::env::temp_dir().join(format!("arad_audio_{}_{}.npk", std::process::id(), plain));
        std::fs::write(&path, bytes).unwrap();
        let archive = NpkArchive::open(&path).unwrap();
        assert_eq!(archive.entries.len(), 3);
        assert_eq!(NpkArchive::read_index_only(&path).unwrap().len(), 3);
        assert_eq!(archive.read_slice("Sounds\\TEST.WAV"), Some(wav.as_slice()));
        assert!(archive.read_slice("sprite/sounds/test.wav").is_none());
        assert!(archive.read_slice("test.img").is_some());
        drop(archive);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn v1_raw_declared_length_must_not_skip_last_frame() {
    // First frame declares 80 bytes, placing its declared end at EOF. Its true
    // 16-bit payload is 40 bytes, followed by a 36-byte header + 4 pixel bytes.
    let mut b = b"Neople Image File".to_vec();
    b.resize(24, 0);
    b.extend_from_slice(&1i32.to_le_bytes());
    b.extend_from_slice(&2i32.to_le_bytes());
    for (width, declared) in [(20i32, 80i32), (2, 8)] {
        for v in [14, 5, width, 1, declared, 0, 0, width, 1] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for _ in 0..width {
            b.extend_from_slice(&0xfc00u16.to_le_bytes());
        }
    }
    let doc = ImgDocument::parse(&b).unwrap();
    assert_eq!(doc.frame_count(), 2);
    let image = doc.decode_frame_tight(&b, 1, 0).unwrap();
    assert_eq!((image.width, image.height), (2, 1));
    assert_eq!(image.rgba, [255, 0, 0, 255, 255, 0, 0, 255]);
}

#[test]
fn oldest_v1_28_byte_header_and_wav_unpadded_metadata() {
    let mut b = b"Neople Image File".to_vec();
    b.resize(24, 0);
    b.extend_from_slice(&1i32.to_le_bytes());
    b.extend_from_slice(&1i32.to_le_bytes());
    for v in [14i32, 1, 1, 1, 4, 2, 2] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&0xfc00u16.to_le_bytes());
    let doc = ImgDocument::parse(&b).unwrap();
    assert_eq!(doc.frames[0].pixel_offset, 60);
    assert_eq!(
        doc.decode_frame_tight(&b, 0, 0).unwrap().rgba,
        [255, 0, 0, 255]
    );
    let mut wav = pcm_wav();
    let data_pos = wav.windows(4).position(|w| w == b"data").unwrap();
    wav[data_pos + 4..data_pos + 8].copy_from_slice(&3u32.to_le_bytes());
    wav.pop();
    wav.extend_from_slice(b"LIST\x04\0\0\0INFO");
    let len = wav.len() as u32 - 8;
    wav[4..8].copy_from_slice(&len.to_le_bytes());
    assert_eq!(decode_audio(&wav).unwrap().samples, [-32768, 0, 32512]);
}

#[test]
#[ignore = "requires ARAD_MEDIA_CLIENT pointing to a local client"]
fn real_media_corpus() {
    let root =
        std::path::PathBuf::from(std::env::var_os("ARAD_MEDIA_CLIENT").expect("ARAD_MEDIA_CLIENT"));
    let mut images = 0;
    let mut empty_images = 0;
    let mut image_failures = Vec::new();
    for file in std::fs::read_dir(root.join("ImagePacks2"))
        .unwrap()
        .flatten()
    {
        if !file
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("npk"))
        {
            continue;
        }
        let archive = NpkArchive::open(&file.path()).unwrap();
        assert_eq!(
            archive.entries.len(),
            NpkArchive::read_index_only(&file.path()).unwrap().len()
        );
        for entry in &archive.entries {
            if !entry.path_lower.ends_with(".img") {
                continue;
            }
            if entry.size == 0 {
                empty_images += 1;
                continue;
            }
            let blob = archive.read_slice(&entry.path_lower).unwrap();
            let result =
                ImgDocument::parse(blob).and_then(|doc| doc.decode_frame_tight(blob, 0, 0));
            match result {
                Ok(_) => images += 1,
                Err(e) => image_failures.push(format!("{}: {e}", entry.path_lower)),
            }
        }
    }
    let mut audio_count = 0;
    let mut empty_audio = 0;
    let mut samples = 0usize;
    for file in std::fs::read_dir(root.join("SoundPacks"))
        .unwrap()
        .flatten()
    {
        if !file
            .path()
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("npk"))
        {
            continue;
        }
        let archive = NpkArchive::open(&file.path()).unwrap();
        for entry in &archive.entries {
            if entry.size == 0 {
                empty_audio += 1;
                continue;
            }
            let bytes = archive.read_slice(&entry.path_lower).unwrap();
            let decoded = decode_audio(bytes)
                .unwrap_or_else(|e| panic!("{} {}: {e}", file.path().display(), entry.path_lower));
            audio_count += 1;
            samples += decoded.samples.len();
        }
    }
    println!(
        "CORPUS {} images_ok={images} images_failed={} images_empty={empty_images} audio_ok={audio_count} audio_empty={empty_audio} samples={samples}",
        root.display(),
        image_failures.len()
    );
    for err in image_failures.iter().take(12) {
        println!("IMAGE_FAILURE {err}");
    }
    assert!(images > 0 && audio_count > 0);
    // Some clients intentionally contain empty placeholder frames. Report these
    // separately; the screenshot's 40jp swordman image must decode every frame.
    if root
        .join("ImagePacks2/sprite_character_swordman.NPK")
        .is_file()
    {
        let lib = ImagePackLibrary::open(&root).unwrap();
        if let Some((blob, _)) = lib.read_img_blob("Character/Swordman/sm_body.img") {
            let doc = ImgDocument::parse(&blob).unwrap();
            for i in 0..doc.frame_count() {
                doc.decode_frame_tight(&blob, i, 0).unwrap();
            }
            println!("SWORDMAN all {} frames decoded", doc.frame_count());
        }
    }
}

#[cfg(any(windows, all(target_os = "linux", feature = "gui")))]
#[test]
#[ignore = "opens the native audio device at zero volume"]
fn native_audio_transport() {
    use arad_forge::core::media::audio::DecodedAudio;
    use arad_forge::service::audio::AudioPlayer;
    use std::{sync::Arc, thread::sleep, time::Duration};
    let samples = (0..44100)
        .map(|i| ((i as f32 * 440.0 * std::f32::consts::TAU / 44100.0).sin() * 1000.0) as i16)
        .collect();
    let mut p = AudioPlayer::new(Arc::new(DecodedAudio {
        format: AudioFormat::Wav,
        channels: 1,
        sample_rate: 44100,
        samples,
    }))
    .unwrap();
    p.play_from(0.0, 0).unwrap(); // exercise output without making a test tone audible
    sleep(Duration::from_millis(150));
    assert!(p.position() > 0.0 && p.is_playing());
    p.pause().unwrap();
    let paused = p.position();
    sleep(Duration::from_millis(80));
    assert!((p.position() - paused).abs() < 0.03);
    p.resume().unwrap();
    sleep(Duration::from_millis(80));
    assert!(p.position() > paused);
    p.play_from(0.7, 0).unwrap();
    sleep(Duration::from_millis(80));
    assert!(p.position() >= 0.7);
    p.stop().unwrap();
    assert_eq!(p.position(), 0.0);
    assert!(!p.is_playing());
    println!("native play/advance/pause/resume/seek/stop OK");
}
