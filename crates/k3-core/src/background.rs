//! One optional, portable lyric background per project, independent of the audio tracks.

use std::{
    fs::{self, File},
    io::{self, BufWriter, Cursor, Read, Write},
    path::Path,
};

use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder,
};
use lofty::{config::ParseOptions, file::TaggedFileExt, picture::PictureType, probe::Probe};

use crate::Project;

pub const FILE_NAME: &str = "lyrics-background.jpg";
const MAX_BYTES: u64 = 24 * 1024 * 1024;
const MAX_DECODED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_EDGE: u32 = 1600;

/// Prefer the front cover across all tags. Some formats only mark it as generic artwork.
#[must_use]
pub fn album_cover(project: &Project) -> Option<DynamicImage> {
    read_album_cover(project).ok().flatten()
}

fn read_album_cover(project: &Project) -> io::Result<Option<DynamicImage>> {
    let source = project.source_path();
    if !fs::metadata(&source)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an audio file",
        ));
    }
    let tags = Probe::open(source)
        .map_err(io::Error::other)?
        .options(ParseOptions::new().read_properties(false))
        .guess_file_type()?
        .read()
        .map_err(io::Error::other)?;
    for kind in [PictureType::CoverFront, PictureType::Other] {
        for picture in tags.tags().iter().flat_map(lofty::tag::Tag::pictures) {
            if picture.pic_type() == kind
                && let Ok(image) = decode(picture.data())
            {
                return Ok(Some(image));
            }
        }
    }
    Ok(None)
}

/// Result of a non-destructive attempt to extract a project background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillResult {
    Created,
    Existing,
    NoCover,
}

/// Extract a cover only if the project does not already have a background.
///
/// # Errors
/// Returns an error if the source cannot be read or the image cannot be saved.
pub fn fill_missing(project: &Project) -> io::Result<FillResult> {
    let path = project.root().join(FILE_NAME);
    if path.try_exists()? {
        return Ok(FillResult::Existing);
    }
    let Some(image) = read_album_cover(project)? else {
        return Ok(FillResult::NoCover);
    };
    // A manual selection may have appeared while the cover was being decoded.
    match encode(project, &image)?.persist_noclobber(path) {
        Ok(_) => Ok(FillResult::Created),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            Ok(FillResult::Existing)
        }
        Err(error) => Err(error.error),
    }
}

/// Open a user image or a saved project background with bounded decoding.
///
/// # Errors
/// Returns an error for unreadable, oversized or unsupported images.
pub fn read(path: &Path) -> io::Result<DynamicImage> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an image file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    decode(&bytes)
}

fn decode(bytes: &[u8]) -> io::Result<DynamicImage> {
    let invalid = |reason| io::Error::new(io::ErrorKind::InvalidData, reason);
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid("Image exceeds 24 MiB"));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP)
    ) {
        return Err(invalid("Choose a JPEG, PNG or WebP image"));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(io::Error::other)?;
    if decoder.total_bytes() > MAX_DECODED_BYTES {
        return Err(invalid("Decoded image is too large"));
    }
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).map_err(io::Error::other)?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    Ok(image)
}

/// Store an unblurred JPEG and replace the previous copy only after encoding succeeds.
///
/// # Errors
/// Returns an error if encoding or publishing the image fails.
pub fn save(project: &Project, image: &DynamicImage) -> io::Result<()> {
    encode(project, image)?.persist(project.root().join(FILE_NAME))?;
    Ok(())
}

fn encode(project: &Project, image: &DynamicImage) -> io::Result<tempfile::NamedTempFile> {
    let resized;
    let image = if image.width().max(image.height()) > MAX_EDGE {
        resized = image.thumbnail(MAX_EDGE, MAX_EDGE);
        &resized
    } else {
        image
    };
    let mut file = tempfile::NamedTempFile::new_in(project.root())?;
    {
        let mut writer = BufWriter::new(&mut file);
        JpegEncoder::new_with_quality(&mut writer, 88)
            .encode_image(&image.to_rgb8())
            .map_err(io::Error::other)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    Ok(file)
}
