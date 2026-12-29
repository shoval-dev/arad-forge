// SPDX-License-Identifier: GPL-3.0-only
//! On-demand background decoding and a single audio transport for the active entry.

use crate::core::media::audio::{DecodedAudio, decode_audio_while};
#[cfg(any(windows, target_os = "linux"))]
use crate::service::audio::AudioPlayer;
use crate::service::prefs::DEFAULT_PREVIEW_VOLUME;
use crate::ui::shell::AradForgeApp;
use cpui::{Align, IconName, Side, Style, Ui};
use std::sync::{Arc, Weak, mpsc};
use std::time::Duration;

type DecodeResult = Result<Arc<DecodedAudio>, String>;

struct DecodeTask {
    active: Weak<()>,
    result: mpsc::Receiver<DecodeResult>,
}

#[cfg(any(windows, target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Playback {
    Stopped,
    Playing,
    // The device is paused; only a normal slider release should restart it.
    Dragging,
    Paused { edited: bool },
    // Only a pause caused by silence may resume on its own.
    Muted { edited: bool },
}

struct Transport {
    volume: u32,
    muted: bool,
    looping: bool,
    position: f64,
    ignore_held_slider: bool,
    #[cfg(any(windows, target_os = "linux", test))]
    playback: Playback,
    #[cfg(any(windows, target_os = "linux", test))]
    queued_gain: u32,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            volume: DEFAULT_PREVIEW_VOLUME,
            muted: false,
            looping: false,
            position: 0.0,
            ignore_held_slider: false,
            #[cfg(any(windows, target_os = "linux", test))]
            playback: Playback::Stopped,
            #[cfg(any(windows, target_os = "linux", test))]
            queued_gain: 0,
        }
    }
}

impl Transport {
    fn gain(&self) -> u32 {
        if self.muted { 0 } else { self.volume.min(100) }
    }
}

#[cfg(any(windows, target_os = "linux", test))]
pub(super) trait Output {
    fn check_device(&self) -> Result<(), String> {
        Ok(())
    }
    fn position(&self) -> f64;
    fn play_from(&mut self, position: f64, volume: u32) -> Result<(), String>;
    fn pause(&mut self) -> Result<(), String>;
    fn resume(&mut self) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
}

#[cfg(any(windows, target_os = "linux"))]
impl Output for AudioPlayer {
    #[cfg(target_os = "linux")]
    fn check_device(&self) -> Result<(), String> {
        AudioPlayer::check_device(self)
    }
    fn position(&self) -> f64 {
        self.position()
    }
    fn play_from(&mut self, position: f64, volume: u32) -> Result<(), String> {
        self.play_from(position, volume)
    }
    fn pause(&mut self) -> Result<(), String> {
        self.pause()
    }
    fn resume(&mut self) -> Result<(), String> {
        self.resume()
    }
    fn stop(&mut self) -> Result<(), String> {
        self.stop()
    }
}

#[cfg(any(windows, target_os = "linux", test))]
impl Transport {
    // The device owns the cursor only while running. Once paused, its queued
    // PCM may no longer match either slider, including the baked-in gain.
    fn poll(&mut self, player: &impl Output, duration: f64) {
        if self.playback == Playback::Playing {
            self.position = player.position();
            if self.position >= duration {
                self.position = duration;
                self.playback = Playback::Stopped;
            }
        }
    }

    fn tick(&mut self, player: &mut impl Output, duration: f64) -> Result<(), String> {
        // An asynchronous worker failure freezes the cursor short of the end.
        // Surface it once instead of polling forever or looping a failed voice.
        if let Err(error) = player.check_device() {
            self.playback = Playback::Stopped;
            return Err(error);
        }
        let was_playing = self.playback == Playback::Playing;
        if was_playing && self.queued_gain != self.gain() {
            // Freeze before reading the cursor. Silent PCM would keep advancing
            // and could reach the end while the user expects to resume.
            if let Err(error) = self.pause(player, duration) {
                // Do not keep playing at the old gain behind a muted UI, or
                // retry every frame. Explicit Play can retry from the last cursor.
                self.poll(player, duration);
                self.playback = Playback::Stopped;
                let _ = player.stop();
                return Err(error);
            }
            if matches!(self.playback, Playback::Paused { .. }) {
                self.play(player, duration)?;
            }
        } else if let Playback::Muted { edited } = self.playback
            && self.gain() != 0
        {
            // A device failure should require an explicit retry, not one per frame.
            self.playback = Playback::Paused { edited };
            self.play(player, duration)?;
        } else {
            self.poll(player, duration);
        }
        if was_playing && self.playback == Playback::Stopped && self.looping && duration > 0. {
            self.play(player, duration)?;
        }
        Ok(())
    }

    fn cancel_drag(&mut self) {
        if self.playback == Playback::Dragging {
            self.ignore_held_slider = true;
            self.playback = Playback::Paused { edited: true };
        }
    }

    fn pause(&mut self, player: &mut impl Output, duration: f64) -> Result<(), String> {
        self.cancel_drag();
        if let Playback::Muted { edited } = self.playback {
            self.playback = Playback::Paused { edited };
        }
        if self.playback == Playback::Playing {
            player.pause()?;
            self.poll(player, duration);
            if self.playback == Playback::Playing {
                self.playback = Playback::Paused { edited: false };
            }
        }
        Ok(())
    }

    fn stop(&mut self, player: &mut impl Output) -> Result<(), String> {
        self.cancel_drag();
        if matches!(self.playback, Playback::Muted { .. }) {
            // A stop must revoke auto-resume even if the device rejects reset.
            self.playback = Playback::Paused { edited: true };
        }
        player.stop()?;
        self.playback = Playback::Stopped;
        self.position = 0.0;
        Ok(())
    }

    fn play(&mut self, player: &mut impl Output, duration: f64) -> Result<(), String> {
        let edited = match self.playback {
            Playback::Playing | Playback::Dragging | Playback::Muted { .. } => return Ok(()),
            Playback::Paused { edited } => edited,
            Playback::Stopped => true,
        };
        let gain = self.gain();
        if gain == 0 {
            self.playback = Playback::Muted { edited };
            return Ok(());
        }
        if !edited && self.queued_gain == gain {
            player.resume()?;
        } else {
            let start = if self.position >= duration {
                0.0
            } else {
                self.position
            };
            // play_from can discard the old queue even if submission fails.
            self.queued_gain = 0;
            player.play_from(start, gain)?;
            self.queued_gain = gain;
            self.position = start;
        }
        self.playback = Playback::Playing;
        Ok(())
    }

