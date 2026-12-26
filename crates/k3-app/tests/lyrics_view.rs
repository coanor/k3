use std::time::Duration;

use k3_app::{LyricCountdown, lyric_countdown, lyric_cue, lyric_window};
use k3_core::LyricsTimeline;

#[test]
fn lyric_window_keeps_more_upcoming_lines_visible() {
    let timeline = LyricsTimeline::parse(
        "[00:00.000]0\n[00:01.000]1\n[00:02.000]2\n[00:03.000]3\n[00:04.000]4\n[00:05.000]5\n[00:06.000]6\n[00:07.000]7",
    );

    let window = lyric_window(&timeline, Duration::from_millis(3_500), 5);

    assert_eq!(window.range, 2..7);
    assert_eq!(window.current, Some(3));
}

#[test]
fn lyric_countdown_cues_only_the_final_three_seconds() {
    let timeline = LyricsTimeline::parse("[00:02.000]first\n[00:07.000]second");

    assert_eq!(
        lyric_countdown(&timeline, Duration::ZERO),
        Some(LyricCountdown {
            index: 0,
            seconds: 2,
        })
    );
    assert_eq!(
        lyric_countdown(&timeline, Duration::from_millis(4_001)),
        Some(LyricCountdown {
            index: 1,
            seconds: 3,
        })
    );
    assert_eq!(
        lyric_countdown(&timeline, Duration::from_millis(6_001)),
        Some(LyricCountdown {
            index: 1,
            seconds: 1,
        })
    );
    assert_eq!(lyric_countdown(&timeline, Duration::from_secs(7)), None);
}

#[test]
fn lyric_countdown_ignores_rapid_lyrics() {
    let timeline = LyricsTimeline::parse("[00:02.000]fast\n[00:02.900]lyrics");

    assert_eq!(
        lyric_countdown(&timeline, Duration::from_millis(2_100)),
        None
    );
}

#[test]
fn preview_leads_the_countdown_without_changing_lyric_timestamps() {
    let timeline = LyricsTimeline::parse("[00:01]first\n[00:11]second");
    let cue = |ms, lead| {
        let cue = lyric_cue(
            &timeline,
            Duration::from_millis(ms),
            Duration::from_secs(lead),
        )
        .unwrap();
        (cue.index, cue.countdown_seconds)
    };
    assert_eq!(cue(4_999, 6), (0, 0));
    assert_eq!(cue(5_000, 6), (1, 0));
    assert_eq!(cue(7_999, 6), (1, 0));
    assert_eq!(cue(8_000, 6), (1, 3));
    assert_eq!(cue(9_000, 6), (1, 2));
    assert_eq!(cue(10_000, 6), (1, 1));
    assert_eq!(cue(11_000, 6), (1, 0));
    assert_eq!(cue(8_999, 2), (0, 0));
    assert_eq!(cue(9_000, 2), (1, 2));
    assert_eq!(timeline.active_index(Duration::from_secs(9), 0), Some(0));
}

#[test]
fn short_intervals_count_down_on_exact_song_boundaries() {
    let timeline = LyricsTimeline::parse("[00:01]first\n[00:03.40]second\n[00:04]third");
    let cue = |ms| {
        let cue = lyric_cue(&timeline, Duration::from_millis(ms), Duration::from_secs(6)).unwrap();
        (cue.index, cue.countdown_seconds)
    };
    assert_eq!(cue(1_000), (1, 3));
    assert_eq!(cue(1_399), (1, 3));
    assert_eq!(cue(1_400), (1, 2));
    assert_eq!(cue(2_400), (1, 1));
    assert_eq!(cue(3_400), (1, 0));
    assert_eq!(cue(4_000), (2, 0));
}

#[test]
fn blank_markers_do_not_interrupt_a_preview_and_zero_disables_it() {
    let timeline = LyricsTimeline::parse("[00:01]first\n[00:09.8]  \n[00:10]second");
    for ms in [9_700, 9_800] {
        let cue = lyric_cue(&timeline, Duration::from_millis(ms), Duration::from_secs(6)).unwrap();
        assert_eq!((cue.index, cue.countdown_seconds), (2, 1));
    }
    let cue = lyric_cue(&timeline, Duration::from_secs(9), Duration::ZERO).unwrap();
    assert_eq!((cue.index, cue.countdown_seconds), (0, 0));
    assert_eq!(
        lyric_cue(&timeline, Duration::from_millis(9_900), Duration::ZERO),
        None
    );
}
