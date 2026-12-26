// SPDX-License-Identifier: GPL-3.0-only
//! Pure-Rust Neople `.ani` animation parser & frame compositor.
//!
//! Supports BOTH DNF `.ani` formats seamlessly:
//! 1. **S2A5 Binary `.ani`** (`CNAnimationLoader::Load`, exact port of `S2Ani.cs` &
//!    `ani-official-parse.cjs`, extracting image paths, frame numbers, offsets, delay, tint, loop).
//! 2. **Text `.ani`** (Classic `B0 D0` decompiled scripts and plain-text `.ani` files with
//!    `[FRAME000]`, `[IMAGE]`, `[IMAGE POS]`, `[IMAGE RATE]`, `[IMAGE ROTATE]`, `[RGBA]`, `[DELAY]`).

mod binary;
pub(crate) use binary::{binary_ani_matches_number, read_ani_import, same_ani_text};
pub use binary::{decode_binary_ani, encode_binary_ani, parse_binary_ani};

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};

use super::canvas::{RgbaSurface, RgbaSurfaceMut, blit_rgba_on_clear};
use super::img::{ImgFrameMeta, ImgVersion, decode_frame_pixels};
use super::pack_library::{ImagePackLibrary, ImgAsset};

const DEFAULT_DELAY_MS: u32 = 100;
const MIN_DELAY_MS: u32 = 24;
const MAX_DELAY_MS: u32 = 3000;
const MAX_ANI_CANVAS: i64 = 512;

#[derive(Clone, Debug, PartialEq)]
pub struct AniFrame {
    pub image_path: String,
    pub frame_index: usize,
    pub pos_x: i32,
    pub pos_y: i32,
    pub delay_ms: u32,
    pub rgba: [u8; 4],
    pub rate_x: f32,
    pub rate_y: f32,
    pub rotate: f32,
    /// DODGE or LINEARDODGE: black contributes no light.
    pub additive: bool,
}

