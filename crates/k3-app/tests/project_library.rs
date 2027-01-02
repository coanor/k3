use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use k3_app::{ProjectLibrary, ProjectOrder};
use k3_core::{CreateProject, FileProjectRepository, ProjectMutation, ProjectRepository};

#[test]
fn project_library_finds_projects_sorted_by_title() {
    let directory = tempfile::tempdir().unwrap();
    create_project(directory.path(), "zulu", "Zulu");
    create_project(directory.path(), "alpha", "Alpha");
    fs::create_dir(directory.path().join("not-a-project")).unwrap();

    let projects = ProjectLibrary::scan(directory.path()).unwrap();

    assert!(projects.iter().all(|project| project.take_count == 0));
    assert_eq!(
        projects
            .iter()
            .map(|project| project.title.as_str())
            .collect::<Vec<_>>(),
        ["Alpha", "Zulu"]
    );
}

#[test]
fn project_library_filters_unicode_titles_without_case_sensitivity() {
    let directory = tempfile::tempdir().unwrap();
    create_project(directory.path(), "one", "Neon Moon");
    create_project(directory.path(), "two", "月亮代表我的心");
    let projects = ProjectLibrary::scan(directory.path()).unwrap();

    let english = ProjectLibrary::filter(&projects, "NEON");
    let chinese = ProjectLibrary::filter(&projects, "代表");

    assert_eq!(english[0].title, "Neon Moon");
    assert_eq!(chinese[0].title, "月亮代表我的心");
}

#[test]
fn project_library_revision_changes_with_the_project_document() {
    let directory = tempfile::tempdir().unwrap();
    create_project(directory.path(), "one", "Song");
    let before = ProjectLibrary::scan(directory.path()).unwrap();

    FileProjectRepository
        .apply(
            &directory.path().join("one"),
            ProjectMutation::SetKeyShift(2),
        )
        .unwrap();
    let after = ProjectLibrary::scan(directory.path()).unwrap();

    assert_ne!(before[0].document_revision, after[0].document_revision);
}

#[test]
fn project_library_uses_the_revision_from_the_same_repository_read() {
    let directory = tempfile::tempdir().unwrap();
    create_project(directory.path(), "one", "Song");

    let summary = ProjectLibrary::scan(directory.path()).unwrap().remove(0);
    let loaded = FileProjectRepository
        .open(&directory.path().join("one"))
        .unwrap();

    assert_eq!(
        summary.document_revision.unwrap().as_bytes(),
        loaded.document_revision().unwrap().as_bytes()
    );
}

#[test]
fn project_order_preserves_search_and_places_unknown_dates_last() {
    use ProjectOrder::{
        CreatedNewest, CreatedOldest, NameAscending, NameDescending, RecordedNewest, RecordedOldest,
    };
    let directory = tempfile::tempdir().unwrap();
    for title in ["Zulu", "alpha", "Bravo", "Other"] {
        create_project(directory.path(), title, title);
    }
    let mut rows = ProjectLibrary::scan(directory.path()).unwrap();
    let early = Some(UNIX_EPOCH);
    let late = Some(UNIX_EPOCH + Duration::from_mins(1));
    for row in &mut rows {
        (row.created_at, row.last_recorded_at) = match row.title.as_str() {
            "alpha" => (late, None),
            "Bravo" => (early, late),
            "Other" => (early, early),
            _ => (None, early),
        };
    }
    let titles = |order, query: &str| {
        ProjectLibrary::ordered(&rows, query, order)
            .iter()
            .map(|row| row.title.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        titles(NameDescending, ""),
        ["Zulu", "Other", "Bravo", "alpha"]
    );
    assert_eq!(
        titles(RecordedNewest, ""),
        ["Bravo", "Other", "Zulu", "alpha"]
    );
    assert_eq!(
        titles(RecordedOldest, ""),
        ["Other", "Zulu", "Bravo", "alpha"]
    );
    assert_eq!(
        titles(CreatedNewest, ""),
        ["alpha", "Bravo", "Other", "Zulu"]
    );
    assert_eq!(
        titles(CreatedOldest, ""),
        ["Bravo", "Other", "alpha", "Zulu"]
    );
    assert_eq!(titles(RecordedNewest, " A "), ["Bravo", "alpha"]);
    assert_eq!(
        titles(NameAscending, ""),
        ["alpha", "Bravo", "Other", "Zulu"]
    );
}

#[test]
fn recording_order_uses_start_times_across_offsets_and_legacy_ids() {
    let directory = tempfile::tempdir().unwrap();
    create_project(directory.path(), "song", "Song");
    let root = directory.path().join("song");
    let path = root.join("project.json");
    let mut project: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let latest = "take-2024-01-01_00-00-01.000+0000";
    project["takes"] = serde_json::json!([
        {"id": latest, "dry_audio": "takes/a.wav"},
        {"id": "take-2024-01-01_07-00-00.000+0800", "dry_audio": "takes/b.wav"},
        {"id": "take-1704067200000", "dry_audio": "takes/c.wav"}
    ]);
    fs::write(&path, serde_json::to_vec(&project).unwrap()).unwrap();
    let row = ProjectLibrary::scan(directory.path()).unwrap().remove(0);
    assert_eq!(row.take_count, 3);
    let midnight: SystemTime = chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
        .unwrap()
        .into();
    assert_eq!(
        row.last_recorded_at,
        Some(midnight + Duration::from_secs(1))
    );
    let deleted = FileProjectRepository
        .delete_take(&root, latest, row.document_revision.as_ref())
        .unwrap();
    assert_eq!(
        ProjectLibrary::last_recorded_at(&deleted.project),
        Some(midnight)
    );
    let refreshed = ProjectLibrary::scan(directory.path()).unwrap().remove(0);
    assert_eq!(refreshed.created_at, row.created_at);
    assert_eq!(refreshed.take_count, 2);
    assert_eq!(refreshed.last_recorded_at, Some(midnight));
}

fn create_project(root: &Path, directory: &str, title: &str) {
    let song = root.join(format!("{directory}.wav"));
    fs::write(&song, b"test audio").unwrap();
    FileProjectRepository
        .create(CreateProject {
            root: root.join(directory),
            song,
            lyrics: None,
            title: Some(title.to_owned()),
        })
        .unwrap();
}
