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
use crate::song::points::PointKey;
use crate::song::{LaneKind, SamplerSlot, Song};
use crate::ui::audio_editor::{self, Action, At, AudioEditor, Transport};
use crate::ui::clips::{key_items, range_key};
use crate::ui::popup;
use crate::ui::preview::ClipKey;
use crate::ui::region::{RegionOp, TimeRange};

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

/// Draws the independent bipolar Audio Clip Sampler PITCH dial.
fn pitch_knob(ui: &mut egui::Ui, id: Id, value: &mut f64, range: f64) -> bool {
    let before = *value;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::drag());
    let start_id = id.with("drag_start");
    if response.drag_started() {
        ui.data_mut(|data| data.insert_temp(start_id, *value));
    }
    if response.dragged() {
        let start = ui.data(|data| data.get_temp::<f64>(start_id)).unwrap_or(*value);
        *value = (start - f64::from(response.drag_delta().y) * range / 72.0).clamp(-range, range);
    }
    let painter = ui.painter();
    let center = rect.center();
    painter.circle_filled(center, 13.0, ui.visuals().widgets.inactive.bg_fill);
    painter.circle_stroke(center, 13.0, egui::Stroke::new(1.0, ui.visuals().widgets.inactive.fg_stroke.color));
    let angle = -std::f32::consts::FRAC_PI_2 + (*value as f32 / range as f32) * std::f32::consts::PI * 0.75;
    let end = center + egui::vec2(angle.cos(), angle.sin()) * 9.0;
    painter.line_segment([center, end], egui::Stroke::new(2.0, ui.visuals().text_color()));
    response.on_hover_text(format!("PITCH: {:+.2} semitones", *value));
    *value != before
}


/// Compact rotary control for a normalized sampler parameter.
fn sampler_knob(ui: &mut egui::Ui, label: &str, value: &mut f32) -> (bool, bool) {
    let before = *value;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(48.0, 58.0), egui::Sense::drag());
    let start_id = response.id.with("drag_start");
    if response.drag_started() {
        ui.data_mut(|data| data.insert_temp(start_id, *value));
    }
    if response.dragged() {
        let start = ui.data(|data| data.get_temp::<f32>(start_id)).unwrap_or(*value);
        *value = (start - response.drag_delta().y / 100.0).clamp(0.0, 1.0);
    }
    let center = egui::pos2(rect.center().x, rect.top() + 17.0);
    let painter = ui.painter();
    painter.circle_filled(center, 13.0, ui.visuals().widgets.inactive.bg_fill);
    painter.circle_stroke(center, 13.0, egui::Stroke::new(1.0, ui.visuals().widgets.inactive.fg_stroke.color));
    let angle = -std::f32::consts::FRAC_PI_2 + (*value - 0.5) * std::f32::consts::PI * 1.5;
    painter.line_segment([center, center + egui::vec2(angle.cos(), angle.sin()) * 9.0],
        egui::Stroke::new(2.0, ui.visuals().text_color()));
    painter.text(egui::pos2(rect.center().x, rect.bottom() - 1.0), egui::Align2::CENTER_BOTTOM,
        label, egui::FontId::proportional(10.0), ui.visuals().text_color());
    let final_edit = response.drag_stopped() || (response.changed() && !response.dragged());
    response.on_hover_text(format!("{label}: {:.3}", *value));
    (*value != before, final_edit)
}

fn sampler_slider(ui: &mut egui::Ui, label: &str, value: &mut f32) -> (bool, bool) {
    let response = ui.add(egui::Slider::new(value, 0.0..=1.0).text(label));
    (
        response.changed(),
        response.drag_stopped() || (response.changed() && !response.dragged()),
    )
}