impl Default for AniFrame {
    fn default() -> Self {
        Self {
            image_path: String::new(),
            frame_index: 0,
            pos_x: 0,
            pos_y: 0,
            delay_ms: DEFAULT_DELAY_MS,
            rgba: [255, 255, 255, 255],
            rate_x: 1.0,
            rate_y: 1.0,
            rotate: 0.0,
            additive: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AniData {
    pub is_binary: bool,
    pub is_loop: bool,
    pub frames: Vec<AniFrame>,
}

/// One composited RGBA frame of a rendered `.ani` animation on a unified shared canvas.
#[derive(Clone, Debug)]
pub struct RenderedAniFrame<P = Vec<u8>> {
    pub rgba: P,
    pub delay_ms: u32,
    pub source_img: String,
    pub source_frame: usize,
}

/// Aligned animation. The default owns all RGBA buffers for batch callers.
#[derive(Clone, Debug)]
pub struct RenderedAnimation<P = Vec<u8>> {
    pub width: u32,
    pub height: u32,
    pub is_binary: bool,
    pub is_loop: bool,
    pub total_declared_frames: usize,
    pub frames: Vec<RenderedAniFrame<P>>,
}

/// Parses an `.ani` file from raw archive bytes plus optional decompiled/decoded text.
pub fn parse_ani(raw_bytes: &[u8], text_opt: Option<&str>) -> Option<AniData> {
    // Classic binary PVF script (`0xB0 0xD0`) and NKPI/Protected headerless token scripts
    // decompile to `#PVF_File` text; parse that text first so headerless token streams never
    // collide with speculative `BinaryAni` parsing.
    let is_classic_script = raw_bytes.len() >= 2 && raw_bytes[0] == 0xB0 && raw_bytes[1] == 0xD0;
    if let Some(txt) = text_opt
        && txt.trim_start().starts_with("#PVF_File")
        && let Some(parsed) = parse_text_ani(txt)
    {
        return Some(parsed);
    }
    if !is_classic_script && let Some(bin) = parse_binary_ani(raw_bytes) {
        return Some(bin);
    }
    if let Some(txt) = text_opt
        && let Some(parsed) = parse_text_ani(txt)
    {
        return Some(parsed);
    }
    if !is_classic_script {
        let lossy = String::from_utf8_lossy(raw_bytes);
        return parse_text_ani(&lossy);
    }
    None
}

struct AniToken {
    text: String,
    quoted: bool,
}

// Both text and compiled scripts feed the same section semantics. A tag
// starts a new section even when its name or values are not used for preview.
struct AniSections {
    data: AniData,
    image_paths: Vec<String>,
    tag: String,
    values: Vec<AniToken>,
}

impl AniSections {
    fn new() -> Self {
        Self {
            data: AniData {
                is_binary: false,
                is_loop: true,
                frames: Vec::new(),
            },
            image_paths: Vec::new(),
            tag: String::new(),
            values: Vec::new(),
        }
    }

    fn start(&mut self, tag: &str) {
        self.flush();
        self.tag.push_str(tag);
        self.tag.make_ascii_uppercase();
        if let Some(id) = self.tag.strip_prefix("FRAME")
            && !id.is_empty()
            && id.bytes().all(|c| c.is_ascii_digit())
        {
            self.data.frames.push(AniFrame::default());
            self.tag.clear();
        }
    }

    fn flush(&mut self) {
        match self.tag.as_str() {
            "LOOP" => {
                if let Some(v) = self.values.first().and_then(|s| s.text.parse::<i32>().ok()) {
                    self.data.is_loop = v != 0;
                }
            }
            "IMAGE PATH" => {
                for tok in &self.values {
                    if !tok.quoted && tok.text.starts_with("[/") && tok.text.ends_with(']') {
                        continue;
                    }
                    let cleaned = clean_ani_path(&tok.text);
                    if tok.quoted || !cleaned.is_empty() {
                        self.image_paths.push(cleaned);
                    }
                }
            }
            tag => {
                if let Some(frame) = self.data.frames.last_mut() {
                    apply_text_ani_tag(frame, tag, &self.values, &mut self.image_paths);
                }
            }
        }
        self.tag.clear();
        self.values.clear();
    }

    fn finish(mut self) -> Option<AniData> {
        self.flush();
        (!self.data.frames.is_empty()).then_some(self.data)
    }
}

/// Parses plain-text or Classic/NKPI-decompiled `.ani` script text.
pub fn parse_text_ani(text: &str) -> Option<AniData> {
    let mut sections = AniSections::new();
    for raw_line in text.lines() {
        let mut line = strip_comment(raw_line).trim();
        while let Some(rest) = strip_leading_closing_tag(line) {
            sections.flush();
            line = rest;
        }
        if let Some((tag, rest)) = split_leading_tag(line) {
            sections.start(tag);
            line = rest;
        }
        if !sections.tag.is_empty() && !line.is_empty() {
            push_ani_tokens(line, &mut sections.values);
        }
    }
    sections.finish()
}

/// Read the stored operands directly. The editable projection includes typed
/// escapes and the token view includes comments; neither is plain ANI text.
pub(crate) fn parse_nkpi_ani(raw: &[u8], resolve: impl Fn(i32) -> String) -> Option<AniData> {
    use crate::core::archive::nkpi::decompiler::{combine_i64, split_token_stream};
    let (_, tokens) = split_token_stream(raw)?;
    let mut tokens = tokens.iter();
    let mut sections = AniSections::new();
    let mut labels = HashMap::new();
    while let Some(&[op, bytes @ ..]) = tokens.next() {
        let v = i32::from_le_bytes(bytes);
        if matches!(op, 3 | 4) {
            let label = labels.entry(v).or_insert_with(|| resolve(v));
            if let Some((tag, _)) = split_leading_tag(label) {
                sections.start(tag);
            } else {
                sections.flush();
            }
            continue;
        }
        if sections.tag.is_empty() {
            continue;
        }
        let text = match op {
            0 | 1 => v.to_string(),
            2 => f32::from_bits(v as u32).to_string(),
            5..=8 => resolve(v),
            9 => {
                let &[9, lo @ ..] = tokens.next()? else {
                    return None;
                };
                combine_i64(v, i32::from_le_bytes(lo)).to_string()
            }
            10 => format!("{{{}}}", resolve(v)),
            _ => return None,
        };
        sections.values.push(AniToken {
            text,
            quoted: matches!(op, 5 | 6),
        });
    }
    sections.finish()
}

/// Keep a loop prefix rather than thrashing an LRU on long, cyclic scans.
const PLAYBACK_RGBA_BYTES: usize = 4 * 1024 * 1024;

/// A still image or a deferred ANI step. No work is queued: dropping or
/// replacing a preview never leaves a decoder running behind the next one.
#[derive(Clone)]
pub struct FramePixels(Arc<PixelSource>);

enum PixelSource {
    Still(Arc<Vec<u8>>),
    Animation {
        packs: Arc<ImagePackLibrary>,
        step: Box<Step>,
        retain: bool,
        pixels: OnceLock<Arc<Vec<u8>>>,
    },
}

impl std::fmt::Debug for FramePixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FramePixels")
            .field("cache_bytes", &self.cache_bytes())
            .finish()
    }
}

impl From<Vec<u8>> for FramePixels {
    fn from(rgba: Vec<u8>) -> Self {
        Self(Arc::new(PixelSource::Still(Arc::new(rgba))))
    }
}

impl FramePixels {
    /// Reserve for the entire cacheable prefix, even before its first decode.
    pub(crate) fn cache_bytes(&self) -> usize {
        match &*self.0 {
            PixelSource::Still(rgba) => rgba.len(),
            PixelSource::Animation { step, retain, .. } => {
                // Conservatively charge shared palettes once per referencing step.
                let palette = step.placement.as_ref().and_then(|p| p.palette.as_deref());
                step.path.len()
                    + palette.map_or(0, std::mem::size_of_val)
                    + if *retain { step.canvas.byte_len() } else { 0 }
            }
        }
    }

