// SPDX-License-Identifier: GPL-3.0-only
//! Arena-backed directory-bucketed path & tree index shared via `Arc` between
//! `ProtectedArchive` / `NkpiArchive` and `TreeIndex`.
//!
//! Replaces 3× per-file `String` allocations (`paths`, `by_path`, and `TreeIndex::dirs`)
//! with deduplicated UTF-8 directory and basename arenas + compact `u32` directory buckets.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use hashbrown::HashTable;
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap};

use super::crypto::normalize_archive_path_cow;
use super::tree::{CompactFileName, RowKind, TreeRow, file_prefix_cuts_from_names, stem};
use crate::core::catalog::dict::{CATEGORY_RULES, categorize_path};

pub(crate) const EMPTY_ROW_DIR: u32 = u32::MAX;

pub(super) enum EditedPath<'a> {
    Existing(usize),
    New(&'a str),
}

#[derive(Clone, Copy, Debug, Default)]
struct CompactDirNode {
    subdirs_start: u32,
    subdirs_len: u32,
    files_start: u32,
    files_len: u32,
    recursive_file_count: u32,
}

impl CompactDirNode {
    #[inline]
    fn subdirs_range(self) -> Range<usize> {
        let s = self.subdirs_start as usize;
        s..s + self.subdirs_len as usize
    }

    #[inline]
    fn files_range(self) -> Range<usize> {
        let s = self.files_start as usize;
        s..s + self.files_len as usize
    }
}

/// Immutable, `Arc`-shareable path store and hierarchical directory tree.
pub(crate) struct CompactPathIndex {
    dir_blob: Box<[u8]>,
    dir_offs: Box<[u32]>,
    dir_table: HashTable<u32>,
    dir_nodes: Box<[CompactDirNode]>,
    subdir_ids: Box<[u32]>,
    name_blob: Box<[u8]>,
    name_offs: Box<[u32]>,
    row_dir: Box<[u32]>,
    row_name: Box<[u32]>,
    leading_slashes: FxHashMap<u32, u32>,
    dir_files: Box<[u32]>,
    prefix_cuts: Mutex<FxHashMap<u32, Box<[u32]>>>,
    pub(crate) category_counts: Vec<(&'static str, &'static str, usize)>,
    pub(crate) total_files: usize,
    first_empty_row: Option<u32>,
    has_duplicates: bool,
}

impl Default for CompactPathIndex {
    fn default() -> Self {
        Self::empty()
    }
}

impl std::fmt::Debug for CompactPathIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompactPathIndex")
            .field("dirs", &self.dir_nodes.len())
            .field("rows", &self.row_dir.len())
            .field("total_files", &self.total_files)
            .finish()
    }
}

struct DirBuilder {
    blob: Vec<u8>,
    offs: Vec<u32>,
    table: HashTable<u32>,
    direct_counts: Vec<u32>,
    parent_ids: Vec<u32>,
    subdirs: Vec<Vec<u32>>,
    dir_order: Vec<u32>,
}

impl DirBuilder {
    fn new(est_dirs: usize) -> Self {
        let mut b = Self {
            blob: Vec::with_capacity(est_dirs.saturating_mul(40).min(32 * 1024 * 1024)),
            offs: Vec::with_capacity(est_dirs + 2),
            table: HashTable::with_capacity(est_dirs + 2),
            direct_counts: Vec::with_capacity(est_dirs + 2),
            parent_ids: Vec::with_capacity(est_dirs + 2),
            subdirs: Vec::with_capacity(est_dirs + 2),
            dir_order: Vec::with_capacity(est_dirs + 1),
        };
        b.offs.push(0);
        // Root directory `""` is always id 0.
        let root_id = b.insert_raw("", 0);
        debug_assert_eq!(root_id, 0);
        b
    }

    #[inline]
    fn dir_str(&self, id: u32) -> &str {
        let s = self.offs[id as usize] as usize;
        let e = self.offs[id as usize + 1] as usize;
        // SAFETY: only valid UTF-8 strings are pushed into `self.blob`.
        unsafe { std::str::from_utf8_unchecked(&self.blob[s..e]) }
    }

    #[inline]
    fn lookup(&self, dir: &str) -> Option<u32> {
        let hash = FxBuildHasher.hash_one(dir.as_bytes());
        let blob = &self.blob;
        let offs = &self.offs;
        self.table
            .find(hash, |&id| {
                let s = offs[id as usize] as usize;
                let e = offs[id as usize + 1] as usize;
                &blob[s..e] == dir.as_bytes()
            })
            .copied()
    }

    fn insert_raw(&mut self, dir: &str, parent_id: u32) -> u32 {
        let hash = FxBuildHasher.hash_one(dir.as_bytes());
        let id = (self.offs.len() - 1) as u32;
        self.blob.extend_from_slice(dir.as_bytes());
        self.offs.push(self.blob.len() as u32);
        self.direct_counts.push(0);
        self.parent_ids.push(parent_id);
        self.subdirs.push(Vec::new());
        let blob = &self.blob;
        let offs = &self.offs;
        self.table.insert_unique(hash, id, |&existing| {
            let s = offs[existing as usize] as usize;
            let e = offs[existing as usize + 1] as usize;
            FxBuildHasher.hash_one(&blob[s..e])
        });
        id
    }

    /// Ensures `dir` and all of its ancestor prefixes exist, returning `dir`'s id.
    fn intern_with_ancestors(&mut self, dir: &str) -> u32 {
        if dir.is_empty() {
            return 0;
        }
        if let Some(id) = self.lookup(dir) {
            return id;
        }
        let mut parent_id = 0u32;
        for (end, _) in dir.match_indices('/') {
            let prefix = &dir[..end];
            if let Some(id) = self.lookup(prefix) {
                parent_id = id;
            } else {
                let id = self.insert_raw(prefix, parent_id);
                self.subdirs[parent_id as usize].push(id);
                self.dir_order.push(id);
                parent_id = id;
            }
        }
        let id = self.insert_raw(dir, parent_id);
        self.subdirs[parent_id as usize].push(id);
        self.dir_order.push(id);
        id
    }
}

struct NameBuilder {
    blob: Vec<u8>,
    offs: Vec<u32>,
    table: HashTable<u32>,
}

impl NameBuilder {
    fn new(est_names: usize) -> Self {
        let mut offs = Vec::with_capacity(est_names + 2);
        offs.push(0);
        Self {
            blob: Vec::with_capacity(est_names.saturating_mul(22).min(48 * 1024 * 1024)),
            offs,
            table: HashTable::with_capacity(est_names + 2),
        }
    }

    fn intern(&mut self, name: &str) -> u32 {
        let bytes = name.as_bytes();
        let hash = FxBuildHasher.hash_one(bytes);
        let blob = &self.blob;
        let offs = &self.offs;
        if let Some(&id) = self.table.find(hash, |&id| {
            let s = offs[id as usize] as usize;
            let e = offs[id as usize + 1] as usize;
            &blob[s..e] == bytes
        }) {
            return id;
        }
        let id = (self.offs.len() - 1) as u32;
        self.blob.extend_from_slice(bytes);
        self.offs.push(self.blob.len() as u32);
        let blob = &self.blob;
        let offs = &self.offs;
        self.table.insert_unique(hash, id, |&existing| {
            let s = offs[existing as usize] as usize;
            let e = offs[existing as usize + 1] as usize;
            FxBuildHasher.hash_one(&blob[s..e])
        });
        id
    }

