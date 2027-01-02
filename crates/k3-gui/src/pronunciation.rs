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
const SUPERSCRIPTS: [char; 6] = ['¹', '²', '³', '⁴', '⁵', '⁶'];

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Off,
    Jyutping,
    #[serde(rename = "jyutping_with_tones")]
    JyutpingWithTones,
    #[serde(rename = "easy_cantonese")]
    EasyCantonese,
    Romaji,
    Kana,
}

impl Mode {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Off,
            2 => Self::Jyutping,
            3 => Self::JyutpingWithTones,
            4 => Self::EasyCantonese,
            5 => Self::Romaji,
            6 => Self::Kana,
            _ => Self::Auto,
        }
    }

    // Cantonese display styles share the same dictionary and legacy readings.
    fn source(self) -> Self {
        match self {
            Self::JyutpingWithTones | Self::EasyCantonese => Self::Jyutping,
            other => other,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Preferences {
    mode: Mode,
    // Keep readings saved by older builds when switching modes.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    corrections: BTreeMap<Mode, BTreeMap<String, String>>,
}

#[derive(Default)]
pub struct Reading {
    pub text: String,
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
    selection: Option<Mode>,
) -> io::Result<(Mode, Vec<Reading>)> {
    let path = root.join("lyrics/pronunciation.json");
    let saved = optional_text(&path)?;
    let mut prefs = if saved.is_empty() {
        Preferences::default()
    } else {
        serde_json::from_str(&saved)?
    };
    if let Some(mode) = selection {
        prefs.mode = mode;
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
                && (mode != Mode::Jyutping
                    || source.text.contains(TONES)
                    || source.text.contains(SUPERSCRIPTS))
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
            if matches!(mode, Mode::Auto | Mode::Jyutping) {
                reading.text = display_jyutping(&reading.text, prefs.mode);
                for (_, label) in &mut reading.groups {
                    *label = display_jyutping(label, prefs.mode);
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

// Interpret a digit only after a known syllable. Timed readings may run
// together ("jyu4gwo2") or include ordinary numbers and labels like MP3.
fn display_jyutping(mut text: &str, mode: Mode) -> String {
    static SYLLABLES: LazyLock<HashSet<&str>> = LazyLock::new(|| {
        JYUTPING
            .rows
            .iter()
            .flat_map(|(_, reading)| reading.split_whitespace())
            .map(|s| s.trim_end_matches(TONES))
            .collect()
    });
    let mut result = String::with_capacity(text.len());
    while let Some(start) = text.find(|c: char| c.is_ascii_alphabetic()) {
        result.push_str(&text[..start]);
        text = &text[start..];
        let end = text
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(text.len());
        let syllable = &text[..end];
        text = &text[end..];
        let lower = syllable.to_ascii_lowercase();
        if !SYLLABLES.contains(lower.as_str()) {
            result.push_str(syllable);
            continue;
        }
        if mode == Mode::EasyCantonese {
            push_easy_syllable(&mut result, &lower);
        } else {
            result.push_str(syllable);
        }
        if let Some(c) = text.chars().next()
            && let Some(tone) = TONES
                .iter()
                .position(|&t| t == c)
                .or_else(|| SUPERSCRIPTS.iter().position(|&t| t == c))
            && !text[c.len_utf8()..].starts_with(|c: char| c.is_ascii_digit())
        {
            if mode == Mode::JyutpingWithTones {
                result.push(SUPERSCRIPTS[tone]);
            }
            text = &text[c.len_utf8()..];
            if text.starts_with(|c: char| c.is_ascii_alphabetic()) {
                result.push(' ');
            }
        }
    }
    result.push_str(text);
    result
}

// Use Pinyin-friendly initials and keyboard "v" for ü. Keep Cantonese
// vowel length and final consonants distinct, including -p, -t and -k.
fn push_easy_syllable(out: &mut String, syllable: &str) {
    let split = syllable
        .find(['a', 'e', 'i', 'o', 'u', 'y'])
        .unwrap_or(syllable.len());
    let (initial, rhyme) = syllable.split_at(split);
    let front = rhyme.starts_with('i') || rhyme.starts_with("yu");
    out.push_str(match initial {
        "gw" => "gu",
        "kw" => "ku",
        "j" => "y",
        "z" if front => "j",
        "c" if front => "q",
        "s" if front => "x",
        _ => initial,
    });
    if let Some(rest) = rhyme.strip_prefix("yu") {
        out.push('v');
        out.push_str(rest);
    } else {
        out.push_str(rhyme);
    }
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
        assert_eq!(rows[0].text, "nei⁵ hou²");
        assert_eq!(rows[0].groups, [(1, "nei⁵".into()), (1, "hou²".into())]);
        assert_eq!(rows[1].text, "oi³ oi³");
    }

    #[test]
    fn cantonese_styles_follow_timed_words_and_whole_lines() {
        let raw = "[1000,800](1000,300,0)如(1300,500,0)果\n[00:02]如果";
        for (mode, first, second) in [
            (Mode::Jyutping, "jyu", "gwo"),
            (Mode::JyutpingWithTones, "jyu⁴", "gwo²"),
            (Mode::EasyCantonese, "yv", "guo"),
        ] {
            let rows = read(raw, mode, "");
            assert_eq!(rows[0].text, format!("{first} {second}"));
            assert_eq!(rows[0].groups, [(1, first.into()), (1, second.into())]);
            assert_eq!(rows[1].text, rows[0].text);
            assert_eq!(rows[1].groups, [] as [(usize, String); 0]);
        }
    }

    #[test]
    fn easy_cantonese_converts_syllables_without_rewriting_other_words() {
        let raw = "[1000,800](1000,300,0)如(1300,500,0)果\n[00:02]例";
        let provider = "[1000,800](1000,300,0)jyu4(1300,500,0)gwo2\n[00:02]kwong2 jing1 zi6 cing4 syut3 jyun4, Jazz MP3";
        let rows = read(raw, Mode::EasyCantonese, provider);
        assert_eq!(rows[0].text, "yv guo");
        assert_eq!(rows[0].groups, [(1, "yv".into()), (1, "guo".into())]);
        assert_eq!(rows[1].text, "kuong ying ji qing xvt yvn, Jazz MP3");
    }

    #[test]
    fn only_syllable_tones_become_superscripts() {
        let provider = "[00:01]si1 si2 si3 si4 si5 si6, K3 MP3 2026 si12\n[00:02]jyu⁴gwo²";
        let raw = "[00:01]例\n[00:02]如果";
        let rows = read(raw, Mode::JyutpingWithTones, provider);
        assert_eq!(rows[0].text, "si¹ si² si³ si⁴ si⁵ si⁶, K3 MP3 2026 si12");
        assert_eq!(rows[1].text, "jyu⁴ gwo²");
        assert_eq!(read(raw, Mode::Jyutping, provider)[1].text, "jyu gwo");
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
    fn cantonese_styles_preserve_legacy_readings() {
        let lyrics = LyricsTimeline::parse("[00:01]你");
        let mut prefs: Preferences =
            serde_json::from_str(r#"{"mode":"jyutping","corrections":{"jyutping":{"你":"lei5"}}}"#)
                .unwrap();
        let provider = LyricsTimeline::default();
        let rows = render(&lyrics, &provider, &prefs);
        assert_eq!(rows[0].text, "lei");
        prefs.mode = Mode::from_index(4);
        assert_eq!(render(&lyrics, &provider, &prefs)[0].text, "lei");
        prefs.mode = Mode::from_index(3);
        let saved = serde_json::to_string(&prefs).unwrap();
        let reopened: Preferences = serde_json::from_str(&saved).unwrap();
        assert_eq!(render(&lyrics, &provider, &reopened)[0].text, "lei⁵");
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
    fn project_persists_only_the_selected_mode_and_leaves_lyrics_intact() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().join("project");
        let song = sandbox.path().join("demo.mp3");
        let source = sandbox.path().join("demo.lrc");
        let raw = "[00:01]如果";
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
        let command = |mode| prepare(&root, &lyrics, mode).unwrap().1;
        command(Some(Mode::EasyCantonese));
        assert_eq!(command(None)[0].text, "yv guo");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &fs::read(root.join("lyrics/pronunciation.json")).unwrap()
            )
            .unwrap(),
            serde_json::json!({"mode":"easy_cantonese"})
        );
        assert!(command(Some(Mode::Off)).is_empty());
        assert!(command(None).is_empty());
        assert_eq!(command(Some(Mode::JyutpingWithTones))[0].text, "jyu⁴ gwo²");
        assert_eq!(
            fs::read_to_string(project.lyrics().unwrap().resolve(&root)).unwrap(),
            raw
        );
    }
}