    /// Obtain one aligned transparent frame. Clones share cached pixels; the
    /// caller owns the lifetime of a frame outside the playback byte budget.
    pub fn acquire(&self) -> Arc<Vec<u8>> {
        match &*self.0 {
            PixelSource::Still(rgba) => rgba.clone(),
            PixelSource::Animation {
                packs,
                step,
                retain,
                pixels,
            } => {
                let render = || Arc::new(step.render(packs));
                if *retain {
                    pixels.get_or_init(render).clone()
                } else {
                    render()
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Canvas {
    width: usize,
    height: usize,
    // ANI positions and IMG keys are both signed 32-bit values. Keep their
    // sum and exclusive bounds wide until after clipping to the small canvas.
    origin: (i64, i64),
}

impl Canvas {
    fn byte_len(self) -> usize {
        self.width * self.height * 4
    }
}

struct Placement {
    asset: Weak<ImgAsset>,
    palette: Option<Arc<[[u8; 4]]>>,
    meta: ImgFrameMeta,
    version: ImgVersion,
    requested: usize,
    x: i64,
    y: i64,
}

impl Placement {
    // Never pin the raw cache or apply saved offsets to unrelated bytes. After
    // eviction, verify the reloaded layout and take its own palette as well.
    fn with_source<T>(
        &self,
        path: &str,
        packs: &ImagePackLibrary,
        read: impl FnOnce(&[u8], Option<&[[u8; 4]]>) -> T,
    ) -> Option<T> {
        if let Some(asset) = self.asset.upgrade() {
            return Some(read(asset.bytes(), self.palette.as_deref()));
        }
        let (asset, doc) = packs.img_for_layout(path)?;
        if doc.version != self.version
            || doc.frame_count() == 0
            || doc.tight_meta(self.requested % doc.frame_count()).ok()? != &self.meta
        {
            return None;
        }
        let palette = doc.palettes.first().map(Vec::as_slice);
        Some(read(asset.bytes(), palette))
    }

    fn right(&self) -> i64 {
        self.x + i64::from(self.meta.width)
    }
    fn bottom(&self) -> i64 {
        self.y + i64::from(self.meta.height)
    }
}

struct Step {
    canvas: Canvas,
    path: String,
    placement: Option<Placement>,
    tint: [u8; 4],
    additive: bool,
}

impl Step {
    fn render(&self, packs: &ImagePackLibrary) -> Vec<u8> {
        let canvas = self.canvas;
        let mut rgba = vec![0; canvas.byte_len()];
        // Missing, invalid and corrupt steps keep their original timing and
        // transparent canvas. Never substitute the first frame for a bad index.
        let Some(p) = &self.placement else {
            return rgba;
        };
        let dx = p.x - canvas.origin.0;
        let dy = p.y - canvas.origin.1;
        if self.tint[3] == 0
            || dx >= canvas.width as i64
            || dy >= canvas.height as i64
            || dx <= -i64::from(p.meta.width)
            || dy <= -i64::from(p.meta.height)
        {
            return rgba;
        }
        if let Some(Ok(pixels)) = p.with_source(&self.path, packs, |blob, palette| {
            decode_frame_pixels(blob, &p.meta, palette, p.version)
        }) {
            blit_rgba_on_clear(
                &mut RgbaSurfaceMut {
                    rgba: &mut rgba,
                    width: canvas.width,
                    height: canvas.height,
                },
                RgbaSurface {
                    rgba: &pixels,
                    width: p.meta.width as usize,
                    height: p.meta.height as usize,
                },
                (dx as i32, dy as i32),
                self.tint,
            );
            if self.additive {
                // Convert D3D additive (SRCALPHA, ONE) glow on clear canvas so pure-black
                // backgrounds contribute zero alpha while preserving exact light radiance.
                let x0 = dx.max(0) as usize;
                let y0 = dy.max(0) as usize;
                let x1 = (dx + i64::from(p.meta.width)).clamp(0, canvas.width as i64) as usize;
                let y1 = (dy + i64::from(p.meta.height)).clamp(0, canvas.height as i64) as usize;
                if x0 < x1 && y0 < y1 {
                    for y in y0..y1 {
                        let row_start = (y * canvas.width + x0) * 4;
                        let row_end = (y * canvas.width + x1) * 4;
                        for px in rgba[row_start..row_end].as_chunks_mut::<4>().0 {
                            let [r, g, b, a] = *px;
                            let max_c = r.max(g).max(b);
                            if max_c == 0 || a == 0 {
                                *px = [0, 0, 0, 0];
                            } else {
                                let out_a = ((u32::from(max_c) * u32::from(a) + 127) / 255) as u8;
                                let m = u32::from(max_c);
                                *px = [
                                    ((u32::from(r) * 255 + m / 2) / m).min(255) as u8,
                                    ((u32::from(g) * 255 + m / 2) / m).min(255) as u8,
                                    ((u32::from(b) * 255 + m / 2) / m).min(255) as u8,
                                    out_a,
                                ];
                            }
                        }
                    }
                }
            }
        }
        rgba
    }
}

/// Resolve each distinct IMG once for layout. Keep only the referenced metadata,
/// not a strong reference to every blob, palette table or complete IMG index.
fn placements(frames: &[AniFrame], packs: &ImagePackLibrary) -> Vec<Option<Placement>> {
    let mut result: Vec<_> = frames.iter().map(|_| None).collect();
    let mut indices: Vec<_> = (0..frames.len())
        .filter(|&i| !frames[i].image_path.is_empty())
        .collect();
    indices.sort_unstable_by_key(|&i| frames[i].image_path.as_str());
    for group in indices.chunk_by(|&a, &b| frames[a].image_path == frames[b].image_path) {
        let Some((asset, doc)) = packs.img_for_layout(&frames[group[0]].image_path) else {
            continue;
        };
        if doc.frame_count() == 0 {
            continue;
        }
        // Palette8 has at most 256 addressable colors, even if the source
        // contains several large palettes. Only palette zero is used for ANI.
        let palette = doc
            .palettes
            .first()
            .map(|p| Arc::from(&p[..p.len().min(256)]));
        for &index in group {
            let f = &frames[index];
            let Ok(meta) = doc.tight_meta(f.frame_index % doc.frame_count()) else {
                continue;
            };
            result[index] = Some(Placement {
                asset: Arc::downgrade(&asset),
                palette: palette.clone(),
                version: doc.version,
                requested: f.frame_index,
                x: i64::from(f.pos_x) + i64::from(meta.key_x),
                y: i64::from(f.pos_y) + i64::from(meta.key_y),
                meta: meta.clone(),
            });
        }
    }
    result
}

/// A bad compressed outlier must not displace every good frame. Only payloads
/// that actually determine an edge need checking. If an edge fails, remove it
/// and try the next extremum. Interior failures cannot change the layout.
fn checked_canvas(
    frames: &[AniFrame],
    slots: &mut [Option<Placement>],
    packs: &ImagePackLibrary,
) -> Option<Canvas> {
    let mut checked = HashMap::new();
    loop {
        let candidates = slots
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.as_ref()?)));
        let left = candidates.clone().min_by_key(|(_, p)| p.x)?;
        let top = candidates.clone().min_by_key(|(_, p)| p.y)?;
        let right = candidates.clone().min_by_key(|(_, p)| Reverse(p.right()))?;
        let bottom = candidates.min_by_key(|(_, p)| Reverse(p.bottom()))?;
        let invalid = [left, top, right, bottom].into_iter().find(|&(i, p)| {
            let path = frames[i].image_path.as_str();
            !*checked.entry((path, p.meta.index)).or_insert_with(|| {
                p.with_source(path, packs, |blob, _| p.meta.valid_payload(blob))
                    .unwrap_or(false)
            })
        });
        if let Some((index, bad)) = invalid {
            // A long animation may refer to the same bad sprite thousands of
            // times. Drop all placements of that payload in one pass instead
            // of scanning the entire timeline again for every occurrence.
            let key = (&frames[index].image_path, bad.meta.index);
            for (slot, frame) in slots.iter_mut().zip(frames) {
                if slot
                    .as_ref()
                    .is_some_and(|p| (&frame.image_path, p.meta.index) == key)
                {
                    *slot = None;
                }
            }
            continue;
        }
        let x = left.1.x;
        let y = top.1.y;
        let raw_w = right.1.right() - x;
        let raw_h = bottom.1.bottom() - y;
        let width = raw_w.min(MAX_ANI_CANVAS);
        let height = raw_h.min(MAX_ANI_CANVAS);
        return Some(Canvas {
            width: width as usize,
            height: height as usize,
            origin: (x + (raw_w - width) / 2, y + (raw_h - height) / 2),
        });
    }
}

fn build_animation<P>(
    ani: &AniData,
    packs: &ImagePackLibrary,
    max_frames: usize,
    pixels: impl Fn(usize, Step) -> P,
) -> Option<RenderedAnimation<P>> {
    // Only the eager caller needs a ceiling on full-size RGBA allocations.
    let count = ani.frames.len().min(max_frames.max(1));
    let frames = &ani.frames[..count];
    let mut slots = placements(frames, packs);
    let canvas = checked_canvas(frames, &mut slots, packs)?;
    let frames = frames
        .iter()
        .zip(slots)
        .enumerate()
        .map(|(i, (f, placement))| {
            let step = Step {
                canvas,
                path: f.image_path.clone(),
                placement,
                tint: f.rgba,
                additive: f.additive,
            };
            RenderedAniFrame {
                rgba: pixels(i, step),
                delay_ms: f.delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS),
                source_img: f.image_path.clone(),
                source_frame: f.frame_index,
            }
        })
        .collect();
    Some(RenderedAnimation {
        width: canvas.width as u32,
        height: canvas.height as u32,
        is_binary: ani.is_binary,
        is_loop: ani.is_loop,
        total_declared_frames: ani.frames.len(),
        frames,
    })
}

/// Plan UI playback without decoding an IMG to RGBA or allocating a canvas.
pub fn prepare_ani_frames(
    ani: &AniData,
    packs: &Arc<ImagePackLibrary>,
    max_frames: usize,
) -> Option<RenderedAnimation<FramePixels>> {
    build_animation(ani, packs, max_frames, |i, step| {
        FramePixels(Arc::new(PixelSource::Animation {
            packs: packs.clone(),
            retain: i < PLAYBACK_RGBA_BYTES / step.canvas.byte_len(),
            step: Box::new(step),
            pixels: OnceLock::new(),
        }))
    })
}

/// Eager compatibility path for callers that request all RGBA buffers.
pub fn render_ani_frames(
    ani: &AniData,
    packs: &ImagePackLibrary,
    max_frames: usize,
) -> Option<RenderedAnimation> {
    build_animation(ani, packs, max_frames.min(120), |_, step| {
        step.render(packs)
    })
}

fn clean_ani_path(raw: &str) -> String {
    raw.trim_matches(|c| matches!(c, '`' | '\'' | '"'))
        .trim()
        .to_owned()
}

fn parse_ani_int(raw: &str) -> Option<i32> {
    raw.parse::<i32>().ok().or_else(|| {
        raw.parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v.round() as i32)
    })
}

fn apply_image_ref(frame: &mut AniFrame, vals: &[AniToken], image_paths: &mut Vec<String>) {
    if let Some(first) = vals.first() {
        if !first.quoted
            && let Ok(path_idx) = first.text.parse::<i32>()
        {
            if path_idx >= 0 {
                frame.image_path = image_paths
                    .get(path_idx as usize)
                    .cloned()
                    .unwrap_or_default();
            } else {
                frame.image_path.clear();
            }
        } else {
            let cleaned = clean_ani_path(&first.text);
            if !cleaned.is_empty()
                && !image_paths
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&cleaned))
            {
                image_paths.push(cleaned.clone());
            }
            frame.image_path = cleaned;
        }
    }
    if let Some(idx) = vals.get(1).and_then(|s| parse_ani_int(&s.text))
        && idx >= 0
    {
        frame.frame_index = idx as usize;
    }
}

