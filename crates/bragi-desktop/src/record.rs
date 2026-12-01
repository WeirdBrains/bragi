//! The desktop's microphone: `cpal`'s default input device feeds a [`bragi_core::record::Take`]
//! while the user records, and stopping gives the take back to become a sound in the message box.
//! The operating system asks for microphone access the first time (macOS shows the app's
//! `NSMicrophoneUsageDescription`); refused or missing input is said in a sentence. With
//! `BRAGI_AUDIO=null` (the headless scenario) no device is opened and a quiet tone stands in.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use bragi_core::record::Take;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// A recording in progress.
pub struct Recorder {
    take: Arc<Mutex<Take>>,
    /// Kept alive while recording; `None` for the stand-in.
    _stream: Option<cpal::Stream>,
    started: Instant,
}

impl Recorder {
    /// Starts recording from the default input device (or the stand-in with `BRAGI_AUDIO=null`).
    pub fn start() -> Result<Self, String> {
        if std::env::var("BRAGI_AUDIO").is_ok_and(|v| v == "null") {
            return Ok(Self::stand_in());
        }
        let host = cpal::default_host();
        let device = host.default_input_device().ok_or("No microphone found: plug one in, or allow Bragi to use it in the system settings.")?;
        let config = device.default_input_config().map_err(|e| format!("The microphone can't be opened: {e}"))?;
        let format = config.sample_format();
        let config: cpal::StreamConfig = config.into();
        let take = Arc::new(Mutex::new(Take::new(config.sample_rate.0)));
        let channels = config.channels;
        let err = |e: cpal::StreamError| eprintln!("bragi: microphone: {e}");
        let stream = match format {
            cpal::SampleFormat::F32 => {
                let t = take.clone();
                device.build_input_stream(&config, move |d: &[f32], _: &_| t.lock().unwrap().push_f32(d, channels), err, None)
            }
            cpal::SampleFormat::I16 => {
                let t = take.clone();
                device.build_input_stream(&config, move |d: &[i16], _: &_| t.lock().unwrap().push_i16(d, channels), err, None)
            }
            cpal::SampleFormat::U16 => {
                let t = take.clone();
                device.build_input_stream(
                    &config,
                    move |d: &[u16], _: &_| {
                        let f: Vec<f32> = d.iter().map(|&s| (s as f32 - 32768.0) / 32768.0).collect();
                        t.lock().unwrap().push_f32(&f, channels)
                    },
                    err,
                    None,
                )
            }
            other => return Err(format!("The microphone gives {other:?} samples, which Bragi can't record yet.")),
        }
        .map_err(|e| format!("The microphone can't be opened: {e}"))?;
        stream.play().map_err(|e| format!("The microphone can't start: {e}"))?;
        Ok(Self { take, _stream: Some(stream), started: Instant::now() })
    }

    /// The stand-in: no device, a quiet tone for as long as it runs.
    pub fn stand_in() -> Self {
        Self { take: Arc::new(Mutex::new(Take::new(bragi_core::record::TARGET_RATE))), _stream: None, started: Instant::now() }
    }

    /// Feeds the stand-in up to now (a quiet 220 Hz tone, one chunk per call).
    fn fill_stand_in(&self) {
        if self._stream.is_some() {
            return;
        }
        let mut t = self.take.lock().unwrap();
        let want = (self.started.elapsed().as_millis() as u64).min(bragi_core::record::MAX_RECORD_MS);
        let have = t.duration_ms();
        if want > have {
            let rate = t.rate() as u64;
            let n = ((want - have) * rate / 1000) as usize;
            let start = have * rate / 1000;
            let chunk: Vec<f32> =
                (0..n).map(|i| ((start + i as u64) as f32 / rate as f32 * 220.0 * std::f32::consts::TAU).sin() * 0.2).collect();
            t.push_f32(&chunk, 1);
        }
    }

    /// `Recording 0:07` and the level (0..1), for the button.
    pub fn status(&self) -> (String, f32, bool) {
        self.fill_stand_in();
        let t = self.take.lock().unwrap();
        (t.label(), t.level(), t.is_full())
    }

    /// Stops and gives the take back.
    pub fn stop(self) -> Take {
        self.fill_stand_in();
        let take = self.take.lock().unwrap().clone();
        drop(self._stream);
        take
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stand_in_records_for_as_long_as_it_runs() {
        let r = Recorder::stand_in();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let (label, level, full) = r.status();
        assert!(label.starts_with("Recording 0:0"), "{label}");
        assert!(level > 0.1 && !full);
        let take = r.stop();
        assert!(take.duration_ms() >= 250, "{}", take.duration_ms());
        assert_eq!(bragi_core::audio::duration_ms(&take.wav()), Some(take.duration_ms()));
    }
}
