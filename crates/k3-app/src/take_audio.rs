//! Storage codecs for saved takes. Capture and peak normalization stay in float WAV.

use std::{
    error::Error,
    fs::{self, File},
    path::Path,
    process::Command,
};

use rodio::{ChannelCount, Decoder, SampleRate, Source, buffer::SamplesBuffer};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingFormat {
    #[default]
    Compact,
    Lossless,
    Original,
}

impl RecordingFormat {
    pub(crate) fn mix_extension(self) -> &'static str {
        match self {
            Self::Compact => "opus",
            Self::Lossless => "flac",
            Self::Original => "wav",
        }
    }

    pub(crate) fn for_take(take: &k3_core::Take) -> Self {
        // The saved paths belong to the take, independent of today's preference.
        let audio = take.mix_audio().unwrap_or_else(|| take.dry_audio());
        match Path::new(audio.as_str())
            .extension()
            .and_then(|s| s.to_str())
        {
            Some("opus") => Self::Compact,
            Some("flac") => Self::Lossless,
            _ => Self::Original,
        }
    }
}

fn ffmpeg() -> Command {
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let bundled = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("runtime/bin").join(&name)));
    let mut command = Command::new(
        bundled
            .filter(|path| path.is_file())
            .unwrap_or_else(|| name.into()),
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.args([
        "-nostdin",
        "-loglevel",
        "error",
        "-xerror",
        "-abort_on",
        "empty_output",
    ]);
    command
}

fn run(command: &mut Command) -> Result<Vec<u8>, Box<dyn Error>> {
    let output = command
        .output()
        .map_err(|error| format!("cannot run FFmpeg: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "FFmpeg failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(output.stdout)
}

/// Publish only after the encoder has successfully finalized the container.
pub(crate) fn encode(wav: &Path, destination: &Path) -> Result<(), Box<dyn Error>> {
    let temporary =
        tempfile::NamedTempFile::new_in(destination.parent().ok_or("missing take directory")?)?
            .into_temp_path();
    let mut command = ffmpeg();
    command.args(["-f", "wav", "-i"]).arg(wav);
    match destination.extension().and_then(|s| s.to_str()) {
        Some("flac") => command.args([
            "-c:a",
            "flac",
            "-sample_fmt",
            "s32",
            "-bits_per_raw_sample",
            "24",
            "-f",
            "flac",
        ]),
        Some("opus") => command.args([
            "-c:a", "libopus", "-b:a", "192k", "-ar", "48000", "-f", "opus",
        ]),
        _ => return Err("unsupported take encoding".into()),
    };
    run(command.arg("-y").arg(&temporary))?;
    temporary.persist_noclobber(destination)?;
    Ok(())
}

pub(crate) fn playback_source(path: &Path) -> Result<Box<dyn Source + Send>, Box<dyn Error>> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("opus"))
    {
        return Ok(Box::new(Decoder::try_from(File::open(path)?)?));
    }
    // Rodio has no Opus decoder. Let FFmpeg trim Opus pre-skip and padding,
    // then expose exact duration and sample-accurate seeking without a disk cache.
    let bytes = run(ffmpeg()
        .args(["-f", "ogg", "-i"])
        .arg(fs::canonicalize(path)?)
        .args(["-ac", "2", "-ar", "48000", "-f", "f32le", "pipe:1"]))?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(8) {
        return Err("incomplete Opus audio".into());
    }
    let samples = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect::<Vec<_>>();
    drop(bytes);
    Ok(Box::new(SamplesBuffer::new(
        ChannelCount::new(2).unwrap(),
        SampleRate::new(48_000).unwrap(),
        samples,
    )))
}
