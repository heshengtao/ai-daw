use ai_daw_plugin_api::{
    IoLayout, ParamId, ParamInfo, Plugin, PluginCapabilities, PluginDescriptor, PluginError,
    PluginKind, ProcessContext, TimedMidiEvent,
};

/// 6 段参数均衡器（64-bit TDF-II RBJ Biquad）。
///
/// 拓扑顺序：HPF (12 dB/oct) → Low Shelf → Peak 1 → Peak 2 → High Shelf → LPF (12 dB/oct) → Output Trim / Mix。
/// 默认状态下 HPF/LPF 关闭且各段增益为 0 dB：整条链处于完全直通状态。
#[derive(Debug)]
pub struct ParametricEq {
    sample_rate: f64,
    values: [f32; PARAM_COUNT],
    sections: [BiquadSection; 6],
    coeffs_dirty: bool,
}

const PARAM_COUNT: usize = 20;

/// 参数索引常量（顺序与 `PARAM_TABLE` / `save_state` 严格对应）。
const P_HPF_ON: usize = 0;
const P_HPF_FREQ: usize = 1;
const P_HPF_Q: usize = 2;
const P_LOW_FREQ: usize = 3;
const P_LOW_GAIN: usize = 4;
const P_LOW_Q: usize = 5;
const P_MID1_FREQ: usize = 6;
const P_MID1_GAIN: usize = 7;
const P_MID1_Q: usize = 8;
const P_MID2_FREQ: usize = 9;
const P_MID2_GAIN: usize = 10;
const P_MID2_Q: usize = 11;
const P_HIGH_FREQ: usize = 12;
const P_HIGH_GAIN: usize = 13;
const P_HIGH_Q: usize = 14;
const P_LPF_ON: usize = 15;
const P_LPF_FREQ: usize = 16;
const P_LPF_Q: usize = 17;
const P_OUTPUT_DB: usize = 18;
const P_MIX: usize = 19;

struct ParamDef {
    id: &'static str,
    name: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
    step_count: Option<u32>,
    group: &'static str,
}

const PARAM_TABLE: [ParamDef; PARAM_COUNT] = [
    ParamDef { id: "hpf_on", name: "HPF On", min: 0.0, max: 1.0, default: 0.0, unit: None, step_count: Some(2), group: "HPF" },
    ParamDef { id: "hpf_freq", name: "HPF Freq", min: 20.0, max: 500.0, default: 80.0, unit: Some("Hz"), step_count: None, group: "HPF" },
    ParamDef { id: "hpf_q", name: "HPF Q", min: 0.5, max: 4.0, default: 0.707, unit: Some("Q"), step_count: None, group: "HPF" },
    ParamDef { id: "low_freq", name: "Low Freq", min: 40.0, max: 500.0, default: 100.0, unit: Some("Hz"), step_count: None, group: "Low Shelf" },
    ParamDef { id: "low_gain", name: "Low Gain", min: -18.0, max: 18.0, default: 0.0, unit: Some("dB"), step_count: None, group: "Low Shelf" },
    ParamDef { id: "low_q", name: "Low Q", min: 0.4, max: 2.0, default: 0.707, unit: Some("Q"), step_count: None, group: "Low Shelf" },
    ParamDef { id: "mid1_freq", name: "Mid 1 Freq", min: 100.0, max: 4_000.0, default: 500.0, unit: Some("Hz"), step_count: None, group: "Mid 1" },
    ParamDef { id: "mid1_gain", name: "Mid 1 Gain", min: -18.0, max: 18.0, default: 0.0, unit: Some("dB"), step_count: None, group: "Mid 1" },
    ParamDef { id: "mid1_q", name: "Mid 1 Q", min: 0.3, max: 12.0, default: 1.0, unit: Some("Q"), step_count: None, group: "Mid 1" },
    ParamDef { id: "mid2_freq", name: "Mid 2 Freq", min: 400.0, max: 12_000.0, default: 2_500.0, unit: Some("Hz"), step_count: None, group: "Mid 2" },
    ParamDef { id: "mid2_gain", name: "Mid 2 Gain", min: -18.0, max: 18.0, default: 0.0, unit: Some("dB"), step_count: None, group: "Mid 2" },
    ParamDef { id: "mid2_q", name: "Mid 2 Q", min: 0.3, max: 12.0, default: 1.0, unit: Some("Q"), step_count: None, group: "Mid 2" },
    ParamDef { id: "high_freq", name: "High Freq", min: 2_000.0, max: 16_000.0, default: 8_000.0, unit: Some("Hz"), step_count: None, group: "High Shelf" },
    ParamDef { id: "high_gain", name: "High Gain", min: -18.0, max: 18.0, default: 0.0, unit: Some("dB"), step_count: None, group: "High Shelf" },
    ParamDef { id: "high_q", name: "High Q", min: 0.4, max: 2.0, default: 0.707, unit: Some("Q"), step_count: None, group: "High Shelf" },
    ParamDef { id: "lpf_on", name: "LPF On", min: 0.0, max: 1.0, default: 0.0, unit: None, step_count: Some(2), group: "LPF" },
    ParamDef { id: "lpf_freq", name: "LPF Freq", min: 2_000.0, max: 20_000.0, default: 16_000.0, unit: Some("Hz"), step_count: None, group: "LPF" },
    ParamDef { id: "lpf_q", name: "LPF Q", min: 0.5, max: 4.0, default: 0.707, unit: Some("Q"), step_count: None, group: "LPF" },
    ParamDef { id: "output_db", name: "Output", min: -18.0, max: 18.0, default: 0.0, unit: Some("dB"), step_count: None, group: "Output" },
    ParamDef { id: "mix", name: "Mix", min: 0.0, max: 1.0, default: 1.0, unit: Some("%"), step_count: None, group: "Output" },
];

