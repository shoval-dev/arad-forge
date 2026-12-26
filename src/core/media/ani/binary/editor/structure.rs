// SPDX-License-Identifier: GPL-3.0-only
//! Rebuild the visible layout while retaining opaque fields on their source frames.

use super::super::{BinaryAni, Frame, MAX_FRAMES, NO_PATH, Tags};
use super::{numbers, set_flag};
use crate::core::media::ani::{split_leading_tag, strip_comment};
use std::{borrow::Cow, collections::HashSet};

impl BinaryAni<'_> {
    pub(super) fn edit(&mut self, text: &str) -> Result<(), String> {
        let original_paths = self.paths.len();
        let mut originals: Vec<_> = std::mem::take(&mut self.frames)
            .into_iter()
            .map(Some)
            .collect();
        let mut ids = HashSet::new();
        let mut seen = HashSet::new();
        let mut declared = None;
        let mut lines = text
            .trim_start_matches('\u{feff}')
            .lines()
            .enumerate()
            .map(|(i, s)| (i + 1, strip_comment(s).trim()))
            .filter(|(_, s)| !s.is_empty())
            .peekable();
        lines.next_if(|(_, s)| s.eq_ignore_ascii_case("#PVF_File"));
        while let Some((line, field)) = lines.next() {
            let (name, rest) =
                split_leading_tag(field).ok_or_else(|| format!("第 {line} 行：需要 [标签]"))?;
            let tag = name.to_ascii_uppercase();
            let mut value = Cow::Borrowed(rest);
            while let Some((_, part)) = lines.next_if(|(_, s)| !s.starts_with('[')) {
                let v = value.to_mut();
                if !v.is_empty() {
                    v.push(' ');
                }
                v.push_str(part);
            }
            let error = |msg: &str| format!("第 {line} 行 [{tag}]：{msg}");
            if let Some(num) = tag.strip_prefix("FRAME")
                && tag != "FRAME MAX"
            {
                let id = num
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n < MAX_FRAMES && num.bytes().all(|c| c.is_ascii_digit()))
                    .ok_or_else(|| error("帧编号无效或超出范围"))?;
                if !value.is_empty() || !ids.insert(id) {
                    return Err(error("帧编号重复或包含多余参数"));
                }
                self.finish_section(&seen)?;
                seen.clear();
                // Frame order is textual. IDs bind retained extension data even
                // when a middle frame is removed or two sections change places.
                let mut frame = originals
                    .get_mut(id)
                    .and_then(Option::take)
                    .unwrap_or_else(|| Frame {
                        boxes: Tags(Vec::new()),
                        path: NO_PATH,
                        index: 0,
                        pos: [0; 2],
                        tags: Tags(Vec::new()),
                    });
                frame.boxes.0.clear();
                self.frames.push(frame);
                continue;
            }
            if !matches!(tag.as_str(), "DAMAGE BOX" | "ATTACK BOX") && !seen.insert(tag.clone()) {
                return Err(error("标签重复"));
            }
            if let Some(frame) = self.frames.last_mut() {
                frame.edit(&mut self.paths, &tag, &value).map_err(error)?;
            } else {
                match tag.as_str() {
                    "FRAME MAX" => declared = Some(numbers::<usize, 1>(&value).map_err(error)?[0]),
                    "LOOP" | "SHADOW" => set_flag(&mut self.header, &tag, &value).map_err(error)?,
                    _ => return Err(error("不支持的文件头标签或缺少 [FRAME000]")),
                }
            }
        }
        self.finish_section(&seen)?;
        let count = self.frames.len();
        if count == 0 && declared.is_none() || declared.is_some_and(|n| n != count) {
            return Err(format!("[FRAME MAX] 应与实际帧数 {count} 一致"));
        }
        if self.paths.len() > original_paths {
            self.assign_new_paths(original_paths)?;
        }
        Ok(())
    }

    fn finish_section(&mut self, seen: &HashSet<String>) -> Result<(), String> {
        let Some(frame) = self.frames.last_mut() else {
            self.header.0.retain(|(id, _)| match id {
                0 => seen.contains("LOOP"),
                1 => seen.contains("SHADOW"),
                _ => true,
            });
            return Ok(());
        };
        if seen.is_empty() && frame.boxes.0.is_empty() {
            return Err(format!("第 {} 帧为空，请指定图像或延时", self.frames.len()));
        }
        if !seen.contains("IMAGE") {
            frame.path = NO_PATH;
            frame.index = 0;
        }
        if !seen.contains("IMAGE POS") {
            frame.pos = [0; 2];
        }
        frame.tags.0.retain(|(id, _)| {
            seen.contains(match id {
                1 => "SHADOW",
                7 => "IMAGE RATE",
                8 => "IMAGE ROTATE",
                9 => "RGBA",
                10 => "INTERPOLATION",
                11 => "GRAPHIC EFFECT",
                12 => "DELAY",
                13 => "DAMAGE TYPE",
                16 => "PLAY SOUND",
                17 => "PRELOAD",
                _ => return true,
            })
        });
        Ok(())
    }
}
