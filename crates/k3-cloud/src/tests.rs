use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use content::{document, snapshot, text};
use profile::{Config, Profile};
use provider::Store;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use transfer::{Library, Task};

const ID: &str = "5c942ea8-5d20-4a59-baf8-0b9e98720cb0";
fn settings() -> Value {
    json!({"name":"音樂","provider":"oss","endpoint":"https://oss.example.invalid","region":"cn-hangzhou",
        "bucket":"music","prefix":"k3/","readonly":false,"path_style":false})
}
#[test]
fn profiles_retain_old_ids_and_keep_fallback_keys_private() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let profile = Profile::parse(&settings())?;
    let id = profile.id.clone();
    assert_eq!(
        id,
        "996ed98b38a5ea1a00d097e3607c91b7b9d086a105c83461d9887baf0cab5bb3"
    );
    let mut config = Config {
        active: id.clone(),
        ..Config::default()
    };
    config.profiles.insert(id.clone(), profile);
    let keys = ["sample-id".into(), "sample-secret".into()];
    config.remember(&id, &keys, false);
    config.save(folder.path())?;
    let path = folder.path().join("profiles.json");
    let mut reloaded: Config = load(&path)?;
    assert_eq!(reloaded.checked()?.id, id);
    assert_eq!(reloaded.credentials[&id], keys);
    assert!(!reloaded.event().to_string().contains("sample-"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    }
    reloaded.remember(&id, &keys, true);
    reloaded.save(folder.path())?;
    assert!(!fs::read_to_string(path)?.contains("sample-"));
    Ok(())
}

#[test]
fn saved_keys_and_paused_queue_survive_a_restart_offline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let mut profile = settings();
    // OSS needs a domain for virtual-host addressing. Fail locally before any network I/O.
    profile["endpoint"] = json!("https://127.0.0.1");
    let profile = Profile::parse(&profile)?;
    let id = profile.id.clone();
    let config = Config {
        active: id.clone(),
        profiles: BTreeMap::from([(id.clone(), profile)]),
        credentials: BTreeMap::from([(
            id.clone(),
            ["example-key".into(), "example-secret".into()],
        )]),
    };
    config.save(&root)?;
    let queue = root
        .join(&id)
        .join(digest(root.to_str().unwrap().as_bytes()))
        .join("queue.json");
    atomic(
        &queue,
        &json!({"paused":true, "tasks":[{"op":"download","id":ID,"open":true}]}),
    )?;
    for paused in [true, false] {
        let (tx, rx) = mpsc::channel();
        let worker = start(root.clone(), move |e| {
            let _ = tx.send(e);
        });
        worker.send(json!({"op":"scan","root":root,"paths":{}}));
        let receive = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
        for kind in ["profiles", "rows", "queue", "status"] {
            let event = receive();
            assert_eq!(event["event"], kind);
            assert!(!event.to_string().contains("example-"));
            match kind {
                "queue" => {
                    assert_eq!(event["paused"], paused);
                    assert_eq!(
                        event["tasks"].as_array().unwrap().len(),
                        usize::from(paused)
                    );
                    if paused {
                        assert_eq!(event["tasks"][0]["id"], ID);
                    }
                }
                "status" => assert!(text(&event["detail"])?.contains("endpoint")),
                _ => {}
            }
        }
        if paused {
            worker.send(json!({"op":"cancel"}));
            assert_eq!(receive()["code"], "connected");
            assert_eq!(receive()["tasks"], json!([]));
        }
        assert!(!fs::read_to_string(&queue)?.contains("example-"));
    }
    Ok(())
}

