// SPDX-License-Identifier: GPL-3.0-only
//! Native PCM playback without a bundled FMOD DLL: WinMM on Windows, ALSA
//! (which PipeWire and PulseAudio both provide) on Linux.

#[cfg(any(windows, all(target_os = "linux", feature = "gui")))]
fn check_pcm(audio: &crate::core::media::audio::DecodedAudio) -> Result<(), String> {
    if !(1..=2).contains(&audio.channels)
        || !(8_000..=192_000).contains(&audio.sample_rate)
        || audio.samples.is_empty()
        || !audio
            .samples
            .len()
            .is_multiple_of(usize::from(audio.channels))
        || audio.samples.len() > 32 * 1024 * 1024
    {
        return Err("无效或过大的 PCM 播放数据".into());
    }
    Ok(())
}

#[cfg(any(windows, all(target_os = "linux", feature = "gui")))]
fn start_frame(seconds: f64, frames: usize, rate: u32) -> usize {
    let rate = f64::from(rate);
    if seconds >= frames as f64 / rate {
        return frames;
    }
    // A device cursor converted to seconds and back can be just below an
    // integer frame. Never drop a sample on each successive gain change.
    ((seconds * rate).round() as usize).min(frames - 1)
}

#[cfg(windows)]
mod winmm {
    use super::{check_pcm, start_frame};
    use crate::core::media::audio::DecodedAudio;
    use std::sync::Arc;

    #[repr(C, packed(1))]
    struct WaveFormat {
        tag: u16,
        channels: u16,
        rate: u32,
        bytes_per_sec: u32,
        block_align: u16,
        bits: u16,
        extra: u16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct WaveHeader {
        data: *mut i16,
        bytes: u32,
        recorded: u32,
        user: usize,
        flags: u32,
        loops: u32,
        next: usize,
        reserved: usize,
    }

    #[repr(C)]
    struct MmTime {
        kind: u32,
        value: u32,
        padding: u32,
    }

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn waveOutOpen(
            handle: *mut usize,
            device: u32,
            fmt: *const WaveFormat,
            callback: usize,
            instance: usize,
            flags: u32,
        ) -> u32;
        fn waveOutPrepareHeader(handle: usize, header: *mut WaveHeader, size: u32) -> u32;
        fn waveOutUnprepareHeader(handle: usize, header: *mut WaveHeader, size: u32) -> u32;
        fn waveOutWrite(handle: usize, header: *mut WaveHeader, size: u32) -> u32;
        fn waveOutPause(handle: usize) -> u32;
        fn waveOutRestart(handle: usize) -> u32;
        fn waveOutReset(handle: usize) -> u32;
        fn waveOutClose(handle: usize) -> u32;
        fn waveOutGetPosition(handle: usize, time: *mut MmTime, size: u32) -> u32;
        fn waveOutGetErrorTextW(code: u32, text: *mut u16, len: u32) -> u32;
    }

    fn check(code: u32) -> Result<(), String> {
        if code == 0 {
            return Ok(());
        }
        let mut text = [0u16; 256];
        // SAFETY: the writable UTF-16 buffer lives through this synchronous call.
        unsafe {
            waveOutGetErrorTextW(code, text.as_mut_ptr(), text.len() as u32);
        }
        let end = text.iter().position(|&x| x == 0).unwrap_or(text.len());
        Err(format!(
            "音频设备错误 {code}: {}",
            String::from_utf16_lossy(&text[..end])
        ))
    }

    fn fill_pcm(buffer: &mut Vec<i16>, samples: &[i16], volume: u32) {
        buffer.clear();
        buffer.reserve_exact(samples.len());
        match volume {
            0 => buffer.resize(samples.len(), 0),
            100.. => buffer.extend_from_slice(samples),
            _ => {
                let gain = volume as f32 / 100.0;
                buffer.extend(samples.iter().map(|&s| (f32::from(s) * gain) as i16));
            }
        }
    }

    pub struct AudioPlayer {
        handle: usize,
        header: Box<WaveHeader>,
        buffer: Vec<i16>,
        audio: Arc<DecodedAudio>,
        prepared: bool,
        start_frame: usize,
        paused: bool,
    }

    impl AudioPlayer {
        pub fn new(audio: Arc<DecodedAudio>) -> Result<Self, String> {
            check_pcm(&audio)?;
            let align = audio.channels * 2;
            let fmt = WaveFormat {
                tag: 1,
                channels: audio.channels,
                rate: audio.sample_rate,
                bytes_per_sec: audio.sample_rate * u32::from(align),
                block_align: align,
                bits: 16,
                extra: 0,
            };
            let mut handle = 0;
            // SAFETY: valid format and output handle, CALLBACK_NULL, WAVE_MAPPER.
            check(unsafe { waveOutOpen(&mut handle, u32::MAX, &fmt, 0, 0, 0) })?;
            Ok(Self {
                handle,
                header: Box::default(),
                buffer: Vec::new(),
                audio,
                prepared: false,
                start_frame: 0,
                paused: true,
            })
        }

        fn clear(&mut self) -> Result<(), String> {
            // SAFETY: owned device handle. Reset returns all queued buffers before
            // unprepare; only after both succeed may their backing memory move.
            unsafe {
                check(waveOutReset(self.handle))?;
                if self.prepared {
                    check(waveOutUnprepareHeader(
                        self.handle,
                        &mut *self.header,
                        size_of::<WaveHeader>() as u32,
                    ))?;
                    self.prepared = false;
                }
            }
            self.paused = true;
            Ok(())
        }

