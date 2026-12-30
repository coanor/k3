mod support;

use k3_core::{FileProjectRepository, ProjectRepository, SeparationState};
use std::fs;

fn prepared() -> std::path::PathBuf {
    let project = support::project_fixture();
    let root = project.root();
    let mut doc = serde_json::to_value(&project).unwrap();
    let model = serde_json::json!({
        "provider":"local","architecture":"test","checkpoint_id":"a",
        "checkpoint_sha256":"a".repeat(64),"profile":"fast"
    });
    doc["separation"] = serde_json::json!({"status":"ready","details":{
        "accompaniment":"stems/accompaniment.wav","provenance":model
    }});
    doc["separation"]["details"]["provenance"]["backing_vocals_model"] = model;
    fs::write(root.join("stems/accompaniment.wav"), b"backing").unwrap();
    fs::write(root.join("project.json"), serde_json::to_vec(&doc).unwrap()).unwrap();
    root.to_path_buf()
}

#[test]
fn cleanup_refuses_stale_previews_and_busy_projects() {
    let root = legacy();
    let preview = || k3_core::StemCleanup::scan(&root).unwrap();
    let lead = root.join("stems/vocals.wav");
    let plan = preview();
    let lock = fs::File::create(root.join(".project.lock")).unwrap();
    lock.lock().unwrap();
    assert!(plan.remove([true, true]).is_err());
    drop(lock);
    let plan = preview();
    fs::write(&lead, b"new contents").unwrap();
    assert!(plan.remove([true, true]).is_err());
    let plan = preview();
    let manifest = root.join("project.json");
    fs::write(
        &manifest,
        format!("{}\n", fs::read_to_string(&manifest).unwrap()),
    )
    .unwrap();
    assert!(plan.remove([true, true]).is_err());
    assert_eq!(fs::read(lead).unwrap(), b"new contents");
    assert!(root.join("stems/backing-vocals.wav").exists());
}

#[test]
fn cleanup_ignores_stems_also_used_as_source() {
    let root = legacy();
    let manifest = root.join("project.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    doc["source"] = "stems/vocals.wav".into();
    fs::write(manifest, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert_eq!(k3_core::StemCleanup::scan(&root).unwrap().bytes(), [0, 5]);
}

#[cfg(unix)]
#[test]
fn cleanup_skips_links() {
    let root = legacy();
    let lead = root.join("stems/vocals.wav");
    fs::remove_file(&lead).unwrap();
    std::os::unix::fs::symlink(root.join("stems/accompaniment.wav"), lead).unwrap();
    assert_eq!(k3_core::StemCleanup::scan(&root).unwrap().bytes(), [0, 5]);
}

#[test]
fn accompaniment_alone_keeps_model_provenance() {
    let root = prepared();
    let mut project = FileProjectRepository.open(&root).unwrap();
    FileProjectRepository.save(&mut project).unwrap();
    let reopened = FileProjectRepository.open(&root).unwrap();
    let SeparationState::Ready(stems) = reopened.separation() else {
        panic!()
    };
    assert!(stems.provenance.backing_vocals_model.is_some());
    assert!(stems.accompaniment.resolve(&root).is_file());
}

fn legacy() -> std::path::PathBuf {
    let root = prepared();
    let mut doc: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("project.json")).unwrap()).unwrap();
    let details = &mut doc["separation"]["details"];
    for (key, name) in [("vocals", "vocals"), ("backing_vocals", "backing-vocals")] {
        let path = format!("stems/{name}.wav");
        fs::write(root.join(&path), b"track").unwrap();
        details[key] = path.into();
    }
    fs::write(root.join("project.json"), serde_json::to_vec(&doc).unwrap()).unwrap();
    root
}

#[test]
fn cleanup_keeps_unselected_tracks_and_unmanaged_files() {
    let root = legacy();
    fs::write(root.join("stems/vocals-unrelated.wav"), b"keep").unwrap();
    let plan = k3_core::StemCleanup::scan(&root).unwrap();
    assert_eq!(plan.bytes(), [5, 5]);
    let result = plan.remove([false, true]).unwrap();
    assert_eq!((result.removed_bytes, result.failures), (5, 0));
    let project = FileProjectRepository.open(&root).unwrap();
    let SeparationState::Ready(stems) = project.separation() else {
        panic!()
    };
    assert!(stems.backing_vocals.is_none());
    assert!(stems.provenance.backing_vocals_model.is_some());
    assert!(!root.join("stems/backing-vocals.wav").exists());
    for name in ["vocals", "vocals-unrelated", "accompaniment"] {
        assert!(root.join(format!("stems/{name}.wav")).is_file());
    }
}
