use crate::{Error, Result, digest, require};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const BLOCK: usize = 8 << 20;
pub const METADATA: u64 = 4 << 20;
pub const FIELDS: [&str; 4] = [
    "title",
    "latency_compensation_ms",
    "key_shift_semitones",
    "effects_schema_version",
];
const RENDER: [&str; 4] = [
    "effect_preset",
    "recording_timing",
    "vocal_level_percent",
    "keep_backing_outro",
];
const MODEL: [&str; 4] = [
    "provider",
    "architecture",
    "checkpoint_id",
    "checkpoint_sha256",
];
pub type Items = BTreeMap<String, Value>;
pub type Paths = BTreeMap<String, PathBuf>;
pub fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or(Error::Invalid)
}
pub fn uuid(s: &str) -> Result<()> {
    require(Uuid::parse_str(s).is_ok_and(|u| u.to_string() == s))
}
fn hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn identifier(s: &str) -> bool {
    (1..=160).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c))
}
fn allowed_name(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let first = lower.split('.').next().unwrap_or_default();
    !(s.is_empty()
        || s.len() > 255
        || matches!(s, "." | "..")
        || s.ends_with([' ', '.'])
        || s.chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
        || matches!(first, "con" | "prn" | "aux" | "nul")
        || ((first.starts_with("com") || first.starts_with("lpt"))
            && first.len() == 4
            && first.as_bytes()[3].is_ascii_digit())
        || lower.starts_with("vocals-")
        || lower.starts_with("backing-vocals-"))
}

pub fn safe(root: &Path, name: &str) -> Result<PathBuf> {
    require(!root.is_symlink())?;
    let mut path = root.to_path_buf();
    for part in name.split('/') {
        require(!matches!(part, "" | "." | "..") && !part.contains(['\\', ':']))?;
        path.push(part);
        require(!path.is_symlink())?;
        #[cfg(windows)]
        if let Ok(metadata) = path.symlink_metadata() {
            use std::os::windows::fs::MetadataExt;
            require(metadata.file_attributes() & 0x400 == 0)?;
        }
    }
    Ok(path)
}
pub fn document(root: &Path) -> Result<Value> {
    let path = safe(root, "project.json")?;
    require(path.metadata()?.len() <= METADATA)?;
    let doc: Value = serde_json::from_slice(&fs::read(path)?)?;
    require(doc["schema_version"] == 1 && doc["separation"]["status"] != "running")?;
    Ok(doc)
}
pub fn clean(items: &mut Items) {
    for (key, item) in items {
        if key.starts_with("take:")
            && let Some(render) = item.get_mut("render").and_then(Value::as_object_mut)
        {
            render.remove("rendered_key_semitones");
            render.remove("rendered_latency_ms");
        }
    }
}
pub fn blocks(item: &Value) -> Result<&[Value]> {
    item["blocks"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or(Error::Invalid)
}
pub fn validate(items: &Items) -> Result<()> {
    let field = |name: &str| items.get(name).ok_or(Error::Invalid);
    require((1..=4096).contains(&text(field("title")?)?.trim().chars().count()))?;
    require(
        field("key_shift_semitones")?
            .as_i64()
            .is_some_and(|n| (-12..=6).contains(&n)),
    )?;
    require(
        field("latency_compensation_ms")?
            .as_i64()
            .is_some_and(|n| n.unsigned_abs() < (1 << 31)),
    )?;
    require(field("effects_schema_version")? == 1 && items.contains_key("source"))?;
    let mut total = 0;
    for (key, item) in items {
        if FIELDS.contains(&key.as_str()) {
            continue;
        }
        let ext = text(&item["ext"])?;
        let sha = text(&item["sha"])?;
        let size = item["size"].as_u64().ok_or(Error::Invalid)?;
        require(
            hash(sha)
                && matches!(text(&item["encoding"])?, "raw" | "zstd")
                && (1..=4_u64 << 30).contains(&size),
        )?;
        require(
            blocks(item)?.len() as u64 == size.div_ceil(BLOCK as u64)
                && blocks(item)?.iter().all(|b| b.as_str().is_some_and(hash)),
        )?;
        total += size;
        require(total <= 32_u64 << 30)?;
        match key.as_str() {
            "source" | "lyrics" => {
                let name = text(&item["filename"])?;
                require(
                    allowed_name(name) && name.to_ascii_lowercase().ends_with(&format!(".{ext}")),
                )?;
                require(if key == "source" {
                    matches!(
                        ext,
                        "mp3"
                            | "wav"
                            | "flac"
                            | "ogg"
                            | "opus"
                            | "aac"
                            | "m4a"
                            | "mp4"
                            | "wma"
                            | "aiff"
                    )
                } else {
                    matches!(ext, "lrc" | "txt" | "yrc" | "json")
                })?;
            }
            "background" => require(ext == "jpg")?,
            "accompaniment" => {
                require(ext == "wav" && hash(text(&item["model"]["checkpoint_sha256"])?))?;
            }
            _ => {
                let (name, sum) = key
                    .strip_prefix("take:")
                    .and_then(|s| s.split_once(':'))
                    .ok_or(Error::Invalid)?;
                require(
                    identifier(name)
                        && sum == sha
                        && items.contains_key("accompaniment")
                        && matches!(ext, "wav" | "flac"),
                )?;
                require(
                    item["render"]
                        .as_object()
                        .is_some_and(|m| m.keys().all(|k| RENDER.contains(&k.as_str()))),
                )?;
            }
        }
    }
    Ok(())
}
pub fn chunks(path: &Path, mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut sha = Sha256::new();
    let mut buffer = Vec::with_capacity(BLOCK);
    loop {
        buffer.clear();
        if (&mut file).take(BLOCK as u64).read_to_end(&mut buffer)? == 0 {
            break;
        }
        sha.update(&buffer);
        visit(&buffer)?;
    }
    Ok(format!("{:x}", sha.finalize()))
}

#[derive(Default)]
pub struct Snapshot {
    pub doc: Value,
    pub items: Items,
    pub paths: Paths,
}

fn subset(v: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|&k| v.get(k).map(|x| (k.to_owned(), x.clone())))
            .collect(),
    )
}

