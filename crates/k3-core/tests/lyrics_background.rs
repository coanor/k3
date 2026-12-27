use std::{fs, io::Cursor, path::Path};

use image::{DynamicImage, ImageFormat};
use k3_core::{CreateProject, FileProjectRepository, Project, ProjectRepository, background};
use lofty::{
    config::WriteOptions,
    file::{AudioFile, TaggedFileExt},
    picture::{Picture, PictureType},
    tag::Tag,
};

fn picture(kind: PictureType, width: u32) -> Picture {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(width, 24)
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    bytes.set_position(0);
    let mut picture = Picture::from_reader(&mut bytes).unwrap();
    picture.set_pic_type(kind);
    picture
}

fn create(root: &Path, pictures: Vec<Picture>) -> Project {
    let song = root.join("song.wav");
    let mut wav = hound::WavWriter::create(
        &song,
        hound::WavSpec {
            channels: 1,
            sample_rate: 8_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    wav.write_sample(0_i16).unwrap();
    wav.finalize().unwrap();
    let mut file = lofty::read_from_path(&song).unwrap();
    let mut tag = Tag::new(file.primary_tag_type());
    for picture in pictures {
        tag.push_picture(picture);
    }
    file.insert_tag(tag);
    file.save_to_path(&song, WriteOptions::default()).unwrap();
    FileProjectRepository
        .create(CreateProject {
            root: root.join("project"),
            song,
            lyrics: None,
            title: None,
        })
        .unwrap()
}

#[test]
fn creation_saves_the_front_cover_separately_and_preserves_the_source() {
    let temp = tempfile::tempdir().unwrap();
    let project = create(
        temp.path(),
        vec![
            picture(PictureType::Other, 12),
            picture(PictureType::CoverFront, 42),
        ],
    );
    let saved = project.root().join(background::FILE_NAME);
    assert_eq!(background::read(&saved).unwrap().width(), 42);
    assert_eq!(
        fs::read(project.source_path()).unwrap(),
        fs::read(temp.path().join("song.wav")).unwrap()
    );
    fs::remove_file(project.source_path()).unwrap();
    assert_eq!(background::read(&saved).unwrap().height(), 24);
}

#[test]
fn generic_art_is_used_if_the_front_cover_is_corrupt() {
    let temp = tempfile::tempdir().unwrap();
    let bad = Picture::unchecked(b"not an image".to_vec())
        .pic_type(PictureType::CoverFront)
        .build();
    let project = create(temp.path(), vec![bad, picture(PictureType::Other, 36)]);
    assert_eq!(
        background::read(&project.root().join(background::FILE_NAME))
            .unwrap()
            .width(),
        36
    );
}

#[test]
fn a_custom_background_survives_reopening_and_is_independent_of_the_chosen_file() {
    let temp = tempfile::tempdir().unwrap();
    let project = create(temp.path(), vec![]);
    let saved = project.root().join(background::FILE_NAME);
    assert!(!saved.exists());
    let image = temp.path().join("custom.webp");
    DynamicImage::new_rgb8(2000, 200).save(&image).unwrap();
    background::save(&project, &background::read(&image).unwrap()).unwrap();
    fs::remove_file(&image).unwrap();
    let reopened = FileProjectRepository.open(project.root()).unwrap();
    assert!(background::album_cover(&reopened).is_none());
    assert_eq!(background::read(&saved).unwrap().width(), 1600);
    background::save(&reopened, &DynamicImage::new_rgb8(24, 24)).unwrap();
    assert_eq!(background::read(&saved).unwrap().width(), 24);
    assert_eq!(reopened, project);
}

#[test]
fn filling_an_old_project_preserves_custom_art_and_the_project_document() {
    use background::FillResult::{Created, Existing};
    let temp = tempfile::tempdir().unwrap();
    let project = create(temp.path(), vec![picture(PictureType::CoverFront, 80)]);
    let saved = project.root().join(background::FILE_NAME);
    fs::remove_file(&saved).unwrap();
    let reopened = FileProjectRepository.open(project.root()).unwrap();
    assert_eq!(background::fill_missing(&reopened).unwrap(), Created);
    assert_eq!(background::read(&saved).unwrap().width(), 80);
    assert_eq!(background::fill_missing(&reopened).unwrap(), Existing);
    background::save(&reopened, &DynamicImage::new_rgb8(12, 12)).unwrap();
    let custom = fs::read(&saved).unwrap();
    assert_eq!(background::fill_missing(&reopened).unwrap(), Existing);
    assert_eq!(fs::read(&saved).unwrap(), custom);
    assert_eq!(FileProjectRepository.open(project.root()).unwrap(), project);
}

#[test]
fn filling_without_artwork_distinguishes_an_unavailable_source() {
    let temp = tempfile::tempdir().unwrap();
    let project = create(temp.path(), vec![]);
    assert_eq!(
        background::fill_missing(&project).unwrap(),
        background::FillResult::NoCover
    );
    fs::remove_file(project.source_path()).unwrap();
    assert!(background::fill_missing(&project).is_err());
    assert!(!project.root().join(background::FILE_NAME).exists());
}
