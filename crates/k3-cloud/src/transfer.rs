use crate::{
    Error, Result, atomic,
    content::{
        BLOCK, FIELDS, Items, METADATA, blocks, chunks, clean, merge, snapshot, text, uuid,
        validate,
    },
    digest, fingerprint, load,
    provider::Store,
    require, restore,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::Path,
    sync::Mutex,
    time::Instant,
};

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct Manifest {
    version: u8,
    pub items: Items,
    removed: Vec<String>,
    pub deleted: bool,
    locations: BTreeMap<String, u64>,
}
fn empty() -> Manifest {
    Manifest {
        version: 1,
        items: Items::new(),
        removed: vec![],
        deleted: false,
        locations: BTreeMap::new(),
    }
}
fn names(items: &Items) -> Result<BTreeSet<String>> {
    let mut all = BTreeSet::new();
    for (key, item) in items {
        if FIELDS.contains(&key.as_str()) {
            continue;
        }
        for hash in blocks(item)? {
            all.insert(format!("{}/{}", text(&item["encoding"])?, text(hash)?));
        }
    }
    Ok(all)
}

pub fn revisions(keys: Vec<String>) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for key in keys {
        if let Some((id, n)) = key
            .strip_prefix("projects/")
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.split_once("/revisions/"))
            && n.len() == 16
            && n.bytes().all(|x| x.is_ascii_digit())
            && uuid(id).is_ok()
            && let Ok(num) = n.parse::<u64>()
            && num > 0
        {
            let rev = out.entry(id.to_owned()).or_insert(0);
            *rev = (*rev).max(num);
        }
    }
    out
}

#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Task {
    pub op: String,
    pub id: String,
    pub take: Option<String>,
    pub selected: Option<Vec<String>>,
    pub open: bool,
    pub revision: Option<u64>,
    pub source: Option<String>,
    pub checkpoint: Option<String>,
    pub choices: Value,
}

pub struct Library<'a> {
    pub store: &'a dyn Store,
    pub state: &'a Path,
    pub check: &'a (dyn Fn() -> Result<()> + Sync),
    pub emit: &'a (dyn Fn(Value) + Sync),
}

fn parallel<T: Sync>(jobs: &[T], run: impl Fn(&T) -> Result<()> + Sync) -> Result<()> {
    std::thread::scope(|scope| {
        let split = jobs.len().div_ceil(2);
        let (left, right) = jobs.split_at(split);
        if right.is_empty() {
            return left.iter().try_for_each(&run);
        }
        let worker = scope.spawn(|| right.iter().try_for_each(&run));
        let result = left.iter().try_for_each(&run);
        worker.join().map_err(|_| Error::Invalid)??;
        result
    })
}