fn original(name: &str, sha: &str) -> String {
    if let Some(s) = name.strip_prefix(&format!("k3-{}", &sha[..12])) {
        if let Some(rest) = s.strip_prefix('-') {
            return rest.to_owned();
        }
        if let Some((tag, rest)) = s.strip_prefix('~').and_then(|s| s.split_once('-'))
            && tag.len() == 8
            && tag.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return rest.to_owned();
        }
    }
    name.to_owned()
}

pub fn snapshot(
    root: &Path,
    id: &str,
    selected: Option<&[String]>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Snapshot> {
    let doc = document(root)?;
    require(doc["id"] == id)?;
    let mut items: Items = FIELDS
        .into_iter()
        .map(|key| (key.into(), doc.get(key).cloned().unwrap_or(json!(0))))
        .collect();
    let mut paths = Paths::new();
    let details = &doc["separation"]["details"];
    let takes = doc["takes"].as_array().ok_or(Error::Invalid)?;
    let mut add = |kind: &str, relative: &str, take: Option<&Value>| -> Result<()> {
        let folder = match kind {
            "take" => "takes",
            "accompaniment" => "stems",
            _ => kind,
        };
        if kind != "background" {
            require(
                relative
                    .split_once('/')
                    .is_some_and(|(dir, name)| dir == folder && allowed_name(name)),
            )?;
        }
        require(
            details["vocals"] != relative
                && details["backing_vocals"] != relative
                && !takes.iter().any(|t| t["mix_audio"] == relative),
        )?;
        let path = safe(root, relative)?;
        if !path.is_file() && kind != "source" {
            return Ok(());
        }
        let filename = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(Error::Invalid)?;
        let ext = path
            .extension()
            .and_then(|v| v.to_str())
            .ok_or(Error::Invalid)?
            .to_ascii_lowercase();
        let size = path.metadata()?.len();
        require((1..=4_u64 << 30).contains(&size))?;
        let mut sums = Vec::new();
        let sha = chunks(&path, |part| {
            check()?;
            sums.push(digest(part));
            Ok(())
        })?;
        let encoding = if matches!(ext.as_str(), "wav" | "lrc" | "txt" | "json" | "yrc") {
            "zstd"
        } else {
            "raw"
        };
        let mut item = json!({"ext":ext,"size":size,"sha":sha,"blocks":sums,"encoding":encoding});
        let mut key = kind.to_owned();
        match kind {
            "source" | "lyrics" => item["filename"] = json!(original(filename, &sha)),
            "accompaniment" => {
                require(filename == "accompaniment.wav" || filename.starts_with("accompaniment-"))?;
                let provenance = &details["provenance"];
                let mut model = subset(provenance, &MODEL);
                model["profile"] = provenance["profile"].clone();
                if provenance["backing_vocals_model"].is_object() {
                    model["backing_vocals_model"] =
                        subset(&provenance["backing_vocals_model"], &MODEL);
                }
                item["model"] = model;
            }
            "take" => {
                let t = take.ok_or(Error::Invalid)?;
                let tid = text(&t["id"])?;
                require(identifier(tid) && filename == format!("{tid}-dry.{ext}"))?;
                let name = tid.strip_suffix(&format!("-{}", &sha[..12])).unwrap_or(tid);
                key = format!("take:{name}:{sha}");
                item["render"] = subset(t, &RENDER);
            }
            _ => {}
        }
        paths.insert(key.clone(), path);
        items.insert(key, item);
        Ok(())
    };
    add("source", text(&doc["source"])?, None)?;
    if let Some(lyrics) = doc["lyrics"].as_str() {
        add("lyrics", lyrics, None)?;
    }
    add("background", "lyrics-background.jpg", None)?;
    if doc["separation"]["status"] == "ready" {
        add("accompaniment", text(&details["accompaniment"])?, None)?;
    }
    for t in takes {
        if selected.is_none_or(|list| list.iter().any(|k| t["id"] == *k)) {
            add("take", text(&t["dry_audio"])?, Some(t))?;
        }
    }
    validate(&items)?;
    Ok(Snapshot { doc, items, paths })
}

pub fn merge(
    source: &Items,
    dest: &Items,
    base: &Items,
    choices: &Value,
    side: &str,
) -> Result<(Items, Items)> {
    let mut result = dest.clone();
    let mut common = base.clone();
    let mut conflicts = Vec::new();
    let mut accept =
        |key: &str, incoming: Option<&Value>, current: Option<&Value>, prior: Option<&Value>| {
            if incoming == current {
                return true;
            }
            if incoming == prior {
                return false;
            }
            if current == prior {
                return true;
            }
            if let Some(choice @ ("local" | "cloud")) = choices
                .get(key)
                .or_else(|| choices.get("*"))
                .and_then(Value::as_str)
            {
                choice == side
            } else {
                conflicts.push(key.to_owned());
                false
            }
        };
    for (key, value) in source {
        let old = dest.get(key);
        if key.starts_with("take:")
            && let Some(existing) = old
            && value != existing
        {
            let mut shared = base.get(key).cloned().unwrap_or_else(|| existing.clone());
            let mut updated = existing.clone();
            if !base.contains_key(key) {
                shared["render"] = json!({});
            }
            for field in RENDER {
                let incoming = value["render"].get(field);
                if accept(
                    &format!("{key}/{field}"),
                    incoming,
                    existing["render"].get(field),
                    base.get(key).and_then(|v| v["render"].get(field)),
                ) {
                    for target in [&mut shared, &mut updated] {
                        let m = target["render"].as_object_mut().ok_or(Error::Invalid)?;
                        if let Some(v) = incoming {
                            m.insert(field.into(), v.clone());
                        } else {
                            m.remove(field);
                        }
                    }
                }
            }
            result.insert(key.clone(), updated);
            common.insert(key.clone(), shared);
        } else if old.is_none() || accept(key, Some(value), old, base.get(key)) {
            result.insert(key.clone(), value.clone());
            common.insert(key.clone(), value.clone());
        }
    }
    if !conflicts.is_empty() {
        return Err(Error::Conflict(conflicts));
    }
    Ok((result, common))
}
