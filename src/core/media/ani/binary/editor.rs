// SPDX-License-Identifier: GPL-3.0-only
//! Reversible text projection of a compiled ANI.

mod structure;

use super::{BinaryAni, Frame, MAX_PATH_BYTES, MAX_PATHS, NO_PATH, Tags, label};
use std::{
    borrow::Cow,
    fmt::{self, Write},
    str::FromStr,
};

const EFFECTS: [&str; 6] = ["NONE", "DODGE", "LINEARDODGE", "DARK", "XOR", "MONOCHROME"];
const DAMAGE: [&str; 3] = ["NORMAL", "SUPERARMOR", "UNBREAKABLE"];

pub fn decode_binary_ani(data: &[u8]) -> Option<String> {
    BinaryAni::parse(data)?.text()
}

/// Match integer fields in the editor projection without formatting every
/// frame. Filenames, quoted enum names and decimal transforms are not numbers.
pub(crate) fn binary_ani_matches_number(data: &[u8], number: i32) -> bool {
    let Some(ani) = BinaryAni::parse(data) else {
        return false;
    };
    if !ani.can_display() || ani.paths.iter().any(|p| safe_label(p).is_none()) {
        return false;
    }
    number == ani.frames.len() as i32
        || number == i32::from(ani.header.byte(0, 0))
        || number == i32::from(ani.header.byte(1, 1))
        || ani.frames.iter().any(|f| f.matches_number(number))
}

pub fn encode_binary_ani(data: &[u8], text: &str) -> Result<Vec<u8>, String> {
    let mut ani = BinaryAni::parse(data).ok_or("无法解析原始二进制 ANI")?;
    let before = ani.text().ok_or("不支持的二进制 ANI 字段")?;
    if same_ani_text(&before, text) {
        return Ok(data.to_vec());
    }
    ani.edit(text)?;
    let out = ani.serialize();
    if BinaryAni::parse(&out).as_ref() != Some(&ani) {
        return Err("二进制 ANI 回读校验失败，未写入".into());
    }
    Ok(out)
}

pub(crate) fn same_ani_text(left: &str, right: &str) -> bool {
    fn lines(text: &str) -> impl Iterator<Item = &str> {
        text.lines().map(str::trim).filter(|line| !line.is_empty())
    }

    left == right || lines(left).eq(lines(right))
}

fn safe_label(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let s = label(bytes);
    (!s.contains(['`', '\u{fffd}']) && !s.chars().any(char::is_control)).then_some(s)
}

// Keep the familiar six decimals, but never round away bits when another
// value on the same line is edited. Display emits a round-trippable decimal.
struct Decimal(f32);

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.to_bits() {
            0 => f.write_str("0.000000"),
            n if n == 1.0f32.to_bits() => f.write_str("1.000000"),
            _ => {
                let value = self.0.to_string();
                f.write_str(&value)?;
                if let Some((_, frac)) = value.split_once('.') {
                    f.write_str(&"000000"[frac.len().min(6)..])
                } else {
                    f.write_str(".000000")
                }
            }
        }
    }
}

