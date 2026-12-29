//! Physically-modeled 44.1 kHz procedural footstep foley synthesizer and multi-surface bank.
//!
//! Synthesizes 6 distinct organic variations per [`FootstepSurface`] (`Grass`, `Dirt`, `Stone`,
//! `Wood`) using two-phase heel-strike / toe-roll envelopes, Paul Kellet pink noise, 2-pole
//! biquad filters, and warm spectral rolloff — eliminating harsh single-sample static clicks.

use crate::FootstepSurface;
use kira::sound::static_sound::StaticSoundData;
use std::{
    f64::consts::PI,
    io::Cursor,
    path::{Path, PathBuf},
};

pub(crate) const SAMPLE_RATE: u32 = 44_100;
pub(crate) const VARIATIONS_PER_SURFACE: usize = 6;
const DURATION_MS: usize = 225;
const NUM_SAMPLES: usize = (SAMPLE_RATE as usize * DURATION_MS) / 1000;

struct XorShift64(u64);

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform float in `[-1.0, 1.0]`.
    #[allow(clippy::cast_precision_loss)]
    fn next_signed(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64 / ((1u64 << 53) as f64)) * 2.0 - 1.0
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[allow(clippy::cast_precision_loss)]
    fn next_unit(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        bits as f64 / ((1u64 << 53) as f64)
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_unit()
    }
}

/// Warm `-3 dB/octave` pink noise filter (Paul Kellet 3-pole economy approximation).
#[derive(Default)]
struct PinkNoise {
    b0: f64,
    b1: f64,
    b2: f64,
}

impl PinkNoise {
    fn next(&mut self, rng: &mut XorShift64) -> f64 {
        let w = rng.next_signed();
        self.b0 = 0.99765 * self.b0 + w * 0.099_046;
        self.b1 = 0.96300 * self.b1 + w * 0.296_516_4;
        self.b2 = 0.57000 * self.b2 + w * 1.052_691_3;
        (self.b0 + self.b1 + self.b2 + w * 0.1848) * 0.20
    }
}

