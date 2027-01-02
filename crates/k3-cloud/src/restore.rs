//! Materialize cloud content under a temporary sibling, then commit project.json last.
use crate::{
    Error, Result, atomic,
    content::{FIELDS, Items, Snapshot, chunks, document, safe, text},
    require,
};
use k3_core::{FileProjectRepository, ProjectRepository};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub struct FileJob<'a> {
    pub key: &'a str,
    pub item: &'a Value,
    pub path: PathBuf,
    relative: String,
}

fn filename(root: &Path, kind: &str, item: &Value) -> Result<String> {
    let name = text(&item["filename"])?;
    let prefix = &text(&item["sha"])?[..12];
    for candidate in [
        format!("{kind}/{name}"),
        format!("{kind}/k3-{prefix}-{name}"),
        format!(
            "{kind}/k3-{prefix}~{}-{name}",
            &Uuid::new_v4().simple().to_string()[..8]
        ),
    ] {
        if !safe(root, &candidate)?.try_exists()? {
            return Ok(candidate);
        }
    }
    Err(Error::Changed)
}

fn take_path(key: &str, item: &Value, local: &Snapshot, takes: &mut Vec<Value>) -> Result<String> {
    let mut id = if let Some(path) = local.paths.get(key) {
        path.file_stem()
            .and_then(|v| v.to_str())
            .and_then(|v| v.strip_suffix("-dry"))
            .ok_or(Error::Invalid)?
            .to_owned()
    } else {
        key.split(':').nth(1).ok_or(Error::Invalid)?.to_owned()
    };
    if !local.paths.contains_key(key) && takes.iter().any(|t| t["id"] == id) {
        id.push('-');
        id.push_str(&text(&item["sha"])?[..12]);
        require(!takes.iter().any(|t| t["id"] == id))?;
    }
    let name = format!("takes/{id}-dry.{}", text(&item["ext"])?);
    let mut take = item["render"].clone();
    take["id"] = json!(id);
    take["dry_audio"] = json!(name);
    if let Some(old) = takes.iter_mut().find(|t| t["id"] == id) {
        *old = take;
    } else {
        takes.push(take);
    }
    Ok(name)
}

pub fn restore(
    id: &str,
    root: &Path,
    local: &Snapshot,
    items: &Items,
    fetch: impl FnOnce(&[FileJob<'_>]) -> Result<()>,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let parent = root.parent().ok_or(Error::Invalid)?;
    require(!root.is_symlink() && parent.is_dir())?;
    let temp = tempfile::Builder::new()
        .prefix(".k3-transfer-")
        .tempdir_in(parent)?;
    let stage = temp.path().join("ready");
    for folder in ["source", "lyrics", "stems", "takes", "exports"] {
        fs::create_dir_all(stage.join(folder))?;
    }
    let new = local.doc.is_null();
    let mut doc = if new {
        json!({"schema_version":1,"id":id,"lyrics":null,"takes":[],
        "separation":{"status":"not_requested"}})
    } else {
        local.doc.clone()
    };
    for field in FIELDS {
        doc[field] = items[field].clone();
    }
    let mut jobs = Vec::new();
    for (key, item) in items {
        if FIELDS.contains(&key.as_str()) || local.items.get(key) == Some(item) {
            continue;
        }
        let relative = match key.as_str() {
            "background" => "lyrics-background.jpg".to_owned(),
            "accompaniment" => {
                let path = format!("stems/accompaniment-{}.wav", text(&item["sha"])?);
                doc["separation"] = json!({"status":"ready","details":{"accompaniment":path,"provenance":item["model"]}});
                for take in doc["takes"].as_array_mut().ok_or(Error::Invalid)? {
                    take.as_object_mut()
                        .ok_or(Error::Invalid)?
                        .remove("mix_audio");
                }
                path
            }
            "source" | "lyrics" => {
                let name = filename(root, key, item)?;
                doc[key] = json!(name);
                name
            }
            _ => take_path(
                key,
                item,
                local,
                doc["takes"].as_array_mut().ok_or(Error::Invalid)?,
            )?,
        };
        if local.paths.get(key) != Some(&root.join(&relative))
            || local.items[key]["sha"] != item["sha"]
        {
            jobs.push(FileJob {
                key,
                item,
                path: safe(&stage, &relative)?,
                relative,
            });
        }
    }
    fetch(&jobs)?;
    atomic(&stage.join("project.json"), &doc)?;
    FileProjectRepository
        .open(&stage)
        .map_err(|_| Error::Invalid)?;
    check()?;
    if new {
        if root.try_exists()? {
            return Err(Error::Changed);
        }
        return Ok(fs::rename(stage, root)?);
    }
    commit(root, &stage, temp.path(), local, jobs, check)
}

fn commit(
    root: &Path,
    stage: &Path,
    temp: &Path,
    local: &Snapshot,
    jobs: Vec<FileJob<'_>>,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(safe(root, ".project.lock")?)?;
    lock.try_lock().map_err(|_| Error::Changed)?;
    if document(root)? != local.doc {
        return Err(Error::Changed);
    }
    let bg = safe(root, "lyrics-background.jpg")?;
    let backup = temp.join("original.jpg");
    let mut added = Vec::new();
    let result = (|| {
        for job in jobs {
            check()?;
            if let Some(old) = local.paths.get(job.key)
                && chunks(old, |_| check())? != text(&local.items[job.key]["sha"])?
            {
                return Err(Error::Changed);
            }
            let dest = safe(root, &job.relative)?;
            fs::create_dir_all(dest.parent().ok_or(Error::Invalid)?)?;
            if dest == bg {
                if dest.try_exists()? {
                    fs::copy(&dest, &backup)?;
                }
                fs::rename(job.path, &dest)?;
            } else if dest.try_exists()? {
                require(chunks(&dest, |_| check())? == text(&job.item["sha"])?)?;
                continue;
            } else {
                fs::hard_link(job.path, &dest)?;
            }
            added.push(dest);
        }
        fs::rename(stage.join("project.json"), root.join("project.json"))?;
        Ok(())
    })();
    if result.is_err() {
        for dest in added {
            if dest == bg && backup.exists() {
                let _ = fs::rename(&backup, dest);
            } else {
                let _ = fs::remove_file(dest);
            }
        }
    }
    result
}
