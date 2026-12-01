//! Recording from a microphone (voice follow-up): a shell captures samples from the platform
//! (`cpal` on the desktop) and feeds them to a [`Take`], which keeps them as mono 16-bit PCM, shows
//! a level and the time, stops at [`MAX_RECORD_MS`], and makes the WAV that becomes a sound in the
//! message box (then "To text" transcribes it, like any sound). Nothing is recorded until the user
//! presses record, and nothing leaves the device until the message is sent or transcribed.

/// The longest take: ten minutes (about 19 MiB at 16 kHz, under what a transcription takes).
pub const MAX_RECORD_MS: u64 = 10 * 60 * 1000;

/// The rate a take is kept at when the device's rate is higher: speech models want 16 kHz.
pub const TARGET_RATE: u32 = 16_000;

/// One recording in progress.
#[derive(Debug, Clone)]
pub struct Take {
    in_rate: u32,
    rate: u32,
    /// Fractional position in the input, for the resampler (input frames per kept frame).
    step: f64,
    pos: f64,
    samples: Vec<i16>,
    level: f32,
}

impl Take {
    /// A take from a device that gives `in_rate` frames a second; kept at [`TARGET_RATE`] (or the
    /// device's rate when it is lower).
    pub fn new(in_rate: u32) -> Self {
        let in_rate = in_rate.max(1);
        let rate = in_rate.min(TARGET_RATE);
        Self { in_rate, rate, step: in_rate as f64 / rate as f64, pos: 0.0, samples: Vec::new(), level: 0.0 }
    }

    /// The rate the take is kept at.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Adds `data`, interleaved with `channels` channels, as floats in -1..1: mixed to mono and
    /// resampled (nearest frame). Ignored once the take is full.
    pub fn push_f32(&mut self, data: &[f32], channels: u16) {
        let ch = usize::from(channels.max(1));
        let frames = data.len() / ch;
        let mut peak = 0f32;
        let max = self.max_samples();
        while (self.pos as usize) < frames && self.samples.len() < max {
            let i = self.pos as usize * ch;
            let v = data[i..i + ch].iter().sum::<f32>() / ch as f32;
            let v = v.clamp(-1.0, 1.0);
            peak = peak.max(v.abs());
            self.samples.push((v * i16::MAX as f32) as i16);
            self.pos += self.step;
        }
        self.pos -= frames as f64;
        if self.pos < 0.0 {
            self.pos = 0.0;
        }
        self.level = peak;
    }

    /// Adds 16-bit samples, interleaved with `channels` channels.
    pub fn push_i16(&mut self, data: &[i16], channels: u16) {
        let f: Vec<f32> = data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
        self.push_f32(&f, channels);
    }

    fn max_samples(&self) -> usize {
        (MAX_RECORD_MS * u64::from(self.rate) / 1000) as usize
    }

    /// How long the take is.
    pub fn duration_ms(&self) -> u64 {
        self.samples.len() as u64 * 1000 / u64::from(self.rate)
    }

    /// It reached [`MAX_RECORD_MS`]; the shell stops recording.
    pub fn is_full(&self) -> bool {
        self.samples.len() >= self.max_samples()
    }

    /// The loudest sample of the last chunk, 0..1, for a level meter.
    pub fn level(&self) -> f32 {
        self.level
    }

    /// Nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// What the record button says while recording: `Recording 00:07`.
    pub fn label(&self) -> String {
        format!("Recording {}", crate::audio::clock(self.duration_ms()))
    }

    /// The take as a mono 16-bit WAV.
    pub fn wav(&self) -> Vec<u8> {
        wav_i16(self.rate, 1, &self.samples)
    }

    /// The device's rate this take was started with.
    pub fn input_rate(&self) -> u32 {
        self.in_rate
    }
}

/// `samples` (interleaved, `channels` channels, `rate` frames a second) as a 16-bit PCM WAV.
pub fn wav_i16(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let block = channels * 2;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&channels.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    w.extend_from_slice(&block.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        w.extend_from_slice(&s.to_le_bytes());
    }
    w
}

/// The name a take gets in the message box: `recording-00m07s.wav`.
pub fn file_name(duration_ms: u64) -> String {
    let s = duration_ms / 1000;
    format!("recording-{:02}m{:02}s.wav", s / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stereo_48k_take_is_kept_as_mono_16k_and_reads_back_as_a_wav() {
        let mut t = Take::new(48_000);
        assert_eq!(t.rate(), 16_000);
        // One second of stereo: left 0.5, right -0.5 then 0.5 → mono 0 then 0.5.
        let mut data = Vec::new();
        for i in 0..48_000 {
            if i < 24_000 {
                data.extend([0.5, -0.5]);
            } else {
                data.extend([0.5, 0.5]);
            }
        }
        for chunk in data.chunks(960) {
            t.push_f32(chunk, 2);
        }
        assert_eq!(t.duration_ms(), 1000);
        assert!((t.level() - 0.5).abs() < 0.01);
        let wav = t.wav();
        assert_eq!(crate::audio::duration_ms(&wav), Some(1000));
        assert_eq!(&wav[22..28], &[1, 0, 0x80, 0x3E, 0, 0], "mono, 16 kHz");
        assert_eq!(t.label(), "Recording 0:01");
        assert_eq!(file_name(t.duration_ms()), "recording-00m01s.wav");
    }

    #[test]
    fn a_take_stops_at_the_limit_and_a_slow_device_keeps_its_rate() {
        let mut t = Take::new(8_000);
        assert_eq!(t.rate(), 8_000);
        let second = vec![0i16; 8_000];
        for _ in 0..(MAX_RECORD_MS / 1000 + 5) {
            t.push_i16(&second, 1);
        }
        assert!(t.is_full());
        assert_eq!(t.duration_ms(), MAX_RECORD_MS);
        assert!(Take::new(44_100).is_empty());
    }
}