/// Direct Form II transposed 2-pole biquad filter (`f64` precision for low-frequency stability).
#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn lowpass(freq_hz: f64, q: f64, sr: f64) -> Self {
        let w0 = 2.0 * PI * (freq_hz / sr).clamp(0.0005, 0.45);
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) * 0.5) / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: ((1.0 - cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn bandpass(freq_hz: f64, q: f64, sr: f64) -> Self {
        let w0 = 2.0 * PI * (freq_hz / sr).clamp(0.0005, 0.45);
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Smooth zero-click attack / exponential-decay envelope.
fn smooth_env(t: f64, onset_sec: f64, attack_sec: f64, tau_sec: f64) -> f64 {
    let dt = t - onset_sec;
    if dt <= 0.0 {
        return 0.0;
    }
    let rise = if dt < attack_sec {
        0.5 * (1.0 - (PI * dt / attack_sec).cos())
    } else {
        1.0
    };
    let fall = (-(dt - attack_sec).max(0.0) / tau_sec.max(0.001)).exp();
    rise * fall
}

/// Smooth symmetric Hann window pulse centered around `[start, start + width]`.
fn hann_pulse(t: f64, start: f64, width: f64) -> f64 {
    let dt = t - start;
    if dt <= 0.0 || dt >= width {
        return 0.0;
    }
    0.5 * (1.0 - (2.0 * PI * dt / width).cos())
}

#[derive(Clone, Copy)]
struct Grain {
    start: f64,
    width: f64,
    amp: f64,
}

#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub(crate) fn synthesize_samples(surface: FootstepSurface, variation: usize) -> Vec<f32> {
    let sr = f64::from(SAMPLE_RATE);
    let surface_salt = match surface {
        FootstepSurface::Grass => 0x51A7_1001_u64,
        FootstepSurface::Dirt => 0x51A7_2002_u64,
        FootstepSurface::Stone => 0x51A7_3003_u64,
        FootstepSurface::Wood => 0x51A7_4004_u64,
    };
    let mut rng = XorShift64::new(
        surface_salt ^ ((variation as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
    );
    let mut pink_body = PinkNoise::default();
    let mut pink_tex = PinkNoise::default();
    let mut pink_grain = PinkNoise::default();

    let (body_f0, body_f1, body_tau, body_gain, body_lpf_hz) = match surface {
        FootstepSurface::Grass => (
            rng.range(76.0, 94.0),
            rng.range(38.0, 48.0),
            rng.range(0.020, 0.028),
            rng.range(0.32, 0.42),
            rng.range(155.0, 195.0),
        ),
        FootstepSurface::Dirt => (
            rng.range(92.0, 114.0),
            rng.range(44.0, 56.0),
            rng.range(0.018, 0.026),
            rng.range(0.42, 0.54),
            rng.range(190.0, 240.0),
        ),
        FootstepSurface::Stone => (
            rng.range(135.0, 168.0),
            rng.range(64.0, 82.0),
            rng.range(0.011, 0.016),
            rng.range(0.44, 0.56),
            rng.range(260.0, 340.0),
        ),
        FootstepSurface::Wood => (
            rng.range(102.0, 128.0),
            rng.range(56.0, 72.0),
            rng.range(0.026, 0.036),
            rng.range(0.48, 0.58),
            rng.range(220.0, 290.0),
        ),
    };

    let (tex_band_hz, tex_band_q, tex_cut_hz, tex_gain, roll_onset, roll_attack, roll_tau) =
        match surface {
            FootstepSurface::Grass => (
                rng.range(620.0, 860.0),
                0.82,
                rng.range(1450.0, 1750.0),
                rng.range(0.58, 0.72),
                rng.range(0.018, 0.034),
                rng.range(0.016, 0.024),
                rng.range(0.055, 0.078),
            ),
            FootstepSurface::Dirt => (
                rng.range(460.0, 720.0),
                0.90,
                rng.range(1650.0, 2000.0),
                rng.range(0.52, 0.66),
                rng.range(0.020, 0.036),
                rng.range(0.012, 0.018),
                rng.range(0.044, 0.064),
            ),
            FootstepSurface::Stone => (
                rng.range(780.0, 1180.0),
                1.05,
                rng.range(1850.0, 2250.0),
                rng.range(0.24, 0.34),
                rng.range(0.046, 0.068),
                rng.range(0.006, 0.010),
                rng.range(0.022, 0.034),
            ),
            FootstepSurface::Wood => (
                rng.range(500.0, 820.0),
                0.95,
                rng.range(1500.0, 1850.0),
                rng.range(0.28, 0.38),
                rng.range(0.036, 0.054),
                rng.range(0.009, 0.015),
                rng.range(0.030, 0.046),
            ),
        };

    let (grain_count, grain_bp_hz, grain_bp_q, grain_gain, grain_min_w, grain_max_w) = match surface
    {
        FootstepSurface::Grass => (5usize, rng.range(980.0, 1380.0), 1.35, 0.32, 0.012, 0.024),
        FootstepSurface::Dirt => (9usize, rng.range(820.0, 1320.0), 1.50, 0.42, 0.005, 0.012),
        FootstepSurface::Stone => (3usize, rng.range(950.0, 1450.0), 1.60, 0.20, 0.004, 0.008),
        FootstepSurface::Wood => (4usize, rng.range(680.0, 1080.0), 1.45, 0.22, 0.006, 0.014),
    };

    let mut grains = Vec::with_capacity(grain_count);
    for g in 0..grain_count {
        let base = 0.012 + (g as f64 / grain_count.max(1) as f64) * 0.105;
        grains.push(Grain {
            start: (base + rng.range(-0.008, 0.014)).max(0.006),
            width: rng.range(grain_min_w, grain_max_w),
            amp: rng.range(0.45, 1.0),
        });
    }

    let mut body_lp = Biquad::lowpass(body_lpf_hz, 0.72, sr);
    let mut tex_band = Biquad::bandpass(tex_band_hz, tex_band_q, sr);
    let mut tex_cut = Biquad::lowpass(tex_cut_hz, 0.70, sr);
    let mut grain_bp = Biquad::bandpass(grain_bp_hz, grain_bp_q, sr);
    let warm_cutoff = match surface {
        FootstepSurface::Grass => 1850.0,
        FootstepSurface::Dirt => 2150.0,
        FootstepSurface::Wood => 1950.0,
        FootstepSurface::Stone => 2400.0,
    };
    let mut master_lp = Biquad::lowpass(warm_cutoff, 0.707, sr);

    let heel_attack = match surface {
        FootstepSurface::Grass => rng.range(0.009, 0.014),
        FootstepSurface::Dirt => rng.range(0.007, 0.011),
        FootstepSurface::Wood => rng.range(0.005, 0.008),
        FootstepSurface::Stone => rng.range(0.004, 0.007),
    };
    let cavity_freq = match surface {
        FootstepSurface::Wood => rng.range(215.0, 265.0),
        FootstepSurface::Stone => rng.range(250.0, 310.0),
        _ => 0.0,
    };
    let cavity_tau = if surface == FootstepSurface::Wood {
        0.024
    } else {
        0.009
    };
    let cavity_gain = match surface {
        FootstepSurface::Wood => 0.22,
        FootstepSurface::Stone => 0.24,
        _ => 0.0,
    };

    let mut buf = vec![0.0_f64; NUM_SAMPLES];
    let mut phase_body = 0.0_f64;
    let mut phase_toe = 0.0_f64;
    let mut phase_cav = 0.0_f64;
    let mut dc_prev_x = 0.0_f64;
    let mut dc_prev_y = 0.0_f64;

    for (i, out) in buf.iter_mut().enumerate() {
        let t = i as f64 / sr;

        // 1. Heel-strike low-frequency body impact.
        let freq_now = body_f1 + (body_f0 - body_f1) * (-t / 0.016).exp();
        phase_body += 2.0 * PI * freq_now / sr;
        let heel_env = smooth_env(t, 0.0, heel_attack, body_tau);
        let body_noise = body_lp.process(pink_body.next(&mut rng));
        let mut sample = (phase_body.sin() * 0.72 + body_noise * 1.15) * heel_env * body_gain;

        // Optional wood cavity / stone mid-sole knock resonance.
        if cavity_gain > 0.0 {
            phase_cav += 2.0 * PI * cavity_freq / sr;
            let cav_env = smooth_env(t, 0.001, heel_attack * 0.8, cavity_tau);
            sample += phase_cav.sin() * cav_env * cavity_gain;
        }

        // Subtle secondary toe-down weight settle (gives human 2-beat cadence).
        let toe_freq =
            body_f1 * 1.25 + (body_f0 * 0.85) * (-(t - roll_onset).max(0.0) / 0.014).exp();
        if t >= roll_onset {
            phase_toe += 2.0 * PI * toe_freq / sr;
        }
        let toe_body_env = smooth_env(t, roll_onset, heel_attack * 1.35, body_tau * 0.9);
        let toe_weight = match surface {
            FootstepSurface::Stone => 0.45,
            FootstepSurface::Wood => 0.36,
            FootstepSurface::Dirt => 0.28,
            FootstepSurface::Grass => 0.22,
        };
        sample += phase_toe.sin() * toe_body_env * body_gain * toe_weight;

        // 2. Band-limited organic surface swish / soil compression.
        let tex_env = smooth_env(t, roll_onset * 0.55, roll_attack, roll_tau);
        let tex_raw = tex_cut.process(tex_band.process(pink_tex.next(&mut rng)));
        sample += tex_raw * tex_env * tex_gain;

        // 3. Scattered micro-grains (grass blades bending / fine trail soil crunch).
        let mut grain_env = 0.0;
        for grain in &grains {
            grain_env += hann_pulse(t, grain.start, grain.width) * grain.amp;
        }
        if grain_env > 0.0 {
            let g_sig = grain_bp.process(pink_grain.next(&mut rng));
            sample += g_sig * grain_env * grain_gain;
        } else {
            let _ = grain_bp.process(0.0);
        }

        // 4. Warm master rolloff + DC blocker.
        let warm = master_lp.process(sample);
        let dc = warm - dc_prev_x + 0.995 * dc_prev_y;
        dc_prev_x = warm;
        dc_prev_y = dc;
        *out = dc;
    }

    // Soft saturation, peak normalization to 0.58 headroom, and click-free fade-in/out.
    let mut peak = 1e-6_f64;
    for s in &mut buf {
        *s = (*s * 1.15).tanh();
        peak = peak.max(s.abs());
    }
    let scale = 0.58 / peak;
    let fade_in = (SAMPLE_RATE as usize * 4) / 1000;
    let fade_out = (SAMPLE_RATE as usize * 20) / 1000;
    #[allow(clippy::cast_possible_truncation)]
    buf.iter()
        .enumerate()
        .map(|(i, &s)| {
            let mut g = scale;
            if i < fade_in {
                g *= 0.5 * (1.0 - (PI * i as f64 / fade_in as f64).cos());
            }
            if i + fade_out >= NUM_SAMPLES {
                let rem = NUM_SAMPLES.saturating_sub(1 + i);
                g *= 0.5 * (1.0 - (PI * rem as f64 / fade_out as f64).cos());
            }
            (s * g).clamp(-0.98, 0.98) as f32
        })
        .collect()
}

fn encode_mono_pcm16_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    #[allow(clippy::cast_possible_truncation)]
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        #[allow(clippy::cast_possible_truncation)]
        let q = (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        wav.extend_from_slice(&q.to_le_bytes());
    }
    wav
}

fn load_custom_surface_clips(root: &Path, surface: FootstepSurface) -> Vec<StaticSoundData> {
    let dir = root.join("assets/audio/footsteps");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let prefix = match surface {
        FootstepSurface::Grass => "grass",
        FootstepSurface::Dirt => "dirt",
        FootstepSurface::Stone => "stone",
        FootstepSurface::Wood => "wood",
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let stem_ok = p
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.to_ascii_lowercase().starts_with(prefix));
            let ext_ok = p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                e.eq_ignore_ascii_case("wav")
                    || e.eq_ignore_ascii_case("ogg")
                    || e.eq_ignore_ascii_case("opus")
            });
            stem_ok && ext_ok && p.is_file()
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| StaticSoundData::from_file(p).ok())
        .filter(|d| !d.frames.is_empty())
        .collect()
}