    // Seeking suspends playback while the cursor is held. Volume edits never
    // enter this state: a drag only commits one gain change on release.
    fn seek_input(
        &mut self,
        player: &mut impl Output,
        duration: f64,
        previous: f64,
        held: bool,
        cancelled: bool,
    ) -> Result<(), String> {
        if cancelled {
            self.position = previous;
            self.cancel_drag();
        } else if held && matches!(self.playback, Playback::Playing | Playback::Muted { .. }) {
            // Muted output is already paused. In both cases only release can
            // commit a seek to the end, not a transient drag over the last frame.
            if self.playback == Playback::Playing
                && let Err(error) = player.pause()
            {
                self.position = previous;
                return Err(error);
            }
            self.playback = Playback::Dragging;
        } else if !held || self.playback != Playback::Dragging {
            self.seek_changed(player, duration)?;
        }
        Ok(())
    }

    fn seek_changed(&mut self, player: &mut impl Output, duration: f64) -> Result<(), String> {
        match &mut self.playback {
            Playback::Stopped => {}
            Playback::Paused { edited } => *edited = true,
            Playback::Muted { edited } if self.position < duration => *edited = true,
            Playback::Playing | Playback::Dragging | Playback::Muted { .. } => {
                // Seeking to the end is not an explicit replay from zero.
                if self.position >= duration {
                    if let Err(error) = self.stop(player) {
                        self.poll(player, duration);
                        return Err(error);
                    }
                    self.position = duration;
                } else {
                    // play_from can clear the old queue before failing.
                    self.playback = Playback::Stopped;
                    self.play(player, duration)?;
                }
            }
        }
        Ok(())
    }
}

/// One member of a script sound group. Use the same cursor and gain rules as
/// the audio tab; finishing one member must not restart it with the others.
#[cfg(any(windows, target_os = "linux", test))]
pub(super) struct SoundVoice<P> {
    player: P,
    duration: f64,
    transport: Transport,
}

#[cfg(any(windows, target_os = "linux", test))]
impl<P: Output> SoundVoice<P> {
    pub(super) fn start(mut player: P, duration: f64, volume: u32) -> Result<Self, String> {
        let mut transport = Transport {
            volume,
            ..Default::default()
        };
        transport.play(&mut player, duration)?;
        Ok(Self {
            player,
            duration,
            transport,
        })
    }

    /// Returns true once this voice has reached its natural end.
    pub(super) fn tick(&mut self, volume: u32) -> Result<bool, String> {
        self.transport.volume = volume;
        self.transport.tick(&mut self.player, self.duration)?;
        Ok(self.transport.playback == Playback::Stopped)
    }

    #[cfg(all(test, any(windows, target_os = "linux")))]
    pub(super) fn device_position(&self) -> f64 {
        self.player.position()
    }
}

/// Each widget owns its pointer capture, but neither owns the committed level.
#[derive(Default)]
struct VolumeSlider {
    draft: Option<u32>,
    ignore_held: bool,
}

impl VolumeSlider {
    fn cancel(&mut self) {
        if self.draft.take().is_some() {
            self.ignore_held = true;
        }
    }

    fn edit(&mut self, ui: &mut Ui<'_>, current: u32, width: Option<f32>) -> Option<u32> {
        let input = ui.input();
        let cancelled = !ui.window_focused() || input.cancel;
        self.ignore_held = input.down && (cancelled || (self.ignore_held && !input.pressed));
        let mut level = self.draft.unwrap_or(current);
        let slider = ui.slider(&mut level, 0..=100).disabled(self.ignore_held);
        let slider = match width {
            Some(w) => slider.w(w),
            None => slider.w_fill(),
        }
        .tooltip("试听音量 · 音频文件和脚本声音共用，松开应用")
        .response();
        if cancelled || self.ignore_held {
            self.cancel();
            return None;
        }
        if slider.pressed() && ui.input().down {
            self.draft = Some(level);
            return None;
        }
        let commit = if self.draft.take().is_some() {
            ui.input().released
        } else {
            slider.changed() // keyboard or a press and release in one frame
        };
        (commit && level != current).then_some(level)
    }
}

#[derive(Default)]
pub(crate) struct AudioViewerState {
    revision: u64,
    request: Option<Arc<()>>,
    worker: Option<DecodeTask>,
    decoded: Option<Arc<DecodedAudio>>,
    error: Option<String>,
    transport: Transport,
    last_audible: u32,
    status_slider: VolumeSlider,
    panel_slider: VolumeSlider,
    #[cfg(any(windows, target_os = "linux"))]
    player: Option<AudioPlayer>,
}

impl AudioViewerState {
    pub(crate) fn with_volume(volume: u32) -> Self {
        let mut state = Self::default();
        state.transport.volume = volume.min(100);
        state
    }

    pub(crate) fn volume(&self) -> u32 {
        self.transport.gain()
    }

    fn toggle_mute(&mut self) {
        if self.transport.volume == 0 {
            self.transport.volume = if self.last_audible == 0 {
                DEFAULT_PREVIEW_VOLUME
            } else {
                self.last_audible
            };
            self.transport.muted = false;
        } else {
            self.transport.muted = !self.transport.muted;
        }
    }

    fn set_volume(&mut self, level: u32) {
        if level == 0 && self.transport.volume != 0 {
            self.last_audible = self.transport.volume;
        }
        self.transport.volume = level;
    }

    fn sync_output(&mut self) {
        #[cfg(any(windows, target_os = "linux"))]
        if let (Some(player), Some(audio)) = (&mut self.player, &self.decoded)
            && let Err(error) = self.transport.tick(player, audio.duration_seconds())
        {
            if self.transport.playback == Playback::Stopped {
                // Drop also attempts to reset a device that refused to stop.
                self.player = None;
            }
            self.error = Some(error);
        }
    }