impl BinaryAni<'_> {
    fn can_display(&self) -> bool {
        self.frames.iter().all(|f| {
            (f.tags.word(13) as usize) < DAMAGE.len()
                && f.tags
                    .get(16)
                    .is_none_or(|sound| safe_label(&sound[4..]).is_some())
        })
    }

    fn text(&self) -> Option<String> {
        let paths = self
            .paths
            .iter()
            .map(|p| safe_label(p))
            .collect::<Option<Vec<_>>>()?;
        let mut out = String::with_capacity(48 + self.frames.len() * 256);
        writeln!(
            out,
            "[LOOP] {}\n[SHADOW] {}\n[FRAME MAX] {}",
            self.header.byte(0, 0),
            self.header.byte(1, 1),
            self.frames.len()
        )
        .unwrap();
        for (i, f) in self.frames.iter().enumerate() {
            let path = paths.get(f.path as usize).map_or("", AsRef::as_ref);
            let [x, y] = f.pos;
            let [rx, ry] = f.rate().map(Decimal);
            let rotate = Decimal(f.rotate());
            let [r, g, b, a] = f.rgba();
            let effect = f.tags.word(11);
            let damage = DAMAGE.get(f.tags.word(13) as usize)?;
            writeln!(
                out,
                "\n[FRAME{i:03}]\n[IMAGE] `{path}` {}\n[IMAGE POS] {x} {y}",
                f.index
            )
            .unwrap();
            writeln!(
                out,
                "[IMAGE RATE] {rx} {ry}\n[IMAGE ROTATE] {rotate}\n[RGBA] {r} {g} {b} {a}"
            )
            .unwrap();
            write!(
                out,
                "[INTERPOLATION] {}\n[GRAPHIC EFFECT] ",
                f.tags.byte(10, 0)
            )
            .unwrap();
            if let Some([6, 0, a, b, c, d]) = f.tags.get(11) {
                write!(
                    out,
                    "6 {} {}",
                    u16::from_le_bytes([*a, *b]),
                    u16::from_le_bytes([*c, *d])
                )
                .unwrap();
            } else {
                write!(out, "`{}`", EFFECTS.get(effect as usize)?).unwrap();
                if let Some([_, _, r, g, b]) = f.tags.get(11) {
                    write!(out, " {r} {g} {b}").unwrap();
                }
            }
            writeln!(out, "\n[DELAY] {}\n[DAMAGE TYPE] `{damage}`", f.delay()).unwrap();
            for (id, payload) in &f.boxes.0 {
                let kind = if *id == 14 { "DAMAGE" } else { "ATTACK" };
                write!(out, "[{kind} BOX]").unwrap();
                for bytes in payload.as_chunks::<4>().0 {
                    write!(out, " {}", i32::from_le_bytes(*bytes)).unwrap();
                }
                out.push('\n');
            }
            if let Some(sound) = f.tags.get(16) {
                writeln!(out, "[PLAY SOUND] `{}`", safe_label(&sound[4..])?).unwrap();
            }
            if f.tags.get(17).is_some() {
                out.push_str("[PRELOAD] 1\n");
            }
            if let Some(shadow) = f.tags.get(1) {
                writeln!(out, "[SHADOW] {}", shadow[0]).unwrap();
            }
        }
        Some(out)
    }

    // Resolve against the original table until ALL edits are known. An earlier
    // frame may drop a path that a later frame still needs (including swaps).
    fn assign_new_paths(&mut self, original: usize) -> Result<(), String> {
        let mut used = [false; MAX_PATHS];
        for f in &self.frames {
            if (f.path as usize) < original {
                used[f.path as usize] = true;
            }
        }
        let mut free = (0..MAX_PATHS).filter(|&i| !used[i]);
        let mut remap = Vec::new();
        for path in self.paths.split_off(original) {
            let slot = free.next().ok_or("图像路径数量超过上限")?;
            if slot < original {
                self.paths[slot] = path;
            } else {
                self.paths.push(path);
            }
            remap.push(slot as u16);
        }
        for f in &mut self.frames {
            if f.path != NO_PATH && f.path as usize >= original {
                f.path = remap[f.path as usize - original];
            }
        }
        Ok(())
    }

    fn serialize(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend((self.frames.len() as u16).to_le_bytes());
        out.extend((self.paths.len() as u16).to_le_bytes());
        for p in &self.paths {
            out.extend((p.len() as u32).to_le_bytes());
            out.extend(p);
        }
        self.header.write(&mut out);
        for f in &self.frames {
            f.boxes.write(&mut out);
            out.extend(f.path.to_le_bytes());
            if f.path != NO_PATH {
                out.extend(f.index.to_le_bytes());
            }
            out.extend(f.pos.into_iter().flat_map(i32::to_le_bytes));
            f.tags.write(&mut out);
        }
        if self.frames.is_empty() {
            self.padding.clear();
        } else if !self.padding.is_empty() {
            self.padding
                .resize(out.len().next_multiple_of(4) - out.len(), 0);
            out.extend(&self.padding);
        }
        out
    }
}

impl Tags<'_> {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend((self.0.len() as u16).to_le_bytes());
        for (id, bytes) in &self.0 {
            out.extend(id.to_le_bytes());
            out.extend_from_slice(bytes);
        }
    }
}