        pub fn play_from(&mut self, seconds: f64, volume: u32) -> Result<(), String> {
            self.clear()?;
            let channels = usize::from(self.audio.channels);
            let frames = self.audio.samples.len() / channels;
            self.start_frame = start_frame(seconds, frames, self.audio.sample_rate);
            if self.start_frame == frames {
                return Ok(());
            }
            // clear() has returned ownership of the previous queue to us. Reuse
            // its allocation, but always scale from the original, unmodified PCM.
            fill_pcm(
                &mut self.buffer,
                &self.audio.samples[self.start_frame * channels..],
                volume,
            );
            *self.header = WaveHeader {
                data: self.buffer.as_mut_ptr(),
                bytes: (self.buffer.len() * 2) as u32,
                ..Default::default()
            };
            // SAFETY: boxed header and sample buffer are stable until clear/Drop.
            unsafe {
                check(waveOutPrepareHeader(
                    self.handle,
                    &mut *self.header,
                    size_of::<WaveHeader>() as u32,
                ))?;
                self.prepared = true;
                check(waveOutWrite(
                    self.handle,
                    &mut *self.header,
                    size_of::<WaveHeader>() as u32,
                ))?;
            }
            self.paused = false;
            Ok(())
        }

        pub fn pause(&mut self) -> Result<(), String> {
            // SAFETY: owned live handle.
            check(unsafe { waveOutPause(self.handle) })?;
            self.paused = true;
            Ok(())
        }

        pub fn resume(&mut self) -> Result<(), String> {
            // SAFETY: owned live handle; queued memory remains stable while paused.
            check(unsafe { waveOutRestart(self.handle) })?;
            self.paused = false;
            Ok(())
        }

        pub fn stop(&mut self) -> Result<(), String> {
            self.clear()?;
            self.start_frame = 0;
            Ok(())
        }

        pub fn position(&self) -> f64 {
            let mut time = MmTime {
                kind: 2,
                value: 0,
                padding: 0,
            }; // TIME_SAMPLES
            // SAFETY: valid live handle and writable MMTIME union storage.
            let ok =
                unsafe { waveOutGetPosition(self.handle, &mut time, size_of::<MmTime>() as u32) }
                    == 0;
            // Add the seek offset in frames, then convert to seconds only once.
            // Adding two rounded durations could miss the exact end of the track.
            let rate = f64::from(self.audio.sample_rate);
            let elapsed_frames = if !ok || !self.prepared {
                0.0
            } else {
                match time.kind {
                    2 => f64::from(time.value),
                    4 => f64::from(time.value) / (f64::from(self.audio.channels) * 2.0),
                    1 => f64::from(time.value) * rate / 1000.0,
                    _ => 0.0,
                }
            };
            ((self.start_frame as f64 + elapsed_frames) / rate).min(self.audio.duration_seconds())
        }

        pub fn is_playing(&self) -> bool {
            self.prepared && !self.paused && self.position() < self.audio.duration_seconds()
        }
    }

    impl Drop for AudioPlayer {
        fn drop(&mut self) {
            if self.clear().is_err() {
                // A broken driver must not retain dangling pointers. Keep both
                // allocations alive if it refused to return/unprepare the buffer.
                std::mem::forget(std::mem::take(&mut self.buffer));
                std::mem::forget(std::mem::take(&mut self.header));
                return;
            }
            // SAFETY: no prepared or queued buffers remain.
            unsafe {
                waveOutClose(self.handle);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn resubmission_reuses_pcm_and_never_scales_an_already_scaled_sample() {
            let original = [i16::MIN, i16::MAX, -120, 180, -1, 1];
            let mut buffer = Vec::new();
            fill_pcm(&mut buffer, &original, 25);
            assert_eq!(buffer, [-8192, 8191, -30, 45, 0, 0]);
            let allocation = buffer.as_ptr();
            for gain in [0, 25, 100, 200] {
                fill_pcm(&mut buffer, &original[2..], gain);
                assert_eq!(buffer.as_ptr(), allocation);
                match gain {
                    0 => assert_eq!(buffer, [0; 4]),
                    25 => assert_eq!(buffer, [-30, 45, 0, 0]),
                    _ => assert_eq!(buffer, original[2..]),
                }
            }
        }

        #[test]
        fn device_cursor_roundtrips_to_the_same_frame_including_the_end() {
            let frames = 16_384;
            for rate in [22_050, 44_100, 48_000] {
                for frame in 0..=frames {
                    let seconds = frame as f64 / f64::from(rate);
                    assert_eq!(start_frame(seconds, frames, rate), frame);
                }
                let end = frames as f64 / f64::from(rate);
                assert_eq!(start_frame(end.next_down(), frames, rate), frames - 1);
                assert_eq!(start_frame(end + 1., frames, rate), frames);
            }
        }
    }
}

#[cfg(windows)]
pub use winmm::AudioPlayer;

#[cfg(all(target_os = "linux", feature = "gui"))]
mod linux;
#[cfg(all(target_os = "linux", feature = "gui"))]
pub use linux::AudioPlayer;
