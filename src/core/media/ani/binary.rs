// SPDX-License-Identifier: GPL-3.0-only
//! Compiled ANI. Keep the on-disk fields separate from the playback model:
//! preview timing limits must never change stored delays on save.

use super::{AniData, AniFrame, MAX_DELAY_MS, MIN_DELAY_MS};
use std::borrow::Cow;

mod editor;
pub(crate) use editor::{binary_ani_matches_number, same_ani_text};
pub use editor::{decode_binary_ani, encode_binary_ani};

/// Read a compiled ANI replacement as editable text, or return None for valid binary.
pub(crate) fn read_ani_import(incoming: &[u8]) -> Result<Option<Cow<'_, str>>, String> {
    if BinaryAni::parse(incoming).is_some() {
        return Ok(None);
    }
    let (encoding, bytes) = match incoming {
        [0xff, 0xfe, rest @ ..] => (encoding_rs::UTF_16LE, rest),
        [0xfe, 0xff, rest @ ..] => (encoding_rs::UTF_16BE, rest),
        [0xef, 0xbb, 0xbf, rest @ ..] => (encoding_rs::UTF_8, rest),
        _ => match std::str::from_utf8(incoming) {
            Ok(text) => return import_ani_text(Cow::Borrowed(text)),
            Err(_) => (encoding_rs::EUC_KR, incoming),
        },
    };
    let text = encoding
        .decode_without_bom_handling_and_without_replacement(bytes)
        .ok_or("无法无损读取导入的 ANI 文本")?;
    import_ani_text(text)
}

fn import_ani_text(text: Cow<'_, str>) -> Result<Option<Cow<'_, str>>, String> {
    if text.contains('\0')
        || !text
            .lines()
            .map(super::strip_comment)
            .map(str::trim)
            .find(|s| !s.is_empty() && !s.eq_ignore_ascii_case("#PVF_File"))
            .is_some_and(|s| s.starts_with('['))
    {
        return Err("导入文件不是有效的 ANI 文本或二进制 ANI".into());
    }
    Ok(Some(text))
}

const MAX_FRAMES: usize = 4096;
const MAX_PATHS: usize = 64;
const MAX_PATH_BYTES: usize = 1024;
const NO_PATH: u16 = u16::MAX;

#[derive(PartialEq)]
struct BinaryAni<'a> {
    paths: Vec<Vec<u8>>,
    header: Tags<'a>,
    frames: Vec<Frame<'a>>,
    padding: Vec<u8>,
}

#[derive(PartialEq)]
struct Frame<'a> {
    boxes: Tags<'a>,
    path: u16,
    index: u16,
    pos: [i32; 2],
    tags: Tags<'a>,
}

// Preserve the presence, order and exact payload of extension tags as well
// as the distinction between an omitted field and an explicit default.
#[derive(PartialEq)]
struct Tags<'a>(Vec<(u16, Cow<'a, [u8]>)>);

enum Section {
    Header,
    Boxes,
    Frame,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(bytes)
    }
    fn word(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(*self.take(2)?.first_chunk()?))
    }
    fn int(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(*self.take(4)?.first_chunk()?))
    }
    fn tags(&mut self, section: Section) -> Option<Tags<'a>> {
        let count = usize::from(self.word()?);
        // Only boxes may repeat arbitrarily. Limit speculative allocations
        // for a corrupt count before the payload has been checked.
        if count > self.0.len() / 2 || (!matches!(section, Section::Boxes) && count > 256) {
            return None;
        }
        let mut tags = Vec::with_capacity(count.min(32));
        for _ in 0..count {
            let id = self.word()?;
            let len = match (&section, id) {
                (Section::Header, 0 | 1) => 1,
                (Section::Header, 3 | 28) => 2,
                (Section::Header, 18) => 15,
                (Section::Boxes, 14 | 15) => 24,
                (Section::Frame, 1 | 10) => 1,
                (Section::Frame, 7 | 27) => 8,
                (Section::Frame, 8 | 9 | 12 | 23 | 26) => 4,
                (Section::Frame, 11) => match u16::from_le_bytes(*self.0.first_chunk()?) {
                    0..=4 => 2,
                    5 => 5,
                    // Extended effect: type followed by two little-endian words.
                    6 => 6,
                    _ => return None,
                },
                (Section::Frame, 13 | 24) => 2,
                (Section::Frame, 16) => {
                    let len = u32::from_le_bytes(*self.0.first_chunk()?) as usize;
                    if len > 259 {
                        return None;
                    }
                    4 + len
                }
                (Section::Frame, 17 | 25) => 0,
                _ => return None,
            };
            tags.push((id, Cow::Borrowed(self.take(len)?)));
        }
        Some(Tags(tags))
    }
}