type EditResult<T = ()> = Result<T, &'static str>;

fn numbers<T: FromStr + Default + Copy, const N: usize>(s: &str) -> EditResult<[T; N]> {
    let mut words = s.split_whitespace();
    let mut result = [T::default(); N];
    for item in &mut result {
        *item = words
            .next()
            .ok_or("缺少参数")?
            .parse()
            .map_err(|_| "数值无效或超出范围")?;
    }
    if words.next().is_some() {
        return Err("参数过多");
    }
    Ok(result)
}

fn quoted(s: &str) -> EditResult<(&str, &str)> {
    s.strip_prefix('`')
        .and_then(|s| s.split_once('`'))
        .map(|(word, tail)| (word, tail.trim()))
        .ok_or("需要用反引号包围字符串")
}

fn set_flag(tags: &mut Tags, tag: &str, value: &str) -> EditResult {
    let [v] = numbers::<u8, 1>(value)?;
    let (id, default, max) = match tag {
        "LOOP" => (0, 0, 1),
        "SHADOW" => (1, 1, 2),
        "INTERPOLATION" => (10, 0, 1),
        _ => return Err("标志值超出范围"),
    };
    if tags.byte(id, default) == v {
        return Ok(());
    }
    if v > max {
        return Err("标志值超出范围");
    }
    tags.put(id, vec![v])
}

fn string_bytes(s: &str, limit: usize, original: &[u8]) -> EditResult<Vec<u8>> {
    if s.is_empty() || s.chars().any(char::is_control) || s.contains('\u{fffd}') {
        return Err("字符串为空或包含控制字符");
    }
    let mut bytes = if !original.is_ascii() && std::str::from_utf8(original).is_ok() {
        s.as_bytes().to_vec()
    } else {
        let (bytes, _, invalid) = encoding_rs::EUC_KR.encode(s);
        if invalid {
            return Err("字符串无法用原格式无损表示");
        }
        bytes.into_owned()
    };
    if original.ends_with(&[0]) {
        bytes.push(0);
    }
    if bytes.len() > limit || label(&bytes) != s {
        return Err("字符串过长或无法用原格式无损表示");
    }
    Ok(bytes)
}

