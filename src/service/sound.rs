// SPDX-License-Identifier: GPL-3.0-only
//! Client-local audio.xml graph and SoundPacks lookup. No process-wide client fallback.
use crate::core::archive::npk::NpkArchive;
use crate::core::media::audio::{DecodedAudio, decode_audio_while};
use crate::core::script::sound::is_audio_path;
use quick_xml::{Reader, events::Event};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug)]
enum Node {
    File(String),
    Random(Vec<(String, u32)>),
    Group(Vec<String>),
    Composition(Vec<String>),
}

#[derive(Default)]
struct RandomGroupState {
    group_probs: HashMap<String, u32>,
    playtags: Vec<(String, Vec<(String, String)>)>,
    in_group: bool,
    active_playtag: Option<(String, Vec<(String, String)>)>,
}

#[derive(Default, Debug)]
pub struct SoundDatabase {
    nodes: HashMap<String, Node>,
    upper_ids: HashMap<String, String>,
}

impl SoundDatabase {
    pub fn parse(xml: &str) -> Result<Self, String> {
        Self::parse_while(xml, || true)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn insert_node(&mut self, id: String, node: Node) {
        let upper = id.to_ascii_uppercase();
        self.nodes.entry(id.clone()).or_insert(node);
        self.upper_ids.entry(upper).or_insert(id);
    }

    fn get_node(&self, id: &str) -> Option<&Node> {
        self.nodes.get(id).or_else(|| {
            self.upper_ids
                .get(&id.to_ascii_uppercase())
                .and_then(|k| self.nodes.get(k))
        })
    }

    fn parse_while(xml: &str, active: impl Fn() -> bool) -> Result<Self, String> {
        let mut reader = Reader::from_str(xml);
        reader.config_mut().expand_empty_elements = true;
        let mut db = Self::default();
        let mut depth = 0usize;
        let mut current: Option<(String, Node)> = None;
        let mut random_group: Option<RandomGroupState> = None;
        let mut root = false;
        loop {
            match reader.read_event().map_err(|e| format!("audio.xml: {e}"))? {
                Event::Start(e) => {
                    if !active() {
                        return Err("声音索引已取消".into());
                    }
                    let name = e.name().as_ref().to_ascii_uppercase();
                    let mut attrs = HashMap::new();
                    for a in e.attributes() {
                        let a = a.map_err(|e| e.to_string())?;
                        attrs.insert(
                            a.key.as_ref().to_ascii_uppercase(),
                            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .map_err(|e| e.to_string())?
                                .into_owned(),
                        );
                    }
                    if depth == 0 {
                        root = name == "AUDIOTAGDATABASE";
                    }
                    if !root {
                        return Err("缺少 AudioTagDatabase 根节点".into());
                    }
                    if depth == 1 && name == "RANDOMGROUP" {
                        random_group = Some(RandomGroupState::default());
                    } else if depth == 1
                        && let Some(id) = attrs.get("ID")
                    {
                        let node = match name.as_str() {
                            "EFFECT" | "MUSIC" | "AMBIENT" | "VOICE" | "UNINTERRUPTED_EFFECT" => {
                                attrs.get("FILE").cloned().map(Node::File)
                            }
                            "RANDOM" => Some(Node::Random(Vec::new())),
                            "GROUP" => Some(Node::Group(Vec::new())),
                            "COMPOSITION" => Some(Node::Composition(
                                ["IN", "LOOP", "OUT"]
                                    .iter()
                                    .filter_map(|k| {
                                        attrs.get(*k).filter(|v| !v.is_empty()).cloned()
                                    })
                                    .collect(),
                            )),
                            _ => None,
                        };
                        current = node.map(|n| (id.clone(), n));
                    } else if depth == 2
                        && let Some(rg) = &mut random_group
                    {
                        match name.as_str() {
                            "GROUP" => rg.in_group = true,
                            "PLAYTAG" => {
                                if let Some(id) = attrs.get("ID") {
                                    rg.active_playtag = Some((id.clone(), Vec::new()));
                                }
                            }
                            _ => {}
                        }
                    } else if depth == 2
                        && name == "ITEM"
                        && let Some((_, node)) = &mut current
                        && let Some(tag) = attrs.get("TAG")
                    {
                        match node {
                            Node::Random(items) => items.push((
                                tag.clone(),
                                attrs.get("PROB").and_then(|p| p.parse().ok()).unwrap_or(0),
                            )),
                            Node::Group(items) => items.push(tag.clone()),
                            _ => {}
                        }
                    } else if depth == 3
                        && name == "ITEM"
                        && let Some(rg) = &mut random_group
                    {
                        if rg.in_group {
                            if let Some(grp_id) = attrs.get("ID") {
                                let prob = attrs
                                    .get("PROB")
                                    .and_then(|p| p.parse::<u32>().ok())
                                    .unwrap_or(0);
                                rg.group_probs.insert(grp_id.to_ascii_uppercase(), prob);
                            }
                        } else if let Some((_, items)) = &mut rg.active_playtag
                            && let Some(tag) = attrs.get("TAG")
                        {
                            let grp = attrs
                                .get("GROUP")
                                .map(|g| g.to_ascii_uppercase())
                                .unwrap_or_default();
                            items.push((tag.clone(), grp));
                        }
                    }
                    depth += 1;
                    if depth > 32 || db.nodes.len() > 500_000 {
                        return Err("audio.xml 超出解析上限".into());
                    }
                }
                Event::End(_) => {
                    depth = depth.checked_sub(1).ok_or("audio.xml 标签不匹配")?;
                    if depth == 2
                        && let Some(rg) = &mut random_group
                    {
                        rg.in_group = false;
                        if let Some(playtag) = rg.active_playtag.take() {
                            rg.playtags.push(playtag);
                        }
                    } else if depth == 1 {
                        if let Some((id, mut node)) = current.take() {
                            if let Node::Random(ref mut weighted) = node
                                && !weighted.is_empty()
                                && weighted.iter().all(|(_, w)| *w == 0)
                            {
                                for (_, w) in weighted {
                                    *w = 1;
                                }
                            }
                            db.insert_node(id, node);
                        }
                        if let Some(rg) = random_group.take() {
                            for (play_id, entries) in rg.playtags {
                                if entries.is_empty() {
                                    continue;
                                }
                                let mut weighted: Vec<(String, u32)> = entries
                                    .into_iter()
                                    .map(|(tag, grp)| {
                                        let weight = rg.group_probs.get(&grp).copied().unwrap_or(1);
                                        (tag, weight)
                                    })
                                    .collect();
                                if weighted.iter().all(|(_, w)| *w == 0) {
                                    for (_, w) in &mut weighted {
                                        *w = 1;
                                    }
                                }
                                db.insert_node(play_id, Node::Random(weighted));
                            }
                        }
                    }
                }
                Event::DocType(_) => return Err("audio.xml 不支持 DTD".into()),
                Event::Eof => break,
                _ => {}
            }
        }
        if !root || depth != 0 {
            return Err("audio.xml 不完整".into());
        }
        Ok(db)
    }

    /// Random selects one positive-weight leaf; groups preview all children together;
    /// composition previews IN/LOOP/OUT once in order, without game loops or delays.
    pub fn resolve(&self, id: &str, seed: u64) -> Result<Vec<Vec<String>>, String> {
        let mut stages = self.resolve_paths(id, seed)?;
        // Keep the public, normalized NPK keys, but do not lose the original
        // spelling before looking up a loose file on a case-sensitive volume.
        for path in stages.iter_mut().flatten() {
            path.make_ascii_lowercase();
        }
        Ok(stages)
    }

    fn resolve_paths(&self, id: &str, mut seed: u64) -> Result<Vec<Vec<String>>, String> {
        self.walk(id, &mut seed, &mut Vec::new())
    }
    fn walk(
        &self,
        id: &str,
        seed: &mut u64,
        stack: &mut Vec<String>,
    ) -> Result<Vec<Vec<String>>, String> {
        if stack.len() >= 24 || stack.iter().any(|v| v.eq_ignore_ascii_case(id)) {
            return Err(format!("声音引用循环或过深: {id}"));
        }
        if is_audio_path(id) {
            return Ok(vec![vec![safe_path(id)?]]);
        }
        let node = self
            .get_node(id)
            .ok_or_else(|| format!("audio.xml 未找到声音 ID: {id}"))?;
        stack.push(id.into());
        let result = match node {
            Node::File(p) => Ok(vec![vec![safe_path(p)?]]),
            Node::Random(items) => {
                let sum: u64 = items.iter().map(|(_, w)| u64::from(*w)).sum();
                if sum == 0 {
                    return Err(format!("随机声音没有正权重: {id}"));
                }
                *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let mut pick = (*seed >> 16) % sum;
                let selected = items
                    .iter()
                    .find(|(_, w)| {
                        if pick < u64::from(*w) {
                            true
                        } else {
                            pick -= u64::from(*w);
                            false
                        }
                    })
                    .unwrap();
                self.walk(&selected.0, seed, stack)
            }
            Node::Group(items) => {
                let mut stages: Vec<Vec<String>> = Vec::new();
                for child in items {
                    for (i, layer) in self.walk(child, seed, stack)?.into_iter().enumerate() {
                        if stages.len() <= i {
                            stages.push(Vec::new());
                        }
                        stages[i].extend(layer);
                        if stages.iter().map(Vec::len).sum::<usize>() > 64 {
                            return Err("组合声音超过 64 段".into());
                        }
                    }
                }
                Ok(stages)
            }
            Node::Composition(items) => {
                let mut stages = Vec::new();
                for child in items {
                    stages.extend(self.walk(child, seed, stack)?);
                    if stages.iter().map(Vec::len).sum::<usize>() > 64 {
                        return Err("组合声音超过 64 段".into());
                    }
                }
                Ok(stages)
            }
        };
        stack.pop();
        let stages = result?;
        if stages.iter().map(Vec::len).sum::<usize>() > 64 {
            return Err("组合声音超过 64 段".into());
        }
        if stages.is_empty() {
            return Err(format!("声音组为空: {id}"));
        }
        Ok(stages)
    }
}

fn safe_path(raw: &str) -> Result<String, String> {
    let path = raw.replace('\\', "/");
    if path.starts_with('/') || path.contains(':') || path.split('/').any(|c| c == "..") {
        return Err(format!("无效的客户端声音路径: {raw}"));
    }
    Ok(path)
}

/// Resolve one client-local name. Prefer the requested spelling, including on
/// case-sensitive volumes. Never let read_dir order decide between aliases.
fn client_child(
    dir: &Path,
    name: &str,
    matches_type: fn(&Path) -> bool,
    active: &impl Fn() -> bool,
) -> Result<Option<PathBuf>, String> {
    // A bare relative source (e.g. Script.pvf) has an empty parent. Unlike
    // join(), read_dir() needs an explicit current directory in that case.
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let exact = dir.join(name);
    if matches_type(&exact) {
        return Ok(Some(exact));
    }
    let mut found = None;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(None);
    };
    for entry in entries.flatten() {
        if !active() {
            return Err("声音查找已取消".into());
        }
        if entry.file_name().eq_ignore_ascii_case(name) {
            let path = entry.path();
            if !matches_type(&path) {
                continue;
            }
            if found.is_some() {
                return Err(format!("声音资源名称大小写冲突: {name}"));
            }
            found = Some(path);
        }
    }
    Ok(found)
}

