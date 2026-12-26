// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use super::super::nkpi_tree::{has_nkpi_tokens_header, has_pvf_file_header};
use super::super::validate_archive_entry_path;
use super::{
    Cancellation, Changes, Content, MAX_EDITOR_BYTES, Plan, Rendered, Source, editable, read_entry,
};
use crate::core::{
    archive::{DecompileMode, render::is_text_like_ext},
    catalog::dict::is_plain_script_ext,
    media::ani::{read_ani_import, same_ani_text},
};

pub(crate) struct Transfer {
    pub folder: Option<String>,
    pub paths: Vec<String>,
    pub dest: PathBuf,
}

/// Imports one or more local files into an archive directory by filename,
/// updating matching entries or creating missing ones when the format allows it.
pub(crate) struct DirImport {
    pub dir: String,
    pub files: Vec<PathBuf>,
}

pub(crate) fn validate_export_path(relative: &str) -> Result<(), String> {
    for part in relative.split('/') {
        let base = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            base.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || base
            .strip_prefix("COM")
            .or_else(|| base.strip_prefix("LPT"))
            .is_some_and(|s| {
                s.chars().count() == 1
                    && s.contains([
                        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                    ])
            });
        if part.is_empty()
            || part.ends_with([' ', '.'])
            || device
            || part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
            || part.contains(char::is_control)
        {
            return Err(format!("不可用的封包相对路径：{relative}"));
        }
    }
    Ok(())
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn import_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !meta.is_file() || linked(&meta) {
        return Err("只支持普通文件".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_EDITOR_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_EDITOR_BYTES {
        return Err("导入文件超过 16 MiB".into());
    }
    Ok(Some(bytes))
}

fn push_existing_import(
    changes: &mut Changes,
    source: &Source,
    path: &str,
    bytes: Vec<u8>,
) -> Result<(), String> {
    // Choose the baseline before rendering: a large token dump can exceed
    // the editor limit even when the compatible script fits comfortably.
    let mode = if source.entry_nkpi_data_type(path) == Some(1)
        && std::str::from_utf8(&bytes)
            .is_ok_and(|s| has_pvf_file_header(s.trim_start_matches('\u{feff}')))
    {
        DecompileMode::Compatible
    } else {
        DecompileMode::NkpiTokens
    };
    let entry = super::read_entry_with_mode(source, path, mode)?;
    let content = if let Some(before) = entry.rendered.compiled_ani_text() {
        if bytes == entry.raw {
            return Ok(());
        }
        match read_ani_import(&bytes).map_err(|e| format!("{path}：{e}"))? {
            None => Content::Raw(bytes),
            Some(text) => {
                if same_ani_text(before, &text) {
                    return Ok(());
                }
                Content::Text {
                    before: before.to_owned(),
                    after: text.into_owned(),
                }
            }
        }
    } else if let Some(before) = editable(&entry) {
        if bytes == before.as_bytes() {
            return Ok(());
        }
        let raw_text = String::from_utf8(bytes).map_err(|_| format!("{path} 需要 UTF-8 文本"))?;
        let text = if matches!(entry.rendered, Rendered::Script { .. })
            && let Some(stripped) = raw_text.strip_prefix('\u{feff}')
            && (has_pvf_file_header(stripped) || has_nkpi_tokens_header(stripped))
        {
            stripped.to_owned()
        } else {
            raw_text
        };
        let text = if entry.is_script_editable && text.contains("\r\n") {
            text.replace("\r\n", "\n")
        } else {
            text
        };
        if text == before {
            return Ok(());
        }
        Content::Text {
            before: before.to_owned(),
            after: text,
        }
    } else {
        if bytes == entry.raw {
            return Ok(());
        }
        if !matches!(entry.rendered, Rendered::Hex | Rendered::Empty) {
            return Err(format!("{path} 无法无损编辑，不能通过原始字节覆盖"));
        }
        Content::Raw(bytes)
    };
    changes.push(path, entry.raw.len(), content)
}

fn push_new_import(
    changes: &mut Changes,
    source: &Source,
    path: &str,
    bytes: Vec<u8>,
) -> Result<(), String> {
    if !source.can_edit_tree() {
        return Err(format!(
            "当前格式（{}）不支持新增文件，只能更新已有条目（缺失：{path}）",
            source.kind_label()
        ));
    }
    let has_classic_stringtable = matches!(
        source,
        Source::Classic(pack) if pack.get_file_index("stringtable.bin").is_some()
    );
    let is_nkpi_like = matches!(source, Source::Nkpi(_) | Source::Protected(_));
    if !bytes.contains(&0) {
        match String::from_utf8(bytes) {
            Ok(text) => {
                let trimmed = text.trim_start_matches('\u{feff}');
                let allow_compiled = !is_text_like_ext(path) || is_plain_script_ext(path);
                if is_nkpi_like {
                    if has_nkpi_tokens_header(trimmed)
                        || (has_pvf_file_header(trimmed) && allow_compiled)
                    {
                        return changes.push(path, 0, Content::CreateText(trimmed.to_owned()));
                    }
                    if is_text_like_ext(path) || is_plain_script_ext(path) {
                        return changes.push(path, 0, Content::CreateText(text));
                    }
                    return changes.push(path, 0, Content::CreateRaw(text.into_bytes()));
                }
                if has_classic_stringtable && has_pvf_file_header(trimmed) && allow_compiled {
                    return changes.push(path, 0, Content::CreateText(trimmed.to_owned()));
                }
                if is_text_like_ext(path) || is_plain_script_ext(path) {
                    return changes.push(path, 0, Content::CreateText(text));
                }
                return changes.push(path, 0, Content::CreateRaw(text.into_bytes()));
            }
            Err(err) => {
                return changes.push(path, 0, Content::CreateRaw(err.into_bytes()));
            }
        }
    }
    changes.push(path, 0, Content::CreateRaw(bytes))
}

impl DirImport {
    pub fn import(
        &self,
        src: &Arc<RwLock<Source>>,
        revision: u64,
        stop: &Cancellation,
    ) -> Result<Plan, String> {
        if self.files.is_empty() {
            return Err("未选择要导入的文件".into());
        }
        let dir = self.dir.trim_matches('/');
        if dir.trim() != dir || dir.contains('\\') {
            return Err(format!("不能精确定位导入目录：{}", self.dir));
        }
        let mut changes = Changes::default();
        let mut seen_targets = HashSet::with_capacity(self.files.len());
        for file in &self.files {
            stop.check()?;
            let file_name = file
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("无法读取文件名：{}", file.display()))?;
            // A local basename must not become another entry after archive path normalization.
            if file_name.trim() != file_name || file_name.contains('\\') {
                return Err(format!("导入文件名包含首尾空白或反斜杠：{file_name:?}"));
            }
            let raw_target = if dir.is_empty() {
                file_name.to_owned()
            } else {
                format!("{dir}/{file_name}")
            };
            let bytes = import_bytes(file)
                .map_err(|e| format!("{file_name}：{e}"))?
                .ok_or_else(|| format!("找不到文件：{}", file.display()))?;
            let guard = src.read().map_err(|_| "封包不可用")?;
            let target_path = validate_archive_entry_path(&raw_target, &guard, false)?;
            if !seen_targets.insert(target_path.clone()) {
                return Err(format!("所选文件包含同名目标路径：{target_path}"));
            }
            if guard.entry_size(&target_path).is_some() {
                push_existing_import(&mut changes, &guard, &target_path, bytes)?;
            } else {
                push_new_import(&mut changes, &guard, &target_path, bytes)?;
            }
        }
        changes.prepare(src, revision, self.files.len(), Vec::new(), stop)
    }
}

impl Transfer {
    fn disk_path(&self, path: &str, export: bool) -> Result<Option<PathBuf>, String> {
        let Some(folder) = &self.folder else {
            return Ok(Some(self.dest.clone()));
        };
        let rel = if folder.is_empty() {
            path
        } else {
            path.strip_prefix(folder)
                .and_then(|p| p.strip_prefix('/'))
                .ok_or("文件不属于所选目录")?
        };
        validate_export_path(rel)?;
        let mut dest = self.dest.clone();
        let file_name = if let Some((dirs, name)) = rel.rsplit_once('/') {
            for part in dirs.split('/') {
                dest.push(part);
                match dest.symlink_metadata() {
                    Ok(m) if m.is_dir() && !linked(&m) => (),
                    Ok(_) => return Err(format!("拒绝通过链接或非目录访问：{rel}")),
                    Err(e) if e.kind() == ErrorKind::NotFound && export => {
                        fs::create_dir(&dest).map_err(|e| e.to_string())?
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e.to_string()),
                }
            }
            name
        } else {
            rel
        };
        dest.push(file_name);
        Ok(Some(dest))
    }

    pub fn import(
        &self,
        src: &Arc<RwLock<Source>>,
        revision: u64,
        stop: &Cancellation,
    ) -> Result<Plan, String> {
        let mut changes = Changes::default();
        for path in &self.paths {
            stop.check()?;
            let Some(file) = self.disk_path(path, false)? else {
                continue;
            };
            let Some(bytes) = import_bytes(&file).map_err(|e| format!("{path}：{e}"))? else {
                continue;
            };
            let guard = src.read().map_err(|_| "封包不可用")?;
            push_existing_import(&mut changes, &guard, path, bytes)?;
        }
        changes.prepare(src, revision, self.paths.len(), Vec::new(), stop)
    }

    pub fn export(&self, src: &Arc<RwLock<Source>>, stop: &Cancellation) -> Result<String, String> {
        let mut count = 0;
        for path in &self.paths {
            stop.check()?;
            let file = self.disk_path(path, true)?.ok_or("找不到目标目录")?;
            let entry = read_entry(&*src.read().map_err(|_| "封包不可用")?, path)?;
            let bytes = editable(&entry).map_or(entry.raw.as_slice(), str::as_bytes);
            let parent = file.parent().ok_or("无效的导出路径")?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
            tmp.write_all(bytes).map_err(|e| e.to_string())?;
            stop.check()?;
            tmp.persist_noclobber(&file).map_err(|e| {
                format!(
                    "已导出 {count} 个，{path} 写入失败（不覆盖同名文件）：{}",
                    e.error
                )
            })?;
            count += 1;
        }
        Ok(format!("已导出 {count} 个文件"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_paths_cannot_escape_the_chosen_folder() {
        for path in [
            "../x",
            "a/../x",
            "x/..",
            "a//b",
            "/abs",
            "a\\b",
            "a:b",
            "CON.txt",
            "a/nul",
            "b/LPT2.bin",
            "dir./x",
        ] {
            assert!(validate_export_path(path).is_err(), "{path}");
        }
        assert!(validate_export_path("items/测试.equ").is_ok());
    }
}