    fn finish(mut self) -> (Box<[u8]>, Box<[u32]>) {
        self.blob.shrink_to_fit();
        self.offs.shrink_to_fit();
        (self.blob.into_boxed_slice(), self.offs.into_boxed_slice())
    }
}

#[inline]
fn count_leading_slashes(s: &str) -> (u32, &str) {
    let trimmed = s.trim_start_matches('/');
    let lead = (s.len() - trimmed.len()) as u32;
    (lead, trimmed)
}

#[inline]
fn dir_leaf<'a>(parent: &str, child: &'a str) -> &'a str {
    if parent.is_empty() {
        child
    } else {
        &child[parent.len() + 1..]
    }
}

/// Exact comparison of two full paths inside the same `dir` sharing the same `name`,
/// differing only in their `leading_slashes` count. Zero allocation.
#[inline]
fn cmp_leading_slashes(dir: &str, name: &str, lead_a: u32, lead_b: u32) -> Ordering {
    if lead_a == lead_b {
        return Ordering::Equal;
    }
    match dir.as_bytes().first().or_else(|| name.as_bytes().first()) {
        Some(&first) => {
            if lead_a > lead_b {
                b'/'.cmp(&first)
            } else {
                first.cmp(&b'/')
            }
        }
        None => lead_a.cmp(&lead_b),
    }
}

impl CompactPathIndex {
    pub(crate) fn empty() -> Self {
        Self::finalize(
            DirBuilder::new(0),
            NameBuilder::new(0),
            Vec::new(),
            Vec::new(),
            FxHashMap::default(),
            FxHashMap::default(),
            0,
        )
    }