fn apply_text_ani_tag(
    frame: &mut AniFrame,
    upper_tag: &str,
    vals: &[AniToken],
    image_paths: &mut Vec<String>,
) {
    match upper_tag {
        "IMAGE" => apply_image_ref(frame, vals, image_paths),
        "IMAGE EX" => {
            if let Some(path_idx) = vals.first().and_then(|s| parse_ani_int(&s.text)) {
                if path_idx >= 0 {
                    frame.image_path = image_paths
                        .get(path_idx as usize)
                        .cloned()
                        .unwrap_or_default();
                } else {
                    frame.image_path.clear();
                }
            }
            if let Some(idx) = vals.get(1).and_then(|s| parse_ani_int(&s.text))
                && idx >= 0
            {
                frame.frame_index = idx as usize;
            }
        }
        "LOOPIMAGE" if frame.image_path.is_empty() => apply_image_ref(frame, vals, image_paths),
        "IMAGE POS" => {
            if let Some(x) = vals.first().and_then(|s| parse_ani_int(&s.text)) {
                frame.pos_x = x;
            }
            if let Some(y) = vals.get(1).and_then(|s| parse_ani_int(&s.text)) {
                frame.pos_y = y;
            }
        }
        "IMAGE RATE" => {
            if let Some(rx) = vals.first().and_then(|s| s.text.parse::<f32>().ok()) {
                frame.rate_x = rx;
            }
            if let Some(ry) = vals.get(1).and_then(|s| s.text.parse::<f32>().ok()) {
                frame.rate_y = ry;
            }
        }
        "IMAGE ROTATE" => {
            if let Some(rot) = vals.first().and_then(|s| s.text.parse::<f32>().ok()) {
                frame.rotate = rot;
            }
        }
        "GRAPHIC EFFECT" => {
            frame.additive = vals.first().is_some_and(|s| {
                s.text.eq_ignore_ascii_case("DODGE") || s.text.eq_ignore_ascii_case("LINEARDODGE")
            });
        }
        "RGBA" => {
            if vals.len() >= 4 {
                let r = parse_ani_int(&vals[0].text).unwrap_or(255).clamp(0, 255) as u8;
                let g = parse_ani_int(&vals[1].text).unwrap_or(255).clamp(0, 255) as u8;
                let b = parse_ani_int(&vals[2].text).unwrap_or(255).clamp(0, 255) as u8;
                let a = parse_ani_int(&vals[3].text).unwrap_or(255).clamp(0, 255) as u8;
                frame.rgba = [r, g, b, a];
            }
        }
        "DELAY" => {
            if let Some(d) = vals.first().and_then(|s| parse_ani_int(&s.text))
                && d > 0
            {
                frame.delay_ms = (d as u32).clamp(MIN_DELAY_MS, MAX_DELAY_MS);
            }
        }
        _ => {}
    }
}