impl Tags<'_> {
    fn get(&self, id: u16) -> Option<&[u8]> {
        self.0
            .iter()
            .rev()
            .find(|t| t.0 == id)
            .map(|t| t.1.as_ref())
    }
    fn byte(&self, id: u16, default: u8) -> u8 {
        self.get(id).map_or(default, |v| v[0])
    }
    fn word(&self, id: u16) -> u16 {
        self.get(id).map_or(0, |v| u16::from_le_bytes([v[0], v[1]]))
    }
    fn put(&mut self, id: u16, bytes: Vec<u8>) -> Result<(), &'static str> {
        if self.get(id) == Some(bytes.as_slice()) {
            return Ok(());
        }
        let mut matches = self.0.iter_mut().filter(|t| t.0 == id);
        if let Some(tag) = matches.next() {
            if matches.next().is_some() {
                return Err("原文件有重复标签，无法确定要修改的字段");
            }
            tag.1 = Cow::Owned(bytes);
        } else {
            self.0.push((id, Cow::Owned(bytes)));
        }
        Ok(())
    }
}

impl Frame<'_> {
    fn rate(&self) -> [f32; 2] {
        self.tags.get(7).map_or([1.0; 2], |v| {
            [
                f32::from_le_bytes(*v.first_chunk().unwrap()),
                f32::from_le_bytes(*v.last_chunk().unwrap()),
            ]
        })
    }
    fn rotate(&self) -> f32 {
        self.tags
            .get(8)
            .map_or(0.0, |v| f32::from_le_bytes(*v.first_chunk().unwrap()))
    }
    fn rgba(&self) -> [u8; 4] {
        self.tags
            .get(9)
            .map_or([255; 4], |v| *v.first_chunk().unwrap())
    }
    fn delay(&self) -> i32 {
        self.tags
            .get(12)
            .map_or(0, |v| i32::from_le_bytes(*v.first_chunk().unwrap()))
    }
}

fn label(bytes: &[u8]) -> Cow<'_, str> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    std::str::from_utf8(bytes)
        .map(Cow::Borrowed)
        .unwrap_or_else(|_| encoding_rs::EUC_KR.decode_without_bom_handling(bytes).0)
}

impl<'a> BinaryAni<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let mut r = Reader(data);
        let count = r.word()? as usize;
        let npaths = r.word()? as usize;
        if count > MAX_FRAMES || npaths > MAX_PATHS || data.len() > 2 * 1024 * 1024 {
            return None;
        }
        let mut paths = Vec::with_capacity(npaths);
        for _ in 0..npaths {
            let len = r.int()? as usize;
            if !(1..=MAX_PATH_BYTES).contains(&len) {
                return None;
            }
            paths.push(r.take(len)?.to_vec());
        }
        let header = r.tags(Section::Header)?;
        if r.0.len() < count * 14 {
            return None;
        }
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            let boxes = r.tags(Section::Boxes)?;
            let path = r.word()?;
            let index = if path == NO_PATH {
                0
            } else {
                paths.get(path as usize)?;
                r.word()?
            };
            let pos = [r.int()?, r.int()?];
            let tags = r.tags(Section::Frame)?;
            let frame = Frame {
                boxes,
                path,
                index,
                pos,
                tags,
            };
            if !frame.rate().iter().all(|v| v.is_finite()) || !frame.rotate().is_finite() {
                return None;
            }
            frames.push(frame);
        }
        // Some entries include the archive's final alignment bytes.
        if !r.0.is_empty() && (count == 0 || r.0.len() > 3 || !data.len().is_multiple_of(4)) {
            return None;
        }
        Some(Self {
            paths,
            header,
            frames,
            padding: r.0.to_vec(),
        })
    }
}

pub fn parse_binary_ani(data: &[u8]) -> Option<AniData> {
    let ani = BinaryAni::parse(data)?;
    if ani.frames.is_empty() {
        return None;
    }
    let paths: Vec<_> = ani.paths.iter().map(|p| label(p)).collect();
    let frames = ani
        .frames
        .iter()
        .map(|f| {
            let [rate_x, rate_y] = f.rate();
            let delay = f.delay();
            AniFrame {
                // NO_PATH carries no image index. Keep the timed transparent
                // step instead of showing sprite zero of an unrelated path.
                image_path: paths
                    .get(f.path as usize)
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                frame_index: f.index as usize,
                pos_x: f.pos[0],
                pos_y: f.pos[1],
                rate_x,
                rate_y,
                rotate: f.rotate(),
                rgba: f.rgba(),
                additive: matches!(f.tags.word(11), 1 | 2),
                delay_ms: if delay > 0 {
                    (delay as u32).clamp(MIN_DELAY_MS, MAX_DELAY_MS)
                } else {
                    super::DEFAULT_DELAY_MS
                },
            }
        })
        .collect();
    Some(AniData {
        is_binary: true,
        is_loop: ani.header.byte(0, 0) != 0,
        frames,
    })
}