pub(crate) struct FootstepBank {
    grass: Vec<StaticSoundData>,
    dirt: Vec<StaticSoundData>,
    stone: Vec<StaticSoundData>,
    wood: Vec<StaticSoundData>,
    rng: XorShift64,
    last_idx: [usize; 4],
    prev_idx: [usize; 4],
    left: bool,
}

impl FootstepBank {
    pub(crate) fn new(project_root: &Path) -> Result<Self, String> {
        let build_surface = |surface: FootstepSurface| -> Result<Vec<StaticSoundData>, String> {
            let custom = load_custom_surface_clips(project_root, surface);
            if !custom.is_empty() {
                return Ok(custom);
            }
            let mut out = Vec::with_capacity(VARIATIONS_PER_SURFACE);
            for v in 0..VARIATIONS_PER_SURFACE {
                let pcm = synthesize_samples(surface, v);
                let wav = encode_mono_pcm16_wav(&pcm, SAMPLE_RATE);
                let data = StaticSoundData::from_cursor(Cursor::new(wav))
                    .map_err(|e| format!("footstep synth decode failed: {e}"))?;
                out.push(data);
            }
            Ok(out)
        };
        Ok(Self {
            grass: build_surface(FootstepSurface::Grass)?,
            dirt: build_surface(FootstepSurface::Dirt)?,
            stone: build_surface(FootstepSurface::Stone)?,
            wood: build_surface(FootstepSurface::Wood)?,
            rng: XorShift64::new(0xF007_57E9_2026_1227),
            last_idx: [usize::MAX; 4],
            prev_idx: [usize::MAX; 4],
            left: false,
        })
    }

