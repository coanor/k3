use std::time::Duration;

/// A timed syllable, character or word from a YRC line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricWord {
    pub at: Duration,
    pub duration: Duration,
    pub text: String,
}

/// One timestamped lyric line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricsLine {
    /// Position of the lyric in the song.
    pub at: Duration,
    /// Text displayed at this position.
    pub text: String,
    /// Empty for line-timed LRC.
    pub words: Vec<LyricWord>,
    order: usize,
}

/// Parsed LRC or YRC lyrics ordered by playback position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LyricsTimeline {
    lines: Vec<LyricsLine>,
}

impl LyricsTimeline {
    /// Parses timestamped lines from LRC or YRC text.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut lines = Vec::new();
        let mut order = 0;

        for input_line in input.trim_start_matches('\u{feff}').lines() {
            if let Some(line) = parse_yrc_line(input_line, order) {
                lines.push(line);
                order += 1;
                continue;
            }
            let (timestamps, text) = timestamps_and_text(input_line);
            for at in timestamps {
                lines.push(LyricsLine {
                    at,
                    text: text.to_owned(),
                    words: Vec::new(),
                    order,
                });
                order += 1;
            }
        }

        lines.sort_by_key(|line| (line.at, line.order));
        Self { lines }
    }

    /// Returns every parsed line in playback order.
    #[must_use]
    pub fn lines(&self) -> &[LyricsLine] {
        &self.lines
    }

    /// Returns the lyric active at `position` after applying a signed offset.
    #[must_use]
    pub fn line_at(&self, position: Duration, offset_ms: i64) -> Option<&LyricsLine> {
        self.active_index(position, offset_ms)
            .map(|index| &self.lines[index])
    }

    /// Returns the index of the lyric active at `position` after a signed offset.
    #[must_use]
    pub fn active_index(&self, position: Duration, offset_ms: i64) -> Option<usize> {
        let adjusted_ms =
            i128::try_from(position.as_millis()).unwrap_or(i128::MAX) + i128::from(offset_ms);
        if adjusted_ms < 0 {
            return None;
        }
        let adjusted = Duration::from_millis(u64::try_from(adjusted_ms).unwrap_or(u64::MAX));

        self.lines
            .partition_point(|line| line.at <= adjusted)
            .checked_sub(1)
    }
}

// YRC uses absolute milliseconds for both line and word timestamps.
// Only numeric triples start words. Literal parentheses belong to the text.
fn parse_yrc_line(line: &str, order: usize) -> Option<LyricsLine> {
    let (header, body) = line.strip_prefix('[')?.split_once(']')?;
    let (start, length) = header.split_once(',')?;
    let at = Duration::from_millis(start.parse().ok()?);
    length.parse::<u64>().ok()?;

    let mut markers = body
        .match_indices('(')
        .filter_map(|(offset, _)| {
            let rest = &body[offset + 1..];
            let end = rest.find(['(', ')'])?;
            if rest.as_bytes()[end] != b')' {
                return None;
            }
            let timing = &rest[..end];
            let mut fields = timing.split(',');
            let start = fields.next()?.parse::<u64>().ok()?;
            let duration = fields.next()?.parse::<u64>().ok()?;
            fields.next()?.parse::<i32>().ok()?;
            if fields.next().is_some() {
                return None;
            }
            Some((offset, offset + timing.len() + 2, start, duration))
        })
        .peekable();
    if markers.peek()?.0 != 0 {
        return None;
    }
    let mut text = String::new();
    let mut words = Vec::new();
    while let Some((_, from, start, duration)) = markers.next() {
        let end = markers.peek().map_or(body.len(), |marker| marker.0);
        let word = &body[from..end];
        if !word.is_empty() {
            text.push_str(word);
            words.push(LyricWord {
                at: Duration::from_millis(start),
                duration: Duration::from_millis(duration),
                text: word.to_owned(),
            });
        }
    }
    if text.trim().is_empty() {
        return None;
    }
    Some(LyricsLine {
        at,
        text,
        words,
        order,
    })
}

fn timestamps_and_text(line: &str) -> (Vec<Duration>, &str) {
    let mut rest = line;
    let mut timestamps = Vec::new();

    while let Some(after_open) = rest.strip_prefix('[') {
        let Some(close) = after_open.find(']') else {
            break;
        };
        let token = &after_open[..close];
        let Some(timestamp) = parse_timestamp(token) else {
            break;
        };
        timestamps.push(timestamp);
        rest = &after_open[close + 1..];
    }

    (timestamps, rest)
}

fn parse_timestamp(token: &str) -> Option<Duration> {
    let (minutes, seconds) = token.split_once(':')?;
    let minutes = minutes.parse::<u64>().ok()?;
    let (seconds, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let seconds = seconds.parse::<u64>().ok()?;
    if seconds >= 60 {
        return None;
    }

    let millis = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<u64>().ok()? * 100,
        2 => fraction.parse::<u64>().ok()? * 10,
        3 => fraction.parse::<u64>().ok()?,
        _ => return None,
    };
    Some(Duration::from_millis(
        minutes * 60_000 + seconds * 1_000 + millis,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yrc_uses_absolute_times_and_preserves_literal_text() {
        let timeline = LyricsTimeline::parse(
            "{\"t\":0,\"c\":[]}\n[2000,1600](2100,250,0)甲(2350,1200,0)乙 (A)\n[00:01.00]Intro",
        );
        assert_eq!(timeline.lines()[0].words, []);
        let line = timeline.line_at(Duration::from_millis(2200), 0).unwrap();
        assert_eq!(line.at, Duration::from_secs(2));
        assert_eq!(line.text, "甲乙 (A)");
        assert_eq!(line.words.len(), 2);
        assert_eq!(line.words[1].at, Duration::from_millis(2350));
        assert_eq!(line.words[1].duration, Duration::from_millis(1200));
        assert_eq!(line.words[1].text, "乙 (A)");
    }

    #[test]
    fn invalid_or_empty_yrc_does_not_replace_lrc() {
        let timeline = LyricsTimeline::parse(
            "[4,10]bad\n[5,10](5,x,0)bad\n[6,10](6,10,0)  \n[00:02.00][00:03.00]OK",
        );
        assert_eq!(timeline.lines().len(), 2);
        assert!(
            timeline
                .lines()
                .iter()
                .all(|line| line.words.is_empty() && line.text == "OK")
        );
    }
}
