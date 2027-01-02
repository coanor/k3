use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read},
    path::Path,
    sync::LazyLock,
    time::Duration,
};

use flate2::read::ZlibDecoder;
use k3_core::{FileProjectRepository, LyricsLine, LyricsTimeline, ProjectRepository};
use serde::{Deserialize, Serialize};
use wana_kana::{ConvertJapanese, Options};

const TONES: [char; 6] = ['1', '2', '3', '4', '5', '6'];

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Off,
    Jyutping,
    #[serde(rename = "jyutping_with_tones")]
    JyutpingWithTones,
    Romaji,
    Kana,
}

impl Mode {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Off,
            2 => Self::Jyutping,
            3 => Self::JyutpingWithTones,
            4 => Self::Romaji,
            5 => Self::Kana,
            _ => Self::Auto,
        }
    }

    // Both views use the original Jyutping corrections, including saved tones.
    fn source(self) -> Self {
        match self {
            Self::JyutpingWithTones => Self::Jyutping,
            other => other,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Preferences {
    mode: Mode,
    corrections: BTreeMap<Mode, BTreeMap<String, String>>,
}

pub enum Change {
    Load,
    Select(Mode),
    Correct { index: usize, value: String },
}

#[derive(Default)]
pub struct Reading {
    pub text: String,
    pub edit_text: Option<String>,
    // Each annotation covers one or more whole timed words.
    pub groups: Vec<(usize, String)>,
}

fn optional_text(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

pub fn prepare(
    root: &Path,
    lyrics: &LyricsTimeline,
    change: Change,
) -> io::Result<(Mode, Vec<Reading>)> {
    let path = root.join("lyrics/pronunciation.json");
    let saved = optional_text(&path)?;
    let mut prefs = if saved.is_empty() {
        Preferences::default()
    } else {
        serde_json::from_str(&saved)?
    };
    let save = !matches!(change, Change::Load);
    match change {
        Change::Select(mode) => prefs.mode = mode,
        Change::Correct { index, value } => {
            let Some(line) = lyrics.lines().get(index) else {
                return Err(io::Error::other("The selected line has changed"));
            };
            let overrides = prefs.corrections.entry(prefs.mode.source()).or_default();
            if value.trim().is_empty() {
                overrides.remove(&line.text);
            } else {
                overrides.insert(line.text.clone(), value.trim().to_owned());
            }
        }
        Change::Load => (),
    }
    if save {
        let mut file = tempfile::NamedTempFile::new_in(root.join("lyrics"))?;
        serde_json::to_writer_pretty(&mut file, &prefs)?;
        file.persist(path)?;
    }
    if prefs.mode == Mode::Off {
        return Ok((Mode::Off, Vec::new()));
    }
    let project = FileProjectRepository.open(root).map_err(io::Error::other)?;
    let provider = project
        .lyrics()
        .map(|file| file.resolve(root).with_added_extension("romalrc"))
        .map(|file| optional_text(&file))
        .transpose()?
        .unwrap_or_default();
    Ok((
        prefs.mode,
        render(lyrics, &LyricsTimeline::parse(&provider), &prefs),
    ))
}

fn render(lyrics: &LyricsTimeline, provider: &LyricsTimeline, prefs: &Preferences) -> Vec<Reading> {
    let lines = lyrics.lines();
    let mode = match prefs.mode.source() {
        Mode::Auto if lines.iter().any(|l| l.text.contains(is_kana)) => Mode::Romaji,
        Mode::Auto
            if lines.iter().any(|l| {
                l.text
                    .contains(['佢', '哋', '嘅', '喺', '冇', '唔', '啲', '咗'])
            }) =>
        {
            Mode::Jyutping
        }
        other => other,
    };
    let mut matched = vec![None; lines.len()];
    // Match to the nearest original timestamp, never by row number. A missing
    // reading or extra credit line must not shift the remainder of the song.
    for reading in provider.lines() {
        let next = lines.partition_point(|l| l.at < reading.at);
        let Some(index) = [next.checked_sub(1), Some(next)]
            .into_iter()
            .flatten()
            .filter(|&i| i < lines.len())
            .min_by_key(|&i| lines[i].at.abs_diff(reading.at))
        else {
            continue;
        };
        let distance = lines[index].at.abs_diff(reading.at);
        if distance <= Duration::from_millis(300)
            && matched[index].is_none_or(|(old, _)| distance < old)
            && !reading.text.trim().is_empty()
        {
            matched[index] = Some((distance, reading));
        }
    }
    let corrections = prefs.corrections.get(&prefs.mode.source());
    lines
        .iter()
        .zip(matched)
        .map(|(line, found)| {
            let mut reading = if let Some(value) = corrections.and_then(|map| map.get(&line.text)) {
                supplied(line, value, None)
            } else if let Some((_, source)) = found
                && mode != Mode::Kana
                && (mode != Mode::Jyutping || source.text.contains(TONES))
            {
                supplied(line, &source.text, Some(source))
            } else {
                match mode {
                    Mode::Romaji | Mode::Kana => japanese(line, mode),
                    Mode::Jyutping => cantonese(line),
                    _ => Reading::default(),
                }
            };
            // An otherwise ambiguous Han line may have supplied Jyutping in Auto.
            if matches!(mode, Mode::Auto | Mode::Jyutping) && prefs.mode != Mode::JyutpingWithTones
            {
                reading.edit_text = hide_tones(&mut reading.text);
                for (_, label) in &mut reading.groups {
                    let _ = hide_tones(label);
                }
            }
            reading
        })
        .collect()
}

fn supplied(line: &LyricsLine, value: &str, source: Option<&LyricsLine>) -> Reading {
    let parts: Vec<_> = if let Some(source) = source.filter(|s| !s.words.is_empty()) {
        source.words.iter().map(|word| word.text.trim()).collect()
    } else {
        value.split_whitespace().collect()
    };
    let groups = if parts.len() == line.words.len() {
        parts.into_iter().map(|part| (1, part.to_owned())).collect()
    } else {
        Vec::new()
    };
    Reading {
        text: value.trim().to_owned(),
        edit_text: None,
        groups,
    }
}

fn is_kana(c: char) -> bool {
    matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ')
}

// A table is decompressed only on first use, off the playback and UI threads.
struct Dictionary {
    rows: Vec<(&'static str, &'static str)>,
    longest: usize,
}

impl Dictionary {
    fn decompress(bytes: &[u8]) -> String {
        let mut text = String::new();
        ZlibDecoder::new(bytes)
            .read_to_string(&mut text)
            .expect("embedded dictionary");
        text
    }

    fn index(text: &'static str) -> Self {
        let rows: Vec<_> = text.lines().filter_map(|s| s.split_once('\t')).collect();
        let longest = rows
            .iter()
            .map(|(key, _)| key.chars().count())
            .max()
            .unwrap_or(1);
        Self { rows, longest }
    }

    fn prefix(&self, text: &str) -> Option<(&'static str, &'static str)> {
        let end = text
            .char_indices()
            .nth(self.longest)
            .map_or(text.len(), |(i, _)| i);
        let mut prefix = &text[..end];
        while let Some(last) = prefix.chars().next_back() {
            if let Ok(i) = self.rows.binary_search_by_key(&prefix, |&(key, _)| key) {
                return Some(self.rows[i]);
            }
            prefix = &prefix[..prefix.len() - last.len_utf8()];
        }
        None
    }
}

static JYUTPING: LazyLock<Dictionary> = LazyLock::new(|| {
    static TABLE: LazyLock<String> =
        LazyLock::new(|| Dictionary::decompress(include_bytes!("../assets/readings/jyutping.z")));
    Dictionary::index(&TABLE)
});

// Strip only tone suffixes on known syllables, preserving years and labels like MP3.
// Return the original for editing so saving a displayed line cannot erase its tones.
fn hide_tones(text: &mut String) -> Option<String> {
    static SYLLABLES: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        JYUTPING
            .rows
            .iter()
            .flat_map(|(_, reading)| reading.split_whitespace())
            .map(|s| s.trim_end_matches(TONES))
            .collect()
    });
    let mut plain = String::new();
    let mut start = 0;
    for (i, _) in text.match_indices(TONES) {
        let syllable = text[..i]
            .rsplit(|c: char| !c.is_ascii_alphabetic())
            .next()?;
        if syllable.is_empty()
            || text.as_bytes().get(i + 1).is_some_and(u8::is_ascii_digit)
            || !SYLLABLES.contains(syllable.to_ascii_lowercase().as_str())
        {
            continue;
        }
        plain.push_str(&text[start..i]);
        start = i + 1;
        if text
            .as_bytes()
            .get(start)
            .is_some_and(u8::is_ascii_alphabetic)
        {
            plain.push(' ');
        }
    }
    if start == 0 {
        return None;
    }
    plain.push_str(&text[start..]);
    Some(std::mem::replace(text, plain))
}

fn cantonese(line: &LyricsLine) -> Reading {
    let mut rest = line.text.as_str();
    let mut units = Vec::new();
    let mut found = false;
    while let Some(first) = rest.chars().next() {
        if let Some((phrase, reading)) = JYUTPING.prefix(rest) {
            found = true;
            for (ch, syllable) in phrase.chars().zip(reading.split_whitespace()) {
                units.push((ch.len_utf8(), syllable.to_owned()));
            }
            rest = &rest[phrase.len()..];
        } else {
            units.push((first.len_utf8(), String::new()));
            rest = &rest[first.len_utf8()..];
        }
    }
    if found {
        align(line, units, " ")
    } else {
        Reading::default()
    }
}

fn japanese(line: &LyricsLine, mode: Mode) -> Reading {
    static TABLE: LazyLock<String> =
        LazyLock::new(|| Dictionary::decompress(include_bytes!("../assets/readings/kana.z")));
    static DICT: LazyLock<Dictionary> = LazyLock::new(|| Dictionary::index(&TABLE));
    let mut rest = line.text.as_str();
    let mut units = Vec::new();
    let mut phrase = String::new();
    let mut boundary = false;
    while let Some(first) = rest.chars().next() {
        let entry = DICT.prefix(rest);
        let (size, kana) = if let Some((word, reading)) = entry {
            (word.len(), reading)
        } else if is_kana(first) {
            // Keep small kana, gemination and vowel length with their syllable.
            let mut size = first.len_utf8();
            for ch in rest[size..].chars() {
                let doubled =
                    matches!(first, 'っ' | 'ッ') && size == first.len_utf8() && is_kana(ch);
                if !(doubled || "ゃゅょぁぃぅぇぉャュョァィゥェォー".contains(ch))
                {
                    break;
                }
                size += ch.len_utf8();
            }
            (size, &rest[..size])
        } else {
            (first.len_utf8(), "")
        };
        let reading = if mode == Mode::Kana {
            kana.to_hiragana_with_opt(Options {
                pass_romaji: true,
                ..Options::default()
            })
        } else {
            kana.to_romaji()
        };
        if !reading.is_empty() {
            if !phrase.is_empty() && (boundary || entry.is_some()) {
                phrase.push(' ');
            }
            phrase.push_str(&reading);
        }
        boundary = entry.is_some() || reading.is_empty();
        units.push((size, reading));
        rest = &rest[size..];
    }
    let mut aligned = align(line, units, "");
    aligned.text = phrase;
    aligned
}

// Intersect lexical and timing boundaries. A kanji compound can have one
// reading over several independently highlighted characters (e.g. 今日).
fn align(line: &LyricsLine, units: Vec<(usize, String)>, separator: &str) -> Reading {
    let mut result = Reading::default();
    let mut end = 0;
    let mut words = line.words.iter();
    let mut timed_end = 0;
    let mut count = 0;
    let mut label = String::new();
    for (size, reading) in units {
        end += size;
        if !reading.is_empty() {
            if !result.text.is_empty() {
                result.text.push_str(separator);
            }
            result.text.push_str(&reading);
            if !label.is_empty() {
                label.push_str(separator);
            }
            label.push_str(&reading);
        }
        while timed_end < end {
            let Some(word) = words.next() else { break };
            timed_end += word.text.len();
            count += 1;
        }
        if timed_end == end {
            result.groups.push((count, std::mem::take(&mut label)));
            count = 0;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use k3_core::CreateProject;

    fn read(raw: &str, mode: Mode, romanization: &str) -> Vec<Reading> {
        render(
            &LyricsTimeline::parse(raw),
            &LyricsTimeline::parse(romanization),
            &Preferences {
                mode,
                ..Preferences::default()
            },
        )
    }

    #[test]
    fn jyutping_supports_both_scripts_without_assuming_every_han_song_is_cantonese() {
        let raw = "[1000,800](1000,300,0)你(1300,500,0)好\n[00:02]愛爱";
        assert_eq!(read(raw, Mode::Auto, "")[0].text, "");
        let rows = read(raw, Mode::Jyutping, "");
        assert_eq!(rows[0].text, "nei hou");
        assert_eq!(rows[0].groups, [(1, "nei".into()), (1, "hou".into())]);
        assert_eq!(rows[1].text, "oi oi");
        let rows = read(raw, Mode::JyutpingWithTones, "");
        assert_eq!(rows[0].text, "nei5 hou2");
        assert_eq!(rows[0].groups, [(1, "nei5".into()), (1, "hou2".into())]);
        assert_eq!(rows[1].text, "oi3 oi3");
    }

    #[test]
    fn auto_hides_only_tone_suffixes_in_local_and_supplied_readings() {
        assert_eq!(read("[00:01]佢", Mode::Auto, "")[0].text, "keoi");
        let raw = "[1000,800](1000,300,0)你(1300,500,0)好\n[00:02]香港";
        let provider =
            "[1000,800](1000,300,0)Nei5(1300,500,0)hou2\n[00:02]hoeng1 gong2, K3 MP3 2026";
        let rows = read(raw, Mode::Auto, provider);
        assert_eq!(rows[0].text, "Nei hou");
        assert_eq!(rows[0].groups, [(1, "Nei".into()), (1, "hou".into())]);
        assert_eq!(rows[1].text, "hoeng gong, K3 MP3 2026");
        assert_eq!(read(raw, Mode::Romaji, provider)[0].text, "Nei5hou2");
    }

    #[test]
    fn jyutping_views_share_existing_corrections_and_keep_tones_for_editing() {
        let lyrics = LyricsTimeline::parse("[00:01]你");
        let mut prefs: Preferences =
            serde_json::from_str(r#"{"mode":"jyutping","corrections":{"jyutping":{"你":"lei5"}}}"#)
                .unwrap();
        let provider = LyricsTimeline::default();
        let rows = render(&lyrics, &provider, &prefs);
        assert_eq!(rows[0].text, "lei");
        assert_eq!(rows[0].edit_text.as_deref(), Some("lei5"));
        prefs.mode = Mode::from_index(3);
        let saved = serde_json::to_string(&prefs).unwrap();
        let reopened: Preferences = serde_json::from_str(&saved).unwrap();
        assert_eq!(render(&lyrics, &provider, &reopened)[0].text, "lei5");
    }

    #[test]
    fn japanese_compounds_span_timed_characters_and_auto_prefers_romaji() {
        let raw = "[1000,800](1000,300,0)花(1300,500,0)火\n[00:02]ネコ";
        let rows = read(raw, Mode::Auto, "");
        assert_eq!(rows[0].groups, [(2, "hanabi".into())]);
        assert_eq!(rows[1].text, "neko");
        let kana = read(raw, Mode::Kana, "[00:01]hanabi");
        assert_eq!(kana[0].text, "はなび");
        assert_eq!(kana[1].text, "ねこ");
        assert_eq!(
            read("[00:01]今日 花火", Mode::Romaji, "")[0].text,
            "kyou hanabi"
        );
    }

    #[test]
    fn missing_provider_lines_do_not_shift_subsequent_readings() {
        let raw = "[00:01]あ\n[00:02]花火\n[3000,800](3000,400,0)今(3400,400,0)日";
        let rows = read(
            raw,
            Mode::Auto,
            "[00:00]credit\n[00:01.10]first\n[00:03.01]kyou",
        );
        assert_eq!(rows[0].text, "first");
        assert_eq!(rows[1].text, "hanabi");
        assert_eq!(rows[2].text, "kyou");
        assert_eq!(rows[2].groups, [] as [(usize, String); 0]);
    }

    #[test]
    fn project_persists_mode_and_corrections_without_rewriting_source() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().join("project");
        let song = sandbox.path().join("demo.mp3");
        let source = sandbox.path().join("demo.lrc");
        let raw = "[00:01]明日";
        fs::write(&song, b"audio").unwrap();
        fs::write(&source, raw).unwrap();
        let project = FileProjectRepository
            .create(CreateProject {
                root: root.clone(),
                song,
                lyrics: Some(source),
                title: None,
            })
            .unwrap();
        let lyrics = LyricsTimeline::parse(raw);
        let command = |change| prepare(&root, &lyrics, change).unwrap().1;
        command(Change::Select(Mode::Romaji));
        command(Change::Correct {
            index: 0,
            value: "asu".into(),
        });
        assert_eq!(command(Change::Load)[0].text, "asu");
        assert!(command(Change::Select(Mode::Off)).is_empty());
        assert!(command(Change::Load).is_empty());
        assert_eq!(command(Change::Select(Mode::Romaji))[0].text, "asu");
        assert_eq!(
            command(Change::Correct {
                index: 0,
                value: String::new()
            })[0]
                .text,
            "ashita"
        );
        assert_eq!(
            fs::read_to_string(project.lyrics().unwrap().resolve(&root)).unwrap(),
            raw
        );
    }
}