fn strip_leading_closing_tag(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("[/")?;
    let end = rest.find(']')?;
    Some(rest[end + 1..].trim_start())
}

fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => {
                if matches!(ch, '`' | '\'' | '"') {
                    quote = Some(ch);
                } else if ch == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    return &line[..i];
                }
            }
        }
        i += 1;
    }
    line
}

fn split_leading_tag(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    let tag = rest[..end].trim();
    if tag.is_empty() || tag.starts_with('/') {
        return None;
    }
    Some((tag, rest[end + 1..].trim()))
}

fn push_ani_tokens(s: &str, out: &mut Vec<AniToken>) {
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if matches!(c, '`' | '\'' | '"') {
            let q = c;
            chars.next();
            let mut tok = String::new();
            for ch in chars.by_ref() {
                if ch == q {
                    break;
                }
                tok.push(ch);
            }
            out.push(AniToken {
                text: tok,
                quoted: true,
            });
        } else if c == '[' {
            let mut tok = String::new();
            for ch in chars.by_ref() {
                tok.push(ch);
                if ch == ']' {
                    break;
                }
            }
            out.push(AniToken {
                text: tok,
                quoted: false,
            });
        } else {
            let mut tok = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                tok.push(ch);
                chars.next();
            }
            out.push(AniToken {
                text: tok,
                quoted: false,
            });
        }
    }
}

#[cfg(test)]
mod playback_tests {
    use super::*;
    use crate::core::archive::npk::encrypt_npk_name;
    use crate::core::media::img::{IMG_PARSES, PAYLOAD_CHECKS, RGBA_DECODES};
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    const PATH: &str = "sprite/test/steps.img";

    // A raw sprite, two links, a cycle, bad zlib, a valid compressed sprite
    // with a different key, and a valid stream shorter than its declared area.
    fn library() -> (tempfile::TempDir, Arc<ImagePackLibrary>) {
        padded_library(0)
    }

    fn padded_library(min_size: usize) -> (tempfile::TempDir, Arc<ImagePackLibrary>) {
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(&[30, 20, 10, 255, 0, 0, 0, 0]).unwrap();
        let payload = z.finish().unwrap();
        let size = payload.len() as i32;
        let entries = [
            0x10i32, 5, 2, 1, 8, -3, 2, 20, 20, 0x11, 0, 0x11, 1, 0x11, 3, 0x10, 6, 2, 1, 4, -3, 2,
            20, 20, 0x10, 6, 1, 2, size, 2, 0, 20, 20, 0x10, 6, 3, 2, size, 0, 0, 20, 20,
        ];
        let mut img = b"Neople Img File\0".to_vec();
        img.extend(
            [(entries.len() * 4) as i32, 0, 2, 7]
                .into_iter()
                .chain(entries)
                .flat_map(i32::to_le_bytes),
        );
        img.extend([20, 60, 100, 255, 200, 100, 50, 128]);
        img.extend([0xff; 4]);
        img.extend_from_slice(&payload);
        img.extend_from_slice(&payload);
        img.resize(min_size.max(img.len()), 0);
        library_with_img(img)
    }

