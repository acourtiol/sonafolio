//! Conservative recovery of quiet replies in mono 16 kHz transcription copies.
//! Each source owns its own noise estimate. No lookahead or change in sample count.
pub const FRAME_SAMPLES: usize = 1600;
pub const VOICE_RMS: f64 = 250.0;
const MAX_GAIN: f64 = 8.0;

#[derive(Default)]
pub struct QuietSpeech {
    floor: f64,
    observed: u8,
    remaining: u8,
    previous_gain: f64,
}

impl QuietSpeech {
    /// Process one 100 ms PCM16 frame. Returns whether to count it as voiced.
    /// The caller retains the original recording separately.
    pub fn process(&mut self, frame: &mut [i16]) -> bool {
        let level = rms(frame);
        if level >= VOICE_RMS {
            self.remaining = 0;
            self.previous_gain = 0.0;
            return true;
        }
        if !self.detect(frame, level, 3.2) {
            self.previous_gain = 0.0;
            return false;
        }
        // Target at most 500 RMS. Even if all energy were in one sample
        // its amplitude could not exceed 500 * sqrt(1600) = 20,000.
        let gain = MAX_GAIN.min(VOICE_RMS * 2.0 / level);
        // Smooth changes across voiced frames. Limit the previous gain to
        // the headroom of the next 5 ms, even on a sudden transient.
        let peak = frame[..80]
            .iter()
            .map(|s| s.unsigned_abs())
            .max()
            .unwrap_or(0);
        let start = self
            .previous_gain
            .max(1.0)
            .min(32767.0 / f64::from(peak.max(1)));
        for (i, sample) in frame.iter_mut().enumerate() {
            let factor = start + (gain - start) * (i.min(80) as f64 / 80.0);
            *sample = (f64::from(*sample) * factor).round() as i16;
        }
        self.previous_gain = gain;
        true
    }

    fn detect(&mut self, frame: &[i16], level: f64, separation: f64) -> bool {
        // Wait for 300 ms of local background before opening a quieter window.
        // Require separation from background and syllabic variation. This avoids
        // boosting steady hum, DC offsets and stationary broadband noise.
        let candidate = frame.len() == FRAME_SAMPLES
            && self.observed >= 3
            && level >= (VOICE_RMS / MAX_GAIN).max(self.floor * separation)
            && modulated(frame, level, self.remaining > 0);
        if candidate {
            if self.remaining == 0 {
                self.remaining = 10;
            }
            self.remaining -= 1;
            return true;
        }
        self.remaining = 0;
        // Adapt quickly to quieter surroundings but resist transient peaks.
        if self.observed == 0 || level < self.floor {
            self.floor = level;
        } else {
            self.floor += (0.2 * (level - self.floor)).min(4.0);
        }
        self.observed = self.observed.saturating_add(1);
        false
    }
}

// A retained file allows us to wait for the end of a reply and apply a
// single gain across it. Requiring 18 dB above the floor avoids amplifying
// background changes that can hide words from the long-form decoder.
#[derive(Default)]
pub(crate) struct FileRecovery {
    detector: QuietSpeech,
    count: usize,
}

impl FileRecovery {
    pub(crate) fn observe(&mut self, frame: &[i16], previous: &mut [f32]) {
        let level = rms(frame);
        if level >= VOICE_RMS {
            *self = Self::default();
        } else if self.detector.detect(frame, level, 8.0) {
            self.count += 1;
        } else {
            self.finish(previous);
        }
    }

    pub(crate) fn finish(&mut self, data: &mut [f32]) {
        let frames = std::mem::take(&mut self.count);
        if !(2..10).contains(&frames) {
            return;
        }
        let len = frames * FRAME_SAMPLES;
        let start = data.len() - len;
        let reply = &mut data[start..];
        let peak = reply.iter().fold(0.0_f32, |p, s| p.max(s.abs()));
        let gain = MAX_GAIN.min(0.9 / f64::from(peak));
        if gain > 1.0 {
            for (i, sample) in reply.iter_mut().enumerate() {
                *sample *= envelope(i, len, gain) as f32;
            }
        }
    }
}

// Five millisecond ramps preserve continuity at the edges of a boosted region.
fn envelope(i: usize, len: usize, gain: f64) -> f64 {
    let fade = i.min(len - 1 - i).min(80) as f64 / 80.0;
    1.0 + (gain - 1.0) * fade
}

pub fn rms(samples: &[i16]) -> f64 {
    let energy: f64 = samples.iter().map(|&s| f64::from(s).powi(2)).sum();
    (energy / samples.len().max(1) as f64).sqrt()
}