/// The audio clip's sampler settings, alongside Honeydew's waveform and envelope editor.
/// Draws the functional controls Honeydew currently maps to an audio clip's sampler slot.
/// Draws the audio clip sampler controls and returns any destructive sample operation requested.
fn sampler_controls(ui: &mut egui::Ui, slot: &mut SamplerSlot, frames: usize, loop_frames: Option<(u32, u32)>, show_slice_markers: bool) -> (bool, bool, Option<RegionOp>, bool, bool) {
    let (mut changed, mut final_edit, mut sample_op) = (false, false, None);
    let mut import_regions = false;
    let mut show_slice_markers = show_slice_markers;
    egui::ScrollArea::vertical()
        .id_salt("audio_clip_sampler_controls")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("File");
                ui.label(if slot.name.is_empty() { "No sample name" } else { &slot.name });
            });
            ui.separator();

            macro_rules! slider {
                ($ui:expr, $label:expr, $value:expr) => {{
                    let (did_change, is_final) = sampler_slider($ui, $label, $value);
                    changed |= did_change;
                    final_edit |= is_final;
                }};
            }

            ui.columns(3, |columns| {
                columns[0].group(|ui| {
                    ui.strong("Content");
                    ui.label("Sample loaded in this clip");
                    ui.horizontal(|ui| {
                        let has_regions = loop_frames.is_some_and(|(start, end)| end > start);
                        if ui.add_enabled(has_regions, egui::Button::new("Load regions"))
                            .on_hover_text("Import loop points stored in the audio file")
                            .clicked()
                        {
                            import_regions = true;
                        }
                        if ui.selectable_label(show_slice_markers, "Load slice markers").clicked() {
                            show_slice_markers = !show_slice_markers;
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Declicking mode");
                        let mode = match slot.file.declick_mode {
                            1 => "Out only (no bleeding)",
                            2 => "Transient + out",
                            _ => "Off",
                        };
                        egui::ComboBox::from_id_salt("audio_clip_declick_mode")
                            .selected_text(mode)
                            .show_ui(ui, |ui| {
                                for (value, label) in [
                                    (0, "Off"),
                                    (1, "Out only (no bleeding)"),
                                    (2, "Transient + out"),
                                ] {
                                    if ui.selectable_value(&mut slot.file.declick_mode, value, label).changed() {
                                        changed = true;
                                        final_edit = true;
                                    }
                                }
                            });
                    });
                    let mut reverse = slot.file.reverse;
                    if ui.checkbox(&mut reverse, "Reverse playback").changed() {
                        slot.file.reverse = reverse;
                        changed = true;
                        final_edit = true;
                    }
                    let mut overlap = slot.file.overlapping_voices;
                    if ui.checkbox(&mut overlap, "Overlap voices").changed() {
                        slot.file.overlapping_voices = overlap;
                        changed = true;
                        final_edit = true;
                    }
                });
                columns[1].group(|ui| {
                    ui.strong("Time stretching");
                    ui.horizontal(|ui| {
                        ui.label("Mode");
                        let mode = if slot.file.stretch_mode == 0 { "Auto" } else { "e3 generic" };
                        egui::ComboBox::from_id_salt("audio_clip_stretch_mode")
                            .selected_text(mode)
                            .show_ui(ui, |ui| {
                                for (value, label) in [(0_u8, "Auto"), (1_u8, "e3 generic")] {
                                    if ui.selectable_value(&mut slot.file.stretch_mode, value, label).changed() {
                                        changed = true;
                                        final_edit = true;
                                    }
                                }
                            });
                    });
                    ui.horizontal_wrapped(|ui| {
                        let mut pitch = ((slot.file.pitch_semitones as f32 + 48.0) / 96.0).clamp(0.0, 1.0);
                        let (did_change, is_final) = sampler_knob(ui, "PITCH", &mut pitch);
                        if did_change {
                            slot.file.pitch_semitones = f64::from(pitch * 96.0 - 48.0);
                            changed = true;
                        }
                        final_edit |= is_final;
                        let mut ratio = ((slot.file.stretch_ratio as f32 - 0.25) / 3.75).clamp(0.0, 1.0);
                        let (did_change, is_final) = sampler_knob(ui, "MUL", &mut ratio);
                        if did_change {
                            slot.file.stretch_ratio = f64::from(0.25 + ratio * 3.75);
                            changed = true;
                        }
                        final_edit |= is_final;
                    });
                });
                columns[2].group(|ui| {
                    ui.strong("Playback");
                    ui.horizontal_wrapped(|ui| {
                        for (label, index) in [("START", 10), ("LENGTH", 5), ("VOL", 0), ("PAN", 1), ("SPEED", 2)] {
                            let (did_change, is_final) = sampler_knob(ui, label, &mut slot.params[index]);
                            changed |= did_change;
                            final_edit |= is_final;
                        }
                    });
                    let mut mute = slot.params[3] >= 0.5;
                    if ui.checkbox(&mut mute, "Mute").changed() {
                        slot.params[3] = if mute { 1.0 } else { 0.0 };
                        changed = true;
                        final_edit = true;
                    }
                    let mut solo = slot.params[4] >= 0.5;
                    if ui.checkbox(&mut solo, "Solo").changed() {
                        slot.params[4] = if solo { 1.0 } else { 0.0 };
                        changed = true;
                        final_edit = true;
                    }
                    let mut loop_points = slot.file.loop_points;
                    if ui.checkbox(&mut loop_points, "Use loop points").changed() {
                        slot.file.loop_points = loop_points;
                        changed = true;
                        final_edit = true;
                    }
                    let mut ping_pong = slot.file.ping_pong;
                    if ui.checkbox(&mut ping_pong, "Ping-pong loop").changed() {
                        slot.file.ping_pong = ping_pong;
                        changed = true;
                        final_edit = true;
                    }
                    if slot.file.loop_points {
                        ui.horizontal_wrapped(|ui| {
                            let (did_change, is_final) =
                                sampler_knob(ui, "LOOP IN", &mut slot.file.loop_start);
                            if did_change {
                                slot.file.loop_start = slot.file.loop_start.min(slot.file.loop_end - 0.01).max(0.0);
                                changed = true;
                            }
                            final_edit |= is_final;
                            let (did_change, is_final) =
                                sampler_knob(ui, "LOOP OUT", &mut slot.file.loop_end);
                            if did_change {
                                slot.file.loop_end = slot.file.loop_end.max(slot.file.loop_start + 0.01).min(1.0);
                                changed = true;
                            }
                            final_edit |= is_final;
                        });
                    }
                });
            });
            ui.group(|ui| {
                ui.strong("Envelope");
                ui.horizontal(|ui| {
                    slider!(ui, "Attack", &mut slot.params[6]);
                    slider!(ui, "Decay", &mut slot.params[7]);
                    slider!(ui, "Sustain", &mut slot.params[8]);
                    slider!(ui, "Release", &mut slot.params[9]);
                });
            });
            if import_regions
                && let Some((start, end)) = loop_frames
            {
                let frames = frames.max(1) as f32;
                slot.file.loop_start = (start as f32 / frames).clamp(0.0, 0.99);
                slot.file.loop_end = ((end.saturating_add(1)) as f32 / frames)
                    .clamp(slot.file.loop_start + 0.01, 1.0);
                slot.file.loop_points = true;
                changed = true;
                final_edit = true;
            }
            ui.group(|ui| {
                ui.strong("Precomputed effects");
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Remove DC offset").clicked() {
                        sample_op = Some(RegionOp::RemoveDcOffset);
                    }
                    if ui.button("Normalize").clicked() {
                        sample_op = Some(RegionOp::Normalize);
                    }
                    if ui.button("Reverse polarity").clicked() {
                        sample_op = Some(RegionOp::ReversePolarity);
                    }
                    if ui.button("Reverse sample").clicked() {
                        sample_op = Some(RegionOp::Reverse);
                    }
                    if ui.button("Fade stereo").clicked() {
                        sample_op = Some(RegionOp::FadeStereo);
                    }
                    if ui.button("Swap stereo").clicked() {
                        sample_op = Some(RegionOp::SwapStereo);
                    }
                    if ui.button("Fade in").clicked() {
                        sample_op = Some(RegionOp::FadeIn);
                    }
                    if ui.button("Fade out").clicked() {
                        sample_op = Some(RegionOp::FadeOut);
                    }
                });
            });
        });
    (changed, final_edit, sample_op, import_regions, show_slice_markers)
}