impl Library<'_> {
    fn progress(&self, total: u64) -> impl Fn(u64) + Sync {
        let started = Instant::now();
        let bytes = Mutex::new(0_u64);
        (self.emit)(json!({"event":"progress","done":0,"total":total,"speed":0}));
        move |n| {
            if let Ok(mut done) = bytes.lock() {
                *done += n;
                let speed = u128::from(*done) * 1000 / started.elapsed().as_millis().max(100);
                (self.emit)(json!({"event":"progress","done":*done,"total":total,"speed":speed}));
            }
        }
    }
    pub fn base(&self, id: &str) -> Result<Items> {
        uuid(id)?;
        let mut items = load(&self.state.join(format!("{id}.json")))?;
        clean(&mut items);
        Ok(items)
    }
    pub fn remote(&self, id: &str) -> Result<(u64, Manifest)> {
        uuid(id)?;
        let prefix = format!("projects/{id}/revisions/");
        let Some(&rev) = revisions(self.store.list(&prefix)?).get(id) else {
            return Ok((0, empty()));
        };
        let data = self
            .store
            .read(&format!("{prefix}{rev:016}.json"), METADATA)?;
        let mut doc: Manifest = serde_json::from_slice(&data)?;
        require(doc.version == 1)?;
        if doc.deleted {
            require(doc.items.is_empty())?;
        } else {
            clean(&mut doc.items);
            validate(&doc.items)?;
        }
        require(
            names(&doc.items)?.iter().eq(doc.locations.keys())
                && doc.locations.values().all(|&n| n > 0 && n <= rev),
        )?;
        Ok((rev, doc))
    }

    fn publish(&self, id: &str, old: &(u64, Manifest), mut next: Manifest) -> Result<()> {
        (self.check)()?;
        if &self.remote(id)? != old {
            return Err(Error::Changed);
        }
        let (rev, previous) = old;
        let generation = rev + 1;
        next.locations = names(&next.items)?
            .into_iter()
            .map(|key| {
                let revision = previous.locations.get(&key).copied().unwrap_or(generation);
                (key, revision)
            })
            .collect();
        if previous == &next {
            return Ok(());
        }
        let body = serde_json::to_vec(&next)?;
        require(body.len() as u64 <= METADATA && generation < 10_000_000_000_000_000)?;
        // Conditional creation chooses one winner. Only retire blocks from older generations.
        self.store.create(
            &format!("projects/{id}/revisions/{generation:016}.json"),
            &body,
        )?;
        if *rev > 0 {
            self.store
                .delete(&format!("projects/{id}/revisions/{rev:016}.json"))?;
        }
        for (key, n) in &previous.locations {
            if !next.locations.contains_key(key) {
                self.store
                    .delete(&format!("projects/{id}/data/{n}/{key}"))?;
            }
        }
        Ok(())
    }

    pub fn delete(&self, task: &Task, old: &(u64, Manifest)) -> Result<()> {
        if task.revision != Some(old.0) {
            return Err(Error::Changed);
        }
        if old.0 == 0 || old.1.deleted {
            return Ok(());
        }
        let mut next = empty();
        if let Some(key) = &task.take {
            next = old.1.clone();
            require(key.starts_with("take:") && next.items.remove(key).is_some())?;
            next.removed.push(key.clone());
        } else {
            next.deleted = true;
        }
        self.publish(&task.id, old, next)
    }

    pub fn upload(
        &self,
        task: &Task,
        root: &Path,
        old: &(u64, Manifest),
        checkpoint: impl FnOnce(String) -> Result<()>,
    ) -> Result<()> {
        let id = &task.id;
        let selected = Some(task.selected.as_deref().unwrap_or_default());
        let local = snapshot(root, id, selected, self.check)?;
        let source = fingerprint(&json!(local.items));
        if let Some(expected) = &task.checkpoint {
            if expected != &source {
                return Err(Error::Changed);
            }
        } else {
            checkpoint(source)?;
        }
        let mut incoming = local.items.clone();
        for key in &old.1.removed {
            if key.starts_with("take:") {
                incoming.remove(key);
            }
        }
        let (merged, base) = merge(
            &incoming,
            &old.1.items,
            &self.base(id)?,
            &task.choices,
            "local",
        )?;
        validate(&merged)?;
        let prefix = format!("projects/{id}/data/{}/", old.0 + 1);
        let existing: BTreeSet<_> = self.store.list(&prefix)?.into_iter().collect();
        let jobs: Vec<_> = local
            .paths
            .iter()
            .filter_map(|(k, path)| {
                let item = incoming.get(k)?;
                (merged.get(k) == Some(item) && old.1.items.get(k) != Some(item))
                    .then_some((path, item))
            })
            .collect();
        let progress = self.progress(jobs.iter().filter_map(|(_, v)| v["size"].as_u64()).sum());
        parallel(&jobs, |(path, item)| {
            let encoding = text(&item["encoding"])?;
            let mut hashes = blocks(item)?.iter();
            let sum = chunks(path, |part| {
                (self.check)()?;
                let hash = digest(part);
                require(hashes.next().is_some_and(|expected| *expected == hash))?;
                let name = format!("{encoding}/{hash}");
                if !old.1.locations.contains_key(&name) {
                    let key = format!("{prefix}{name}");
                    let compressed;
                    let data = if encoding == "zstd" {
                        compressed = zstd::bulk::compress(part, 3)?;
                        compressed.as_slice()
                    } else {
                        part
                    };
                    let reused = if existing.contains(&key) {
                        true
                    } else {
                        match self.store.create(&key, data) {
                            Ok(()) => false,
                            Err(Error::Changed) => true,
                            Err(error) => return Err(error),
                        }
                    };
                    if reused {
                        require(self.store.read(&key, (BLOCK * 2) as u64)? == data)?;
                    }
                }
                progress(part.len() as u64);
                Ok(())
            })?;
            require(hashes.next().is_none() && sum == text(&item["sha"])?)
        })?;
        let current = snapshot(root, id, selected, self.check)?;
        if current.doc != local.doc || current.items != local.items {
            return Err(Error::Changed);
        }
        self.publish(
            id,
            old,
            Manifest {
                items: merged,
                ..old.1.clone()
            },
        )?;
        atomic(&self.state.join(format!("{id}.json")), &base)
    }

    pub fn download(&self, task: &Task, root: &Path, old: &(u64, Manifest)) -> Result<()> {
        let id = &task.id;
        if old.0 == 0 || old.1.deleted {
            return Err(Error::Changed);
        }
        let local = if root.try_exists()? {
            snapshot(root, id, None, self.check)?
        } else {
            crate::content::Snapshot::default()
        };
        let mut incoming = old.1.items.clone();
        if let Some(selected) = &task.selected {
            incoming.retain(|k, _| {
                !k.starts_with("take:")
                    || selected
                        .iter()
                        .any(|s| s == k || Some(s.as_str()) == k.split(':').nth(1))
            });
        }
        let (merged, base) = merge(
            &incoming,
            &local.items,
            &self.base(id)?,
            &task.choices,
            "cloud",
        )?;
        validate(&merged)?;
        let cache = self.state.join("parts").join(id);
        fs::create_dir_all(&cache)?;
        restore::restore(
            id,
            root,
            &local,
            &merged,
            |jobs| {
                let progress =
                    self.progress(jobs.iter().filter_map(|j| j.item["size"].as_u64()).sum());
                parallel(jobs, |job| {
                    let item = job.item;
                    let mut file = fs::File::create_new(&job.path)?;
                    let mut sha = Sha256::new();
                    let mut remaining = item["size"].as_u64().ok_or(Error::Invalid)?;
                    for block in blocks(item)? {
                        (self.check)()?;
                        let hash = text(block)?;
                        let part = cache.join(hash);
                        let size = usize::try_from(remaining.min(BLOCK as u64))
                            .map_err(|_| Error::Invalid)?;
                        let mut data = if part.metadata().is_ok_and(|m| m.len() == size as u64) {
                            fs::read(&part)?
                        } else {
                            vec![]
                        };
                        if digest(&data) != hash {
                            let name = format!("{}/{hash}", text(&item["encoding"])?);
                            let n = old.1.locations.get(&name).ok_or(Error::Invalid)?;
                            data = self.store.read(
                                &format!("projects/{id}/data/{n}/{name}"),
                                (BLOCK * 2) as u64,
                            )?;
                            if item["encoding"] == "zstd" {
                                require(
                                    zstd::zstd_safe::find_frame_compressed_size(&data)
                                        == Ok(data.len()),
                                )?;
                                let mut decoder = zstd::bulk::Decompressor::new()?;
                                decoder
                                    .set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(23))?;
                                data = decoder.decompress(&data, size)?;
                            }
                            require(data.len() == size && digest(&data) == hash)?;
                            let mut tmp = tempfile::NamedTempFile::new_in(&cache)?;
                            tmp.write_all(&data)?;
                            tmp.persist(part).map_err(|e| e.error)?;
                        }
                        file.write_all(&data)?;
                        sha.update(&data);
                        remaining -= size as u64;
                        progress(size as u64);
                    }
                    require(
                        remaining == 0 && format!("{:x}", sha.finalize()) == text(&item["sha"])?,
                    )
                })?;
                if &self.remote(id)? != old {
                    return Err(Error::Changed);
                }
                Ok(())
            },
            self.check,
        )?;
        atomic(&self.state.join(format!("{id}.json")), &base)?;
        let _ = fs::remove_dir_all(cache);
        Ok(())
    }
}