fn modulated(frame: &[i16], level: f64, continuing: bool) -> bool {
    let mut variation = 0.0;
    let mut active = 0;
    let mut sum = 0.0;
    let mut squares = 0.0;
    for chunk in frame.as_chunks::<160>().0 {
        let sublevel = rms(chunk);
        variation += (sublevel - level).powi(2);
        if sublevel >= level * 0.5 {
            active += 1;
            sum += sublevel;
            squares += sublevel * sublevel;
        }
    }
    if continuing {
        return active >= 3 && variation >= 10.0 * (0.075 * level).powi(2);
    }
    // A fan or a tone starting halfway through a frame also changes the
    // overall RMS. Require variation within the audible part of the onset.
    let count = f64::from(active);
    active >= 3
        && variation >= 10.0 * (0.28 * level).powi(2)
        && squares / count - (sum / count).powi(2) >= (0.1 * level).powi(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply() -> Vec<i16> {
        (0..FRAME_SAMPLES)
            .map(|i| {
                let amplitude = if i < FRAME_SAMPLES / 2 { 120 } else { 55 };
                if i % 80 < 40 { amplitude } else { -amplitude }
            })
            .collect()
    }

    #[test]
    fn file_gain_requires_an_isolated_reply() {
        let silence = [0; FRAME_SAMPLES];
        let loud = [700; FRAME_SAMPLES];
        let quiet = reply();
        for (next, isolated) in [(&silence, true), (&loud, false)] {
            let mut recovery = FileRecovery::default();
            let mut data = Vec::new();
            for frame in [&silence[..], &silence, &silence, &quiet, &quiet] {
                recovery.observe(frame, &mut data);
                data.extend(frame.iter().map(|&s| f32::from(s) / 32768.0));
            }
            let original = data.clone();
            recovery.observe(next, &mut data);
            recovery.finish(&mut data);
            assert_eq!(data != original, isolated);
        }
    }

    #[test]
    fn gain_is_local_to_a_source_and_never_exceeds_headroom() {
        let mut quiet = QuietSpeech::default();
        let mut busy = QuietSpeech::default();
        for _ in 0..10 {
            assert!(!quiet.process(&mut [3; FRAME_SAMPLES]));
            assert!(!busy.process(&mut [60; FRAME_SAMPLES]));
        }
        let mut signal = reply();
        let original = signal.clone();
        assert!(!busy.process(&mut signal));
        assert_eq!(signal, original);
        assert!(quiet.process(&mut signal));
        assert!(rms(&signal) > VOICE_RMS);
        assert!(
            signal
                .iter()
                .zip(&original)
                .all(|(&v, &s)| v.unsigned_abs() <= 8 * s.unsigned_abs())
        );
        let mut transient = reply();
        transient[80] = 9000;
        assert!(!quiet.process(&mut transient));
        assert_eq!(transient[80], 9000);
        let mut normal = [i16::MIN; FRAME_SAMPLES];
        assert!(quiet.process(&mut normal));
        assert_eq!(normal, [i16::MIN; FRAME_SAMPLES]);
    }

    #[test]
    fn gain_is_continuous_across_frames_and_stops_at_steady_noise() {
        let mut detector = QuietSpeech::default();
        for _ in 0..5 {
            detector.process(&mut [0; FRAME_SAMPLES]);
        }
        let mut first = reply();
        let mut second = first.clone();
        let start = second[0];
        let end = first[FRAME_SAMPLES - 1];
        assert!(detector.process(&mut first));
        assert!(detector.process(&mut second));
        assert!(second[0] > start);
        assert!(
            (f64::from(second[0]) / f64::from(start)
                - f64::from(first[FRAME_SAMPLES - 1]) / f64::from(end))
            .abs()
                < 0.02
        );
        let mut stationary = [74; FRAME_SAMPLES];
        assert!(!detector.process(&mut stationary));
        assert_eq!(stationary, [74; FRAME_SAMPLES]);
        for _ in 0..6 {
            detector.process(&mut [0; FRAME_SAMPLES]);
        }
        stationary[..FRAME_SAMPLES / 2].fill(0);
        assert!(!detector.process(&mut stationary));
    }

    #[test]
    fn stationary_noise_impulses_and_partial_frames_are_untouched() {
        let mut detector = QuietSpeech::default();
        let mut seed = 42u32;
        for kind in 0..4 {
            for _ in 0..6 {
                detector.process(&mut [0; FRAME_SAMPLES]);
            }
            for _ in 0..40 {
                let mut frame: Vec<i16> = (0..FRAME_SAMPLES)
                    .map(|i| match kind {
                        0 => 90,
                        1 => {
                            (90.0 * (i as f64 * std::f64::consts::TAU * 60.0 / 16000.0).sin())
                                as i16
                        }
                        2 => {
                            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                            (seed >> 24) as i16 - 128
                        }
                        _ => {
                            if i == 800 {
                                3000
                            } else {
                                0
                            }
                        }
                    })
                    .collect();
                let original = frame.clone();
                assert!(!detector.process(&mut frame));
                assert_eq!(frame, original);
            }
        }
        assert!(!detector.process(&mut reply()[..800]));
    }
}
