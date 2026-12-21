use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BeatGrid {
    pub bpm: f64,
    pub period: f64,
    pub offset: f64,
    pub confidence: f64,
}

impl BeatGrid {
    pub fn beat_times(&self, until: f64) -> Vec<f64> {
        let mut times = Vec::new();
        let mut t = self.offset;
        while t <= until {
            times.push(t);
            t += self.period;
        }
        times
    }

    pub fn quantize_duration(&self, seconds: f64, min_beats: u32, max_beats: u32) -> f64 {
        let beats = (seconds / self.period).round() as i64;
        let beats = beats.clamp(min_beats as i64, max_beats as i64);
        beats as f64 * self.period
    }
}

struct OnsetEnvelope {
    values: Vec<f64>,
    frame_rate: f64,
}

fn build_onset_envelope(pcm: &[f32], sample_rate: u32) -> OnsetEnvelope {
    let hop = 128usize;
    let frame = 256usize;
    let frame_rate = sample_rate as f64 / hop as f64;
    if pcm.len() < frame {
        return OnsetEnvelope {
            values: Vec::new(),
            frame_rate,
        };
    }
    let mut energies = Vec::new();
    let mut pos = 0usize;
    while pos + frame <= pcm.len() {
        let chunk = &pcm[pos..pos + frame];
        let energy: f64 = chunk.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>()
            / chunk.len() as f64;
        energies.push(energy.ln_1p());
        pos += hop;
    }
    let mut onset = Vec::with_capacity(energies.len());
    for i in 0..energies.len() {
        let flux = if i == 0 {
            0.0
        } else {
            (energies[i] - energies[i - 1]).max(0.0)
        };
        onset.push(flux);
    }
    let mean = onset.iter().sum::<f64>() / onset.len().max(1) as f64;
    OnsetEnvelope {
        values: onset.into_iter().map(|v| v - mean).collect(),
        frame_rate,
    }
}

fn autocorrelation_at(values: &[f64], lag: usize) -> f64 {
    if lag == 0 || values.len() <= lag {
        return 0.0;
    }
    let mut sum = 0.0;
    let mut norm_a = 0.0;
    let mut norm_b = 0.0;
    for i in 0..values.len() - lag {
        sum += values[i] * values[i + lag];
        norm_a += values[i] * values[i];
        norm_b += values[i + lag] * values[i + lag];
    }
    if norm_a <= 1e-12 || norm_b <= 1e-12 {
        0.0
    } else {
        sum / (norm_a * norm_b).sqrt()
    }
}

fn refine_lag(values: &[f64], lag: usize) -> f64 {
    if lag <= 1 || lag + 1 >= values.len() {
        return lag as f64;
    }
    let before = autocorrelation_at(values, lag - 1);
    let center = autocorrelation_at(values, lag);
    let after = autocorrelation_at(values, lag + 1);
    let denominator = before - 2.0 * center + after;
    if denominator.abs() < 1e-12 {
        return lag as f64;
    }
    let shift = 0.5 * (before - after) / denominator;
    lag as f64 + shift.clamp(-0.5, 0.5)
}

pub fn detect_beats(pcm: &[f32], sample_rate: u32) -> Option<BeatGrid> {
    let envelope = build_onset_envelope(pcm, sample_rate);
    let values = &envelope.values;
    if values.len() < 32 {
        return None;
    }
    let min_period = 60.0 / 180.0;
    let max_period = 60.0 / 60.0;
    let min_lag = (min_period * envelope.frame_rate).floor() as usize;
    let max_lag = (max_period * envelope.frame_rate).ceil() as usize;
    if max_lag >= values.len() / 2 {
        return None;
    }
    let mut best_lag = 0usize;
    let mut best_score = f64::NEG_INFINITY;
    let mut best_raw = 0.0f64;
    for lag in min_lag.max(1)..=max_lag {
        let raw = autocorrelation_at(values, lag);
        let period = lag as f64 / envelope.frame_rate;
        let distance = (period / 0.5).log2();
        let preference = (-distance * distance / 0.5).exp();
        let score = raw * (0.5 + 0.5 * preference);
        if score > best_score {
            best_score = score;
            best_lag = lag;
            best_raw = raw;
        }
    }
    if best_lag == 0 || best_raw < 0.05 {
        return None;
    }
    let period_frames = refine_lag(values, best_lag);
    let period = period_frames / envelope.frame_rate;
    let mut best_offset = 0usize;
    let mut best_offset_score = f64::NEG_INFINITY;
    for offset in 0..best_lag {
        let mut score = 0.0;
        let mut position = offset as f64;
        while position < values.len() as f64 {
            let index = position.round() as usize;
            if index < values.len() {
                let onset = values[index].max(0.0);
                score += onset * onset;
            }
            position += period_frames;
        }
        if score > best_offset_score {
            best_offset_score = score;
            best_offset = offset;
        }
    }
    let bpm = 60.0 / period;
    Some(BeatGrid {
        bpm,
        period,
        offset: best_offset as f64 / envelope.frame_rate,
        confidence: best_raw,
    })
}

pub fn detect_beats_in_file(path: &std::path::Path) -> anyhow::Result<Option<BeatGrid>> {
    let pcm = crate::proxy::decode_pcm_mono(path, crate::analysis::AUDIO_SAMPLE_RATE)?;
    Ok(detect_beats(&pcm, crate::analysis::AUDIO_SAMPLE_RATE))
}
