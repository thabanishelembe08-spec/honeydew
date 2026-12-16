//! The audio clip editor view: the clip of an audio lane in the editor area. It opens on a clip's `Edit` or on an audio
//! channel's `Edit`, has `Undo` and `Preview`, and goes back to the playlist once its clip is gone. [`AudioEditor`]
//! draws and edits it; its edits go through the funnel, one undo step each, but a region op goes to the app
//! ([`State::request`]), which saves the edited sample first. The clip's sample comes from the app's sample cache,
//! decoded on first sight.

use std::collections::HashMap;

use eframe::egui::{self, Id, Pos2, UiBuilder};
use honeydew_audio::analysis::key;

use super::{AppCtx, Nav, held_clip};
use crate::sample_cache;
use crate::song::{LaneKind, SamplerSlot, Song};
use crate::ui::audio_editor::{self, Action, At, AudioEditor, Transport};
use crate::ui::clips::{key_items, range_key};
use crate::ui::popup;
use crate::ui::preview::ClipKey;
use crate::ui::region::RegionOp;

/// What the audio editor keeps between frames.
#[derive(Default)]
pub struct State {
    /// Each channel's current audio lane and clip id, by channel index (the app re-keys them when channels or tracks
    /// move, `app/tracks.rs`).
    pub(crate) clips: HashMap<usize, (usize, u32)>,
    /// The editor: its lane, snap, views and gestures.
    pub(crate) editor: AudioEditor,
    /// A region op for the app (`app/audio_edit.rs`): its envelope part and its audio part are one edit, made once the
    /// edited sample is saved.
    pub(crate) request: Option<(At, Action)>,
    /// The name the `New sample name` dialog's `SAVE` gave, for the app.
    pub(crate) named: Option<String>,
    /// A Honeydew addition (#162, #206): the key the region menu's `Detect key` found for the range, shown here until closed.
    pub(crate) key: Option<(Pos2, Option<key::Estimate>)>,
}

impl State {
    /// The clip `channel`'s editor edits, while it is an audio clip.
    pub fn current(&self, song: &Song, channel: usize) -> Option<ClipKey> {
        held_clip(song, channel, self.clips.get(&channel), LaneKind::Audio)
    }
}

/// Draws `channel`'s audio editor in `app.regions.editor`, on the clip it holds for the channel (the app points it at the
/// playlist's current clip, [`super::Slots::follow`], which collapses the editor once that clip is gone).

fn sampler_slider(ui: &mut egui::Ui, label: &str, value: &mut f32) -> (bool, bool) {
    let response = ui.add(egui::Slider::new(value, 0.0..=1.0).text(label));
    (
        response.changed(),
        response.drag_stopped() || (response.changed() && !response.dragged()),
    )
}

/// The audio clip's desktop-style sampler controls, alongside Honeydew's waveform/envelope editor.
/// Returns (changed, final edit); edits are applied to the clip slot by the caller.
fn sampler_controls(ui: &mut egui::Ui, slot: &mut SamplerSlot) -> (bool, bool) {
    let (mut changed, mut final_edit) = (false, false);
    egui::ScrollArea::vertical()
        .id_salt("audio_clip_sampler_controls")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("AUDIO CLIP SAMPLER");
                ui.separator();
                ui.label(if slot.name.is_empty() { "No sample name" } else { &slot.name });
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("CONTENT");
                ui.label("Playback and source controls");
                ui.separator();
                ui.label("TIME STRETCHING");
                ui.separator();
                ui.label("SAMPLE ENVELOPE");
            });
            ui.separator();

            macro_rules! slider {
                ($ui:expr, $label:expr, $value:expr) => {{
                    let (did_change, is_final) = sampler_slider($ui, $label, $value);
                    changed |= did_change;
                    final_edit |= is_final;
                }};
            }
            egui::Grid::new("audio_clip_sampler_grid")
                .num_columns(3)
                .spacing([12.0, 3.0])
                .show(ui, |ui| {
                    slider!(ui, "Volume", &mut slot.params[0]);
                    slider!(ui, "Pan", &mut slot.params[1]);
                    slider!(ui, "Speed", &mut slot.params[2]);
                    ui.end_row();

                    let mut mute = slot.params[3] >= 0.5;
                    let response = ui.checkbox(&mut mute, "Mute");
                    if response.changed() {
                        slot.params[3] = if mute { 1.0 } else { 0.0 };
                        changed = true;
                        final_edit = true;
                    }
                    let mut solo = slot.params[4] >= 0.5;
                    let response = ui.checkbox(&mut solo, "Solo");
                    if response.changed() {
                        slot.params[4] = if solo { 1.0 } else { 0.0 };
                        changed = true;
                        final_edit = true;
                    }
                    slider!(ui, "Length", &mut slot.params[5]);
                    ui.end_row();

                    slider!(ui, "Attack", &mut slot.params[6]);
                    slider!(ui, "Decay", &mut slot.params[7]);
                    slider!(ui, "Sustain", &mut slot.params[8]);
                    ui.end_row();

                    slider!(ui, "Release", &mut slot.params[9]);
                    slider!(ui, "Start offset", &mut slot.params[10]);
                    let mut reverse = slot.file.reverse;
                    let response = ui.checkbox(&mut reverse, "Reverse");
                    if response.changed() {
                        slot.file.reverse = reverse;
                        changed = true;
                        final_edit = true;
                    }
                    ui.end_row();

                    let mut sync = slot.file.stretch_mode != 0;
                    let response = ui.checkbox(&mut sync, "Time stretch / Sync");
                    if response.changed() {
                        slot.file.stretch_mode = u8::from(sync);
                        changed = true;
                        final_edit = true;
                    }
                    let mut pitch = slot.file.pitch_semitones as f32;
                    let response = ui.add(egui::Slider::new(&mut pitch, -48.0..=48.0).text("Pitch (semitones)"));
                    if response.changed() {
                        slot.file.pitch_semitones = f64::from(pitch);
                        changed = true;
                        final_edit |= !response.dragged() || response.drag_stopped();
                    }
                    let mut ratio = slot.file.stretch_ratio as f32;
                    let response = ui.add(egui::Slider::new(&mut ratio, 0.25..=4.0).text("Stretch ratio"));
                    if response.changed() {
                        slot.file.stretch_ratio = f64::from(ratio);
                        changed = true;
                        final_edit |= !response.dragged() || response.drag_stopped();
                    }
                    ui.end_row();
                });
            ui.horizontal_wrapped(|ui| {
                let mut overlap = slot.file.overlapping_voices;
                if ui.checkbox(&mut overlap, "Allow overlapping voices").changed() {
                    slot.file.overlapping_voices = overlap;
                    changed = true;
                    final_edit = true;
                }
                ui.label("Waveform region operations, fades and envelope editing are below.");
            });
        });
    (changed, final_edit)
}