    /// Rebuild row order after a directory edit, reusing already decoded path components.
    pub(super) fn with_edited_rows<'a>(&self, rows: impl Iterator<Item = EditedPath<'a>>) -> Self {
        let (min, max) = rows.size_hint();
        let capacity = max.unwrap_or(min);
        let mut dirs = DirBuilder::new(self.dir_nodes.len());
        let mut names = NameBuilder::new(self.name_offs.len().saturating_sub(1));
        let mut dir_ids = vec![EMPTY_ROW_DIR; self.dir_nodes.len()];
        let mut name_ids = vec![u32::MAX; self.name_offs.len().saturating_sub(1)];
        let mut row_dir = Vec::with_capacity(capacity);
        let mut row_name = Vec::with_capacity(capacity);
        let mut leading_slashes = FxHashMap::default();
        let mut absolute_counts = FxHashMap::default();
        let mut scratch = String::new();
        let mut total_files = 0;

        for (new, row) in rows.enumerate() {
            let (dir, name) = match row {
                EditedPath::Existing(old) => {
                    let dir = self.row_dir[old];
                    if dir == EMPTY_ROW_DIR {
                        row_dir.push(EMPTY_ROW_DIR);
                        row_name.push(0);
                        continue;
                    }
                    let name = self.row_name[old];
                    let did = &mut dir_ids[dir as usize];
                    if *did == EMPTY_ROW_DIR {
                        *did = dirs.intern_with_ancestors(self.dir_str(dir));
                    }
                    let nid = &mut name_ids[name as usize];
                    if *nid == u32::MAX {
                        *nid = names.intern(self.name_str(name));
                    }
                    if let Some(&lead) = self.leading_slashes.get(&(old as u32)) {
                        self.write_path(old, &mut scratch);
                        leading_slashes.insert(new as u32, lead);
                        *absolute_counts
                            .entry(categorize_path(&scratch[lead as usize..]))
                            .or_default() += 1;
                    }
                    (*did, *nid)
                }
                EditedPath::New(path) => {
                    if path.is_empty() {
                        row_dir.push(EMPTY_ROW_DIR);
                        row_name.push(0);
                        continue;
                    }
                    let (lead, display) = count_leading_slashes(path);
                    if lead > 0 {
                        leading_slashes.insert(new as u32, lead);
                        *absolute_counts.entry(categorize_path(display)).or_default() += 1;
                    }
                    let (dir, name) = display.rsplit_once('/').unwrap_or(("", display));
                    (dirs.intern_with_ancestors(dir), names.intern(name))
                }
            };
            dirs.direct_counts[dir as usize] += 1;
            row_dir.push(dir);
            row_name.push(name);
            total_files += 1;
        }
        Self::finalize(
            dirs,
            names,
            row_dir,
            row_name,
            leading_slashes,
            absolute_counts,
            total_files,
        )
    }

    /// Builds directly from already-normalized archive paths (Classic / Legacy / NPK / `TreeIndex::build`).
    pub(crate) fn from_normalized_iter(paths: impl Iterator<Item = String>) -> Self {
        let (low, _) = paths.size_hint();
        let est_dirs = (low / 12).max(16);
        let est_names = (low / 3).max(16);
        let mut dirs = DirBuilder::new(est_dirs);
        let mut names = NameBuilder::new(est_names);
        let mut row_dir = Vec::with_capacity(low);
        let mut row_name = Vec::with_capacity(low);
        let mut leading_slashes: FxHashMap<u32, u32> = FxHashMap::default();
        let mut absolute_counts: FxHashMap<&'static str, usize> = FxHashMap::default();
        let mut total_files = 0usize;

        for full in paths {
            if full.is_empty() {
                row_dir.push(EMPTY_ROW_DIR);
                row_name.push(0);
                continue;
            }
            let row_idx = row_dir.len() as u32;
            total_files += 1;
            let (lead, display) = count_leading_slashes(&full);
            if lead > 0 {
                leading_slashes.insert(row_idx, lead);
                *absolute_counts.entry(categorize_path(display)).or_default() += 1;
            }
            let (parent, label) = display.rsplit_once('/').unwrap_or(("", display));
            let dir_id = dirs.intern_with_ancestors(parent);
            let name_id = names.intern(label);
            dirs.direct_counts[dir_id as usize] += 1;
            row_dir.push(dir_id);
            row_name.push(name_id);
        }

        Self::finalize(
            dirs,
            names,
            row_dir,
            row_name,
            leading_slashes,
            absolute_counts,
            total_files,
        )
    }

    /// Builds directly from a slice of items whose paths are already normalized without cloning
    /// full paths into an intermediate `Vec<String>`.
    pub(crate) fn from_normalized_slice<'a, T>(
        items: &'a [T],
        path_of: impl Fn(&'a T) -> &'a str,
    ) -> Self {
        let len = items.len();
        let mut dirs = DirBuilder::new((len / 12).max(16));
        let mut names = NameBuilder::new((len / 3).max(16));
        let mut row_dir = Vec::with_capacity(len);
        let mut row_name = Vec::with_capacity(len);
        let mut leading_slashes: FxHashMap<u32, u32> = FxHashMap::default();
        let mut absolute_counts: FxHashMap<&'static str, usize> = FxHashMap::default();
        let mut total_files = 0usize;

        for (i, item) in items.iter().enumerate() {
            let full = path_of(item);
            if full.is_empty() {
                row_dir.push(EMPTY_ROW_DIR);
                row_name.push(0);
                continue;
            }
            total_files += 1;
            let (lead, display) = count_leading_slashes(full);
            if lead > 0 {
                leading_slashes.insert(i as u32, lead);
                *absolute_counts.entry(categorize_path(display)).or_default() += 1;
            }
            let (parent, label) = display.rsplit_once('/').unwrap_or(("", display));
            let dir_id = dirs.intern_with_ancestors(parent);
            let name_id = names.intern(label);
            dirs.direct_counts[dir_id as usize] += 1;
            row_dir.push(dir_id);
            row_name.push(name_id);
        }

        Self::finalize(
            dirs,
            names,
            row_dir,
            row_name,
            leading_slashes,
            absolute_counts,
            total_files,
        )
    }

    /// Zero-full-path-allocation builder for `ProtectedArchive` and `NkpiArchive`, taking
    /// pre-resolved normalized string maps for unique `(dir_pool_id, name_pool_id)` pairs.
    ///
    /// When `empty_name_keeps_slash` is `true` (ProtectedArchive), a non-empty `dir` paired
    /// with an empty `name` produces `"{dir}/"`; when `false` (NkpiArchive), it produces `"{dir}"`.
    pub(crate) fn from_resolved_pool_pairs(
        row_count: usize,
        dir_map: &FxHashMap<i32, Box<str>>,
        name_map: &FxHashMap<i32, Box<str>>,
        empty_name_keeps_slash: bool,
        row_pair_at: impl Fn(usize) -> (i32, i32) + Sync,
    ) -> Self {
        // Collect eligible simple directory/basename candidates without interning yet so
        // unused entries (or directories paired only with empty names) never create phantom dirs.
        let mut dir_candidates: Vec<&str> = Vec::with_capacity(dir_map.len() + 1);
        dir_candidates.push(""); // candidate 0 is always root `""`
        let mut dir_pool_to_cand: FxHashMap<i32, u32> =
            FxHashMap::with_capacity_and_hasher(dir_map.len(), FxBuildHasher);
        for (&pool_id, s) in dir_map {
            if s.is_empty() {
                dir_pool_to_cand.insert(pool_id, 0);
            } else if !s.starts_with('/') {
                let cand = dir_candidates.len() as u32;
                dir_candidates.push(s.as_ref());
                dir_pool_to_cand.insert(pool_id, cand);
            }
        }
        let mut name_candidates: Vec<&str> = Vec::with_capacity(name_map.len());
        let mut name_pool_to_cand: FxHashMap<i32, u32> =
            FxHashMap::with_capacity_and_hasher(name_map.len(), FxBuildHasher);
        for (&pool_id, s) in name_map {
            if !s.is_empty() && !s.contains('/') {
                let cand = name_candidates.len() as u32;
                name_candidates.push(s.as_ref());
                name_pool_to_cand.insert(pool_id, cand);
            }
        }

        let dir_used: Vec<AtomicBool> = (0..dir_candidates.len())
            .map(|_| AtomicBool::new(false))
            .collect();
        let name_used: Vec<AtomicBool> = (0..name_candidates.len())
            .map(|_| AtomicBool::new(false))
            .collect();

        // Fast parallel pass mapping the 99.99% simple rows straight to candidate indices
        // and marking which candidates are actually referenced.
        const FALLBACK_SENTINEL: u32 = u32::MAX - 1;
        let mut row_dir = vec![FALLBACK_SENTINEL; row_count];
        let mut row_name = vec![0u32; row_count];
        let mark_used = |flags: &[AtomicBool], idx: u32| {
            let slot = &flags[idx as usize];
            if !slot.load(AtomicOrdering::Relaxed) {
                slot.store(true, AtomicOrdering::Relaxed);
            }
        };
        if row_count >= 65_536 {
            row_dir
                .par_iter_mut()
                .zip(row_name.par_iter_mut())
                .enumerate()
                .for_each(|(row, (d_slot, n_slot))| {
                    let (dir_pool, name_pool) = row_pair_at(row);
                    if let Some(&ncand) = name_pool_to_cand.get(&name_pool) {
                        if dir_pool < 0 {
                            *d_slot = 0;
                            *n_slot = ncand;
                            mark_used(&name_used, ncand);
                        } else if let Some(&dcand) = dir_pool_to_cand.get(&dir_pool) {
                            *d_slot = dcand;
                            *n_slot = ncand;
                            mark_used(&dir_used, dcand);
                            mark_used(&name_used, ncand);
                        }
                    }
                });
        } else {
            for row in 0..row_count {
                let (dir_pool, name_pool) = row_pair_at(row);
                if let Some(&ncand) = name_pool_to_cand.get(&name_pool) {
                    if dir_pool < 0 {
                        row_dir[row] = 0;
                        row_name[row] = ncand;
                        mark_used(&name_used, ncand);
                    } else if let Some(&dcand) = dir_pool_to_cand.get(&dir_pool) {
                        row_dir[row] = dcand;
                        row_name[row] = ncand;
                        mark_used(&dir_used, dcand);
                        mark_used(&name_used, ncand);
                    }
                }
            }
        }
        drop(dir_pool_to_cand);
        drop(name_pool_to_cand);

        let used_dir_count = dir_used
            .iter()
            .skip(1)
            .filter(|f| f.load(AtomicOrdering::Relaxed))
            .count();
        let used_name_count = name_used
            .iter()
            .filter(|f| f.load(AtomicOrdering::Relaxed))
            .count();
        let mut dirs = DirBuilder::new(used_dir_count.saturating_mul(2).max(16));
        let mut names = NameBuilder::new(used_name_count.max(16));

        let mut dir_cand_to_id = vec![0u32; dir_candidates.len()];
        for (cand, &s) in dir_candidates.iter().enumerate().skip(1) {
            if dir_used[cand].load(AtomicOrdering::Relaxed) {
                dir_cand_to_id[cand] = dirs.intern_with_ancestors(s);
            }
        }
        let mut name_cand_to_id = vec![0u32; name_candidates.len()];
        for (cand, &s) in name_candidates.iter().enumerate() {
            if name_used[cand].load(AtomicOrdering::Relaxed) {
                name_cand_to_id[cand] = names.intern(s);
            }
        }
        drop(dir_candidates);
        drop(dir_used);
        drop(name_candidates);
        drop(name_used);

        let mut leading_slashes: FxHashMap<u32, u32> = FxHashMap::default();
        let mut absolute_counts: FxHashMap<&'static str, usize> = FxHashMap::default();
        let mut total_files = 0usize;
        let mut scratch = String::new();

        for row in 0..row_count {
            let dcand = row_dir[row];
            if dcand != FALLBACK_SENTINEL {
                let did = dir_cand_to_id[dcand as usize];
                let nid = name_cand_to_id[row_name[row] as usize];
                row_dir[row] = did;
                row_name[row] = nid;
                dirs.direct_counts[did as usize] += 1;
                total_files += 1;
                continue;
            }
            // Rare fallback: empty name, `/` inside name, or leading `/` in dir.
            let (dir_pool, name_pool) = row_pair_at(row);
            let name = name_map.get(&name_pool).map(Box::as_ref).unwrap_or("");
            let dir = if dir_pool < 0 {
                ""
            } else {
                dir_map.get(&dir_pool).map(Box::as_ref).unwrap_or("")
            };
            scratch.clear();
            if dir.is_empty() {
                scratch.push_str(name);
            } else if name.is_empty() {
                scratch.push_str(dir);
                if empty_name_keeps_slash {
                    scratch.push('/');
                }
            } else {
                scratch.push_str(dir);
                scratch.push('/');
                scratch.push_str(name);
            }
            if scratch.is_empty() {
                row_dir[row] = EMPTY_ROW_DIR;
                row_name[row] = 0;
                continue;
            }
            total_files += 1;
            let (lead, display) = count_leading_slashes(&scratch);
            if lead > 0 {
                leading_slashes.insert(row as u32, lead);
                *absolute_counts.entry(categorize_path(display)).or_default() += 1;
            }
            let (parent, label) = display.rsplit_once('/').unwrap_or(("", display));
            let new_did = dirs.intern_with_ancestors(parent);
            let new_nid = names.intern(label);
            dirs.direct_counts[new_did as usize] += 1;
            row_dir[row] = new_did;
            row_name[row] = new_nid;
        }

        Self::finalize(
            dirs,
            names,
            row_dir,
            row_name,
            leading_slashes,
            absolute_counts,
            total_files,
        )
    }

    fn finalize(
        mut dirs: DirBuilder,
        names: NameBuilder,
        row_dir: Vec<u32>,
        row_name: Vec<u32>,
        leading_slashes: FxHashMap<u32, u32>,
        absolute_counts: FxHashMap<&'static str, usize>,
        total_files: usize,
    ) -> Self {
        let (name_blob, name_offs) = names.finish();
        let first_empty_row = row_dir
            .iter()
            .position(|&d| d == EMPTY_ROW_DIR)
            .map(|r| r as u32);

        if total_files == 0 {
            let mut category_counts = Vec::with_capacity(CATEGORY_RULES.len());
            for &(prefix, note) in CATEGORY_RULES {
                category_counts.push((prefix, note, 0));
            }
            return Self {
                dir_blob: Box::default(),
                dir_offs: Box::default(),
                dir_table: HashTable::new(),
                dir_nodes: Box::default(),
                subdir_ids: Box::default(),
                name_blob,
                name_offs,
                row_dir: row_dir.into_boxed_slice(),
                row_name: row_name.into_boxed_slice(),
                leading_slashes,
                dir_files: Box::default(),
                prefix_cuts: Mutex::new(FxHashMap::default()),
                category_counts,
                total_files: 0,
                first_empty_row,
                has_duplicates: false,
            };
        }

        let num_dirs = dirs.direct_counts.len();

        // 1. Fold recursive file counts bottom-up in O(num_dirs) without hashing.
        let mut recursive_counts = dirs.direct_counts.clone();
        for &child_id in dirs.dir_order.iter().rev() {
            let count = recursive_counts[child_id as usize];
            let parent_id = dirs.parent_ids[child_id as usize];
            recursive_counts[parent_id as usize] += count;
        }

        // 2. Flatten & sort child subdirectory IDs per directory.
        let total_subdirs: usize = dirs.subdirs.iter().map(Vec::len).sum();
        let mut subdir_ids = Vec::with_capacity(total_subdirs);
        let mut dir_nodes = Vec::with_capacity(num_dirs);
        let mut files_cursor = 0u32;
        #[allow(clippy::needless_range_loop)] // `dirs` is also read by id inside
        for dir_id in 0..num_dirs {
            let mut children = std::mem::take(&mut dirs.subdirs[dir_id]);
            let parent_str = dirs.dir_str(dir_id as u32);
            if children.len() > 1 {
                children.sort_unstable_by(|&a, &b| {
                    let la = dir_leaf(parent_str, dirs.dir_str(a));
                    let lb = dir_leaf(parent_str, dirs.dir_str(b));
                    la.cmp(lb)
                });
            }
            let subdirs_start = subdir_ids.len() as u32;
            let subdirs_len = children.len() as u32;
            subdir_ids.extend_from_slice(&children);

            let files_len = dirs.direct_counts[dir_id];
            let files_start = files_cursor;
            files_cursor += files_len;
            dir_nodes.push(CompactDirNode {
                subdirs_start,
                subdirs_len,
                files_start,
                files_len,
                recursive_file_count: recursive_counts[dir_id],
            });
        }
        drop(dirs.subdirs);
        drop(dirs.dir_order);
        drop(dirs.direct_counts);
        drop(dirs.parent_ids);
        drop(recursive_counts);

        dirs.blob.shrink_to_fit();
        dirs.offs.shrink_to_fit();
        let dir_blob = dirs.blob.into_boxed_slice();
        let dir_offs = dirs.offs.into_boxed_slice();
        let mut dir_table = dirs.table;
        dir_table.shrink_to_fit(|&id| {
            let s = dir_offs[id as usize] as usize;
            let e = dir_offs[id as usize + 1] as usize;
            FxBuildHasher.hash_one(&dir_blob[s..e])
        });

        // 3. Bucket-scatter row indices into contiguous `dir_files`.
        let mut dir_files = vec![0u32; total_files];
        let mut write_pos: Vec<u32> = dir_nodes.iter().map(|n| n.files_start).collect();
        for (row, &did) in row_dir.iter().enumerate() {
            if did == EMPTY_ROW_DIR {
                continue;
            }
            let pos = write_pos[did as usize] as usize;
            dir_files[pos] = row as u32;
            write_pos[did as usize] += 1;
        }
        drop(write_pos);

        // 4. Sort each directory's file bucket by `(name_str, full_path_cmp, row_idx)`.
        let has_leading = !leading_slashes.is_empty();
        let name_at = |nid: u32| -> &str {
            let s = name_offs[nid as usize] as usize;
            let e = name_offs[nid as usize + 1] as usize;
            // SAFETY: `name_blob` is valid UTF-8.
            unsafe { std::str::from_utf8_unchecked(&name_blob[s..e]) }
        };
        let dir_at = |did: u32| -> &str {
            let s = dir_offs[did as usize] as usize;
            let e = dir_offs[did as usize + 1] as usize;
            // SAFETY: `dir_blob` is valid UTF-8.
            unsafe { std::str::from_utf8_unchecked(&dir_blob[s..e]) }
        };

        let sort_bucket = |did: usize, bucket: &mut [u32]| -> bool {
            if bucket.len() <= 1 {
                return false;
            }
            let dstr = dir_at(did as u32);
            bucket.sort_unstable_by(|&a, &b| {
                let na = name_at(row_name[a as usize]);
                let nb = name_at(row_name[b as usize]);
                na.cmp(nb)
                    .then_with(|| {
                        if has_leading {
                            let la = leading_slashes.get(&a).copied().unwrap_or(0);
                            let lb = leading_slashes.get(&b).copied().unwrap_or(0);
                            cmp_leading_slashes(dstr, na, la, lb)
                        } else {
                            Ordering::Equal
                        }
                    })
                    .then_with(|| a.cmp(&b))
            });
            bucket.windows(2).any(|w| {
                row_name[w[0] as usize] == row_name[w[1] as usize]
                    && (!has_leading
                        || leading_slashes.get(&w[0]).copied().unwrap_or(0)
                            == leading_slashes.get(&w[1]).copied().unwrap_or(0))
            })
        };

        let has_duplicates = if total_files >= 65_536 {
            let mut slices: Vec<(usize, &mut [u32])> = Vec::with_capacity(num_dirs);
            let mut rem = dir_files.as_mut_slice();
            for (did, node) in dir_nodes.iter().enumerate() {
                let (head, tail) = rem.split_at_mut(node.files_len as usize);
                if head.len() > 1 {
                    slices.push((did, head));
                }
                rem = tail;
            }
            slices
                .into_par_iter()
                .map(|(did, bucket)| sort_bucket(did, bucket))
                .reduce(|| false, |a, b| a | b)
        } else {
            let mut any_dup = false;
            for (did, node) in dir_nodes.iter().enumerate() {
                let range = node.files_range();
                if sort_bucket(did, &mut dir_files[range]) {
                    any_dup = true;
                }
            }
            any_dup
        };

        // 5. Category counts from top-level directory subtrees.
        let mut cat_counts = HashMap::<&'static str, usize>::new();
        let mut other = total_files;
        for &(prefix, note) in CATEGORY_RULES {
            let top = prefix.trim_end_matches('/');
            let hash = FxBuildHasher.hash_one(top.as_bytes());
            if let Some(&did) = dir_table.find(hash, |&id| {
                let s = dir_offs[id as usize] as usize;
                let e = dir_offs[id as usize + 1] as usize;
                &dir_blob[s..e] == top.as_bytes()
            }) {
                let cnt = dir_nodes[did as usize].recursive_file_count as usize;
                *cat_counts.entry(note).or_default() += cnt;
                other -= cnt;
            }
        }
        for (note, count) in absolute_counts {
            if let Some(total) = cat_counts.get_mut(note) {
                *total -= count;
                other += count;
            }
        }
        let mut category_counts = Vec::with_capacity(CATEGORY_RULES.len() + 1);
        for &(prefix, note) in CATEGORY_RULES {
            let count = cat_counts.get(note).copied().unwrap_or(0);
            category_counts.push((prefix, note, count));
        }
        if other > 0 {
            category_counts.push(("", "其他", other));
        }

        Self {
            dir_blob,
            dir_offs,
            dir_table,
            dir_nodes: dir_nodes.into_boxed_slice(),
            subdir_ids: subdir_ids.into_boxed_slice(),
            name_blob,
            name_offs,
            row_dir: row_dir.into_boxed_slice(),
            row_name: row_name.into_boxed_slice(),
            leading_slashes,
            dir_files: dir_files.into_boxed_slice(),
            prefix_cuts: Mutex::new(FxHashMap::default()),
            category_counts,
            total_files,
            first_empty_row,
            has_duplicates,
        }
    }

    // -----------------------------------------------------------------------
    // Low-level arena accessors
    // -----------------------------------------------------------------------

    #[inline]
    pub(crate) fn row_count(&self) -> usize {
        self.row_dir.len()
    }

    #[inline]
    pub(crate) fn dir_count(&self) -> usize {
        self.dir_nodes.len()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.dir_nodes.is_empty()
    }

    #[inline]
    pub(crate) fn has_duplicates(&self) -> bool {
        self.has_duplicates
    }

    #[inline]
    fn dir_str(&self, dir_id: u32) -> &str {
        let s = self.dir_offs[dir_id as usize] as usize;
        let e = self.dir_offs[dir_id as usize + 1] as usize;
        // SAFETY: `dir_blob` contains only valid UTF-8.
        unsafe { std::str::from_utf8_unchecked(&self.dir_blob[s..e]) }
    }

    #[inline]
    fn name_str(&self, name_id: u32) -> &str {
        let s = self.name_offs[name_id as usize] as usize;
        let e = self.name_offs[name_id as usize + 1] as usize;
        // SAFETY: `name_blob` contains only valid UTF-8.
        unsafe { std::str::from_utf8_unchecked(&self.name_blob[s..e]) }
    }

    #[inline]
    fn find_dir_id(&self, dir: &str) -> Option<u32> {
        if self.dir_nodes.is_empty() {
            return None;
        }
        if dir.is_empty() {
            return Some(0);
        }
        let hash = FxBuildHasher.hash_one(dir.as_bytes());
        self.dir_table
            .find(hash, |&id| self.dir_str(id) == dir)
            .copied()
    }

    #[inline]
    pub(crate) fn row_dir_str(&self, row: usize) -> &str {
        let did = self.row_dir[row];
        if did == EMPTY_ROW_DIR {
            ""
        } else {
            self.dir_str(did)
        }
    }

    #[inline]
    pub(crate) fn row_name_str(&self, row: usize) -> &str {
        if self.row_dir[row] == EMPTY_ROW_DIR {
            ""
        } else {
            self.name_str(self.row_name[row])
        }
    }

    /// Visits `(dir, basename, row)` for every non-empty row without formatting full paths.
    #[inline]
    pub(crate) fn for_each_row_parts(&self, mut visit: impl FnMut(&str, &str, usize)) {
        for row in 0..self.row_dir.len() {
            let did = self.row_dir[row];
            if did == EMPTY_ROW_DIR {
                continue;
            }
            visit(self.dir_str(did), self.name_str(self.row_name[row]), row);
        }
    }

    #[inline]
    fn row_leading(&self, row: usize) -> u32 {
        if self.leading_slashes.is_empty() {
            0
        } else {
            self.leading_slashes
                .get(&(row as u32))
                .copied()
                .unwrap_or(0)
        }
    }

    /// Reconstructs the normalized full path for `row` into `out` (zero allocation when reused).
    #[inline]
    pub(crate) fn write_path(&self, row: usize, out: &mut String) {
        out.clear();
        let did = self.row_dir[row];
        if did == EMPTY_ROW_DIR {
            return;
        }
        let lead = self.row_leading(row);
        for _ in 0..lead {
            out.push('/');
        }
        let dir = self.dir_str(did);
        let name = self.name_str(self.row_name[row]);
        if !dir.is_empty() {
            out.push_str(dir);
            out.push('/');
        }
        out.push_str(name);
    }

    /// Returns the reconstructed normalized full path string for `row`.
    pub(crate) fn path_string(&self, row: usize) -> String {
        let did = self.row_dir[row];
        if did == EMPTY_ROW_DIR {
            return String::new();
        }
        let lead = self.row_leading(row) as usize;
        let dir = self.dir_str(did);
        let name = self.name_str(self.row_name[row]);
        let cap = lead + dir.len() + usize::from(!dir.is_empty()) + name.len();
        let mut out = String::with_capacity(cap);
        for _ in 0..lead {
            out.push('/');
        }
        if !dir.is_empty() {
            out.push_str(dir);
            out.push('/');
        }
        out.push_str(name);
        out
    }

    /// O(1) directory hash + O(log bucket) binary search returning the smallest matching row index
    /// (preserving first-row-wins semantics for duplicate paths).
    pub(crate) fn find_row(&self, path_lower: &str) -> Option<usize> {
        let key = normalize_archive_path_cow(path_lower);
        let key_str = key.as_ref();
        if key_str.is_empty() {
            return self.first_empty_row.map(|r| r as usize);
        }
        let (lead, display) = count_leading_slashes(key_str);
        let (dir, label) = display.rsplit_once('/').unwrap_or(("", display));
        let did = self.find_dir_id(dir)?;
        let bucket = &self.dir_files[self.dir_nodes[did as usize].files_range()];
        let start = bucket.partition_point(|&r| {
            let name = self.name_str(self.row_name[r as usize]);
            match name.cmp(label) {
                Ordering::Less => true,
                Ordering::Greater => false,
                Ordering::Equal => {
                    cmp_leading_slashes(dir, name, self.row_leading(r as usize), lead)
                        == Ordering::Less
                }
            }
        });
        let &row = bucket.get(start)?;
        if self.name_str(self.row_name[row as usize]) == label
            && self.row_leading(row as usize) == lead
        {
            Some(row as usize)
        } else {
            None
        }
    }

    /// Visits every row's full path using a single reusable `String` buffer (zero per-row alloc).
    pub(crate) fn for_each_path(&self, mut visit: impl FnMut(usize, &str)) {
        let mut buf = String::with_capacity(128);
        for row in 0..self.row_dir.len() {
            self.write_path(row, &mut buf);
            visit(row, &buf);
        }
    }

    pub(super) fn string_table_paths(
        &self,
        cancel: super::search::SearchCancel<'_>,
    ) -> Result<Vec<String>, ()> {
        let mut paths = Vec::new();
        for row in 0..self.row_count() {
            cancel.check()?;
            if self.row_name_str(row).ends_with(".str") {
                paths.push(self.path_string(row));
            }
        }
        Ok(paths)
    }

    /// Collects all paths matching a fast predicate on `(dir_str, name_str)` without allocating
    /// full paths for non-matching rows (e.g., finding `.str` or `.lst` files in 4.5M rows).
    pub(crate) fn filter_paths_by_parts(&self, pred: impl Fn(&str, &str) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        for row in 0..self.row_dir.len() {
            if self.row_dir[row] == EMPTY_ROW_DIR {
                continue;
            }
            if pred(self.row_dir_str(row), self.row_name_str(row)) {
                out.push(self.path_string(row));
            }
        }
        out
    }

    pub(crate) fn all_paths(&self) -> Vec<String> {
        (0..self.row_dir.len())
            .map(|r| self.path_string(r))
            .collect()
    }

    // -----------------------------------------------------------------------
    // TreeIndex query API
    // -----------------------------------------------------------------------

    pub(crate) fn has_dir(&self, dir: &str) -> bool {
        self.find_dir_id(dir).is_some()
    }

    pub(crate) fn contains_dir(&self, dir: &str) -> bool {
        self.find_dir_id(dir.trim_matches('/')).is_some()
    }

    pub(crate) fn recursive_file_count(&self, dir: &str) -> Option<usize> {
        let did = self.find_dir_id(dir)?;
        Some(self.dir_nodes[did as usize].recursive_file_count as usize)
    }

    pub(crate) fn dir_file_count(&self, dir: &str) -> usize {
        self.find_dir_id(dir)
            .map_or(0, |did| self.dir_nodes[did as usize].files_len as usize)
    }

    pub(crate) fn dir_subdir_names(&self, dir: &str) -> Vec<&str> {
        let Some(did) = self.find_dir_id(dir) else {
            return Vec::new();
        };
        let parent = self.dir_str(did);
        self.subdir_ids[self.dir_nodes[did as usize].subdirs_range()]
            .iter()
            .map(|&cid| dir_leaf(parent, self.dir_str(cid)))
            .collect()
    }

    pub(crate) fn dir_subdir_at(&self, dir: &str, idx: usize) -> Option<&str> {
        let did = self.find_dir_id(dir)?;
        let parent = self.dir_str(did);
        let cid = *self.subdir_ids[self.dir_nodes[did as usize].subdirs_range()].get(idx)?;
        Some(dir_leaf(parent, self.dir_str(cid)))
    }

    pub(crate) fn for_each_dir_file_range(
        &self,
        dir: &str,
        start: usize,
        end: usize,
        mut visit: impl FnMut(&str, &str),
    ) -> usize {
        let Some(did) = self.find_dir_id(dir) else {
            return 0;
        };
        let bucket = &self.dir_files[self.dir_nodes[did as usize].files_range()];
        let clamped_end = end.min(bucket.len());
        let mut buf = String::with_capacity(dir.len() + 48);
        for &row in &bucket[start.min(clamped_end)..clamped_end] {
            let r = row as usize;
            let short = self.name_str(self.row_name[r]);
            self.write_path(r, &mut buf);
            visit(short, &buf);
        }
        bucket.len()
    }

    pub(crate) fn for_each_dir(&self, mut visit: impl FnMut(&str, usize)) {
        for (did, node) in self.dir_nodes.iter().enumerate() {
            visit(self.dir_str(did as u32), node.recursive_file_count as usize);
        }
    }

    pub(crate) fn dir_files_owned(&self, dir: &str) -> Vec<(String, String)> {
        let Some(did) = self.find_dir_id(dir) else {
            return Vec::new();
        };
        let bucket = &self.dir_files[self.dir_nodes[did as usize].files_range()];
        bucket
            .iter()
            .map(|&row| {
                let r = row as usize;
                (
                    self.name_str(self.row_name[r]).to_owned(),
                    self.path_string(r),
                )
            })
            .collect()
    }

    /// Look only at exact-stem direct children in the sorted file bucket. Do not
    /// infer a directory title from an arbitrary descendant or ambiguous scripts.
    pub(crate) fn directory_title_path(&self, dir: &str) -> Option<String> {
        let dir = dir.trim_matches('/');
        let did = self.find_dir_id(dir)?;
        let bucket = &self.dir_files[self.dir_nodes[did as usize].files_range()];
        if bucket.is_empty() || dir.is_empty() {
            return None;
        }
        let prefix = format!("{}.", dir.rsplit('/').next()?);
        let name = |r: u32| self.name_str(self.row_name[r as usize]);
        let start = bucket.partition_point(|&r| name(r) < prefix.as_str());
        let mut result = None;
        for &row in &bucket[start..] {
            let Some(ext) = name(row).strip_prefix(&prefix) else {
                break;
            };
            if ext.contains('.') || !crate::core::catalog::dict::is_named_script_ext(name(row)) {
                continue;
            }
            let path = self.path_string(row as usize);
            if result.as_ref().is_some_and(|old| old != &path) {
                return None;
            }
            result = Some(path);
        }
        result
    }

    fn file_position(&self, path: &str) -> Option<(u32, usize)> {
        let (lead, display) = count_leading_slashes(path);
        let (dir, label) = display.rsplit_once('/').unwrap_or(("", display));
        let did = self.find_dir_id(dir)?;
        let bucket = &self.dir_files[self.dir_nodes[did as usize].files_range()];
        let idx = bucket
            .binary_search_by(|&r| {
                let name = self.name_str(self.row_name[r as usize]);
                name.cmp(label).then_with(|| {
                    cmp_leading_slashes(dir, name, self.row_leading(r as usize), lead)
                })
            })
            .ok()?;
        Some((did, idx))
    }

    #[cfg(feature = "gui")]
    pub(crate) fn contains_file(&self, path: &str) -> bool {
        self.file_position(path).is_some()
    }

    pub(crate) fn contains_file_or_rooted(&self, path: &str) -> bool {
        self.rooted_file_row(path).is_some()
    }

    pub(crate) fn file_path_or_rooted(&self, path: String) -> Option<String> {
        if self.find_row(&path).is_some() {
            return Some(path);
        }
        self.rooted_file_row(&path).map(|row| self.path_string(row))
    }

    fn rooted_file_row(&self, path: &str) -> Option<usize> {
        let (_, display) = count_leading_slashes(path);
        let (dir, label) = display.rsplit_once('/').unwrap_or(("", display));
        let did = self.find_dir_id(dir)?;
        let bucket = &self.dir_files[self.dir_nodes[did as usize].files_range()];
        let start = bucket.partition_point(|&r| self.name_str(self.row_name[r as usize]) < label);
        let row = *bucket.get(start)? as usize;
        (self.name_str(self.row_name[row]) == label).then_some(row)
    }

    pub(crate) fn compact_file_name(&self, path: &str) -> Option<CompactFileName<'_>> {
        let (did, idx) = self.file_position(path)?;
        let node = self.dir_nodes[did as usize];
        if node.files_len < 3 {
            return None;
        }
        let bucket = &self.dir_files[node.files_range()];
        let cut = {
            let mut guard = self.prefix_cuts.lock().unwrap_or_else(|e| e.into_inner());
            let cuts = guard.entry(did).or_insert_with(|| {
                let names = bucket
                    .iter()
                    .map(|&r| self.name_str(self.row_name[r as usize]));
                file_prefix_cuts_from_names(names)
            });
            *cuts.get(idx)? as usize
        };
        if cut == 0 {
            return None;
        }
        let row = bucket[idx] as usize;
        let name = self.name_str(self.row_name[row]);
        Some(CompactFileName {
            suffix: name.get(cut..)?,
            stem: stem(name).get(cut..)?,
        })
    }

    #[cfg(test)]
    pub(crate) fn has_computed_prefix_cuts(&self, dir: Option<&str>) -> bool {
        let guard = self.prefix_cuts.lock().unwrap_or_else(|e| e.into_inner());
        match dir {
            Some(d) => self
                .find_dir_id(d)
                .is_some_and(|did| guard.contains_key(&did)),
            None => !guard.is_empty(),
        }
    }

    pub(crate) fn visible_rows(&self, expanded: &HashSet<String>) -> Vec<TreeRow> {
        let mut out = Vec::new();
        if !self.dir_nodes.is_empty() {
            self.collect_rows_id(0, 0, expanded, &mut out);
        }
        out
    }

    pub(crate) fn collect_rows(
        &self,
        dir_path: &str,
        depth: usize,
        expanded: &HashSet<String>,
        out: &mut Vec<TreeRow>,
    ) {
        if let Some(did) = self.find_dir_id(dir_path) {
            self.collect_rows_id(did, depth, expanded, out);
        }
    }

    fn collect_rows_id(
        &self,
        did: u32,
        depth: usize,
        expanded: &HashSet<String>,
        out: &mut Vec<TreeRow>,
    ) {
        let node = self.dir_nodes[did as usize];
        let parent = self.dir_str(did);
        for &cid in &self.subdir_ids[node.subdirs_range()] {
            let child_full = self.dir_str(cid);
            let sub_label = dir_leaf(parent, child_full);
            let file_count = self.dir_nodes[cid as usize].recursive_file_count as usize;
            let is_open = expanded.contains(child_full);
            out.push(TreeRow {
                depth,
                kind: RowKind::Dir,
                label: sub_label.to_owned(),
                file_count,
                full_path: child_full.to_owned(),
            });
            if is_open {
                self.collect_rows_id(cid, depth + 1, expanded, out);
            }
        }
        for &row in &self.dir_files[node.files_range()] {
            let r = row as usize;
            out.push(TreeRow {
                depth,
                kind: RowKind::File,
                label: self.name_str(self.row_name[r]).to_owned(),
                file_count: 0,
                full_path: self.path_string(r),
            });
        }
    }

    pub(crate) fn visit_paths_under(&self, prefix: &str, f: &mut impl FnMut(&str) -> bool) {
        let norm = prefix
            .trim()
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_ascii_lowercase();
        self.visit_rows_under(&norm, |_, path| f(path));
    }

    /// Visits rows matching an already normalized, literal path prefix.
    pub(super) fn visit_rows_under(
        &self,
        prefix: &str,
        mut visit: impl FnMut(usize, &str) -> bool,
    ) {
        // Directory keys omit leading slashes. Keep them in the full path match.
        let relative = prefix.trim_start_matches('/');
        let start_dir = if relative.is_empty() {
            ""
        } else if let Some(dir_exact) = relative.strip_suffix('/') {
            dir_exact
        } else if let Some((parent, _)) = relative.rsplit_once('/') {
            parent
        } else {
            ""
        };
        if let Some(did) = self.find_dir_id(start_dir) {
            let mut buf = String::with_capacity(128);
            let _ = self.visit_dir_id(did, prefix, relative, &mut buf, &mut visit);
        }
    }

    fn visit_dir_id(
        &self,
        did: u32,
        prefix: &str,
        relative: &str,
        buf: &mut String,
        visit: &mut impl FnMut(usize, &str) -> bool,
    ) -> bool {
        let node = self.dir_nodes[did as usize];
        for &row in &self.dir_files[node.files_range()] {
            self.write_path(row as usize, buf);
            if buf.starts_with(prefix) && !visit(row as usize, buf) {
                return false;
            }
        }
        for &cid in &self.subdir_ids[node.subdirs_range()] {
            let full_sub = self.dir_str(cid);
            if !relative.is_empty() {
                let matches_sub = full_sub.starts_with(relative)
                    || (relative.len() > full_sub.len()
                        && relative.starts_with(full_sub)
                        && relative.as_bytes()[full_sub.len()] == b'/');
                if !matches_sub {
                    continue;
                }
            }
            if !self.visit_dir_id(cid, prefix, relative, buf, visit) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_resolved_pool_pairs_never_creates_phantom_dirs_for_shared_maps_or_empty_names() {
        // Simulate a shared pool map containing both dir strings and file basenames,
        // plus a directory string paired only with an empty filename (NKPI fallback case).
        let mut shared: FxHashMap<i32, Box<str>> = FxHashMap::default();
        shared.insert(0, "root.skel".into());
        shared.insert(1, "equipment/weapon".into());
        shared.insert(2, "sword.equ".into());
        shared.insert(3, "only_empty_parent/leaf.txt".into());
        shared.insert(4, "".into());
        shared.insert(5, "unused_dir".into());

        let rows: &[(i32, i32)] = &[
            (-1, 0), // root.skel
            (1, 2),  // equipment/weapon/sword.equ
            (3, 4),  // only_empty_parent/leaf.txt (empty_name_keeps_slash = false)
        ];
        let idx =
            CompactPathIndex::from_resolved_pool_pairs(rows.len(), &shared, &shared, false, |r| {
                rows[r]
            });

        assert_eq!(idx.total_files, 3);
        assert_eq!(
            idx.dir_subdir_names(""),
            vec!["equipment", "only_empty_parent"]
        );
        assert!(!idx.has_dir("root.skel"));
        assert!(!idx.has_dir("sword.equ"));
        assert!(!idx.has_dir("unused_dir"));
        assert!(!idx.has_dir("only_empty_parent/leaf.txt"));
        assert_eq!(idx.recursive_file_count("equipment"), Some(1));
        assert_eq!(idx.recursive_file_count("only_empty_parent"), Some(1));
        assert_eq!(idx.find_row("root.skel"), Some(0));
        assert_eq!(idx.find_row("equipment/weapon/sword.equ"), Some(1));
        assert_eq!(idx.find_row("only_empty_parent/leaf.txt"), Some(2));
    }

    #[test]
    fn parallel_bucket_sort_sorts_all_buckets_even_with_duplicates() {
        // >= 65_536 files triggers the parallel bucket sort branch.
        let mut paths = Vec::with_capacity(70_004);
        // Add 20 directories with reverse-ordered filenames so any unsorted bucket is caught.
        for d in 0..20usize {
            for f in (0..3500usize).rev() {
                paths.push(format!("dir_{d:02}/file_{f:05}.equ"));
            }
        }
        // Inject same-directory duplicates in multiple directories.
        let dup0_first = paths
            .iter()
            .position(|p| p == "dir_00/file_00010.equ")
            .unwrap();
        let dup1_first = paths
            .iter()
            .position(|p| p == "dir_15/file_01234.equ")
            .unwrap();
        paths.push("dir_00/file_00010.equ".to_owned());
        paths.push("dir_15/file_01234.equ".to_owned());

        let idx = CompactPathIndex::from_normalized_iter(paths.iter().cloned());
        assert!(idx.has_duplicates());
        assert_eq!(idx.find_row("dir_00/file_00010.equ"), Some(dup0_first));
        assert_eq!(idx.find_row("dir_15/file_01234.equ"), Some(dup1_first));

        // Verify every row is findable (returning the first row for duplicates) and every bucket is sorted.
        for (row, p) in paths.iter().enumerate() {
            let expected = if p == "dir_00/file_00010.equ" {
                dup0_first
            } else if p == "dir_15/file_01234.equ" {
                dup1_first
            } else {
                row
            };
            assert_eq!(idx.find_row(p), Some(expected), "failed for {p}");
        }
        for d in 0..20usize {
            let dir = format!("dir_{d:02}");
            let mut prev: Option<String> = None;
            idx.for_each_dir_file_range(&dir, 0, usize::MAX, |name, _| {
                if let Some(p) = &prev {
                    assert!(p.as_str() <= name, "unsorted bucket in {dir}: {p} > {name}");
                }
                prev = Some(name.to_owned());
            });
        }
    }

    #[test]
    fn find_row_empty_returns_first_empty_row() {
        let idx = CompactPathIndex::from_normalized_iter(
            ["a.txt", "", "b/c.txt", ""].into_iter().map(str::to_owned),
        );
        assert_eq!(idx.find_row(""), Some(1));
        let no_empty =
            CompactPathIndex::from_normalized_iter(["a.txt"].into_iter().map(str::to_owned));
        assert_eq!(no_empty.find_row(""), None);
    }

    #[test]
    fn literal_prefix_uses_current_rows_and_preserves_duplicate_paths() {
        let index = CompactPathIndex::from_normalized_iter(
            [
                "map/shop.map",
                "map/church/church.map",
                "map/church/church.map",
                "obsolete/x.map",
                "map/churchyard/gate.map",
                "/map/church/hidden.map",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .with_edited_rows(
            [
                EditedPath::Existing(0),
                EditedPath::Existing(1),
                EditedPath::Existing(2),
                EditedPath::Existing(4),
                EditedPath::Existing(5),
                EditedPath::New("map/church/added.map"),
            ]
            .into_iter(),
        );
        for prefix in [
            "map/church/",
            "map/church",
            "map/church/church",
            "/map/church/",
            "obsolete/",
        ] {
            let mut matches = Vec::new();
            index.visit_rows_under(prefix, |row, _| {
                matches.push(row);
                true
            });
            matches.sort_unstable();
            let mut expected = Vec::new();
            index.for_each_path(|row, path| {
                if path.starts_with(prefix) {
                    expected.push(row);
                }
            });
            assert_eq!(matches, expected, "prefix {prefix}");
        }
    }

    #[test]
    fn edited_rows_preserve_rooted_paths_and_duplicate_order() {
        let original = CompactPathIndex::from_normalized_iter(
            [
                "/equipment/b.txt",
                "",
                "obsolete/x.txt",
                "equipment/a.txt",
                "equipment/a.txt",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        let edited = original.with_edited_rows(
            [
                EditedPath::Existing(0),
                EditedPath::Existing(1),
                EditedPath::Existing(4),
                EditedPath::New("other/가.txt"),
                EditedPath::Existing(3),
            ]
            .into_iter(),
        );
        let rebuilt = CompactPathIndex::from_normalized_iter(
            [
                "/equipment/b.txt",
                "",
                "equipment/a.txt",
                "other/가.txt",
                "equipment/a.txt",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert_eq!(edited.all_paths(), rebuilt.all_paths());
        assert_eq!(edited.category_counts, rebuilt.category_counts);
        assert_eq!(edited.find_row("/equipment/b.txt"), Some(0));
        assert_eq!(edited.find_row(""), Some(1));
        assert_eq!(edited.find_row("equipment/a.txt"), Some(2));
        assert!(edited.has_duplicates());
        assert!(!edited.has_dir("obsolete"));
    }

    #[test]
    fn leading_slashes_over_255_round_trip() {
        let path = format!("{}a/b.txt", "/".repeat(300));
        let idx = CompactPathIndex::from_normalized_iter([path.clone()].into_iter());
        assert_eq!(idx.path_string(0), path);
        assert_eq!(idx.find_row(&path), Some(0));
    }
}
