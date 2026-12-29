// SPDX-License-Identifier: GPL-3.0-only
//! Single-shot editor playback, polled globally even when no audio tab is visible.
use crate::{core::media::audio::DecodedAudio, service::sound::SoundLibrary};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Weak, mpsc},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(any(windows, target_os = "linux"))]
use {super::audio::SoundVoice, crate::service::audio::AudioPlayer};

type Stages = Vec<Vec<Arc<DecodedAudio>>>;
type DecodeResult = Result<Stages, String>;

// Each request has its own reply slot. Dropping Pending both invalidates the
// worker's checkpoints and releases any completed PCM, even without another frame.
struct Pending {
    _active: Arc<()>,
    result: mpsc::Receiver<DecodeResult>,
}

struct Request {
    source: PathBuf,
    id: Arc<str>,
    active: Weak<()>,
    reply: mpsc::Sender<DecodeResult>,
}

fn spawn_worker() -> Result<mpsc::Sender<Request>, String> {
    let (tx, requests) = mpsc::channel::<Request>();
    std::thread::Builder::new()
        .name("script-sound-preview".into())
        .spawn(move || {
            let mut cache: Option<(PathBuf, SoundLibrary)> = None;
            while let Ok(mut request) = requests.recv() {
                while let Ok(newer) = requests.try_recv() {
                    request = newer;
                }
                let active = || request.active.strong_count() != 0;
                if !active() {
                    continue;
                }
                let result = (|| {
                    let library = match &cache {
                        Some((path, library)) if *path == request.source => library,
                        _ => {
                            cache = None;
                            let library = SoundLibrary::open_while(&request.source, active)?;
                            &cache.insert((request.source, library)).1
                        }
                    };
                    let seed = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64;
                    library.decode_while(&request.id, seed, active)
                })();
                // A closed reply slot is normal cancellation, not a dead worker.
                let _ = request.reply.send(result);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(tx)
}

#[derive(Default)]
pub(crate) struct SoundPreviewState {
    revision: u64,
    worker: Option<mpsc::Sender<Request>>,
    queued: Option<Request>,
    pending: Option<Pending>,
    active_id: Option<Arc<str>>,
    stages: VecDeque<Vec<Arc<DecodedAudio>>>,
    #[cfg(any(windows, target_os = "linux"))]
    players: Vec<SoundVoice<AudioPlayer>>,
}

impl SoundPreviewState {
    pub(super) fn active_id(&self) -> Option<&str> {
        self.active_id.as_deref()
    }

    pub(crate) fn cancel(&mut self) {
        self.active_id = None;
        self.queued = None;
        self.pending = None;
        self.stages.clear();
        #[cfg(any(windows, target_os = "linux"))]
        self.players.clear();
    }

    pub fn request(&mut self, source: PathBuf, id: String, revision: u64) {
        self.cancel();
        self.revision = revision;
        let id: Arc<str> = id.into();
        let active = Arc::new(());
        let (reply, result) = mpsc::channel();
        self.queued = Some(Request {
            source,
            id: id.clone(),
            active: Arc::downgrade(&active),
            reply,
        });
        self.pending = Some(Pending {
            _active: active,
            result,
        });
        self.active_id = Some(id);
    }

    fn dispatch(&mut self, request: Request) -> Result<(), String> {
        let worker = match &self.worker {
            Some(worker) => worker,
            None => self.worker.insert(spawn_worker()?),
        };
        worker.send(request).map_err(|_| {
            self.worker = None;
            "声音预览任务意外结束".to_owned()
        })
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn advance(&mut self, volume: u32) -> Result<(), String> {
        // Visit every group member even if one is still running. Muting must
        // pause them all and must never consume the next composition stage.
        let mut i = 0;
        while i < self.players.len() {
            if self.players[i].tick(volume)? {
                // Release the device and PCM of a short voice immediately,
                // even when another voice in this group runs for minutes.
                self.players.swap_remove(i);
            } else {
                i += 1;
            }
        }
        while volume != 0
            && self.players.is_empty()
            && let Some(stage) = self.stages.pop_front()
        {
            for audio in stage {
                let duration = audio.duration_seconds();
                self.players.push(SoundVoice::start(
                    AudioPlayer::new(audio)?,
                    duration,
                    volume,
                )?);
            }
        }
        Ok(())
    }

    fn update(&mut self, ui: &mut cpui::Ui<'_>, volume: u32) -> Result<(), String> {
        if let Some(request) = self.queued.take() {
            if volume == 0 {
                self.cancel();
                ui.toast("试听已静音，点击底栏扬声器恢复");
                return Ok(());
            }
            self.dispatch(request)?;
        }
        #[cfg(any(windows, target_os = "linux"))]
        let starting = self.pending.is_some();
        if let Some(pending) = &self.pending {
            match pending.result.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    self.stages = result?.into();
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.request_repaint_after(Duration::from_millis(30));
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.worker = None;
                    return Err("声音预览任务意外结束".into());
                }
            }
        }
        // Keep both the current group and any decoded future stages while muted.
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.advance(volume)?;
            if !self.players.is_empty() {
                if volume != 0 {
                    if starting && let Some(id) = self.active_id() {
                        ui.toast(format!("播放一次：{id}"));
                    }
                    ui.request_repaint_after(Duration::from_millis(30));
                }
                return Ok(());
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        if !self.stages.is_empty() {
            return Err("音频播放目前仅支持 Windows 和 Linux".into());
        }
        if self.stages.is_empty() {
            self.active_id = None;
            ui.request_repaint();
        }
        Ok(())
    }

    pub fn poll(&mut self, ui: &mut cpui::Ui<'_>, revision: u64, volume: u32) -> bool {
        if self.active_id.is_none() {
            return false;
        }
        if revision != self.revision {
            self.cancel();
            ui.request_repaint();
        } else if let Err(error) = self.update(ui, volume) {
            let id = self.active_id().unwrap_or_default();
            ui.toast(format!("声音预览失败：{id}：{error}"));
            self.cancel();
            ui.request_repaint();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{Source, classic::ClassicPack},
        text::TextEncoding,
    };
    use crate::ui::AradForgeApp;
    use cpui::{
        Context, Offscreen,
        accesskit::{Rect, Role},
    };

    struct Screen {
        app: AradForgeApp,
        ctx: Context,
        target: Offscreen,
        request: Request,
    }

    impl Screen {
        fn new(width: f32) -> Self {
            let mut app = AradForgeApp::with_prefs(Default::default());
            app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
                b"Script/".to_vec(),
                1,
                0,
                TextEncoding::UTF8,
                &[("test.map", b"[sound]\n`TEST_MUSIC`")],
            )));
            app.select_file("test.map");
            let (worker, requests) = mpsc::channel();
            app.media.sound.worker = Some(worker);
            app.media.sound.request(
                PathBuf::new(),
                "TEST_MUSIC_LONG_NAME_FOR_TRUNCATION".into(),
                app.session.media_revision,
            );
            let mut ctx = Context::new(app.current_cpui_theme());
            let mut target = Offscreen::new(width, 620., 1.).unwrap();
            ctx.frame(&mut target, &mut app);
            let request = requests.try_recv().unwrap();
            let mut screen = Self {
                app,
                ctx,
                target,
                request,
            };
            screen.frame();
            screen
        }

        fn frame(&mut self) {
            self.ctx.frame(&mut self.target, &mut self.app);
        }

        fn find_control(&self, label: &str) -> Option<Rect> {
            self.ctx.accessibility().nodes.iter().find_map(|(_, n)| {
                n.bounds().filter(|_| {
                    if label == "slider" {
                        n.role() == Role::Slider
                    } else {
                        n.label() == Some(label)
                    }
                })
            })
        }

        fn control(&self, label: &str) -> Rect {
            self.find_control(label)
                .unwrap_or_else(|| panic!("missing {label}"))
        }

        fn volume_trigger(&self) -> (String, Rect) {
            self.ctx
                .accessibility()
                .nodes
                .iter()
                .find_map(|(_, n)| {
                    if n.role() != Role::Button {
                        return None;
                    }
                    let label = n.label()?;
                    if !label.starts_with("试听音量") {
                        return None;
                    }
                    Some((label.to_owned(), n.bounds()?))
                })
                .expect("missing volume trigger button")
        }

        fn click(&mut self, label: &str) {
            let r = self.control(label);
            self.click_at((r.x0 + r.x1) / 2., (r.y0 + r.y1) / 2.);
        }

        fn click_volume_trigger(&mut self) {
            let (_, r) = self.volume_trigger();
            self.click_at((r.x0 + r.x1) / 2., (r.y0 + r.y1) / 2.);
        }

        fn right_click_volume_trigger(&mut self) {
            let (_, r) = self.volume_trigger();
            self.ctx.input.pointer =
                Some((((r.x0 + r.x1) / 2.) as f32, ((r.y0 + r.y1) / 2.) as f32));
            self.frame();
            self.ctx.input.secondary = true;
            self.frame();
            self.frame();
        }

        fn click_at(&mut self, x: f64, y: f64) {
            self.ctx.input.pointer = Some((x as f32, y as f32));
            self.frame();
            self.ctx.input.down = true;
            self.ctx.input.pressed = true;
            self.frame();
            self.ctx.input.down = false;
            self.ctx.input.released = true;
            self.frame();
            self.frame();
        }
    }

    #[test]
    fn status_bar_changes_volume_and_mute_keeps_the_pending_sound() {
        for width in [960., 1120., 1280., 1440.] {
            let mut screen = Screen::new(width);
            assert_eq!(screen.app.media.audio.volume(), 25);
            assert!(
                screen.find_control("slider").is_none(),
                "volume slider should stay collapsed until opened"
            );
            let (trigger_aria, trigger) = screen.volume_trigger();
            assert_eq!(trigger_aria, "试听音量 25%");
            let trigger_w = trigger.x1 - trigger.x0;
            assert!(
                trigger.y0 > 570. && trigger.x1 <= f64::from(width) && trigger_w < 90.,
                "{trigger:?}"
            );
            // Right-click on the compact status bar button toggles mute directly.
            screen.right_click_volume_trigger();
            assert_eq!(screen.app.media.audio.volume(), 0);
            assert!(screen.app.media.sound.pending.is_some());
            assert!(screen.find_control("slider").is_none());
            let (muted_aria, muted_trigger) = screen.volume_trigger();
            assert_eq!(muted_aria, "试听音量 已静音");
            assert!(
                ((muted_trigger.x1 - muted_trigger.x0) - trigger_w).abs() < 0.5,
                "volume trigger width must not jump on mute: {trigger:?} vs {muted_trigger:?}"
            );
            screen.right_click_volume_trigger();
            assert_eq!(screen.app.media.audio.volume(), 25);

            // Clicking the compact button opens the floating volume popover above it.
            screen.click_volume_trigger();
            let slider = screen.control("slider");
            assert!(
                slider.y1 <= trigger.y0
                    && slider.x1 <= f64::from(width)
                    && slider.x1 - slider.x0 >= 80.,
                "{slider:?} vs {trigger:?}"
            );
            screen.click("slider");
            assert_eq!(screen.app.media.audio.volume(), 50);
            assert_eq!(screen.app.prefs.preview_volume, 50);
            assert_eq!(screen.volume_trigger().0, "试听音量 50%");
            screen.click("静音");
            assert_eq!(screen.app.media.audio.volume(), 0);
            assert!(screen.app.media.sound.pending.is_some());
            assert_eq!(screen.app.prefs.preview_volume, 50);
            assert_eq!(screen.volume_trigger().0, "试听音量 已静音");
            screen.click("继续试听");
            assert_eq!(screen.app.media.audio.volume(), 50);
            assert!(screen.app.media.sound.pending.is_some());
            let slider = screen.control("slider");
            screen.click_at(slider.x0 + 1., (slider.y0 + slider.y1) / 2.);
            assert_eq!(screen.app.media.audio.volume(), 0);
            screen.click("继续试听");
            assert_eq!(screen.app.media.audio.volume(), 50);
            // Dismiss popover by clicking the trigger, then stop playback.
            screen.click_volume_trigger();
            screen.click("停止试听");
            assert!(screen.app.media.sound.pending.is_none());
            assert!(screen.app.media.sound.active_id().is_none());
            assert_eq!(screen.request.active.strong_count(), 0);
        }
    }

    #[test]
    fn status_volume_drag_survives_the_track_controls_disappearing() {
        let mut screen = Screen::new(1440.);
        screen.click_volume_trigger();
        let r = screen.control("slider");
        let y = ((r.y0 + r.y1) / 2.) as f32;
        screen.ctx.input.pointer = Some((((r.x0 + r.x1) / 2.) as f32, y));
        screen.frame();
        screen.ctx.input.pressed = true;
        screen.ctx.input.down = true;
        screen.frame();
        screen.request.reply.send(Ok(Vec::new())).unwrap();
        screen.frame();
        screen.frame();
        assert!(screen.app.media.sound.active_id().is_none());
        let r = screen.control("slider");
        screen.ctx.input.pointer = Some((r.x1 as f32 - 1., y));
        screen.frame();
        assert_eq!(screen.app.media.audio.volume(), 25);
        screen.ctx.input.down = false;
        screen.ctx.input.released = true;
        screen.frame();
        assert_eq!(screen.app.media.audio.volume(), 100);
        assert_eq!(screen.app.prefs.preview_volume, 100);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn sound_decoded_during_mute_waits_until_unmuted_or_cancelled() {
        let mut screen = Screen::new(960.);
        screen.right_click_volume_trigger();
        screen
            .request
            .reply
            .send(Ok(vec![Vec::new(), Vec::new()]))
            .unwrap();
        screen.frame();
        assert_eq!(screen.app.media.sound.stages.len(), 2);
        assert!(screen.app.media.sound.pending.is_none());
        assert!(screen.app.media.sound.players.is_empty());
        screen.click("停止试听");
        screen.click_volume_trigger();
        screen.click("取消静音");
        assert!(screen.app.media.sound.stages.is_empty());
        assert!(screen.app.media.sound.active_id().is_none());
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    #[ignore = "opens the audio device with silent samples"]
    fn native_status_mute_freezes_and_resumes_every_voice_and_preserves_next_stage() {
        let mut screen = Screen::new(1440.);
        let silent = Arc::new(DecodedAudio {
            format: crate::core::media::audio::AudioFormat::Wav,
            channels: 1,
            sample_rate: 22050,
            samples: vec![0; 22050 * 8],
        });
        let short = Arc::new(DecodedAudio {
            format: silent.format,
            channels: silent.channels,
            sample_rate: silent.sample_rate,
            samples: vec![0; 2205],
        });
        let short_pcm = Arc::downgrade(&short);
        screen
            .request
            .reply
            .send(Ok(vec![
                vec![silent.clone(), short, silent.clone()],
                vec![silent],
            ]))
            .unwrap();
        screen.frame();
        std::thread::sleep(Duration::from_millis(200));
        screen.right_click_volume_trigger();
        let positions = |s: &Screen| {
            s.app
                .media
                .sound
                .players
                .iter()
                .map(SoundVoice::device_position)
                .collect::<Vec<_>>()
        };
        let paused = positions(&screen);
        assert_eq!(short_pcm.strong_count(), 0, "ended voice retained its PCM");
        assert_eq!(paused.len(), 2);
        std::thread::sleep(Duration::from_millis(160));
        screen.frame();
        let held = positions(&screen);
        screen.right_click_volume_trigger();
        std::thread::sleep(Duration::from_millis(150));
        screen.frame();
        let resumed = positions(&screen);
        println!("paused={paused:?} held={held:?} resumed={resumed:?}");
        for i in 0..2 {
            assert!(paused[i] > 0.1 && (held[i] - paused[i]).abs() < 0.03);
            assert!(resumed[i] > held[i] + 0.05);
        }
        if screen.find_control("slider").is_none() {
            screen.click_volume_trigger();
        }
        screen.click("slider");
        assert_eq!(screen.app.media.audio.volume(), 50);
        std::thread::sleep(Duration::from_millis(150));
        screen.frame();
        let adjusted = positions(&screen);
        println!("adjusted={adjusted:?}");
        for i in 0..2 {
            assert!(adjusted[i] > resumed[i] + 0.05);
        }
        assert_eq!(screen.app.media.sound.stages.len(), 1);
        screen.click("停止试听");
        assert!(screen.app.media.sound.players.is_empty());
        assert!(screen.app.media.sound.stages.is_empty());
    }

    struct Harness {
        state: SoundPreviewState,
        revision: u64,
        volume: u32,
    }
    impl cpui::App for Harness {
        fn ui(&mut self, ui: &mut cpui::Ui<'_>) {
            self.state.poll(ui, self.revision, self.volume);
        }
    }

    #[test]
    fn sound_dispatch_checks_gain_revision_and_latest_click_before_decode() {
        let (tx, requests) = mpsc::channel();
        let mut app = Harness {
            state: SoundPreviewState {
                worker: Some(tx),
                ..Default::default()
            },
            revision: 1,
            volume: 0,
        };
        let mut ctx = cpui::Context::new(crate::ui::ThemeId::ZedOneLight.cpui_theme(false));
        let mut target = cpui::Offscreen::new(400.0, 200.0, 1.0).unwrap();
        app.state.request(PathBuf::new(), "muted".into(), 1);
        ctx.frame(&mut target, &mut app);
        app.volume = 40;
        ctx.frame(&mut target, &mut app);
        assert!(requests.try_recv().is_err());
        app.state.request(PathBuf::new(), "closed".into(), 1);
        app.revision = 2;
        ctx.frame(&mut target, &mut app);
        assert!(requests.try_recv().is_err());
        assert!(app.state.pending.is_none());
        for id in ["superseded", "latest"] {
            app.state.request(PathBuf::new(), id.into(), 2);
        }
        ctx.frame(&mut target, &mut app);
        assert_eq!(&*requests.try_recv().unwrap().id, "latest");
        assert!(requests.try_recv().is_err());
        assert!(app.state.pending.is_some());
    }

    #[test]
    fn sound_stale_decode_is_discarded_after_document_change_or_new_click() {
        let (tx, requests) = mpsc::channel();
        let mut app = Harness {
            state: SoundPreviewState {
                worker: Some(tx),
                ..Default::default()
            },
            revision: 1,
            volume: 40,
        };
        let mut ctx = cpui::Context::new(crate::ui::ThemeId::ZedOneLight.cpui_theme(false));
        let mut target = cpui::Offscreen::new(400.0, 200.0, 1.0).unwrap();
        app.state.request(PathBuf::new(), "old".into(), 1);
        ctx.frame(&mut target, &mut app);
        let old = requests.try_recv().unwrap();
        app.revision = 2;
        ctx.frame(&mut target, &mut app);
        assert!(app.state.pending.is_none());
        assert_eq!(old.active.strong_count(), 0);
        assert!(old.reply.send(Err("stale error".into())).is_err());

        app.state.request(PathBuf::new(), "first".into(), 2);
        ctx.frame(&mut target, &mut app);
        let first = requests.try_recv().unwrap();
        app.state.request(PathBuf::new(), "latest".into(), 2);
        assert_eq!(first.active.strong_count(), 0);
        assert!(first.reply.send(Ok(vec![Vec::new()])).is_err());
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.state.active_id(), Some("latest"));
        assert!(app.state.stages.is_empty());
        assert!(app.state.pending.is_some());

        // If a worker exits without replying, the next click must not be stuck
        // behind a request that can no longer complete.
        drop(requests.try_recv().unwrap());
        ctx.frame(&mut target, &mut app);
        assert!(app.state.worker.is_none());
        assert!(app.state.pending.is_none());
        assert!(app.state.active_id().is_none());
    }
}