    fn library_with_img(img: Vec<u8>) -> (tempfile::TempDir, Arc<ImagePackLibrary>) {
        let mut npk = b"NeoplePack_Bill\0".to_vec();
        npk.extend(
            [1, 284, img.len() as u32]
                .into_iter()
                .flat_map(u32::to_le_bytes),
        );
        npk.extend(encrypt_npk_name(PATH));
        npk.extend(img);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sprite_test.npk"), npk).unwrap();
        let packs = Arc::new(ImagePackLibrary::open(dir.path()).unwrap());
        (dir, packs)
    }

    fn animation(steps: &[(usize, i32, i32)]) -> AniData {
        AniData {
            is_binary: true,
            is_loop: false,
            frames: steps
                .iter()
                .map(|&(frame_index, pos_x, pos_y)| AniFrame {
                    image_path: PATH.into(),
                    frame_index,
                    pos_x,
                    pos_y,
                    ..Default::default()
                })
                .collect(),
        }
    }

    #[test]
    fn lazy_jump_keeps_tight_keys_wrapped_links_tint_and_blank_steps() {
        let (_dir, packs) = library();
        let mut ani = animation(&[
            (9, 1, -1),
            (3, -900, 700),
            (4, 999, 0),
            (6, 0, -400),
            (4, 1, -3),
            (5, 1, -2),
        ]);
        ani.frames[0].rgba = [128, 255, 255, 128];
        ani.frames[0].delay_ms = 0;
        ani.frames[2].delay_ms = u32::MAX;
        ani.frames.push(AniFrame::default());
        RGBA_DECODES.set(0);
        let plan = prepare_ani_frames(&ani, &packs, 96).unwrap();
        assert_eq!((plan.width, plan.height), (6, 4));
        assert_eq!((plan.frames.len(), plan.total_declared_frames), (7, 7));
        assert!(plan.is_binary && !plan.is_loop);
        assert_eq!(plan.frames[0].source_frame, 9);
        assert_eq!(plan.frames[0].delay_ms, 24);
        assert_eq!(plan.frames[2].delay_ms, 3000);
        assert_eq!(RGBA_DECODES.get(), 0);
        let last = plan.frames[5].rgba.acquire();
        assert_eq!(RGBA_DECODES.get(), 1);
        assert_eq!(&last[20..24], &[10, 20, 30, 255]);
        assert!(Arc::ptr_eq(&last, &plan.frames[5].rgba.acquire()));
        let first = plan.frames[0].rgba.acquire();
        assert_eq!(&first[72..80], &[50, 60, 20, 128, 25, 100, 200, 64]);
        for i in [1, 2, 3, 4, 6] {
            assert_eq!(&*plan.frames[i].rgba.acquire(), &[0; 96]);
        }
        assert_eq!(RGBA_DECODES.get(), 2);
        let eager = render_ani_frames(&ani, &packs, 96).unwrap();
        for (step, reference) in plan.frames.iter().zip(eager.frames) {
            assert_eq!(*step.rgba.acquire(), reference.rgba);
        }
    }

    #[test]
    fn corrupt_only_and_missing_frames_do_not_make_a_renderable_animation() {
        let (_dir, packs) = library();
        let mut ani = animation(&[(3, 0, 0), (4, 1, 0), (6, 2, 0), (5, 3, 0)]);
        ani.frames[3].image_path = "test/absent.img".into();
        RGBA_DECODES.set(0);
        assert!(prepare_ani_frames(&ani, &packs, 48).is_none());
        assert!(render_ani_frames(&ani, &packs, 96).is_none());
        assert_eq!(RGBA_DECODES.get(), 0);
    }

    #[test]
    fn frame_limits_bound_layout_and_dropping_an_unplayed_plan_does_no_rgba_work() {
        let (_dir, packs) = library();
        let mut ani = animation(&[(0, 0, 0); 130]);
        ani.frames[48].pos_x = 1;
        ani.frames[96].pos_x = 2;
        ani.frames[120].pos_x = 3;
        RGBA_DECODES.set(0);
        for (limit, count, width) in [
            (0, 1, 2),
            (48, 48, 2),
            (96, 96, 3),
            (120, 120, 4),
            (999, 130, 5),
        ] {
            PAYLOAD_CHECKS.set(0);
            let plan = prepare_ani_frames(&ani, &packs, limit).unwrap();
            assert_eq!(plan.frames.len(), count);
            assert_eq!((plan.width, plan.total_declared_frames), (width, 130));
            assert_eq!(PAYLOAD_CHECKS.get(), 1);
        }
        assert_eq!(RGBA_DECODES.get(), 0);
        assert_eq!(Arc::strong_count(&packs), 1);
        assert_eq!(
            render_ani_frames(&ani, &packs, 999).unwrap().frames.len(),
            120
        );
    }

    #[test]
    fn late_first_valid_step_is_seekable_after_a_repeated_corrupt_prefix() {
        let (_dir, packs) = library();
        let mut ani = animation(&[(4, -200, 0); 4096]);
        ani.frames[4095].frame_index = 0;
        ani.frames[4095].pos_x = 0;
        PAYLOAD_CHECKS.set(0);
        RGBA_DECODES.set(0);
        let plan = prepare_ani_frames(&ani, &packs, ani.frames.len()).unwrap();
        assert_eq!((plan.width, plan.height), (2, 1));
        assert_eq!(PAYLOAD_CHECKS.get(), 2);
        assert_eq!(RGBA_DECODES.get(), 0);
        assert_eq!(plan.frames[4095].rgba.acquire()[3], 255);
        assert_eq!(RGBA_DECODES.get(), 1);
    }