#[test]
fn region_correction_reuses_selected_keys_only_for_the_same_destination() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut original = settings();
    original["region"] = json!("hangzhou");
    let previous = Profile::parse(&original)?;
    let id = previous.id.clone();
    let config = Config {
        profiles: BTreeMap::from([(id.clone(), previous)]),
        credentials: BTreeMap::from([(id.clone(), ["demo-id".into(), "demo-secret".into()])]),
        ..Config::default()
    };
    config.save(dir.path())?;
    let (tx, rx) = mpsc::channel();
    let worker = start(dir.path().into(), move |event| tx.send(event).unwrap());
    let receive = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let mut command = json!({
        "op": "save", "edit_id": id, "profile": settings(), "keys": ["", ""], "remember": false
    });
    for field in ["endpoint", "bucket"] {
        let mut other = command.clone();
        other["profile"][field] = if field == "endpoint" {
            json!("https://other.example.invalid")
        } else {
            json!("other")
        };
        worker.send(other);
        assert_eq!(receive()["event"], "profiles");
        assert_eq!(receive()["code"], "saved");
    }
    worker.send(command.clone());
    assert_eq!(receive()["code"], "session");
    let event = receive();
    let corrected = Profile::parse(&settings())?.id;
    assert_eq!(event["selected"], corrected);
    assert!(!event.to_string().contains("demo-"));
    assert_eq!(receive()["code"], "saved");
    let stored: Config = load(&dir.path().join("profiles.json"))?;
    assert_eq!(stored.credentials, config.credentials);
    assert_eq!(stored.active, "");
    command["keys"] = json!(["new-id", ""]);
    worker.send(command);
    assert_eq!(receive()["detail"], profile::MISSING);
    Ok(())
}

#[test]
fn worker_validates_then_saves_without_a_runtime_or_network() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (tx, rx) = mpsc::channel();
    let worker = start(dir.path().into(), move |e| {
        let _ = tx.send(e);
    });
    let mut command = json!({"op":"activate","profile":settings(),"remember":false,"keys":["test-id","test-secret"]});
    command["profile"]["endpoint"] = json!("http://insecure.example.invalid");
    worker.send(command.clone());
    let event = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(event["code"], "failed");
    assert!(text(&event["detail"])?.contains("HTTPS"));
    assert!(!dir.path().join("profiles.json").exists());
    command["op"] = json!("save");
    command["profile"] = settings();
    worker.send(command);
    for code in ["session", "profiles", "saved"] {
        let event = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(event["event"] == code || event["code"] == code);
        assert!(!event.to_string().contains("test-"));
    }
    assert!(!fs::read_to_string(dir.path().join("profiles.json"))?.contains("test-"));
    Ok(())
}

#[derive(Default)]
struct Memory(Mutex<BTreeMap<String, Vec<u8>>>);
impl Store for Memory {
    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
    fn read(&self, key: &str, limit: u64) -> Result<Vec<u8>> {
        let map = self.0.lock().unwrap();
        let data = map.get(key).ok_or(Error::Invalid)?;
        require(data.len() as u64 <= limit)?;
        Ok(data.clone())
    }
    fn create(&self, key: &str, data: &[u8]) -> Result<()> {
        let mut map = self.0.lock().unwrap();
        if map.contains_key(key) {
            return Err(Error::Changed);
        }
        map.insert(key.to_owned(), data.to_vec());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}
// A real version-one bucket exported by the former worker, including compressed blocks.
fn legacy() -> Memory {
    let data: BTreeMap<String, String> =
        serde_json::from_str(include_str!("../fixtures/legacy.json")).unwrap();
    Memory(Mutex::new(
        data.into_iter()
            .map(|(k, v)| (k, STANDARD.decode(v).unwrap()))
            .collect(),
    ))
}
fn task(selected: Option<&[&str]>) -> Task {
    Task {
        id: ID.into(),
        selected: selected.map(|s| s.iter().map(ToString::to_string).collect()),
        ..Task::default()
    }
}

#[test]
fn colliding_take_ids_keep_both_recordings_after_repeated_downloads() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let path = temp.path().join("song");
    let lib = library(&store, temp.path());
    download(&lib, &path)?;
    fs::write(path.join("takes/t1-dry.wav"), b"another take")?;
    upload(&lib, &path)?;
    download(&lib, &path)?;
    download(&lib, &path)?;
    let doc = document(&path)?;
    let recordings = doc["takes"].as_array().unwrap();
    assert_eq!(recordings.len(), 2);
    let mut audio = Vec::new();
    for take in recordings {
        audio.push(fs::read(path.join(text(&take["dry_audio"])?))?);
    }
    audio.sort();
    assert_eq!(
        audio,
        [b"another take".to_vec(), b"takes/t1-dry.wav".to_vec()]
    );
    Ok(())
}

