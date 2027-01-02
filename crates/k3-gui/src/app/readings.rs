use std::{
    sync::{Arc, Mutex},
    thread,
};

use k3_core::LyricsTimeline;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::{AppData, K3Window, ReadingGroup, ReadingItem, TimedWord, WordGroup, show_error};
use crate::pronunciation::{self, Change, Mode, Reading};

pub(super) fn install(ui: &K3Window, data: &Arc<Mutex<AppData>>) {
    let window = ui.as_weak();
    let state = Arc::clone(data);
    ui.on_select_reading(move |index| {
        if let Some(ui) = window.upgrade() {
            refresh(&ui, &state, Change::Select(Mode::from_index(index)));
        }
    });
    let window = ui.as_weak();
    let state = Arc::clone(data);
    ui.on_correct_reading(move |index, value| {
        if let Some(ui) = window.upgrade()
            && let Ok(index) = usize::try_from(index)
        {
            refresh(
                &ui,
                &state,
                Change::Correct {
                    index,
                    value: value.to_string(),
                },
            );
        }
    });
}

pub(super) fn load(ui: &K3Window, data: &Arc<Mutex<AppData>>) {
    ui.set_reading_mode(0);
    ui.set_reading_busy(false);
    refresh(ui, data, Change::Load);
}

fn refresh(ui: &K3Window, data: &Arc<Mutex<AppData>>, change: Change) {
    let Some((root, generation, lyrics)) = data.lock().ok().and_then(|data| {
        let selected = data.selected_id?;
        let project = data.projects.iter().find(|row| row.id == selected)?;
        Some((
            project.path.clone(),
            data.presented_project_generation,
            data.presented_lyrics.clone()?,
        ))
    }) else {
        return;
    };
    ui.set_reading_busy(true);
    let window = ui.as_weak();
    let data = Arc::clone(data);
    thread::spawn(move || {
        let result = pronunciation::prepare(&root, &lyrics, change);
        let _ = window.upgrade_in_event_loop(move |ui| {
            if !data.lock().is_ok_and(|state| {
                state.presented_project_generation == generation
                    && state
                        .presented_lyrics
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &lyrics))
            }) {
                return;
            }
            ui.set_reading_busy(false);
            match result {
                Ok((mode, readings)) => {
                    ui.set_reading_mode(mode as i32);
                    ui.set_readings(model(readings.into_iter().map(reading_item)));
                    ui.set_edit_reading_index(-1);
                    let index = usize::try_from(ui.get_active_lyric()).unwrap_or_default();
                    set_active_words(&ui, Some(&lyrics), index);
                }
                Err(error) => show_error(&ui, format!("Cannot update pronunciation: {error}")),
            }
        });
    });
}

fn model<T: Clone + 'static>(values: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(values.collect::<Vec<_>>()))
}

fn reading_item(reading: Reading) -> ReadingItem {
    let text = SharedString::from(reading.text);
    ReadingItem {
        edit_text: reading.edit_text.map_or_else(|| text.clone(), Into::into),
        text,
        groups: model(
            reading
                .groups
                .into_iter()
                .map(|(count, label)| ReadingGroup {
                    count: i32::try_from(count).unwrap_or(1),
                    label: label.into(),
                }),
        ),
    }
}

pub(super) fn set_active_words(ui: &K3Window, lyrics: Option<&LyricsTimeline>, index: usize) {
    let Some(line) = lyrics
        .and_then(|lyrics| lyrics.lines().get(index))
        .filter(|line| !line.words.is_empty())
    else {
        ui.set_active_words(ModelRc::default());
        return;
    };
    let groups = ui.get_readings().row_data(index).unwrap_or_default().groups;
    let mut result = Vec::new();
    let mut remaining = line.words.as_slice();
    while !remaining.is_empty() {
        let annotation = groups.row_data(result.len()).unwrap_or_default();
        let count = usize::try_from(annotation.count.max(1))
            .unwrap_or(1)
            .min(remaining.len());
        let (words, rest) = remaining.split_at(count);
        remaining = rest;
        let mut advance = 0.0_f32;
        let timed = model(words.iter().map(|word| {
            let text = SharedString::from(word.text.as_str());
            let width = ui.invoke_measure_word(text.clone());
            advance += width;
            TimedWord {
                advance: width,
                text,
                start: word.at.as_secs_f32(),
                length: word.duration.as_secs_f32(),
            }
        }));
        if !annotation.label.is_empty() {
            advance = advance.max(ui.invoke_measure_reading(annotation.label.clone()) + 6.0);
        }
        result.push(WordGroup {
            advance,
            reading: annotation.label,
            start: words[0].at.as_secs_f32(),
            words: timed,
        });
    }
    ui.set_active_words(ModelRc::new(VecModel::from(result)));
}