    pub(crate) fn next_clip(
        &mut self,
        surface: FootstepSurface,
        sprinting: bool,
        landing: bool,
    ) -> StaticSoundData {
        self.left = !self.left;
        let slot = surface.index();
        let clips = match surface {
            FootstepSurface::Grass => &self.grass,
            FootstepSurface::Dirt => &self.dirt,
            FootstepSurface::Stone => &self.stone,
            FootstepSurface::Wood => &self.wood,
        };
        let len = clips.len();
        let mut idx = if len <= 1 {
            0
        } else {
            #[allow(clippy::cast_possible_truncation)]
            let pick = (self.rng.next_u64() as usize) % len;
            pick
        };
        if len >= 3 && (idx == self.last_idx[slot] || idx == self.prev_idx[slot]) {
            idx = (idx + 1) % len;
            if idx == self.last_idx[slot] || idx == self.prev_idx[slot] {
                idx = (idx + 1) % len;
            }
        } else if len == 2 && idx == self.last_idx[slot] {
            idx = 1 - idx;
        }
        self.prev_idx[slot] = self.last_idx[slot];
        self.last_idx[slot] = idx;

        let pitch_jitter = self.rng.range(-0.045, 0.045);
        let vol_jitter = self.rng.range(-1.2, 1.2);
        let foot_rate = if self.left { 0.985 } else { 1.015 };
        let base_rate = if landing {
            0.86
        } else if sprinting {
            1.05
        } else {
            0.99
        };
        let base_db = if landing {
            -11.5
        } else if sprinting {
            -13.5
        } else {
            -18.0
        };
        let pan = if landing {
            0.0
        } else if self.left {
            -0.055
        } else {
            0.055
        };

        #[allow(clippy::cast_possible_truncation)]
        clips[idx]
            .volume((base_db + vol_jitter) as f32)
            .playback_rate((base_rate * foot_rate + pitch_jitter).clamp(0.75, 1.25))
            .panning(pan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_footsteps_have_smooth_onset_warm_spectrum_and_surface_distinctness() {
        let mut tail_ratios = [0.0_f64; 4];
        for surface in [
            FootstepSurface::Grass,
            FootstepSurface::Dirt,
            FootstepSurface::Stone,
            FootstepSurface::Wood,
        ] {
            let pcm = synthesize_samples(surface, 0);
            assert_eq!(pcm.len(), NUM_SAMPLES);
            // Smooth zero-click attack: first sample is silent and first 1ms stays soft.
            assert!(pcm[0].abs() < 1e-4, "click at t=0 on {surface:?}");
            assert!(
                pcm[..44].iter().all(|s| s.abs() < 0.22),
                "harsh transient in first 1ms on {surface:?}"
            );
            // Smooth fade-out tail to silence.
            assert!(pcm[pcm.len() - 1].abs() < 1e-3);
            // Headroom-safe peak, non-silent body.
            let peak = pcm.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
            assert!(
                (0.45..=0.70).contains(&peak),
                "unexpected peak {peak} on {surface:?}"
            );
            // Zero-crossing frequency estimate stays warm (< 1200 Hz, unlike old 2322 Hz buzz).
            let zc = pcm
                .windows(2)
                .filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0))
                .count();
            #[allow(clippy::cast_precision_loss)]
            let est_hz = zc as f64 * f64::from(SAMPLE_RATE) / (2.0 * pcm.len() as f64);
            assert!(
                est_hz < 1200.0,
                "footstep {surface:?} spectral centroid too bright ({est_hz:.1} Hz)"
            );
            let early_energy: f64 = pcm[..2205]
                .iter()
                .map(|&s| f64::from(s) * f64::from(s))
                .sum();
            let late_energy: f64 = pcm[3528..7938]
                .iter()
                .map(|&s| f64::from(s) * f64::from(s))
                .sum();
            tail_ratios[surface.index()] = late_energy / early_energy.max(1e-6);

            // Variations on the same surface are genuinely distinct.
            let pcm_v1 = synthesize_samples(surface, 1);
            #[allow(clippy::cast_precision_loss)]
            let diff: f32 = pcm
                .iter()
                .zip(&pcm_v1)
                .map(|(a, b)| (a - b).abs())
                .sum::<f32>()
                / pcm.len() as f32;
            assert!(
                diff > 0.02,
                "variations 0 and 1 too similar on {surface:?} (diff={diff})"
            );
        }
        // Grass has a noticeably fuller late brush/swish tail relative to its soft heel impact
        // compared to Stone's crisp short sole tap.
        assert!(
            tail_ratios[FootstepSurface::Grass.index()]
                > tail_ratios[FootstepSurface::Stone.index()] * 1.5,
            "expected Grass swish tail ({:.3}) > 1.5x Stone tap tail ({:.3})",
            tail_ratios[FootstepSurface::Grass.index()],
            tail_ratios[FootstepSurface::Stone.index()]
        );
    }
}