pub fn show(state: &mut State, ui: &mut egui::Ui, app: &mut AppCtx, channel: usize) -> Option<Nav> {
    let Some(key) = state.current(app.song, channel) else {
        state.clips.remove(&channel);
        return None;
    };
    let at = (key.channel, key.lane, key.id);
    let slot = key.clip(app.song).and_then(|clip| clip.file.sample.as_deref().cloned());
    let sample =
        slot.as_ref().and_then(|s| (app.audio.samples).waveform(s, &sample_cache::reader(app.files)));
    let transport = Transport {
        tick: app.snapshot.map_or(0, |s| s.transport_tick),
        lead: app.audio.playhead_lead(),
        playing: app.playing,
        armed: app.armed,
        previewing: app.previewing,
        covered: app.covered,
    };
    let editor_area = app.regions.editor;
    let sampler_height = (editor_area.height() * 0.4)
        .clamp(120.0, 320.0)
        .min(editor_area.height() * 0.6);
    let sampler_rect = egui::Rect::from_min_max(
        editor_area.min,
        egui::pos2(editor_area.right(), editor_area.top() + sampler_height),
    );
    let wave_rect = egui::Rect::from_min_max(
        egui::pos2(editor_area.left(), sampler_rect.bottom()),
        editor_area.max,
    );
    let mut sampler_ui = ui.new_child(
        UiBuilder::new()
            .id(("audio_clip_sampler", channel))
            .max_rect(sampler_rect),
    );
    if let Some(mut slot) = slot {
        let (changed, final_edit) = sampler_controls(&mut sampler_ui, &mut slot);
        if changed {
            if let Some(clip) = app.song.channels.get_mut(at.0)
                .and_then(|channel| channel.lanes.get_mut(at.1))
                .and_then(|lane| lane.clips.iter_mut().find(|clip| clip.id == at.2))
            {
                clip.file.sample = Some(Box::new(slot));
                app.song_edited(final_edit);
            }
        } else if final_edit {
            app.song_edited(true);
        }
    } else {
        sampler_ui.label("AUDIO CLIP SAMPLER  •  Load a sample from the playlist clip controls.");
    }
    let mut ui = ui.new_child(
        UiBuilder::new()
            .id(("audio_editor", channel))
            .max_rect(wave_rect),
    );
    // The grid size is an app setting (#53): the snap menu's pick is saved with the settings.
    state.editor.snap.size = app.settings.grid_size;
    let actions = (state.editor).show(&mut ui, &app.cx, app.song, at, sample.as_ref(), transport);
    app.settings.grid_size = state.editor.snap.size;
    for action in actions {
        match action {
            Action::SetPlayhead(tick) => app.set_playhead(tick),
            Action::Play => app.play(),
            Action::Seek(tick) => app.seek = Some(tick),
            Action::Copied => app.files.flash(crate::ui::clips::COPIED),
            // It edits nothing: its page shows where it was picked.
            Action::Region {
                op: RegionOp::DetectKey,
                range,
                ..
            } => {
                let at = (ui.ctx().pointer_latest_pos()).unwrap_or(app.regions.editor.center());
                let clip = key.clip(app.song);
                let tempo = app.song.tempo_bpm;
                let found = clip
                    .and_then(|c| range_key(&mut app.audio.samples, app.files, c, tempo, range));
                state.key = Some((at, found));
            }
            // Its envelope part waits for its audio part: the app makes both, after the save.
            Action::Region { .. } => state.request = Some((at, action)),
            action => {
                if audio_editor::apply(app.song, at, &action) {
                    app.song_edited(true);
                }
            }
        }
    }
    if let Some((at, found)) = state.key {
        let items = key_items::<()>("Selection", found);
        let ctx = ui.ctx();
        if popup::show(
            ctx,
            Id::new("audio_key"),
            at,
            app.regions.screen,
            &items,
            &app.cx,
        )
        .close
        {
            state.key = None;
            ctx.request_repaint();
        }
    }
    None
}