#[test]
fn stale_upload_checkpoint_and_outside_source_cannot_change_the_bucket() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let path = temp.path().join("song");
    let lib = library(&store, temp.path());
    download(&lib, &path)?;
    let before = store.0.lock().unwrap().clone();
    let mut stale = task(None);
    stale.checkpoint = Some("old".into());
    assert!(matches!(
        lib.upload(&stale, &path, &lib.remote(ID)?, |_| Ok(())),
        Err(Error::Changed)
    ));
    let mut doc = document(&path)?;
    doc["source"] = json!("../outside.mp3");
    atomic(&path.join("project.json"), &doc)?;
    assert!(upload(&lib, &path).is_err());
    assert_eq!(*store.0.lock().unwrap(), before);
    Ok(())
}
fn library<'a>(store: &'a Memory, state: &'a Path) -> Library<'a> {
    Library {
        store,
        state,
        check: &|| Ok(()),
        emit: &|_| {},
    }
}
fn download(lib: &Library<'_>, path: &Path) -> Result<()> {
    lib.download(&task(None), path, &lib.remote(ID)?)
}
fn upload(lib: &Library<'_>, path: &Path) -> Result<()> {
    lib.upload(&task(Some(&["t1"])), path, &lib.remote(ID)?, |_| Ok(()))
}
#[test]
fn legacy_download_filters_takes_and_restores_on_request() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let lib = library(&store, temp.path());
    let path = temp.path().join("song");
    lib.download(&task(Some(&[])), &path, &lib.remote(ID)?)?;
    assert_eq!(document(&path)?["takes"], json!([]));
    download(&lib, &path)?;
    let doc = document(&path)?;
    assert_eq!(doc["takes"][0]["id"], "t1");
    assert!(doc["takes"][0]["mix_audio"].is_null());
    assert!(doc["separation"]["details"]["vocals"].is_null());
    assert_eq!(
        fs::read(path.join("takes/t1-dry.wav"))?,
        b"takes/t1-dry.wav"
    );
    assert_eq!(fs::read(path.join("lyrics/song.lrc"))?, b"lyrics/song.lrc");
    Ok(())
}
#[test]
fn new_upload_excludes_unselected_files_and_reuses_blocks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let path = root.join("first");
    download(&library(&legacy(), &root.join("old")), &path)?;
    fs::write(path.join("stems/vocals-a.wav"), b"excluded")?;
    fs::write(path.join("takes/t1-mix.wav"), b"excluded")?;
    let mut doc = document(&path)?;
    doc["separation"]["details"]["vocals"] = json!("stems/vocals-a.wav");
    doc["takes"][0]["mix_audio"] = json!("takes/t1-mix.wav");
    fs::rename(path.join("source/song.mp3"), path.join("source/音樂.mp3"))?;
    doc["source"] = json!("source/音樂.mp3");
    atomic(&path.join("project.json"), &doc)?;
    let store = Memory::default();
    let state = root.join("new");
    let lib = library(&store, &state);
    lib.upload(&task(None), &path, &lib.remote(ID)?, |_| Ok(()))?;
    assert_eq!(store.list("")?.len(), 5);
    assert!(!json!(lib.remote(ID)?.1).to_string().contains("t1"));
    upload(&lib, &path)?;
    let original = store.0.lock().unwrap().clone();
    assert_eq!(original.len(), 6);
    upload(&lib, &path)?;
    assert_eq!(*store.0.lock().unwrap(), original);
    assert_eq!(document(&path)?, doc);
    let dest = root.join("second");
    download(&library(&store, &root.join("b")), &dest)?;
    assert!(dest.join("source/音樂.mp3").exists());
    assert!(!dest.join("takes/t1-mix.wav").exists());
    Ok(())
}
#[test]
fn corrupt_download_preserves_project_and_background() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let lib = library(&store, temp.path());
    let path = temp.path().join("song");
    download(&lib, &path)?;
    let before = document(&path)?;
    let bg = path.join("lyrics-background.jpg");
    fs::write(&bg, b"edited locally")?;
    for (k, data) in store.0.lock().unwrap().iter_mut() {
        if k.contains("/data/") {
            *data = b"broken".to_vec();
        }
    }
    let fresh = temp.path().join("fresh");
    let mut request = task(None);
    request.choices = json!({"*":"cloud"});
    assert!(
        library(&store, &fresh)
            .download(&request, &path, &lib.remote(ID)?)
            .is_err()
    );
    assert_eq!(document(&path)?, before);
    assert_eq!(fs::read(bg)?, b"edited locally");
    Ok(())
}
#[test]
fn traversal_and_stale_deletes_are_rejected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let lib = library(&store, temp.path());
    let mut request = task(None);
    request.revision = Some(0);
    assert!(lib.delete(&request, &lib.remote(ID)?).is_err());
    let revision = store
        .list("")?
        .into_iter()
        .find(|s| s.contains("/revisions/"))
        .unwrap();
    let mut doc: Value = serde_json::from_slice(&store.read(&revision, 1 << 20)?)?;
    doc["items"]["source"]["filename"] = json!("../../outside.mp3");
    store
        .0
        .lock()
        .unwrap()
        .insert(revision, serde_json::to_vec(&doc)?);
    assert!(download(&lib, &temp.path().join("song")).is_err());
    assert!(!temp.path().join("outside.mp3").exists());
    Ok(())
}
#[test]
fn independent_edits_conflict_resolution_and_tombstones() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let (a, b) = (temp.path().join("a"), temp.path().join("b"));
    let (one, two) = (library(&store, &a), library(&store, &b));
    let (first, second) = (temp.path().join("first"), temp.path().join("second"));
    download(&one, &first)?;
    download(&two, &second)?;
    let mut doc = document(&first)?;
    doc["title"] = json!("A");
    doc["takes"][0]["vocal_level_percent"] = json!(70);
    atomic(&first.join("project.json"), &doc)?;
    upload(&one, &first)?;
    let mut doc = document(&second)?;
    doc["title"] = json!("B");
    doc["takes"][0]["effect_preset"] = json!("clean");
    atomic(&second.join("project.json"), &doc)?;
    assert!(matches!(upload(&two, &second), Err(Error::Conflict(_))));
    let mut request = task(Some(&["t1"]));
    request.choices = json!({"title":"cloud"});
    two.upload(&request, &second, &two.remote(ID)?, |_| Ok(()))?;
    download(&one, &first)?;
    let doc = document(&first)?;
    assert_eq!(doc["title"], "A");
    assert_eq!(doc["takes"][0]["vocal_level_percent"], 70);
    assert_eq!(doc["takes"][0]["effect_preset"], "clean");
    let current = one.remote(ID)?;
    request.take = current
        .1
        .items
        .keys()
        .find(|s| s.starts_with("take:"))
        .cloned();
    request.revision = Some(current.0);
    one.delete(&request, &current)?;
    upload(&one, &first)?;
    let current = one.remote(ID)?;
    assert!(!current.1.items.keys().any(|s| s.starts_with("take:")));
    request.revision = Some(current.0);
    request.take = None;
    one.delete(&request, &current)?;
    assert!(one.remote(ID)?.1.deleted);
    assert!(store.list("")?.iter().all(|s| !s.contains("/data/")));
    Ok(())
}
#[test]
fn interruption_leaves_only_verified_cache_and_no_partial_project() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = legacy();
    let path = temp.path().join("song");
    let stopped = AtomicBool::new(false);
    let mut lib = library(&store, temp.path());
    let check = || {
        if stopped.load(Ordering::Relaxed) {
            Err(Error::Interrupted)
        } else {
            Ok(())
        }
    };
    let emit = |v: Value| {
        if v["done"].as_u64().unwrap_or_default() > 0 {
            stopped.store(true, Ordering::Relaxed);
        }
    };
    lib.check = &check;
    lib.emit = &emit;
    assert!(matches!(download(&lib, &path), Err(Error::Interrupted)));
    assert!(!path.exists());
    for entry in temp.path().join("parts").join(ID).read_dir()? {
        let name = entry?.file_name().to_str().unwrap().to_owned();
        store.0.lock().unwrap().retain(|k, _| !k.ends_with(&name));
    }
    download(&library(&store, temp.path()), &path)?;
    assert!(snapshot(&path, ID, None, &|| Ok(())).is_ok());
    Ok(())
}