    #[test]
    fn large_img_playback_reuses_resolved_metadata_without_pinning_the_blob() {
        // A large pixel payload is still inside the raw blob budget.
        let (_dir, packs) = padded_library(2 * 1024 * 1024 + 1);
        let ani = animation(&[(2, 0, 0), (5, 0, 0), (0, 0, 0)]);
        IMG_PARSES.set(0);
        let plan = prepare_ani_frames(&ani, &packs, 48).unwrap();
        let (blob, _) = packs.read_img_blob(PATH).unwrap();
        assert_eq!(Arc::strong_count(&blob), 2);
        for frame in &plan.frames {
            assert!(frame.rgba.acquire().iter().any(|&byte| byte != 0));
        }
        assert_eq!(IMG_PARSES.get(), 1);
        assert_eq!(Arc::strong_count(&blob), 2);
    }

    #[test]
    fn palette_layout_uses_only_addressable_colors_and_revalidates_after_eviction() {
        let indexed = |version: i32, color: [u8; 4]| {
            let mut img = b"Neople Img File\0".to_vec();
            img.extend([36, 0, version, 1].into_iter().flat_map(i32::to_le_bytes));
            if version == 6 {
                img.extend(1i32.to_le_bytes());
            }
            img.extend(300i32.to_le_bytes());
            img.extend([0; 255 * 4]);
            img.extend(color);
            img.extend([0; 44 * 4]);
            img.extend(
                [0x0e, 8, 1, 1, 1, 0, 0, 1, 1]
                    .into_iter()
                    .flat_map(i32::to_le_bytes),
            );
            img.push(255);
            library_with_img(img)
        };
        let ani = animation(&[(0, 0, 0)]);
        for version in [4, 6] {
            let (_old, packs) = indexed(version, [1, 2, 3, 255]);
            let step = build_animation(&ani, &packs, 1, |_, step| step)
                .unwrap()
                .frames
                .pop()
                .unwrap()
                .rgba;
            let placement = step.placement.as_ref().unwrap();
            assert_eq!(placement.palette.as_ref().unwrap().len(), 256);
            assert_eq!(step.render(&packs), [1, 2, 3, 255]);
            drop(packs);
            assert!(placement.asset.upgrade().is_none());
            let (_new, next) = indexed(version, [4, 5, 6, 255]);
            assert_eq!(step.render(&next), [4, 5, 6, 255]);
            let (_other, incompatible) = library();
            assert_eq!(step.render(&incompatible), [0; 4]);
        }
    }

    #[test]
    fn invisible_steps_keep_timing_and_layout_without_decoding_pixels() {
        let (_dir, packs) = library();
        let mut ani = animation(&[(0, -600, 0), (5, 600, 0), (2, 0, 0), (0, 0, 0)]);
        ani.frames[2].rgba[3] = 0;
        ani.frames[2].delay_ms = 321;
        let plan = prepare_ani_frames(&ani, &packs, 48).unwrap();
        assert_eq!((plan.width, plan.height), (512, 3));
        assert_eq!(plan.frames[2].delay_ms, 321);
        RGBA_DECODES.set(0);
        for frame in &plan.frames[..3] {
            assert!(frame.rgba.acquire().iter().all(|&byte| byte == 0));
        }
        assert_eq!(RGBA_DECODES.get(), 0);
        assert!(plan.frames[3].rgba.acquire().iter().any(|&byte| byte != 0));
        assert_eq!(RGBA_DECODES.get(), 1);
    }

    #[test]
    fn shifting_the_entire_animation_to_an_i32_limit_preserves_layout_and_pixels() {
        let (_dir, packs) = library();
        let render = |offset| {
            let ani = animation(&[(0, offset, offset), (5, offset, offset)]);
            let plan = prepare_ani_frames(&ani, &packs, 2).unwrap();
            (
                plan.width,
                plan.height,
                plan.frames[0].rgba.acquire(),
                plan.frames[1].rgba.acquire(),
            )
        };
        let reference = render(0);
        assert_eq!(render(i32::MAX), reference);
        assert_eq!(render(i32::MIN), reference);
    }

    #[test]
    fn centered_crop_handles_extreme_offsets_and_does_not_retain_an_oversized_loop() {
        let (_dir, packs) = library();
        let mut ani = animation(&[(0, 0, 0); 8]);
        ani.frames[1].pos_x = i32::MIN;
        ani.frames[1].pos_y = i32::MIN;
        ani.frames[2].pos_x = i32::MAX;
        ani.frames[2].pos_y = i32::MAX;
        let plan = prepare_ani_frames(&ani, &packs, 48).unwrap();
        assert_eq!((plan.width, plan.height), (512, 512));
        let mut held = Vec::new();
        for frame in &plan.frames {
            let pixels = frame.rgba.acquire();
            held.push(Arc::downgrade(&pixels));
        }
        assert_eq!(
            held.iter().filter(|p| p.strong_count() != 0).count(),
            PLAYBACK_RGBA_BYTES / (512 * 512 * 4)
        );
        assert!(held.last().unwrap().upgrade().is_none());
        let pixels = plan.frames[0].rgba.acquire();
        // The common IMG key cancels out. The odd horizontal span rounds down.
        let offset = (256 * 512 + 256) * 4;
        assert_eq!(
            &pixels[offset..offset + 8],
            &[100, 60, 20, 255, 50, 100, 200, 128]
        );
    }