impl Frame<'_> {
    fn matches_number(&self, n: i32) -> bool {
        if self.pos.contains(&n) || self.delay() == n || i32::from(self.index) == n {
            return true;
        }
        if let Ok(byte) = u8::try_from(n)
            && (self.rgba().contains(&byte)
                || self.tags.byte(10, 0) == byte
                || self.tags.get(1) == Some(&[byte][..])
                || byte == 1 && self.tags.get(17).is_some())
        {
            return true;
        }
        let effect_match = match self.tags.get(11) {
            Some([5, 0, r, g, b]) => [*r, *g, *b].map(i32::from).contains(&n),
            Some([6, 0, a, b, c, d]) => [
                6,
                u16::from_le_bytes([*a, *b]),
                u16::from_le_bytes([*c, *d]),
            ]
            .map(i32::from)
            .contains(&n),
            _ => false,
        };
        effect_match
            || self.boxes.0.iter().any(|(_, payload)| {
                payload
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|b| i32::from_le_bytes(*b) == n)
            })
    }

    fn edit(&mut self, paths: &mut Vec<Vec<u8>>, tag: &str, value: &str) -> EditResult {
        match tag {
            "IMAGE" => {
                let (path, tail) = quoted(value)?;
                let [index] = numbers::<u16, 1>(tail)?;
                if path.is_empty() {
                    if index != 0 {
                        return Err("空图像的序号必须为 0");
                    }
                    self.path = NO_PATH;
                } else if !paths
                    .get(self.path as usize)
                    .is_some_and(|p| label(p) == path)
                {
                    // Do not mutate a shared path: other frames may still reference it.
                    self.path = if let Some(i) = paths.iter().position(|p| label(p) == path) {
                        i as u16
                    } else {
                        if paths.len() >= 2 * MAX_PATHS {
                            return Err("图像路径数量超过上限");
                        }
                        let original = paths.get(self.path as usize).map_or(&[][..], Vec::as_slice);
                        paths.push(string_bytes(path, MAX_PATH_BYTES, original)?);
                        (paths.len() - 1) as u16
                    };
                }
                self.index = index;
            }
            "IMAGE POS" => self.pos = numbers(value)?,
            "IMAGE RATE" => {
                let rate = numbers::<f32, 2>(value)?;
                if !rate.iter().all(|n| n.is_finite()) {
                    return Err("缩放必须是有限数");
                }
                if rate.map(f32::to_bits) != self.rate().map(f32::to_bits) {
                    self.tags
                        .put(7, rate.into_iter().flat_map(f32::to_le_bytes).collect())?;
                }
            }
            "IMAGE ROTATE" => {
                let [angle] = numbers::<f32, 1>(value)?;
                if !angle.is_finite() {
                    return Err("旋转必须是有限数");
                }
                if angle.to_bits() != self.rotate().to_bits() {
                    self.tags.put(8, angle.to_le_bytes().to_vec())?;
                }
            }
            "RGBA" => {
                let color = numbers::<u8, 4>(value)?;
                if color != self.rgba() {
                    self.tags.put(9, color.to_vec())?;
                }
            }
            "INTERPOLATION" => set_flag(&mut self.tags, tag, value)?,
            "SHADOW" => {
                // An explicit frame override of 1 differs from inheriting the header.
                let [v] = numbers::<u8, 1>(value)?;
                if v > 2 && self.tags.get(1) != Some(&[v][..]) {
                    return Err("标志值超出范围");
                }
                self.tags.put(1, vec![v])?;
            }
            "GRAPHIC EFFECT" if !value.starts_with('`') => {
                let effect = numbers::<u16, 3>(value)?;
                if effect[0] != 6 {
                    return Err("未知的扩展特效类型");
                }
                self.tags
                    .put(11, effect.into_iter().flat_map(u16::to_le_bytes).collect())?;
            }
            "GRAPHIC EFFECT" | "DAMAGE TYPE" => {
                let (name, tail) = quoted(value)?;
                let (id, options): (u16, &[&str]) = if tag == "GRAPHIC EFFECT" {
                    (11, &EFFECTS)
                } else {
                    (13, &DAMAGE)
                };
                let code = options
                    .iter()
                    .position(|&v| v == name)
                    .ok_or("未知的类型")? as u16;
                let mut bytes = code.to_le_bytes().to_vec();
                if name == "MONOCHROME" {
                    bytes.extend(numbers::<u8, 3>(tail)?);
                } else if !tail.is_empty() {
                    return Err("参数过多");
                }
                if code != 0 || self.tags.get(id).is_some() {
                    self.tags.put(id, bytes)?;
                }
            }
            "DELAY" => {
                let [ms] = numbers::<i32, 1>(value)?;
                if ms != self.delay() {
                    self.tags.put(12, ms.to_le_bytes().to_vec())?;
                }
            }
            "DAMAGE BOX" | "ATTACK BOX" => {
                if self.boxes.0.len() >= u16::MAX as usize {
                    return Err("碰撞框数量超过上限");
                }
                let id = if tag == "DAMAGE BOX" { 14 } else { 15 };
                let payload = numbers::<i32, 6>(value)?
                    .into_iter()
                    .flat_map(i32::to_le_bytes)
                    .collect();
                self.boxes.0.push((id, Cow::Owned(payload)));
            }
            "PLAY SOUND" => {
                let (name, tail) = quoted(value)?;
                if !tail.is_empty() {
                    return Err("参数过多");
                }
                let original = self.tags.get(16).map(|v| &v[4..]);
                if original.is_some_and(|bytes| label(bytes) == name) {
                    return Ok(());
                }
                let sound = string_bytes(name, 259, original.unwrap_or_default())?;
                let mut bytes = (sound.len() as u32).to_le_bytes().to_vec();
                bytes.extend(sound);
                self.tags.put(16, bytes)?;
            }
            "PRELOAD" => match numbers::<u8, 1>(value)? {
                [1] => self.tags.put(17, Vec::new())?,
                [0] => self.tags.0.retain(|(id, _)| *id != 17),
                _ => return Err("预加载标志应为 0 或 1"),
            },
            _ => return Err("不支持的帧标签"),
        }
        Ok(())
    }
}