    pub fn sync_document(&mut self, revision: u64) {
        if revision != self.revision {
            *self = Self {
                revision,
                last_audible: self.last_audible,
                status_slider: std::mem::take(&mut self.status_slider),
                transport: Transport {
                    volume: self.transport.volume,
                    muted: self.transport.muted,
                    looping: self.transport.looping,
                    ..Transport::default()
                },
                // Drop the request token, not the slot. Even a stop/play on the
                // same revision must not pick up the previous PCM or error.
                worker: self.worker.take(),
                ..Self::default()
            };
        }
        if self.request.is_none() {
            self.drain_cancelled();
        }
    }

    // A hidden audio tab must not start playing a completed request when it
    // is shown again. Already playing audio is independent of pending work.
    pub(crate) fn cancel_pending(&mut self) {
        #[cfg(any(windows, target_os = "linux", test))]
        self.transport.cancel_drag();
        self.panel_slider.cancel();
        self.request = None;
        self.drain_cancelled();
    }

    fn drain_cancelled(&mut self) {
        if let Some(worker) = &self.worker
            && worker.active.strong_count() == 0
            && !matches!(worker.result.try_recv(), Err(mpsc::TryRecvError::Empty))
        {
            self.worker = None;
        }
    }

    fn request_decode(&mut self) {
        self.request.get_or_insert_default();
    }

    fn poll_decode(&mut self, raw: &[u8]) -> Result<DecodeResult, mpsc::TryRecvError> {
        self.drain_cancelled();
        let Some(request) = &self.request else {
            return Err(mpsc::TryRecvError::Empty);
        };
        if let Some(worker) = &self.worker {
            if worker.active.strong_count() == 0 {
                // The old decode is still unwinding. Keep only the latest request.
                return Err(mpsc::TryRecvError::Empty);
            }
            let result = worker.result.try_recv();
            if !matches!(result, Err(mpsc::TryRecvError::Empty)) {
                self.worker = None;
                self.request = None;
            }
            return result;
        }
        let active = Arc::downgrade(request);
        let (tx, result) = mpsc::channel();
        self.worker = Some(DecodeTask {
            active: active.clone(),
            result,
        });
        let raw = raw.to_owned();
        rayon::spawn(move || {
            let wanted = || active.strong_count() != 0;
            if let Ok(result) = std::panic::catch_unwind(|| decode_audio_while(&raw, wanted))
                && wanted()
            {
                let _ = tx.send(result.map(Arc::new));
            }
        });
        Err(mpsc::TryRecvError::Empty)
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn start(&mut self) -> Result<(), String> {
        let audio = self.decoded.as_ref().ok_or("音频尚未解码")?;
        if self.player.is_none() {
            self.player = Some(AudioPlayer::new(audio.clone())?);
        }
        self.transport
            .play(self.player.as_mut().unwrap(), audio.duration_seconds())
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn start(&mut self) -> Result<(), String> {
        Err("当前平台支持音频解析；内置播放目前仅支持 Windows 和 Linux".into())
    }

    fn record(&mut self, result: Result<(), String>) {
        self.error = result.err();
    }
}

impl AradForgeApp {
    pub(super) fn render_preview_controls(&mut self, ui: &mut Ui<'_>, narrow: bool) {
        let state = &mut self.media.audio;
        let sound = &mut self.media.sound;
        if let Some(id) = sound.active_id() {
            if ui.window_size().0 >= 1280.0 * ui.theme().text_scale {
                ui.row().max_w(144).children(|ui| {
                    ui.text(id).truncate().text_sm().muted().tooltip(id);
                });
            }
            if crate::ui::widgets::icon_btn(
                ui,
                "停止试听",
                IconName::Stop,
                &format!("停止试听：{id}"),
            ) {
                sound.cancel();
                ui.request_repaint();
            }
        }
        let previous = state.volume();
        let muted = previous == 0;
        let resumable = sound.active_id().is_some();
        #[cfg(any(windows, target_os = "linux"))]
        let resumable = resumable || matches!(state.transport.playback, Playback::Muted { .. });
        let scale = ui.theme().text_scale;
        let shown = state.status_slider.draft.unwrap_or(state.transport.volume);
        let compact = ui.window_size().0 < 880.0 * scale;
        let trigger_icon = if muted {
            IconName::VolumeOff
        } else {
            IconName::Volume
        };
        let trigger_label = if muted {
            "静音".to_owned()
        } else {
            format!("{shown}%")
        };
        let trigger_aria = if muted {
            "试听音量 已静音".to_owned()
        } else {
            format!("试听音量 {shown}%")
        };
        let trigger_tip = if muted && resumable {
            "试听已静音 · 点击展开音量调节，右键从原位置继续试听"
        } else if muted {
            "试听已静音 · 点击展开音量调节，右键恢复试听音量"
        } else {
            "试听音量 · 点击展开音量调节，右键快速静音"
        };
        ui.key("volume-control", |ui| {
            // Both the trigger and the popover toggle use the speaker icon to reflect the
            // current audio state (`Volume` = audible, `VolumeOff` = muted).
            let trigger_btn = ui
                .button(trigger_label)
                .icon(trigger_icon)
                .small()
                .ghost()
                .aria_label(trigger_aria)
                .tooltip(trigger_tip);
            // Fixed width keeps the anchored popover stationary as the label changes
            // between `25%`, `100%`, and `静音` during slider drags or mute toggles.
            let trigger = if compact {
                trigger_btn.icon_only().response()
            } else {
                trigger_btn.w(64.0 * scale).response()
            };
            if trigger.secondary_clicked() {
                state.toggle_mute();
            }
            let pop_w = (if narrow { 196. } else { 224. }) * scale;
            let open = ui
                .popover(&trigger)
                .side(Side::Top)
                .align(Align::End)
                .w(pop_w)
                .children(|ui| {
                    let pop_muted = state.volume() == 0;
                    let (mute_label, mute_icon, mute_tip) = if pop_muted && resumable {
                        (
                            "继续试听",
                            IconName::VolumeOff,
                            "当前已静音 · 点击从原位置继续试听",
                        )
                    } else if pop_muted {
                        (
                            "取消静音",
                            IconName::VolumeOff,
                            "当前已静音 · 点击恢复试听音量",
                        )
                    } else {
                        (
                            "静音",
                            IconName::Volume,
                            "当前有声 · 点击静音并保留播放位置",
                        )
                    };
                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                        if ui
                            .button(mute_label)
                            .icon(mute_icon)
                            .icon_only()
                            .small()
                            .ghost()
                            .tooltip(mute_tip)
                            .clicked()
                        {
                            state.toggle_mute();
                        }
                        if let Some(level) =
                            state.status_slider.edit(ui, state.transport.volume, None)
                        {
                            state.set_volume(level);
                        }
                        let shown = state.status_slider.draft.unwrap_or(state.transport.volume);
                        ui.text(format!("{shown}%"))
                            .w(36.0 * scale)
                            .mono()
                            .text_sm();
                    });
                });
            if open.is_none() {
                state.status_slider.cancel();
            }
        });
        if state.volume() != previous {
            state.sync_output();
            ui.request_repaint();
        }
        self.prefs.preview_volume = state.transport.volume;
    }