    #[test]
    fn parses_modern_image_path_table_and_image_ex_frames() {
        let text = "\
#PVF_File

[LOOP]
\t1

[FRAME MAX]
\t4

[IMAGE PATH]
\t`Contents/2023/Seon/WhiteCloudValley/Monster/Shume/Shume.img`
\t`Contents/2023/Seon/WhiteCloudValley/Monster/Shume/Shume_book.img`
[/IMAGE PATH]

[FRAME000]
[IMAGE EX]
\t0\t0
[IMAGE POS]
\t-254\t-303
[DELAY]
\t200

[FRAME001]
[IMAGE EX]
\t1\t3
[IMAGE POS]
\t-12.5\t10.2
[DELAY]
\t150

[FRAME002]
[IMAGE EX]
\t-1\t0
[DELAY]
\t100

[FRAME003]
[IMAGE]
\t0\t5
[DELAY]
\t120
";
        let ani = parse_text_ani(text).expect("modern text ani");
        assert!(!ani.is_binary);
        assert!(ani.is_loop);
        assert_eq!(ani.frames.len(), 4);
        assert_eq!(
            ani.frames[0].image_path,
            "Contents/2023/Seon/WhiteCloudValley/Monster/Shume/Shume.img"
        );
        assert_eq!(ani.frames[0].frame_index, 0);
        assert_eq!((ani.frames[0].pos_x, ani.frames[0].pos_y), (-254, -303));
        assert_eq!(ani.frames[0].delay_ms, 200);

        assert_eq!(
            ani.frames[1].image_path,
            "Contents/2023/Seon/WhiteCloudValley/Monster/Shume/Shume_book.img"
        );
        assert_eq!(ani.frames[1].frame_index, 3);
        assert_eq!((ani.frames[1].pos_x, ani.frames[1].pos_y), (-13, 10));
        assert_eq!(ani.frames[1].delay_ms, 150);

        assert!(ani.frames[2].image_path.is_empty());
        assert_eq!(ani.frames[2].delay_ms, 100);

        assert_eq!(
            ani.frames[3].image_path,
            "Contents/2023/Seon/WhiteCloudValley/Monster/Shume/Shume.img"
        );
        assert_eq!(ani.frames[3].frame_index, 5);
    }

    #[test]
    fn preserves_empty_quoted_image_path_slots_for_image_ex_indexing() {
        let text = "\
#PVF_File

[FRAME MAX]
\t2

[IMAGE PATH]
\t``
\t`Monster/Ancient_infinited/GhostTrain/hardcore.img`
[/IMAGE PATH]

[FRAME000]
[IMAGE EX]
\t0\t0
[DELAY]
\t80

[FRAME001]
[IMAGE EX]
\t1\t19
[DELAY]
\t120
";
        let ani = parse_text_ani(text).expect("empty quoted slot ani");
        assert_eq!(ani.frames.len(), 2);
        assert!(ani.frames[0].image_path.is_empty());
        assert_eq!(
            ani.frames[1].image_path,
            "Monster/Ancient_infinited/GhostTrain/hardcore.img"
        );
        assert_eq!(ani.frames[1].frame_index, 19);
    }

    #[test]
    fn typed_ani_operands_match_plain_preview_with_and_without_magic() {
        let names = [
            "[LOOP]",
            "[IMAGE PATH]",
            "sprite/a b.img",
            "[/IMAGE PATH]",
            "[FRAME000]",
            "[IMAGE EX]",
            "[DELAY]",
            "[IMAGE RATE]",
            "[FRAME001]",
            "[IMAGE]",
        ];
        let mut raw = Vec::new();
        for (op, v) in [
            (3, 0i32),
            (1, 0),
            (3, 1),
            (6, 2),
            (4, 3),
            (3, 4),
            (3, 5),
            (0, 0),
            (1, 2),
            (3, 6),
            (9, 0),
            (9, 80),
            (3, 7),
            (2, 1.5f32.to_bits() as i32),
            (0, 1),
            (3, 8),
            (3, 9),
            (5, 2),
            (0, 4),
        ] {
            raw.push(op);
            raw.extend(v.to_le_bytes());
        }
        let expected = parse_text_ani("[LOOP] 0\n[IMAGE PATH]\n`sprite/a b.img`\n[/IMAGE PATH]\n[FRAME000]\n[IMAGE EX] 0 2\n[DELAY] 80\n[IMAGE RATE] 1.5 1\n[FRAME001]\n[IMAGE] `sprite/a b.img` 4").unwrap();
        for bytes in [raw.clone(), [vec![0xb0, 0xd0], raw].concat()] {
            let actual = super::parse_nkpi_ani(&bytes, |id| names[id as usize].into()).unwrap();
            assert_eq!(actual.frames, expected.frames);
            assert_eq!(actual.is_loop, expected.is_loop);
        }
    }

    #[test]
    fn parse_ani_prefers_decompiled_pvf_file_text_over_headerless_raw_bytes() {
        let headerless_raw = [0x03u8, 0x00, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00];
        let text = "\
#PVF_File

[IMAGE PATH]
\t`sprite/test/sample.img`
[/IMAGE PATH]

[FRAME000]
[IMAGE EX]
\t0\t4
[DELAY]
\t100
";
        let ani = parse_ani(&headerless_raw, Some(text)).expect("decompiled script ani");
        assert!(!ani.is_binary);
        assert_eq!(ani.frames.len(), 1);
        assert_eq!(ani.frames[0].image_path, "sprite/test/sample.img");
        assert_eq!(ani.frames[0].frame_index, 4);
    }

    #[test]
    fn parse_text_ani_handles_spaced_closing_tag_and_inline_next_frame() {
        let text = "\
#PVF_File
[IMAGE PATH]
\t`sprite/a.img`
[/IMAGE PATH] [FRAME000]
[IMAGE EX]
\t0\t2
[DELAY]
\t80
";
        let ani = parse_text_ani(text).expect("inline frame after closing tag");
        assert_eq!(ani.frames.len(), 1);
        assert_eq!(ani.frames[0].image_path, "sprite/a.img");
        assert_eq!(ani.frames[0].frame_index, 2);
        assert_eq!(ani.frames[0].delay_ms, 80);
    }
}
