use crate::{
    Error, Result, atomic,
    content::{Items, Paths, clean, document, snapshot, text, uuid},
    digest, fingerprint, load,
    profile::{self, Config, Keys, MISSING, Profile},
    provider::{Bucket, Store},
    require,
    transfer::{Library, Task, revisions},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Emit = dyn Fn(Value) + Send + Sync;
#[derive(Default)]
struct Control {
    generation: AtomicU64,
    recording: AtomicBool,
}
/// A single background thread owns the active connection and its durable queue.
pub struct Worker {
    tx: mpsc::Sender<(Value, u64)>,
    control: Arc<Control>,
}
impl Worker {
    /// Submit an action from the desktop. Interrupt transfers at the next block boundary.
    pub fn send(&self, command: Value) {
        match command["op"].as_str() {
            Some("recording") => self
                .control
                .recording
                .store(command["busy"] == true, Relaxed),
            Some("pause" | "cancel" | "activate" | "disconnect" | "scan") => {
                self.control.generation.fetch_add(1, Relaxed);
            }
            _ => {}
        }
        let _ = self
            .tx
            .send((command, self.control.generation.load(Relaxed)));
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.control.generation.fetch_add(1, Relaxed);
    }
}
/// Start a lazy cloud session. The callback receives public status and project metadata only.
pub fn start(folder: PathBuf, emit: impl Fn(Value) + Send + Sync + 'static) -> Worker {
    let (tx, rx) = mpsc::channel();
    let control = Arc::new(Control::default());
    let worker = Worker {
        tx,
        control: Arc::clone(&control),
    };
    thread::spawn(move || {
        let mut session = Session {
            folder,
            control,
            emit: Box::new(emit),
            ..Session::default()
        };
        let Ok(config) = load(&session.folder.join("profiles.json")) else {
            session.failure("Cannot read the local cloud configuration.");
            return;
        };
        session.config = config;
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok((command, generation)) => {
                    session.generation = generation;
                    match session.command(&command) {
                        Ok(()) | Err(Error::Interrupted) => {}
                        Err(Error::Detail(message) | Error::Network(message)) => {
                            session.failure(&message);
                        }
                        Err(_) => session.status("failed"),
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => session.step(),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    worker
}
#[derive(Default, Serialize, Deserialize)]
struct Queue {
    tasks: Vec<Task>,
    paused: bool,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    revision: u64,
    items: Items,
    #[serde(default)]
    status: String,
    #[serde(default)]
    local_takes: BTreeMap<String, String>,
}
struct Session {
    folder: PathBuf,
    config: Config,
    root: PathBuf,
    paths: Paths,
    state: PathBuf,
    keys: BTreeMap<String, Keys>,
    bucket: Option<Bucket>,
    cache: BTreeMap<String, Entry>,
    queue: Queue,
    failed: bool,
    retry: Option<Instant>,
    control: Arc<Control>,
    generation: u64,
    emit: Box<Emit>,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            folder: PathBuf::new(),
            config: Config::default(),
            root: PathBuf::new(),
            paths: Paths::new(),
            state: PathBuf::new(),
            keys: BTreeMap::new(),
            bucket: None,
            cache: BTreeMap::new(),
            queue: Queue::default(),
            failed: false,
            retry: None,
            control: Arc::default(),
            generation: 0,
            emit: Box::new(|_| {}),
        }
    }
}
fn status(local: &Items, remote: &Items, base: &Items) -> &'static str {
    let (mut left, mut right) = (false, false);
    for key in local.keys().chain(remote.keys()) {
        let (a, b) = (local.get(key), remote.get(key));
        if a == b || (b.is_none() && key.starts_with("take:")) {
            continue;
        }
        if a.is_none() || a == base.get(key) {
            right = true;
        } else if b.is_none() || b == base.get(key) {
            left = true;
        } else {
            return "conflict";
        }
    }
    match (left, right) {
        (true, true) => "both",
        (true, false) => "local",
        (false, true) => "cloud",
        _ => "same",
    }
}

impl Session {
    fn status(&self, code: &str) {
        (self.emit)(json!({"event":"status","code":code}));
    }
    fn failure(&self, detail: &str) {
        (self.emit)(json!({"event":"status","code":"failed","detail":detail}));
    }
    fn pair(&self, id: &str) -> Option<Keys> {
        self.keys
            .get(id)
            .or_else(|| self.config.credentials.get(id))
            .cloned()
            .or_else(|| profile::lookup(id))
    }
    fn connect(&mut self, cmd: &Value, activate: bool) -> Result<()> {
        let p = Profile::parse(&cmd["profile"])?;
        let id = p.id.clone();
        let mut keys: Keys = serde_json::from_value(cmd["keys"].clone())?;
        // Reuse the selected profile's keys only when the region alone changed.
        // Recompute its ID so a changed endpoint cannot inherit stored credentials.
        if keys.iter().all(String::is_empty)
            && !self.config.profiles.contains_key(&id)
            && let Some(previous) = cmd["edit_id"].as_str()
            && let Some(old) = self.config.profiles.get(previous)
        {
            let mut original = cmd["profile"].clone();
            original["region"] = json!(old.region);
            if Profile::parse(&original)?.id == previous
                && let Some(pair) = self.pair(previous)
            {
                keys = pair;
            }
        }
        let supplied = keys.iter().any(|k| !k.is_empty());
        if supplied && keys.iter().any(|k| k.trim().is_empty()) {
            return Err(Error::Detail(MISSING.into()));
        }
        let mut next = self.config.clone();
        if activate {
            let pair = if supplied {
                keys.clone()
            } else {
                self.pair(&id)
                    .ok_or_else(|| Error::Detail(MISSING.into()))?
            };
            Bucket::new(p.clone(), pair)?.test()?;
            next.active.clone_from(&id);
        }
        if supplied && cmd["remember"] == true {
            next.remember(&id, &keys, profile::store(&id, &keys));
        }
        next.profiles.insert(id.clone(), p);
        next.save(&self.folder)?;
        self.config = next;
        if supplied {
            self.keys.insert(id.clone(), keys);
            if cmd["remember"] != true {
                self.status("session");
            }
        }
        if activate {
            self.startup()
        } else {
            let mut event = self.config.event();
            event["selected"] = json!(id);
            (self.emit)(event);
            self.status("saved");
            Ok(())
        }
    }
    fn startup(&mut self) -> Result<()> {
        self.bucket = None;
        self.queue = Queue::default();
        self.cache.clear();
        self.failed = false;
        self.retry = None;
        self.state.clear();
        (self.emit)(self.config.event());
        if self.config.active.is_empty() || self.root.as_os_str().is_empty() {
            self.rows(true);
            self.queue_info()?;
            if !self.config.active.is_empty() {
                self.status("connected");
            }
            return Ok(());
        }
        let p = self.config.checked()?;
        self.state = self
            .folder
            .join(&p.id)
            .join(digest(self.root.to_str().ok_or(Error::Invalid)?.as_bytes()));
        self.cache = load(&self.state.join("index.json"))?;
        self.queue = load(&self.state.join("queue.json"))?;
        for (id, entry) in &mut self.cache {
            uuid(id)?;
            clean(&mut entry.items);
        }
        self.rows(true);
        self.queue_info()?;
        let Some(pair) = self.pair(&p.id) else {
            self.status("credentials");
            return Ok(());
        };
        self.bucket = Some(Bucket::new(p, pair)?);
        self.refresh()
    }
    fn rows(&self, cached: bool) {
        let rows: Vec<_> = self
            .cache
            .iter()
            .map(|(id, entry)| {
                let takes: Vec<_> = entry
                    .items
                    .keys()
                    .filter(|k| k.starts_with("take:"))
                    .collect();
                json!({
                    "id": id, "title": entry.items.get("title"), "state": entry.status,
                    "takes": takes, "local_takes": entry.local_takes.keys().collect::<Vec<_>>()
                })
            })
            .collect();
        (self.emit)(json!({"event":"rows","rows":rows,"cached":cached}));
    }
    fn check(&self) -> Result<()> {
        if self.control.generation.load(Relaxed) != self.generation
            || self.control.recording.load(Relaxed)
        {
            return Err(Error::Interrupted);
        }
        Ok(())
    }
    fn index(&self, bucket: &Bucket) -> Result<BTreeMap<String, Entry>> {
        let check = || self.check();
        let library = Library {
            store: bucket,
            state: &self.state,
            check: &check,
            emit: &self.emit,
        };
        let mut entries = BTreeMap::new();
        for (id, rev) in revisions(bucket.list("projects/")?) {
            check()?;
            let (revision, items) =
                if let Some(entry) = self.cache.get(&id).filter(|e| e.revision == rev) {
                    (rev, entry.items.clone())
                } else {
                    let (current, doc) = library.remote(&id)?;
                    if current == 0 || doc.deleted {
                        continue;
                    }
                    (current, doc.items)
                };
            let mut entry = Entry {
                revision,
                items,
                status: "only".into(),
                local_takes: BTreeMap::new(),
            };
            if let Some(path) = self.paths.get(&id) {
                match snapshot(path, &id, None, &check) {
                    Ok(local) => {
                        for (key, file) in local.paths {
                            if key.starts_with("take:")
                                && entry.items.contains_key(&key)
                                && let Some(tid) = file
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .and_then(|s| s.strip_suffix("-dry"))
                            {
                                entry.local_takes.insert(tid.to_owned(), key);
                            }
                        }
                        entry.status =
                            status(&local.items, &entry.items, &library.base(&id)?).into();
                    }
                    Err(Error::Interrupted) => return Err(Error::Interrupted),
                    Err(_) => entry.status = "conflict".into(),
                }
            }
            entries.insert(id, entry);
        }
        Ok(entries)
    }
    fn offline(&mut self) {
        self.retry = Some(Instant::now() + Duration::from_secs(30));
        self.status("offline");
    }
    fn refresh(&mut self) -> Result<()> {
        let Some(bucket) = &self.bucket else {
            return Ok(());
        };
        match self.index(bucket) {
            Ok(cache) => {
                atomic(&self.state.join("index.json"), &cache)?;
                self.cache = cache;
                self.rows(false);
                self.retry = None;
                self.status("connected");
            }
            Err(Error::Network(_)) => {
                self.rows(true);
                self.offline();
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
    fn queue_info(&self) -> Result<()> {
        if !self.state.as_os_str().is_empty() {
            atomic(&self.state.join("queue.json"), &self.queue)?;
        }
        (self.emit)(
            json!({"event":"queue","tasks":self.queue.tasks,"paused":self.queue.paused,"failed":self.failed}),
        );
        Ok(())
    }
    fn enqueue(&mut self, cmd: &Value, op: &str) -> Result<()> {
        require(self.bucket.is_some() && cmd["profile_id"] == self.config.active)?;
        require(op == "download" || !self.config.checked()?.readonly)?;
        let mut next = self.queue.tasks.clone();
        for v in cmd["ids"].as_array().ok_or(Error::Invalid)? {
            let id = text(v)?;
            uuid(id)?;
            require(op != "upload" || self.paths.contains_key(id))?;
            let mut task = Task {
                op: op.to_owned(),
                id: id.to_owned(),
                selected: serde_json::from_value(cmd["selected"].clone())?,
                open: cmd["open"] == true,
                ..Task::default()
            };
            if op == "delete" {
                let entry = self.cache.get(id).ok_or(Error::Invalid)?;
                task.revision = Some(entry.revision);
                if let Some(take) = cmd.get("take") {
                    task.take = Some(
                        entry
                            .local_takes
                            .get(text(take)?)
                            .ok_or(Error::Invalid)?
                            .clone(),
                    );
                }
            }
            if !next.contains(&task) {
                next.push(task);
            }
        }
        self.queue.tasks = next;
        self.queue_info()
    }
    fn command(&mut self, cmd: &Value) -> Result<()> {
        let op = text(&cmd["op"])?;
        match op {
            "scan" => {
                let root = Path::new(text(&cmd["root"])?).canonicalize()?;
                let mut paths = Paths::new();
                for (id, v) in cmd["paths"].as_object().ok_or(Error::Invalid)? {
                    uuid(id)?;
                    let path = Path::new(text(v)?);
                    if !path.is_symlink()
                        && let Ok(path) = path.canonicalize()
                        && path.parent() == Some(root.as_path())
                    {
                        paths.insert(id.clone(), path);
                    }
                }
                self.paths = paths;
                if root != self.root || self.bucket.is_none() {
                    self.root = root;
                    self.startup()
                } else {
                    self.refresh()
                }
            }
            "profiles" => {
                (self.emit)(self.config.event());
                Ok(())
            }
            "save" | "activate" => self.connect(cmd, op == "activate"),
            "disconnect" => {
                let mut next = self.config.clone();
                next.active.clear();
                next.save(&self.folder)?;
                self.config = next;
                self.startup()
            }
            "refresh" => self.refresh(),
            "upload" | "download" | "delete" => self.enqueue(cmd, op),
            "pause" | "cancel" | "retry" | "resolve" => {
                self.queue.paused = op == "pause";
                if op == "cancel" && !self.queue.tasks.is_empty() {
                    self.queue.tasks.remove(0);
                    if self.retry.is_none() {
                        self.status("connected");
                    }
                }
                if op == "resolve"
                    && let Some(task) = self.queue.tasks.first_mut()
                {
                    task.choices = cmd["choices"].clone();
                }
                if op == "retry" {
                    if let Some(task) = self.queue.tasks.first_mut() {
                        task.choices = Value::Null;
                    }
                    if self.retry.is_some() {
                        self.refresh()?;
                    }
                }
                self.failed = false;
                self.queue_info()
            }
            _ => Ok(()),
        }
    }
    fn transfer(&mut self, task: &Task) -> Result<()> {
        uuid(&task.id)?;
        let id = &task.id;
        let path = self
            .paths
            .get(id)
            .cloned()
            .unwrap_or_else(|| self.root.join(id));
        require(path.parent() == Some(&self.root) && !path.is_symlink())?;
        let queue = &mut self.queue;
        let control = &self.control;
        let generation = self.generation;
        let check = || {
            if control.generation.load(Relaxed) == generation && !control.recording.load(Relaxed) {
                Ok(())
            } else {
                Err(Error::Interrupted)
            }
        };
        let library = Library {
            store: self.bucket.as_ref().ok_or(Error::Invalid)?,
            state: &self.state,
            check: &check,
            emit: &self.emit,
        };
        let old = library.remote(id)?;
        if matches!(task.op.as_str(), "upload" | "download") && old.1.deleted {
            (self.emit)(json!({"event":"status","code":"deleted"}));
            return Ok(());
        }
        let source = if path.exists() {
            Some(fingerprint(&document(&path)?))
        } else {
            None
        };
        if task.choices.is_object() && (task.revision != Some(old.0) || task.source != source) {
            return Err(Error::Changed);
        }
        check()?;
        let result = match task.op.as_str() {
            "delete" => library.delete(task, &old),
            "upload" => library.upload(task, &path, &old, |sum| {
                queue.tasks[0].checkpoint = Some(sum);
                atomic(&self.state.join("queue.json"), queue)
            }),
            "download" => library.download(task, &path, &old),
            _ => Err(Error::Invalid),
        };
        if matches!(result, Err(Error::Conflict(_))) {
            queue.tasks[0].revision = Some(old.0);
            queue.tasks[0].source = source;
        }
        if result.is_ok() && task.op == "download" {
            self.paths.insert(id.clone(), path);
            (self.emit)(json!({"event":"downloaded","id":id,"open":task.open}));
        }
        result
    }
    fn step(&mut self) {
        if self.check().is_err() || self.bucket.is_none() {
            return;
        }
        if let Some(at) = self.retry {
            if Instant::now() < at {
                return;
            }
            if self.refresh().is_err() {
                self.offline();
            }
        }
        if self.retry.is_some() || self.queue.paused || self.failed {
            return;
        }
        let Some(task) = self.queue.tasks.first().cloned() else {
            return;
        };
        self.status("working");
        match self.transfer(&task) {
            Ok(()) => {
                self.queue.tasks.remove(0);
                if self.queue_info().and_then(|()| self.refresh()).is_err() {
                    self.status("failed");
                }
            }
            Err(Error::Interrupted) => {}
            Err(Error::Network(_)) => self.offline(),
            Err(error) => {
                self.failed = true;
                let _ = self.queue_info();
                if let Error::Conflict(fields) = error {
                    (self.emit)(json!({"event":"conflict","fields":fields}));
                } else {
                    self.status(if task.op == "delete" {
                        "deleteFailed"
                    } else {
                        "failed"
                    });
                }
            }
        }
    }
}