#[derive(Debug, Clone, Copy)]
struct BiquadCoeffs {
    active: bool,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self {
            active: false,
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }
}

#[derive(Debug, Default)]
struct BiquadSection {
    coeffs: BiquadCoeffs,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl BiquadSection {
    #[inline]
    fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    #[inline]
    fn process_sample(&mut self, ch: usize, x: f64) -> f64 {
        if !self.coeffs.active {
            return x;
        }
        let c = self.coeffs;
        let y = c.b0 * x + self.z1[ch];
        self.z1[ch] = c.b1 * x - c.a1 * y + self.z2[ch];
        self.z2[ch] = c.b2 * x - c.a2 * y;
        y
    }
}

fn normalize_coeffs(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> BiquadCoeffs {
    let inv_a0 = if a0.abs() > 1e-18 { 1.0 / a0 } else { 1.0 };
    BiquadCoeffs {
        active: true,
        b0: b0 * inv_a0,
        b1: b1 * inv_a0,
        b2: b2 * inv_a0,
        a1: a1 * inv_a0,
        a2: a2 * inv_a0,
    }
}

fn hpf_coeffs(fs: f64, freq: f64, q: f64) -> BiquadCoeffs {
    let w0 = std::f64::consts::TAU * freq.clamp(10.0, fs * 0.48) / fs;
    let (sin_w0, cos_w0) = w0.sin_cos();
    let alpha = sin_w0 / (2.0 * q.max(0.1));
    normalize_coeffs(
        (1.0 + cos_w0) * 0.5,
        -(1.0 + cos_w0),
        (1.0 + cos_w0) * 0.5,
        1.0 + alpha,
        -2.0 * cos_w0,
        1.0 - alpha,
    )
}

fn lpf_coeffs(fs: f64, freq: f64, q: f64) -> BiquadCoeffs {
    let w0 = std::f64::consts::TAU * freq.clamp(10.0, fs * 0.48) / fs;
    let (sin_w0, cos_w0) = w0.sin_cos();
    let alpha = sin_w0 / (2.0 * q.max(0.1));
    normalize_coeffs(
        (1.0 - cos_w0) * 0.5,
        1.0 - cos_w0,
        (1.0 - cos_w0) * 0.5,
        1.0 + alpha,
        -2.0 * cos_w0,
        1.0 - alpha,
    )
}

fn peak_coeffs(fs: f64, freq: f64, gain_db: f64, q: f64) -> BiquadCoeffs {
    if gain_db.abs() < 1e-4 {
        return BiquadCoeffs::default();
    }
    let w0 = std::f64::consts::TAU * freq.clamp(10.0, fs * 0.48) / fs;
    let (sin_w0, cos_w0) = w0.sin_cos();
    let a = 10f64.powf(gain_db / 40.0);
    let alpha = sin_w0 / (2.0 * q.max(0.1));
    normalize_coeffs(
        1.0 + alpha * a,
        -2.0 * cos_w0,
        1.0 - alpha * a,
        1.0 + alpha / a,
        -2.0 * cos_w0,
        1.0 - alpha / a,
    )
}

fn low_shelf_coeffs(fs: f64, freq: f64, gain_db: f64, q: f64) -> BiquadCoeffs {
    if gain_db.abs() < 1e-4 {
        return BiquadCoeffs::default();
    }
    let w0 = std::f64::consts::TAU * freq.clamp(10.0, fs * 0.48) / fs;
    let (sin_w0, cos_w0) = w0.sin_cos();
    let a = 10f64.powf(gain_db / 40.0);
    let alpha = sin_w0 / (2.0 * q.max(0.1));
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
    normalize_coeffs(
        a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
        2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
        a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
        (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
        -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
        (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
    )
}

fn high_shelf_coeffs(fs: f64, freq: f64, gain_db: f64, q: f64) -> BiquadCoeffs {
    if gain_db.abs() < 1e-4 {
        return BiquadCoeffs::default();
    }
    let w0 = std::f64::consts::TAU * freq.clamp(10.0, fs * 0.48) / fs;
    let (sin_w0, cos_w0) = w0.sin_cos();
    let a = 10f64.powf(gain_db / 40.0);
    let alpha = sin_w0 / (2.0 * q.max(0.1));
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
    normalize_coeffs(
        a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
        a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
        (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
        2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
        (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
    )
}

impl ParametricEq {
    pub fn new() -> Self {
        let values = std::array::from_fn(|i| PARAM_TABLE[i].default);
        let mut eq = Self {
            sample_rate: 48_000.0,
            values,
            sections: std::array::from_fn(|_| BiquadSection::default()),
            coeffs_dirty: true,
        };
        eq.recompute_coeffs();
        eq
    }

    fn param_index(id: &ParamId) -> Option<usize> {
        PARAM_TABLE.iter().position(|def| def.id == id.0)
    }

    fn recompute_coeffs(&mut self) {
        let fs = self.sample_rate.max(1.0);
        self.sections[0].coeffs = if self.values[P_HPF_ON] >= 0.5 {
            hpf_coeffs(fs, f64::from(self.values[P_HPF_FREQ]), f64::from(self.values[P_HPF_Q]))
        } else {
            BiquadCoeffs::default()
        };
        self.sections[1].coeffs = low_shelf_coeffs(
            fs,
            f64::from(self.values[P_LOW_FREQ]),
            f64::from(self.values[P_LOW_GAIN]),
            f64::from(self.values[P_LOW_Q]),
        );
        self.sections[2].coeffs = peak_coeffs(
            fs,
            f64::from(self.values[P_MID1_FREQ]),
            f64::from(self.values[P_MID1_GAIN]),
            f64::from(self.values[P_MID1_Q]),
        );
        self.sections[3].coeffs = peak_coeffs(
            fs,
            f64::from(self.values[P_MID2_FREQ]),
            f64::from(self.values[P_MID2_GAIN]),
            f64::from(self.values[P_MID2_Q]),
        );
        self.sections[4].coeffs = high_shelf_coeffs(
            fs,
            f64::from(self.values[P_HIGH_FREQ]),
            f64::from(self.values[P_HIGH_GAIN]),
            f64::from(self.values[P_HIGH_Q]),
        );
        self.sections[5].coeffs = if self.values[P_LPF_ON] >= 0.5 {
            lpf_coeffs(fs, f64::from(self.values[P_LPF_FREQ]), f64::from(self.values[P_LPF_Q]))
        } else {
            BiquadCoeffs::default()
        };
        self.coeffs_dirty = false;
    }
}

impl Default for ParametricEq {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for ParametricEq {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: crate::PARAMETRIC_EQ_ID.into(),
            name: "Parametric EQ".into(),
            kind: PluginKind::Effect,
            io: IoLayout { inputs: 2, outputs: 2 },
            capabilities: PluginCapabilities::default(),
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        PARAM_TABLE
            .iter()
            .map(|p| ParamInfo {
                unit: p.unit.map(str::to_string),
                step_count: p.step_count,
                group: Some(p.group.to_string()),
                ..ParamInfo::basic(p.id, p.name, p.min, p.max, p.default, true)
            })
            .collect()
    }

    fn get_param(&self, id: &ParamId) -> Option<f32> {
        Self::param_index(id).map(|i| self.values[i])
    }

    fn set_param(&mut self, id: &ParamId, value: f32) {
        if !value.is_finite() {
            return;
        }
        if let Some(i) = Self::param_index(id) {
            let def = &PARAM_TABLE[i];
            let clamped = if def.step_count == Some(2) {
                if value >= 0.5 { 1.0 } else { 0.0 }
            } else {
                value.clamp(def.min, def.max)
            };
            if (self.values[i] - clamped).abs() > f32::EPSILON {
                self.values[i] = clamped;
                self.coeffs_dirty = true;
            }
        }
    }

    fn format_param(&self, id: &ParamId, value: f32) -> Option<String> {
        let i = Self::param_index(id)?;
        let def = &PARAM_TABLE[i];
        let v = value.clamp(def.min, def.max);
        Some(match def.id {
            "hpf_on" | "lpf_on" => {
                if v >= 0.5 { "On".into() } else { "Off".into() }
            }
            "mix" => format!("{:.0}%", v * 100.0),
            _ if def.unit == Some("Hz") => {
                if v >= 1_000.0 {
                    format!("{:.2} kHz", v / 1_000.0)
                } else {
                    format!("{:.0} Hz", v)
                }
            }
            _ if def.unit == Some("dB") => format!("{:+.1} dB", v),
            _ if def.unit == Some("Q") => format!("Q {:.2}", v),
            _ => format!("{v:.2}"),
        })
    }

    fn prepare(&mut self, sample_rate: f64, _max_block: usize) {
        self.sample_rate = sample_rate.max(1.0);
        self.recompute_coeffs();
        self.reset();
    }

    fn reset(&mut self) {
        for section in &mut self.sections {
            section.reset();
        }
    }

    fn process(
        &mut self,
        _ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        _events: &[TimedMidiEvent],
    ) {
        if self.coeffs_dirty {
            self.recompute_coeffs();
        }
        let channels = audio.len().min(2);
        if channels == 0 {
            return;
        }
        let frames = audio.iter().take(channels).map(|c| c.len()).min().unwrap_or(0);
        if frames == 0 {
            return;
        }
        let out_gain = if self.values[P_OUTPUT_DB].abs() < 1e-4 {
            1.0f64
        } else {
            10f64.powf(f64::from(self.values[P_OUTPUT_DB]) / 20.0)
        };
        let mix = f64::from(self.values[P_MIX].clamp(0.0, 1.0));
        let dry_mix = 1.0 - mix;

        for (ch, buf) in audio.iter_mut().take(channels).enumerate() {
            for sample in &mut buf[..frames] {
                let dry = f64::from(*sample);
                let mut wet = dry;
                for section in &mut self.sections {
                    wet = section.process_sample(ch, wet);
                }
                wet *= out_gain;
                let y = dry * dry_mix + wet * mix;
                *sample = if y.is_finite() { y as f32 } else { 0.0 };
            }
        }
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PARAM_COUNT * 4);
        for v in self.values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), PluginError> {
        if data.len() % 4 != 0 || data.len() / 4 > PARAM_COUNT {
            return Err(PluginError::InvalidState(format!(
                "parametric_eq: unexpected state length {}",
                data.len()
            )));
        }
        for (i, chunk) in data.chunks_exact(4).enumerate() {
            let v = f32::from_le_bytes(chunk.try_into().unwrap());
            if !v.is_finite() {
                return Err(PluginError::InvalidState("non-finite param".into()));
            }
            let def = &PARAM_TABLE[i];
            self.values[i] = v.clamp(def.min, def.max);
        }
        self.recompute_coeffs();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(frames: usize) -> ProcessContext {
        ProcessContext {
            sample_rate: 48_000.0,
            block_size: frames,
            tempo: 120.0,
            playing: true,
            ..ProcessContext::default()
        }
    }

    fn rms_sine_response(eq: &mut ParametricEq, freq_hz: f64, frames: usize) -> f64 {
        let mut l = vec![0.0f32; frames];
        let mut r = vec![0.0f32; frames];
        for i in 0..frames {
            let s = (std::f64::consts::TAU * freq_hz * i as f64 / 48_000.0).sin() as f32;
            l[i] = s;
            r[i] = s;
        }
        eq.process(&ctx(frames), &mut [&mut l[..], &mut r[..]], &[]);
        // Ignore initial transient half
        let tail = &l[frames / 2..];
        let sum_sq: f64 = tail.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        (sum_sq / tail.len() as f64).sqrt() * std::f64::consts::SQRT_2
    }

    #[test]
    fn defaults_are_bit_exact_unity() {
        let mut eq = ParametricEq::new();
        eq.prepare(48_000.0, 256);
        let orig = vec![0.25f32, -0.75, 0.1, -0.33, 0.9, -0.05];
        let mut l = orig.clone();
        let mut r = orig.clone();
        eq.process(&ctx(orig.len()), &mut [&mut l[..], &mut r[..]], &[]);
        assert_eq!(l, orig);
        assert_eq!(r, orig);
    }

    #[test]
    fn hpf_cuts_40hz_and_passes_2khz() {
        let mut eq = ParametricEq::new();
        eq.prepare(48_000.0, 2048);
        eq.set_param(&ParamId("hpf_on".into()), 1.0);
        eq.set_param(&ParamId("hpf_freq".into()), 200.0);

        let low = rms_sine_response(&mut eq, 40.0, 16_384);
        eq.reset();
        let high = rms_sine_response(&mut eq, 2_000.0, 16_384);
        assert!(low < 0.06, "40 Hz should be heavily attenuated (< -24 dB), got {low}");
        assert!((high - 1.0).abs() < 0.05, "2 kHz should pass cleanly, got {high}");
    }

    #[test]
    fn peak_boost_and_lpf_and_nyquist_stability() {
        let mut eq = ParametricEq::new();
        eq.prepare(48_000.0, 2048);
        eq.set_param(&ParamId("mid1_freq".into()), 1_000.0);
        eq.set_param(&ParamId("mid1_gain".into()), 12.0);
        eq.set_param(&ParamId("mid1_q".into()), 2.0);
        let boosted = rms_sine_response(&mut eq, 1_000.0, 16_384);
        // +12 dB ≈ 3.981x
        assert!((boosted - 3.98).abs() < 0.25, "expected ~3.98x (+12 dB), got {boosted}");

        let mut eq2 = ParametricEq::new();
        eq2.prepare(48_000.0, 2048);
        eq2.set_param(&ParamId("lpf_on".into()), 1.0);
        eq2.set_param(&ParamId("lpf_freq".into()), 2_000.0);
        let hf = rms_sine_response(&mut eq2, 12_000.0, 16_384);
        eq2.reset();
        let lf = rms_sine_response(&mut eq2, 200.0, 16_384);
        assert!(hf < 0.05, "12 kHz should be attenuated by 2 kHz LPF, got {hf}");
        assert!((lf - 1.0).abs() < 0.05, "200 Hz should pass cleanly, got {lf}");

        // State roundtrip + rich formatting
        let bytes = eq.save_state();
        let mut restored = ParametricEq::new();
        restored.load_state(&bytes).unwrap();
        assert_eq!(restored.get_param(&ParamId("mid1_gain".into())), Some(12.0));
        assert_eq!(restored.format_param(&ParamId("hpf_on".into()), 1.0).as_deref(), Some("On"));
        assert_eq!(restored.format_param(&ParamId("mid2_freq".into()), 2_500.0).as_deref(), Some("2.50 kHz"));
    }
}
