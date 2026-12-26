// SPDX-License-Identifier: GPL-3.0-only
//! Unified tree-editing adapter over `NkpiArchive` and `ProtectedArchive`, plus shared
//! NKPI/script header helpers used by `tree_ops`, `editing`, `ai`, and `batch::transfer`.

use crate::core::archive::Source;
use crate::core::archive::nkpi::NkpiArchive;
use crate::core::archive::protected::ProtectedArchive;
use crate::core::archive::row_edit::{InsertedEntry, NewEntrySpec};

use super::super::history::RemovedRecord;

pub(super) fn nkpi_affects_linked_names(path: &str) -> bool {
    let norm = crate::core::archive::crypto::normalize_archive_path(path);
    crate::core::archive::classic::stringview::is_string_link_table(&norm) || norm.ends_with(".str")
}

pub(crate) fn has_pvf_file_header(text: &str) -> bool {
    // Match the compatible compiler: comments may precede the header.
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("//"))
        .is_some_and(|line| line.eq_ignore_ascii_case("#pvf_file"))
}

pub(crate) fn has_nkpi_tokens_header(text: &str) -> bool {
    text.trim_start()
        .lines()
        .next()
        .is_some_and(|line| line.trim().to_ascii_lowercase().starts_with("#nkpi_tokens"))
}

pub(super) trait NkpiTreePack {
    fn pool_w_len(&self) -> usize;
    fn pool_w_tail(&self, base: usize) -> Vec<u8>;
    fn rollback_wide_pool(&mut self, len: usize);
    fn append_wide_pool_bytes(&mut self, bytes: &[u8]);
    fn exists(&self, path: &str) -> bool;
    fn validate_new_entry(
        &self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<u32, String>;
    fn check_replacement(&self, path: &str, data: &[u8]) -> Result<(), String>;
    fn write_file_by_path(&mut self, path: &str, data: &[u8]) -> Result<(), String>;
    fn insert_new_files(
        &mut self,
        items: &[NewEntrySpec<'_>],
    ) -> Result<Vec<InsertedEntry>, String>;
    fn take_records(&mut self, paths: &[&str]) -> Vec<RemovedRecord>;
    fn restore_records(&mut self, records: &[&RemovedRecord]) -> Result<(), String>;
    fn prewarm_intern_from_script(&mut self, bytes: &[u8]);
    fn intern_wide_path_components(&mut self, path: &str) -> Result<(), String>;
}

impl NkpiTreePack for NkpiArchive {
    fn pool_w_len(&self) -> usize {
        self.pool_w().len()
    }

    fn pool_w_tail(&self, base: usize) -> Vec<u8> {
        self.pool_w().slice_tail_to_vec(base)
    }

    fn rollback_wide_pool(&mut self, len: usize) {
        NkpiArchive::rollback_wide_pool(self, len);
    }

    fn append_wide_pool_bytes(&mut self, bytes: &[u8]) {
        NkpiArchive::append_wide_pool_bytes(self, bytes);
    }

    fn exists(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    fn validate_new_entry(
        &self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<u32, String> {
        NkpiArchive::validate_new_entry(self, path, bytes, data_type)
    }

    fn check_replacement(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.prepare_replacement(path, data).map(|_| ())
    }

    fn write_file_by_path(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        NkpiArchive::write_file_by_path(self, path, data)
    }

    fn insert_new_files(
        &mut self,
        items: &[NewEntrySpec<'_>],
    ) -> Result<Vec<InsertedEntry>, String> {
        NkpiArchive::insert_new_files(self, items)
    }

    fn take_records(&mut self, paths: &[&str]) -> Vec<RemovedRecord> {
        self.take_files(paths.iter().copied())
            .into_iter()
            .map(RemovedRecord::Nkpi)
            .collect()
    }

    fn restore_records(&mut self, records: &[&RemovedRecord]) -> Result<(), String> {
        let mut typed = Vec::with_capacity(records.len());
        for rec in records {
            let RemovedRecord::Nkpi(nkpi) = rec else {
                return Err("历史记录格式与当前 NKPI 封包不匹配".into());
            };
            typed.push(nkpi);
        }
        self.restore_files(typed);
        Ok(())
    }

    fn prewarm_intern_from_script(&mut self, bytes: &[u8]) {
        NkpiArchive::prewarm_intern_from_script(self, bytes);
    }

    fn intern_wide_path_components(&mut self, path: &str) -> Result<(), String> {
        NkpiArchive::intern_wide_path_components(self, path)
    }
}

impl NkpiTreePack for ProtectedArchive {
    fn pool_w_len(&self) -> usize {
        self.pool_w().len()
    }

    fn pool_w_tail(&self, base: usize) -> Vec<u8> {
        self.pool_w().slice_tail_to_vec(base)
    }

    fn rollback_wide_pool(&mut self, len: usize) {
        ProtectedArchive::rollback_wide_pool(self, len);
    }

    fn append_wide_pool_bytes(&mut self, bytes: &[u8]) {
        ProtectedArchive::append_wide_pool_bytes(self, bytes);
    }

    fn exists(&self, path: &str) -> bool {
        self.find(path).is_some()
    }

    fn validate_new_entry(
        &self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<u32, String> {
        ProtectedArchive::validate_new_entry(self, path, bytes, data_type)
    }

    fn check_replacement(&self, path: &str, data: &[u8]) -> Result<(), String> {
        self.prepare_replacement(path, data).map(|_| ())
    }

    fn write_file_by_path(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        ProtectedArchive::write_file_by_path(self, path, data)
    }

    fn insert_new_files(
        &mut self,
        items: &[NewEntrySpec<'_>],
    ) -> Result<Vec<InsertedEntry>, String> {
        ProtectedArchive::insert_new_files(self, items)
    }

    fn take_records(&mut self, paths: &[&str]) -> Vec<RemovedRecord> {
        self.take_files(paths.iter().copied())
            .into_iter()
            .map(RemovedRecord::Protected)
            .collect()
    }

    fn restore_records(&mut self, records: &[&RemovedRecord]) -> Result<(), String> {
        let mut typed = Vec::with_capacity(records.len());
        for rec in records {
            let RemovedRecord::Protected(prot) = rec else {
                return Err("历史记录格式与当前分段保护 PVF 不匹配".into());
            };
            typed.push(prot);
        }
        self.restore_files(typed);
        Ok(())
    }

    fn prewarm_intern_from_script(&mut self, bytes: &[u8]) {
        ProtectedArchive::prewarm_intern_from_script(self, bytes);
    }

    fn intern_wide_path_components(&mut self, path: &str) -> Result<(), String> {
        ProtectedArchive::intern_wide_path_components(self, path)
    }
}

pub(super) fn nkpi_tree_mut(src: &mut Source) -> Option<&mut dyn NkpiTreePack> {
    match src {
        Source::Nkpi(pack) if pack.supports_tree_ops() => Some(pack),
        Source::Protected(pack) if pack.supports_tree_ops() => Some(pack),
        _ => None,
    }
}