fn loose_file(root: &Path, path: &str, active: &impl Fn() -> bool) -> Result<PathBuf, String> {
    // safe_path has already rejected absolute paths, drives and parent segments.
    let exact = root.join(path);
    if exact.is_file() {
        return Ok(exact);
    }
    let mut file = root.to_path_buf();
    let mut parts = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .peekable();
    while let Some(part) = parts.next() {
        let matches_type = if parts.peek().is_some() {
            Path::is_dir
        } else {
            Path::is_file
        };
        file = client_child(&file, part, matches_type, active)?
            .ok_or_else(|| format!("声音文件不存在: {path}"))?;
    }
    Ok(file)
}

pub struct SoundLibrary {
    root: PathBuf,
    pub database: SoundDatabase,
    packs: HashMap<String, PathBuf>,
}

impl SoundLibrary {
    pub fn open(source: &Path) -> Result<Self, String> {
        Self::open_while(source, || true)
    }

    pub(crate) fn open_while(source: &Path, active: impl Fn() -> bool) -> Result<Self, String> {
        let start = if source.is_dir() {
            source
        } else {
            source.parent().ok_or("没有客户端目录")?
        };
        let mut config = None;
        for dir in start.ancestors().take(3) {
            if let Some(xml) = client_child(dir, "audio.xml", Path::is_file, &active)? {
                config = Some((dir.to_path_buf(), xml));
                break;
            }
        }
        let (root, xml_path) =
            config.ok_or("当前资源附近未找到 audio.xml；请从对应客户端目录打开 Script.pvf")?;
        if std::fs::metadata(&xml_path)
            .map_err(|e| e.to_string())?
            .len()
            > 32 * 1024 * 1024
        {
            return Err("audio.xml 超过 32 MiB".into());
        }
        if !active() {
            return Err("声音索引已取消".into());
        }
        let raw = std::fs::read(&xml_path).map_err(|e| e.to_string())?;
        let database = SoundDatabase::parse_while(&String::from_utf8_lossy(&raw), &active)?;
        let mut paths = Vec::new();
        if let Some(dir) = client_child(&root, "SoundPacks", Path::is_dir, &active)?
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                if !active() {
                    return Err("声音索引已取消".into());
                }
                let path = entry.path();
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("npk"))
                {
                    paths.push(path);
                }
            }
        }
        paths.sort_unstable();
        let mut packs = HashMap::new();
        for path in paths {
            if !active() {
                return Err("声音索引已取消".into());
            }
            for e in NpkArchive::read_index_only(&path)? {
                if e.size != 0 && is_audio_path(&e.path_lower) {
                    packs.entry(e.path_lower).or_insert_with(|| path.clone());
                }
            }
        }
        Ok(Self {
            root,
            database,
            packs,
        })
    }

    pub fn decode(&self, id: &str, seed: u64) -> Result<Vec<Vec<Arc<DecodedAudio>>>, String> {
        self.decode_while(id, seed, || true)
    }

    pub(crate) fn decode_while(
        &self,
        id: &str,
        seed: u64,
        active: impl Fn() -> bool,
    ) -> Result<Vec<Vec<Arc<DecodedAudio>>>, String> {
        let stages = self.database.resolve_paths(id, seed)?;
        let mut bytes = 0usize;
        let mut decoded = Vec::new();
        let mut open_packs: HashMap<&Path, NpkArchive> = HashMap::new();
        for stage in stages {
            let mut layer = Vec::new();
            for path in stage {
                if !active() {
                    return Err("声音解码已取消".into());
                }
                let key = path.to_ascii_lowercase();
                let audio = if let Some(pack) = self.packs.get(&key) {
                    let npk = match open_packs.entry(pack.as_path()) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(NpkArchive::open(pack)?)
                        }
                    };
                    let raw = npk
                        .read_slice(&key)
                        .ok_or_else(|| format!("NPK 条目已失效: {path}"))?;
                    decode_audio_while(raw, &active)?
                } else {
                    let file = loose_file(&self.root, &path, &active)?;
                    if std::fs::metadata(&file)
                        .map_err(|_| format!("声音文件不存在: {path}"))?
                        .len()
                        > 64 * 1024 * 1024
                    {
                        return Err("声音文件超过 64 MiB".into());
                    }
                    let raw = std::fs::read(file).map_err(|e| e.to_string())?;
                    decode_audio_while(&raw, &active)?
                };
                bytes += std::mem::size_of_val(audio.samples.as_slice());
                if bytes > 128 * 1024 * 1024 {
                    return Err("组合声音解码超过 128 MiB".into());
                }
                layer.push(Arc::new(audio));
            }
            decoded.push(layer);
        }
        Ok(decoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn cancelled_preview_stops_indexing_and_decoding_before_returning_partial_results() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("audio.xml"),
            "<AudioTagDatabase><MUSIC ID='song' FILE='song.wav'/></AudioTagDatabase>",
        )
        .unwrap();
        let active = Cell::new(true);
        let result = SoundLibrary::open_while(root, || active.replace(false));
        assert!(matches!(result, Err(e) if e.contains("取消")));

        let library = SoundLibrary::open(root).unwrap();
        // Missing files and invalid data would both report different errors
        // if cancellation did not reach the file and codec checkpoints.
        let result = library.decode_while("song", 0, || false);
        assert!(result.unwrap_err().contains("取消"));
        std::fs::write(root.join("song.wav"), b"invalid").unwrap();
        active.set(true);
        let result = library.decode_while("song", 0, || active.replace(false));
        assert!(result.unwrap_err().contains("取消"));
        assert!(library.decode("song", 0).unwrap_err().contains("文件头"));
    }

    #[test]
    fn parses_110_voice_uninterrupted_effect_randomgroup_and_case_insensitive_ids() {
        let xml = r#"
<AudioTagDatabase>
  <VOICE ID="SM_ATK_01" FILE="sounds/char/sm_atk_01.ogg"/>
  <UNINTERRUPTED_EFFECT ID="AMB_MIST" FILE="sounds/amb/mist.ogg"/>
  <RANDOM ID="R_SM_ATK">
    <ITEM TAG="SM_ATK_01" PROB="100"/>
  </RANDOM>
  <RANDOMGROUP>
    <GROUP>
      <ITEM ID="grp_a" PROB="0"/>
      <ITEM ID="grp_b" PROB="100"/>
    </GROUP>
    <PLAYTAG ID="PT_BOSS_LINE">
      <ITEM TAG="SM_ATK_01" GROUP="grp_a"/>
      <ITEM TAG="AMB_MIST" GROUP="grp_b"/>
    </PLAYTAG>
  </RANDOMGROUP>
</AudioTagDatabase>
"#;
        let db = SoundDatabase::parse(xml).unwrap();
        assert_eq!(db.len(), 4);
        assert_eq!(
            db.resolve("r_sm_atk", 7).unwrap(),
            vec![vec!["sounds/char/sm_atk_01.ogg".to_owned()]]
        );
        assert_eq!(
            db.resolve("amb_mist", 1).unwrap(),
            vec![vec!["sounds/amb/mist.ogg".to_owned()]]
        );
        assert_eq!(
            db.resolve("pt_boss_line", 42).unwrap(),
            vec![vec!["sounds/amb/mist.ogg".to_owned()]]
        );
    }
}