    pub(crate) fn render_audio_viewer_tab(&mut self, ui: &mut Ui<'_>) {
        let Some(format) = self.session.selected_audio else {
            return;
        };
        let state = &mut self.media.audio;
        let log = &self.diagnostics;
        state.sync_document(self.session.media_revision);
        // A Stop click in the frame that receives decoded PCM must win before
        // anything is submitted to the device.
        let mut play_requested = false;
        if state.request.is_some() {
            match state.poll_decode(&self.session.selected_raw) {
                Ok(result) => {
                    use crate::service::diagnostics::Field;
                    log.outcome(
                        "media.audio_decode",
                        result.is_ok(),
                        [("format", Field::Label(format.label()))],
                    );
                    match result {
                        Ok(audio) => {
                            state.decoded = Some(audio);
                            play_requested = true;
                        }
                        Err(error) => state.error = Some(error),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    log.outcome("media.audio_worker_disconnected", false, []);
                    state.error = Some("音频解码任务意外结束".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let duration = state.decoded.as_ref().map_or(0.0, |a| a.duration_seconds());
        #[cfg(any(windows, target_os = "linux"))]
        let initial_playback = state.transport.playback;
        if state.request.is_some() {
            ui.request_repaint_after(Duration::from_millis(50));
        }

        let t = ui.theme();
        let card = Style::column()
            .w_fill()
            .max_w(460)
            .p(20)
            .gap(16)
            .border(1, t.border)
            .rounded(t.radius_lg)
            .bg(t.surface);
        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(16).children(|ui| {
                ui.container(card).children(|ui| {
                    ui.row().items_center().gap(10).children(|ui| {
                        ui.icon(IconName::Headphones).size(20);
                        ui.column().gap(4).children(|ui| {
                            ui.heading("音频预览");
                            ui.text(format!(
                                "{} · {} 字节",
                                format.label(),
                                self.session.selected_raw.len()
                            ))
                            .text_sm()
                            .muted();
                        });
                    });
                    if let Some(audio) = &state.decoded {
                        ui.text(format!(
                            "{} Hz · {} 声道 · {:.2} 秒",
                            audio.sample_rate, audio.channels, duration
                        ))
                        .mono();
                    }
                    ui.flow().gap(8).items_center().children(|ui| {
                        let busy = state.request.is_some() || play_requested;
                        #[cfg(any(windows, target_os = "linux"))]
                        let busy = busy
                            || matches!(
                                state.transport.playback,
                                Playback::Playing | Playback::Dragging | Playback::Muted { .. }
                            );
                        if ui
                            .button(if state.request.is_some() {
                                "正在解码…"
                            } else {
                                "播放"
                            })
                            .icon(IconName::Play)
                            .primary()
                            .disabled(busy)
                            .clicked()
                        {
                            state.error = None;
                            if state.decoded.is_some() {
                                play_requested = true;
                            } else {
                                state.request_decode();
                                ui.request_repaint();
                            }
                        }
                        #[cfg(any(windows, target_os = "linux"))]
                        {
                            let playback = state.transport.playback;
                            let paused = matches!(playback, Playback::Paused { .. });
                            if ui
                                .button(if paused { "继续" } else { "暂停" })
                                .icon(if paused {
                                    IconName::Play
                                } else {
                                    IconName::Pause
                                })
                                .ghost()
                                .disabled(playback == Playback::Stopped)
                                .clicked()
                            {
                                if paused {
                                    play_requested = true;
                                } else if let Some(player) = &mut state.player {
                                    let r = state.transport.pause(player, duration);
                                    state.record(r);
                                }
                            }
                            if ui
                                .button("停止")
                                .icon(IconName::Stop)
                                .ghost()
                                .disabled(state.player.is_none() && !busy)
                                .clicked()
                            {
                                play_requested = false;
                                state.cancel_pending();
                                if let Some(player) = &mut state.player {
                                    let r = state.transport.stop(player);
                                    state.record(r);
                                }
                            }
                        }
                    });
                    ui.row().gap(16).items_center().children(|ui| {
                        ui.checkbox(&mut state.transport.looping, "循环播放");
                        if ui
                            .button(if state.volume() == 0 {
                                "取消静音"
                            } else {
                                "静音"
                            })
                            .small()
                            .outline()
                            .tooltip("同时控制脚本 SOUND 试听")
                            .clicked()
                        {
                            state.toggle_mute();
                        }
                    });
                    // Apply stop, pause, loop and mute before deciding whether to
                    // restart a track that reached its end in this frame.
                    state.sync_output();
                    #[cfg(any(windows, target_os = "linux"))]
                    let previous = state.transport.position;
                    // CPUI can retain both the active slider and the button
                    // across focus changes. Wait for release or a fresh press.
                    let input = ui.input();
                    let ignore_held = input.down
                        && (!ui.window_focused()
                            || input.cancel
                            || (state.transport.ignore_held_slider && !input.pressed));
                    state.transport.ignore_held_slider = ignore_held;
                    let mut changed = false;
                    let mut held = false;
                    if duration > 0.0 {
                        ui.text(format!(
                            "{:.2} / {duration:.2} 秒",
                            state.transport.position
                        ))
                        .mono()
                        .text_sm();
                        let seek = ui
                            .slider(&mut state.transport.position, 0.0..=duration)
                            .disabled(ignore_held)
                            .w_fill()
                            .response();
                        changed = seek.changed();
                        held = seek.pressed();
                    }
                    #[cfg(any(windows, target_os = "linux"))]
                    if let Some(player) = &mut state.player
                        && (changed || state.transport.playback == Playback::Dragging)
                    {
                        let dragging = state.transport.playback == Playback::Dragging;
                        let held = held && ui.input().down;
                        let cancelled = !ui.window_focused()
                            || ui.input().cancel
                            || (dragging && !held && !ui.input().released);
                        let active = dragging || state.transport.playback == Playback::Playing;
                        let r = state
                            .transport
                            .seek_input(player, duration, previous, held, cancelled);
                        if r.is_err() || (active && !cancelled) {
                            state.record(r);
                        }
                    }
                    #[cfg(not(any(windows, target_os = "linux")))]
                    let _ = (changed, held);
                    ui.separator();
                    ui.key("panel-volume", |ui| {
                        ui.row().w_fill().gap(12).items_center().children(|ui| {
                            let level = state.panel_slider.draft.unwrap_or(state.transport.volume);
                            ui.text(format!("音量 {level}%")).w(88);
                            if let Some(level) =
                                state.panel_slider.edit(ui, state.transport.volume, None)
                            {
                                state.set_volume(level);
                                state.sync_output();
                                ui.request_repaint();
                            }
                        });
                    });
                    self.prefs.preview_volume = state.transport.volume;
                    if play_requested {
                        let r = state.start();
                        log.outcome("media.audio_play", r.is_ok(), []);
                        state.record(r);
                    }
                    #[cfg(any(windows, target_os = "linux"))]
                    if initial_playback != state.transport.playback {
                        ui.request_repaint();
                    } else if state.transport.playback == Playback::Playing {
                        ui.request_repaint_after(Duration::from_millis(100));
                    }
                    if let Some(error) = &state.error {
                        let danger = ui.theme().danger;
                        ui.text(error).w_fill().text_color(danger);
                    }
                });
            });
        });
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    const END: f64 = 10.0;

    #[derive(Debug, PartialEq)]
    enum Call {
        Play(f64, u32),
        Pause,
        Resume,
        Stop,
    }

    #[derive(Default)]
    struct Recorder {
        cursor: f64,
        calls: Vec<Call>,
        fail_next: bool,
        disconnected: bool,
    }

    impl Recorder {
        fn submit(&mut self, call: Call) -> Result<(), String> {
            self.calls.push(call);
            if std::mem::take(&mut self.fail_next) {
                return Err("mock device failure".into());
            }
            Ok(())
        }
    }

    impl Output for Recorder {
        fn check_device(&self) -> Result<(), String> {
            if self.disconnected {
                return Err("device disconnected".into());
            }
            Ok(())
        }
        fn position(&self) -> f64 {
            self.cursor
        }
        fn play_from(&mut self, position: f64, volume: u32) -> Result<(), String> {
            self.submit(Call::Play(position, volume))?;
            self.cursor = position;
            Ok(())
        }
        fn pause(&mut self) -> Result<(), String> {
            self.submit(Call::Pause)
        }
        fn resume(&mut self) -> Result<(), String> {
            self.submit(Call::Resume)
        }
        fn stop(&mut self) -> Result<(), String> {
            self.submit(Call::Stop)?;
            self.cursor = 0.0;
            Ok(())
        }
    }

    fn playing() -> (Transport, Recorder) {
        let mut transport = Transport::default();
        let mut output = Recorder::default();
        transport.play(&mut output, END).unwrap();
        assert_eq!(output.calls, [Call::Play(0.0, 25)]);
        output.calls.clear();
        output.cursor = 2.5;
        (transport, output)
    }

    #[test]
    fn failed_worker_stops_polling_without_looping() {
        let (mut transport, mut output) = playing();
        transport.looping = true;
        output.disconnected = true;
        assert!(transport.tick(&mut output, END).is_err());
        assert_eq!(transport.playback, Playback::Stopped);
        assert!(output.calls.is_empty());
    }

    fn dragging() -> (Transport, Recorder) {
        let (mut t, mut out) = playing();
        t.position = 6.0;
        t.seek_input(&mut out, END, 2.5, true, false).unwrap();
        assert_eq!(t.playback, Playback::Dragging);
        (t, out)
    }

    #[test]
    fn sound_voice_resumes_once_or_rebuilds_at_the_frozen_cursor() {
        let mut voice = SoundVoice::start(Recorder::default(), END, 25).unwrap();
        voice.player.cursor = 2.5;
        for level in [0, 0, 25, 25] {
            assert!(!voice.tick(level).unwrap());
        }
        assert_eq!(
            voice.player.calls,
            [Call::Play(0., 25), Call::Pause, Call::Resume]
        );
        voice.player.calls.clear();
        voice.player.cursor = 4.0;
        for level in [0, 18, 18, 32] {
            assert!(!voice.tick(level).unwrap());
        }
        assert_eq!(
            voice.player.calls,
            [
                Call::Pause,
                Call::Play(4., 18),
                Call::Pause,
                Call::Play(4., 32)
            ]
        );
        voice.player.cursor = END;
        assert!(voice.tick(32).unwrap());
        voice.player.calls.clear();
        assert!(voice.tick(0).unwrap());
        assert!(voice.tick(25).unwrap());
        assert!(voice.player.calls.is_empty());
    }

    #[test]
    fn unmute_never_overrides_an_explicit_pause_or_stop() {
        for stop in [true, false] {
            let (mut t, mut out) = playing();
            t.muted = true;
            t.tick(&mut out, END).unwrap();
            if stop {
                t.stop(&mut out).unwrap();
            } else {
                t.pause(&mut out, END).unwrap();
            }
            out.calls.clear();
            t.muted = false;
            t.tick(&mut out, END).unwrap();
            assert!(out.calls.is_empty());
        }
    }

    #[test]
    fn gain_change_uses_the_cursor_at_pause_and_never_replays_the_tail() {
        for (cursor, looping, restart) in [
            (2.51, false, Some(2.51)),
            (END, false, None),
            (END, true, Some(0.0)),
        ] {
            let (mut t, mut out) = playing();
            t.looping = looping;
            t.poll(&out, END);
            out.cursor = cursor;
            t.volume = 40;
            t.tick(&mut out, END).unwrap();
            if let Some(start) = restart {
                assert_eq!(out.calls, [Call::Pause, Call::Play(start, 40)]);
            } else {
                assert_eq!(out.calls, [Call::Pause]);
                assert_eq!((t.playback, t.position), (Playback::Stopped, END));
            }
        }
    }

    #[test]
    fn end_after_seek_waits_for_the_last_frame_before_looping() {
        let rate = 44_100.0;
        let duration = 16_384.0 / rate;
        let start = 4_410.0 / rate;
        for looping in [false, true] {
            let mut t = Transport {
                position: start,
                looping,
                ..Transport::default()
            };
            let mut out = Recorder::default();
            t.play(&mut out, duration).unwrap();
            out.cursor = 16_383.0 / rate;
            t.tick(&mut out, duration).unwrap();
            assert_eq!(t.playback, Playback::Playing);
            assert_eq!(out.calls, [Call::Play(start, 25)]);
            out.cursor = duration;
            t.tick(&mut out, duration).unwrap();
            if looping {
                assert_eq!(out.calls, [Call::Play(start, 25), Call::Play(0.0, 25)]);
            } else {
                assert_eq!((t.playback, t.position), (Playback::Stopped, duration));
            }
        }
    }

    #[test]
    fn volume_drag_is_a_draft_until_release_and_focus_loss_cancels_it() {
        struct Panel(AradForgeApp);
        impl cpui::App for Panel {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.render_audio_viewer_tab(ui);
            }
        }

        // The shared volume slider is available even before opening a device.
        let mut app = Panel(AradForgeApp::with_prefs(Default::default()));
        app.0.session.selected_audio = Some(crate::core::media::audio::AudioFormat::Wav);
        let mut ctx = cpui::Context::new(app.0.current_cpui_theme());
        let mut target = cpui::Offscreen::new(600., 500., 1.).unwrap();
        ctx.frame(&mut target, &mut app);
        let rect = ctx
            .accessibility()
            .nodes
            .iter()
            .find(|(_, n)| n.role() == cpui::accesskit::Role::Slider)
            .unwrap()
            .1
            .bounds()
            .unwrap();
        let y = ((rect.y0 + rect.y1) / 2.) as f32;
        ctx.input.pointer = Some((((rect.x0 + rect.x1) / 2.) as f32, y));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.0.media.audio.volume(),
            25,
            "a held slider must not change playback"
        );
        ctx.set_window_focused(false);
        ctx.frame(&mut target, &mut app);
        ctx.set_window_focused(true);
        ctx.input.pointer = Some((rect.x1 as f32 - 1., y));
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.0.media.audio.volume(), 25);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.0.media.audio.volume(), 25, "cancelled drag was applied");
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.0.media.audio.volume(), 100);
        assert_eq!(app.0.prefs.preview_volume, 100);