/// Draws `channel`'s audio editor in `app.regions.editor`, on the clip it holds for the channel (the app points it at the
/// playlist's current clip, [`super::Slots::follow`], which collapses the editor once that clip is gone).
/// Splits the audio editor into its PITCH strip, sampler panel, and waveform editor.
pub(crate) fn sampler_layout(area: egui::Rect) -> (egui::Rect, egui::Rect, egui::Rect) {
    let pitch_height = 42.0_f32.min(area.height() * 0.2);
    let pitch = egui::Rect::from_min_max(
        area.min,
        egui::pos2(area.right(), area.top() + pitch_height),
    );
    let remaining = egui::Rect::from_min_max(
        egui::pos2(area.left(), pitch.bottom()),
        area.max,
    );
    let sampler_height = (remaining.height() * 0.36)
        .clamp(110.0, 270.0)
        .min(remaining.height() * 0.58);
    let sampler = egui::Rect::from_min_max(
        remaining.min,
        egui::pos2(remaining.right(), remaining.top() + sampler_height),
    );
    let waveform = egui::Rect::from_min_max(
        egui::pos2(remaining.left(), sampler.bottom()),
        remaining.max,
    );
    (pitch, sampler, waveform)
}

pub fn show(state: &mut State, ui: &mut egui::Ui, app: &mut AppCtx, channel: usize) -> Option<Nav> {
    let Some(key) = state.current(app.song, channel) else {
        state.clips.remove(&channel);
        return None;
    };
    let at = (key.channel, key.lane, key.id);
    let clip = &app.song.channels[at.0].lanes[at.1].clips;
    let slot = (clip.iter().find(|c| c.id == at.2)).and_then(|c| c.file.sample.as_deref());
    let sample =
        slot.and_then(|s| (app.audio.samples).waveform(s, &sample_cache::reader(app.files)));
    let transport = Transport {
        tick: app.snapshot.map_or(0, |s| s.transport_tick),
        lead: app.audio.playhead_lead(),
        playing: app.playing,
        armed: app.armed,
        previewing: app.previewing,
        covered: app.covered,
    };
    let (pitch_rect, sampler_rect, editor_rect) = sampler_layout(app.regions.editor);
    let mut root = ui.new_child(
        UiBuilder::new()
            .id(("audio_editor_controls", channel))
            .max_rect(app.regions.editor),
    );
    let mut pitch_ui = root.new_child(
        UiBuilder::new()
            .id(("audio_clip_pitch_controls", channel))
            .max_rect(pitch_rect),
    );
    let mut pitch_changed = false;
    if let Some(slot) = app.song.channels[at.0].lanes[at.1].clips.iter_mut()
        .find(|clip| clip.id == at.2)
        .and_then(|clip| clip.file.sample.as_deref_mut())
    {
        pitch_ui.horizontal(|ui| {
            ui.label("PITCH");
            let range = f64::from(slot.file.clip_pitch_range.clamp(1, 48));
            pitch_changed |= pitch_knob(ui, Id::new(("audio_clip_pitch", at.0, at.1, at.2)),
                &mut slot.file.clip_pitch_semitones, range);
            ui.label(format!("{:+.2} st", slot.file.clip_pitch_semitones));
            ui.separator();
            ui.label("PITCH RANGE");
            egui::ComboBox::from_id_salt(("audio_clip_pitch_range", at.0, at.1, at.2))
                .selected_text(format!("{} semitones", slot.file.clip_pitch_range))
                .show_ui(ui, |ui| {
                    for range in [1_u8, 2, 3, 6, 12, 24, 48] {
                        if ui.selectable_value(&mut slot.file.clip_pitch_range, range, format!("{} semitones", range)).changed() {
                            slot.file.clip_pitch_semitones = slot.file.clip_pitch_semitones
                                .clamp(-f64::from(range), f64::from(range));
                            pitch_changed = true;
                        }
                    }
                });
        });
    }
    if pitch_changed {
        let (tempo, bar_beats) = (app.song.tempo_bpm, app.song.time_sig.bar_beats());
        if let Some(clip) = app.song.channels[at.0].lanes[at.1].clips.iter_mut().find(|clip| clip.id == at.2)
            && let (Some(slot), Some(wave)) = (clip.file.sample.as_deref(), sample.as_ref())
        {
            let pitch = 2.0_f64.powf(slot.file.clip_pitch_semitones.clamp(-48.0, 48.0) / 12.0);
            let speed = honeydew_audio::sample_edit::speed_ratio(slot.params[2]);
            let beats = tempo * wave.data.frames() as f64
                / (f64::from(wave.data.sample_rate) * 60.0 * speed * pitch);
            if beats.is_finite() && beats > 0.0 {
                clip.file.source_len_beats = beats;
                clip.fit_loop(bar_beats);
            }
        }
        app.song_edited(true);
    }
    let mut sampler_ui = root.new_child(
        UiBuilder::new()
            .id(("audio_clip_sampler", channel))
            .max_rect(sampler_rect),
    );
    if let Some(mut slot) = key.clip(app.song).and_then(|clip| clip.file.sample.as_deref().cloned()) {
        let loop_frames = sample.as_ref().and_then(|wave| wave.data.meta.loop_frames);
        let (changed, final_edit, sample_op, regions_loaded, show_slice_markers) =
            sampler_controls(&mut sampler_ui, &mut slot, sample.as_ref().map_or(0, |wave| wave.data.frames()), loop_frames, state.editor.show_slice_markers);
        state.editor.show_slice_markers = show_slice_markers;
        if let Some(op) = sample_op {
            state.request = Some((
                at,
                Action::Region {
                    key: PointKey::Envelope(0),
                    op,
                    range: TimeRange { start: 0, end: u32::MAX },
                    playhead: 0,
                },
            ));
        }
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
    let mut ui = root.new_child(
        UiBuilder::new()
            .id(("audio_editor", channel))
            .max_rect(editor_rect),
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