        // Drag across several values to zero. The speaker must restore the
        // committed value, not an intermediate sample from the drag.
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.input.pointer = Some((((rect.x0 + rect.x1) / 2.) as f32, y));
        ctx.frame(&mut target, &mut app);
        ctx.input.pointer = Some((rect.x0 as f32 + 1., y));
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.0.prefs.preview_volume, 100);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.0.media.audio.volume(), 0);
        app.0.media.audio.toggle_mute();
        assert_eq!(app.0.media.audio.volume(), 100);
    }

    #[test]
    fn muted_volume_and_seek_edits_commit_only_on_unmute() {
        let (mut t, mut out) = playing();
        t.muted = true;
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause]);
        out.calls.clear();
        for volume in [45, 20] {
            t.volume = volume;
            t.tick(&mut out, END).unwrap();
            assert_eq!(t.playback, Playback::Muted { edited: false });
            assert!(out.calls.is_empty());
        }
        t.position = 6.0;
        t.seek_input(&mut out, END, 2.5, true, false).unwrap();
        t.seek_input(&mut out, END, 6.0, false, false).unwrap();
        assert!(out.calls.is_empty());
        assert_eq!(t.playback, Playback::Muted { edited: true });
        t.muted = false;
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls.last(), Some(&Call::Play(6.0, 20)));
    }

    #[test]
    fn muted_seek_only_commits_the_end_if_released_there() {
        for target in [6.0, END] {
            let (mut t, mut out) = playing();
            t.muted = true;
            t.tick(&mut out, END).unwrap();
            t.position = END;
            t.seek_input(&mut out, END, 2.5, true, false).unwrap();
            assert_eq!(out.calls, [Call::Pause]);
            t.position = target;
            t.seek_input(&mut out, END, END, false, false).unwrap();
            t.muted = false;
            t.tick(&mut out, END).unwrap();
            if target == END {
                assert_eq!(out.calls, [Call::Pause, Call::Stop]);
                assert_eq!((t.playback, t.position), (Playback::Stopped, END));
            } else {
                assert_eq!(out.calls, [Call::Pause, Call::Play(target, 25)]);
            }
        }
    }

    #[test]
    fn failed_stop_while_muted_cannot_resume_the_old_queue() {
        for seek_to_end in [false, true] {
            let (mut t, mut out) = playing();
            t.muted = true;
            t.tick(&mut out, END).unwrap();
            out.fail_next = true;
            if seek_to_end {
                t.position = END;
                assert!(t.seek_changed(&mut out, END).is_err());
            } else {
                assert!(t.stop(&mut out).is_err());
            }
            t.muted = false;
            t.tick(&mut out, END).unwrap();
            assert_eq!(out.calls, [Call::Pause, Call::Stop]);
        }
    }

    #[test]
    fn drag_holds_preview_through_mute_and_commits_once_on_release() {
        let (mut t, mut out) = dragging();
        t.looping = true;
        t.muted = true;
        t.tick(&mut out, END).unwrap();
        assert_eq!(t.position, 6.0);
        t.position = 8.0;
        t.seek_input(&mut out, END, 6.0, true, false).unwrap();
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause]);
        t.seek_input(&mut out, END, 8.0, false, false).unwrap();
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause]);
        assert_eq!(t.playback, Playback::Muted { edited: true });
        t.muted = false;
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause, Call::Play(8.0, 25)]);
        assert_eq!(t.playback, Playback::Playing);
    }

    #[test]
    fn focus_loss_or_hidden_tab_requires_explicit_continue_from_preview() {
        for hidden in [false, true] {
            let (transport, mut out) = dragging();
            let mut state = AudioViewerState {
                transport,
                ..Default::default()
            };
            if hidden {
                state.cancel_pending();
            } else {
                state.transport.position = 9.0;
                state
                    .transport
                    .seek_input(&mut out, END, 6.0, true, true)
                    .unwrap();
            }
            let t = &mut state.transport;
            t.tick(&mut out, END).unwrap();
            assert_eq!(t.playback, Playback::Paused { edited: true });
            assert_eq!(out.calls, [Call::Pause]);
            t.play(&mut out, END).unwrap();
            assert_eq!(out.calls, [Call::Pause, Call::Play(6.0, 25)]);
        }
    }

    #[test]
    fn pause_and_stop_override_drag_even_with_looping() {
        let (mut t, mut out) = dragging();
        t.pause(&mut out, END).unwrap();
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause, Call::Play(6.0, 25)]);

        let (mut t, mut out) = dragging();
        t.looping = true;
        t.stop(&mut out).unwrap();
        t.tick(&mut out, END).unwrap();
        assert_eq!(t.position, 0.0);
        assert_eq!(t.playback, Playback::Stopped);
        assert_eq!(out.calls, [Call::Pause, Call::Stop]);
    }

    #[test]
    fn failed_mute_stops_output_and_does_not_retry_or_loop_on_the_next_frame() {
        let (mut t, mut out) = playing();
        t.looping = true;
        t.muted = true;
        out.fail_next = true;
        assert!(t.tick(&mut out, END).is_err());
        t.tick(&mut out, END).unwrap();
        t.muted = false;
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause, Call::Stop]);
        assert_eq!(t.playback, Playback::Stopped);
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls.last(), Some(&Call::Play(2.5, 25)));
    }

    #[test]
    fn failed_pause_rolls_back_seek_and_successful_resume_clears_error() {
        let (mut t, mut out) = playing();
        t.position = 4.0;
        out.fail_next = true;
        assert!(t.seek_input(&mut out, END, 2.5, true, false).is_err());
        assert_eq!(
            (t.position, t.volume, t.playback),
            (2.5, 25, Playback::Playing)
        );
        t.pause(&mut out, END).unwrap();
        let mut state = AudioViewerState {
            transport: t,
            ..Default::default()
        };
        out.fail_next = true;
        let result = state.transport.play(&mut out, END);
        state.record(result);
        assert!(state.error.is_some());
        assert_eq!(state.transport.playback, Playback::Paused { edited: false });
        let result = state.transport.play(&mut out, END);
        state.record(result);
        assert!(state.error.is_none());
        assert_eq!(state.transport.playback, Playback::Playing);
    }

    #[test]
    fn failed_end_seek_tracks_actual_output_and_never_resumes_a_drag() {
        let (mut t, mut out) = playing();
        t.position = END;
        out.fail_next = true;
        assert!(t.seek_changed(&mut out, END).is_err());
        assert_eq!((t.playback, t.position), (Playback::Playing, 2.5));

        let (mut t, mut out) = dragging();
        t.position = END;
        t.looping = true;
        out.fail_next = true;
        assert!(t.seek_input(&mut out, END, END, false, false).is_err());
        t.tick(&mut out, END).unwrap();
        assert_eq!(t.playback, Playback::Paused { edited: true });
        assert_eq!(out.calls, [Call::Pause, Call::Stop]);
    }

    #[test]
    fn failed_drag_release_cannot_loop_or_resume_the_old_queue() {
        let (mut t, mut out) = dragging();
        t.looping = true;
        out.fail_next = true;
        assert!(t.seek_input(&mut out, END, 6.0, false, false).is_err());
        t.tick(&mut out, END).unwrap();
        assert_eq!((t.playback, t.position), (Playback::Stopped, 6.0));
        assert_eq!(out.calls, [Call::Pause, Call::Play(6.0, 25)]);
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls.last(), Some(&Call::Play(6.0, 25)));
        assert_eq!(t.playback, Playback::Playing);
    }

    #[test]
    fn failed_loop_keeps_the_end_cursor_until_explicit_retry() {
        let (mut t, mut out) = playing();
        t.looping = true;
        out.cursor = END;
        out.fail_next = true;
        assert!(t.tick(&mut out, END).is_err());
        t.tick(&mut out, END).unwrap();
        assert_eq!((t.playback, t.position), (Playback::Stopped, END));
        assert_eq!(out.calls, [Call::Play(0.0, 25)]);
        t.play(&mut out, END).unwrap();
        assert_eq!((t.playback, t.position), (Playback::Playing, 0.0));
    }

    #[test]
    fn stopped_edits_stay_silent_and_survive_poll_until_play() {
        let (mut t, mut out) = playing();
        t.pause(&mut out, END).unwrap();
        t.position = 7.0;
        t.seek_changed(&mut out, END).unwrap();
        t.stop(&mut out).unwrap();
        assert_eq!(t.position, 0.0);
        t.volume = 30;
        t.tick(&mut out, END).unwrap();
        t.position = 4.0;
        t.seek_changed(&mut out, END).unwrap();
        t.poll(&out, END);
        t.pause(&mut out, END).unwrap();
        assert_eq!(t.playback, Playback::Stopped);
        assert_eq!(out.calls, [Call::Pause, Call::Stop]);
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause, Call::Stop, Call::Play(4.0, 30)]);
    }

    #[test]
    fn paused_edits_replace_the_queue_once_only_on_continue() {
        let (mut t, mut out) = playing();
        t.pause(&mut out, END).unwrap();
        assert_eq!(t.position, 2.5);
        t.volume = 0;
        t.tick(&mut out, END).unwrap();
        t.poll(&out, END);
        assert_eq!(out.calls, [Call::Pause]);
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause]);
        assert_eq!(t.playback, Playback::Muted { edited: false });
        t.volume = 10;
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls.last(), Some(&Call::Play(2.5, 10)));

        out.calls.clear();
        t.pause(&mut out, END).unwrap();
        for position in [8.0, 1.5] {
            t.position = position;
            t.seek_changed(&mut out, END).unwrap();
            t.poll(&out, END);
        }
        t.volume = 90;
        t.tick(&mut out, END).unwrap();
        t.poll(&out, END);
        assert_eq!(out.calls, [Call::Pause]);
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause, Call::Play(1.5, 90)]);
        assert_eq!(t.playback, Playback::Playing);
    }

    #[test]
    fn unchanged_pause_resumes_the_original_buffer() {
        let (mut t, mut out) = playing();
        t.pause(&mut out, END).unwrap();
        t.poll(&out, END);
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause, Call::Resume]);
        assert_eq!(t.playback, Playback::Playing);
    }

    #[test]
    fn playing_edits_apply_immediately_but_seeking_to_end_does_not_replay() {
        let (mut t, mut out) = playing();
        t.poll(&out, END);
        t.volume = 42;
        t.tick(&mut out, END).unwrap();
        t.position = 6.0;
        t.seek_changed(&mut out, END).unwrap();
        assert_eq!(
            out.calls,
            [Call::Pause, Call::Play(2.5, 42), Call::Play(6.0, 42)]
        );
        assert_eq!(t.playback, Playback::Playing);
        t.position = END;
        t.seek_changed(&mut out, END).unwrap();
        t.poll(&out, END);
        assert_eq!(out.calls.last(), Some(&Call::Stop));
        assert_eq!(t.position, END);
        assert_eq!(t.playback, Playback::Stopped);
    }

    #[test]
    fn loop_and_mute_share_gain_without_reviving_a_stopped_track() {
        let (mut t, mut out) = playing();
        t.looping = true;
        t.muted = true;
        t.volume = 27;
        out.cursor = END;
        t.tick(&mut out, END).unwrap();
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Pause]);
        t.muted = false;
        t.tick(&mut out, END).unwrap();
        assert_eq!(out.calls.last(), Some(&Call::Play(0., 27)));
        t.stop(&mut out).unwrap();
        t.tick(&mut out, END).unwrap();
        assert_eq!(t.playback, Playback::Stopped);
    }

    #[test]
    fn natural_end_waits_for_explicit_replay() {
        let (mut t, mut out) = playing();
        out.cursor = END;
        t.poll(&out, END);
        t.volume = 80;
        t.tick(&mut out, END).unwrap();
        assert_eq!(t.playback, Playback::Stopped);
        assert!(out.calls.is_empty());
        t.play(&mut out, END).unwrap();
        assert_eq!(out.calls, [Call::Play(0.0, 80)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hold_worker(state: &mut AudioViewerState) -> mpsc::Sender<DecodeResult> {
        state.request_decode();
        let (tx, result) = mpsc::channel();
        state.worker = Some(DecodeTask {
            active: Arc::downgrade(state.request.as_ref().unwrap()),
            result,
        });
        tx
    }

    #[test]
    fn duplicate_play_switch_and_stop_restart_keep_one_slot() {
        let mut state = AudioViewerState::default();
        let tx = hold_worker(&mut state);
        let old = state.worker.as_ref().unwrap().active.clone();
        state.request_decode();
        assert_eq!(old.strong_count(), 1);
        for revision in 1..=4 {
            state.sync_document(revision);
            assert_eq!(old.strong_count(), 0);
            assert!(state.request.is_none());
            state.request_decode();
            assert!(matches!(
                state.poll_decode(b"ignored"),
                Err(mpsc::TryRecvError::Empty)
            ));
            assert!(state.worker.as_ref().unwrap().active.ptr_eq(&old));
        }
        tx.send(Err("stale".into())).unwrap();
        assert!(matches!(
            state.poll_decode(b"invalid"),
            Err(mpsc::TryRecvError::Empty)
        ));
        let latest = state.worker.as_ref().unwrap();
        assert!(!latest.active.ptr_eq(&old));
        let error = latest
            .result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap_err();
        assert!(error.contains("文件头"));

        let mut state = AudioViewerState::default();
        let tx = hold_worker(&mut state);
        state.request = None;
        state.request_decode();
        tx.send(Err("stale".into())).unwrap();
        state.drain_cancelled();
        assert!(state.worker.is_none());
        assert!(state.request.is_some());
    }

    #[test]
    fn hiding_audio_tab_discards_a_queued_result_even_on_the_same_document() {
        use crate::core::{
            archive::{Source, classic::ClassicPack},
            text::TextEncoding,
        };
        use crate::service::UserPrefs;
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"audio".to_vec(),
            1,
            0,
            TextEncoding::UTF8,
            &[("test.wav", b"RIFF\x04\0\0\0WAVE")],
        )));
        app.select_file("test.wav");
        assert!(app.session.selected_audio.is_some());
        let mut ctx = cpui::Context::new(app.current_cpui_theme());
        let mut target = cpui::Offscreen::new(960.0, 620.0, 1.0).unwrap();
        app.media.audio.sync_document(app.session.media_revision);
        let tx = hold_worker(&mut app.media.audio);
        tx.send(Err("stale".into())).unwrap();
        app.active_tab = 1;
        ctx.frame(&mut target, &mut app);
        assert!(app.media.audio.request.is_none());
        assert!(app.media.audio.worker.is_none());
        assert!(app.media.audio.error.is_none());
    }

    #[test]
    fn disconnect_and_off_tab_cancel_do_not_leave_decode_busy() {
        let mut state = AudioViewerState::default();
        drop(hold_worker(&mut state));
        assert!(matches!(
            state.poll_decode(&[]),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(state.request.is_none());
        assert!(state.worker.is_none());
        let tx = hold_worker(&mut state);
        tx.send(Err("stale".into())).unwrap();
        state.sync_document(1);
        assert!(state.worker.is_none());
        assert!(state.request.is_none());
        assert!(state.error.is_none());
    }
}
