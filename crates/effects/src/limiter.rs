use ai_daw_plugin_api::{
    IoLayout, ParamId, ParamInfo, Plugin, PluginCapabilities, PluginDescriptor, PluginError,
    PluginKind, ProcessContext, TimedMidiEvent,
};

/// 参数表：id、显示名、范围、默认值。顺序即 `save_state` 的字节顺序。
const PARAM_TABLE: [(&str, &str, f32, f32, f32); 3] = [
    ("ceiling", "Ceiling", -12.0, 0.0, -1.0),
    ("release", "Release", 10.0, 500.0, 80.0),
    ("lookahead", "Lookahead", 1.0, 10.0, 5.0),
];

/// 最大前瞻毫秒数（`prepare` 时按此上限一次性分配缓冲，运行时改 `lookahead` 零分配）。
const MAX_LOOKAHEAD_MS: f64 = 10.0;

/// 前瞻式峰值限幅器。
///
/// - **前瞻**：`lookahead` 毫秒（默认 5 ms）。增益在峰值到达输出**之前**平滑压下去，因此不会
///   出现「先过冲再拉回」的破音，也不会因提前阶跃产生咔哒声。
/// - **采样间峰值检测**：使用 4 点三次 Catmull-Rom 4× 插值估算相邻采样之间的真峰值。
/// - **启动**按前瞻剩余帧平滑斜坡压下、**释放** 1-pole 平滑回弹。
#[derive(Debug)]
pub struct Limiter {
    sample_rate: f64,
    ceiling_db: f32,
    release_ms: f32,
    lookahead_ms: f32,
    /// 每声道的前瞻延迟线（容量 `max_latency`）。
    delay: Vec<Vec<f32>>,
    /// 对应延迟线槽位的所需增益（`min(ceiling / peak, 1.0)`）。
    gain_ring: Vec<f32>,
    /// 延迟线写指针。
    write: usize,
    /// 当前生效的延迟帧数（= 前瞻长度，`<= max_latency`）。
    latency: usize,
    /// `prepare` 时分配的最大延迟容量。
    max_latency: usize,
    /// 当前增益（线性）。
    gain: f32,
    /// 8 抽头 Blackman 窗 sinc 4× 采样间峰值插值历史（[t-7 .. t-1]）。
    hist: [[f32; 7]; 2],
    /// 4× 过采样三个中间相位（t = 0.25, 0.5, 0.75）的 8 抽头归一化 sinc 系数。
    isp_taps: [[f32; 8]; 3],
    release_coef: f32,
    /// 本块的最大衰减（dB），供电平表读取。
    last_gr: f32,
}

impl Limiter {
    fn build_isp_taps() -> [[f32; 8]; 3] {
        use std::f64::consts::PI;
        let mut table = [[0.0f32; 8]; 3];
        let n_taps = 8usize;
        let center = 3i32; // p[3] 与 p[4] 之间（对应 t in (0, 1)）
        for (phase_idx, phase) in [0.25f64, 0.5, 0.75].into_iter().enumerate() {
            let mut weights = [0.0f64; 8];
            let mut sum = 0.0f64;
            for (k, w) in weights.iter_mut().enumerate() {
                let offset = k as i32 - center;
                let x = phase - offset as f64;
                let sinc = if x.abs() < 1e-12 {
                    1.0
                } else {
                    let px = PI * x;
                    px.sin() / px
                };
                let pos = (k as f64 + (1.0 - phase)) / n_taps as f64;
                let win = 0.42 - 0.5 * (2.0 * PI * pos).cos() + 0.08 * (4.0 * PI * pos).cos();
                *w = sinc * win;
                sum += *w;
            }
            for (dst, w) in table[phase_idx].iter_mut().zip(weights.iter()) {
                *dst = (*w / sum) as f32;
            }
        }
        table
    }

    pub fn new() -> Self {
        Limiter {
            sample_rate: 48_000.0,
            ceiling_db: PARAM_TABLE[0].4,
            release_ms: PARAM_TABLE[1].4,
            lookahead_ms: PARAM_TABLE[2].4,
            delay: Vec::new(),
            gain_ring: Vec::new(),
            write: 0,
            latency: 0,
            max_latency: 0,
            gain: 1.0,
            hist: [[0.0; 7]; 2],
            isp_taps: Self::build_isp_taps(),
            release_coef: 0.001,
            last_gr: 0.0,
        }
    }

    fn values(&self) -> [f32; PARAM_TABLE.len()] {
        [self.ceiling_db, self.release_ms, self.lookahead_ms]
    }

    fn ceiling_linear(&self) -> f32 {
        10f32.powf(self.ceiling_db / 20.0)
    }

    fn coef(t_ms: f32, sample_rate: f64) -> f32 {
        let seconds = (t_ms.max(0.1) / 1000.0) as f64;
        let n = seconds * sample_rate;
        if n <= 0.0 {
            1.0
        } else {
            (1.0 - (-1.0 / n).exp()) as f32
        }
    }

    fn compute_latency(&self) -> usize {
        let n = ((self.lookahead_ms as f64 / 1000.0) * self.sample_rate).round() as usize;
        n.clamp(2, self.max_latency.max(2))
    }

    /// 8 抽头 Blackman-sinc 估算采样间峰值（4× 相位点 t=0.25, 0.5, 0.75）。
    #[inline]
    fn inter_sample_peak(taps: &[[f32; 8]; 3], buf: &[f32; 8]) -> f32 {
        let mut peak = buf[7].abs();
        for phase in taps {
            let mut acc = 0.0f32;
            for i in 0..8 {
                acc += phase[i] * buf[i];
            }
            peak = peak.max(acc.abs());
        }
        peak
    }

    /// 按当前采样率一次性分配最大前瞻延迟线（`prepare` 里调用）。
    fn rebuild(&mut self) {
        let max_lat = ((MAX_LOOKAHEAD_MS / 1000.0) * self.sample_rate).round() as usize;
        self.max_latency = max_lat.max(2);
        self.latency = self.compute_latency();
        self.delay = vec![vec![0.0f32; self.max_latency]; 2];
        self.gain_ring = vec![1.0f32; self.max_latency];
        self.write = 0;
        self.gain = 1.0;
        self.hist = [[0.0; 7]; 2];
        self.release_coef = Self::coef(self.release_ms, self.sample_rate);
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for Limiter {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: crate::LIMITER_ID.into(),
            name: "Limiter".into(),
            kind: PluginKind::Effect,
            io: IoLayout { inputs: 2, outputs: 2 },
            capabilities: PluginCapabilities::default(),
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        PARAM_TABLE
            .iter()
            .map(|(id, name, min, max, default)| ParamInfo {
                unit: Some(match *id {
                    "ceiling" => "dB".into(),
                    _ => "ms".into(),
                }),
                ..ParamInfo::basic(*id, *name, *min, *max, *default, true)
            })
            .collect()
    }

    fn format_param(&self, id: &ParamId, value: f32) -> Option<String> {
        let index = PARAM_TABLE.iter().position(|(k, ..)| *k == id.0.as_str())?;
        let (_, _, min, max, _) = PARAM_TABLE[index];
        let v = value.clamp(min, max);
        Some(match id.0.as_str() {
            "ceiling" => format!("{v:.1} dB"),
            _ => format!("{v:.1} ms"),
        })
    }

    fn get_param(&self, id: &ParamId) -> Option<f32> {
        let index = PARAM_TABLE.iter().position(|(k, ..)| *k == id.0.as_str())?;
        Some(self.values()[index])
    }

    fn set_param(&mut self, id: &ParamId, value: f32) {
        let Some(index) = PARAM_TABLE.iter().position(|(k, ..)| *k == id.0.as_str()) else {
            return;
        };
        let (_, _, min, max, _) = PARAM_TABLE[index];
        if !value.is_finite() {
            return;
        }
        let value = value.clamp(min, max);
        match index {
            0 => self.ceiling_db = value,
            1 => {
                self.release_ms = value;
                self.release_coef = Self::coef(value, self.sample_rate);
            }
            2 => {
                self.lookahead_ms = value;
                if self.max_latency > 0 {
                    let new_len = self.compute_latency();
                    if new_len != self.latency {
                        self.latency = new_len;
                        self.write %= self.latency;
                    }
                }
            }
            _ => {}
        }
    }

    fn prepare(&mut self, sample_rate: f64, _block_size: usize) {
        self.sample_rate = sample_rate;
        self.rebuild();
    }

    fn reset(&mut self) {
        for line in self.delay.iter_mut() {
            line.iter_mut().for_each(|s| *s = 0.0);
        }
        self.gain_ring.fill(1.0);
        self.write = 0;
        self.gain = 1.0;
        self.hist = [[0.0; 7]; 2];
        self.last_gr = 0.0;
    }

    fn gain_reduction_db(&self) -> Option<f32> {
        Some(self.last_gr)
    }

    fn latency_samples(&self) -> usize {
        self.latency
    }

    fn process(
        &mut self,
        _ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        _events: &[TimedMidiEvent],
    ) {
        let frames = audio.first().map_or(0, |c| c.len());
        let len = self.latency;
        if frames == 0 || len < 2 || self.delay.len() < 2 || self.gain_ring.len() < len {
            return;
        }
        let ceiling = self.ceiling_linear();
        let mut block_gr = 0.0f32;
        for frame in 0..frames {
            let write = self.write;
            // 1) 新采样入队前先做 8 抽头 4× Blackman-sinc 采样间峰值估算。
            let mut peak = 0.0f32;
            for fd in 0..2 {
                let x = audio.get(fd).map_or(0.0, |ch| ch[frame]);
                let h = &mut self.hist[fd];
                let win = [h[0], h[1], h[2], h[3], h[4], h[5], h[6], x];
                peak = peak.max(Self::inter_sample_peak(&self.isp_taps, &win));
                *h = [h[1], h[2], h[3], h[4], h[5], h[6], x];
            }
            let incoming_desired = if peak > ceiling && peak > 0.0 {
                (ceiling / peak).min(1.0)
            } else {
                1.0
            };

            // 即将离开延迟线的旧帧也必须压得住；把新帧所需增益写入当前槽位。
            let exiting_desired = self.gain_ring[write];
            self.gain_ring[write] = incoming_desired;

            // 2) 扫描前瞻窗口，找到最紧的限幅目标及其距出口的剩余帧数（1..=len）。
            let mut min_ahead = exiting_desired;
            let mut best_dist = 1usize;
            for d in 1..=len {
                let idx = (write + d) % len;
                let g = self.gain_ring[idx];
                if g < min_ahead {
                    min_ahead = g;
                    best_dist = d;
                }
            }

            if min_ahead < self.gain {
                // 按剩余前瞻帧平滑压下来，确保峰值离开延迟线那帧正好 <= min_ahead。
                if best_dist <= 1 {
                    self.gain = min_ahead;
                } else {
                    let step = (self.gain - min_ahead) / best_dist as f32;
                    self.gain = (self.gain - step).max(min_ahead);
                }
            } else {
                self.gain = (self.gain + (min_ahead - self.gain) * self.release_coef)
                    .min(min_ahead)
                    .min(1.0);
            }
            // 最后一道保险：当前离开延迟线的那帧自身不能超过 ceiling。
            self.gain = self.gain.min(exiting_desired);

            let gr_db = if self.gain > 1e-9 {
                -20.0 * self.gain.log10()
            } else {
                120.0
            };
            if gr_db > block_gr {
                block_gr = gr_db;
            }

            // 3) 输出延迟线旧采样，乘以平滑后的安全增益。
            for fd in 0..2 {
                let Some(ch) = audio.get_mut(fd) else { continue };
                let x = ch[frame];
                let delayed = self.delay[fd][write];
                self.delay[fd][write] = x;
                ch[frame] = delayed * self.gain;
            }
            self.write = (write + 1) % len;
        }
        self.last_gr = block_gr;
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PARAM_TABLE.len() * 4);
        for v in self.values() {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), PluginError> {
        if state.len() < PARAM_TABLE.len() * 4 {
            return Err(PluginError::StateTooShort {
                expected: PARAM_TABLE.len() * 4,
                got: state.len(),
            });
        }
        for (index, (id, ..)) in PARAM_TABLE.iter().enumerate() {
            let start = index * 4;
            let value = f32::from_le_bytes(state[start..start + 4].try_into().unwrap());
            self.set_param(&ParamId::from(*id), value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(frames: usize) -> ProcessContext {
        ProcessContext { sample_rate: 48_000.0, block_size: frames, tempo: 120.0, playing: true, ..ProcessContext::default() }
    }

    fn sine(amp: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| amp * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn loud_signal_is_held_under_the_ceiling() {
        let mut l = sine(1.0, 48_000);
        let mut r = l.clone();
        let mut lim = Limiter::new();
        lim.set_param(&ParamId::from("ceiling"), -1.0);
        lim.prepare(48_000.0, 48_000);
        lim.process(&ctx(48_000), &mut [&mut l, &mut r], &[]);
        // 跳过前 200 ms（释放尚未稳定），量后面的部分。
        let peak = l[9_600..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let db = 20.0 * peak.log10();
        assert!(db <= -0.9, "峰值应守在 -1 dBFS 以下，实际 {db}");
        assert!(lim.gain_reduction_db().unwrap() > 0.5);
    }

    #[test]
    fn quiet_signal_passes_through_after_the_lookahead() {
        let mut lim = Limiter::new();
        lim.prepare(48_000.0, 256);
        let input: Vec<f32> = (0..256).map(|i| 0.1 * (i as f32 * 0.01).sin()).collect();
        let mut l = input.clone();
        let mut r = input.clone();
        lim.process(&ctx(256), &mut [&mut l, &mut r], &[]);
        // 延迟 5 ms（240 帧）之后应当逐样本还原（增益恒为 1）。
        assert_eq!(l[240..], input[..16]);
        assert_eq!(lim.gain_reduction_db(), Some(0.0));
    }

    #[test]
    fn reset_clears_delay_and_gain() {
        let mut l = vec![1.0f32; 4_800];
        let mut r = l.clone();
        let mut lim = Limiter::new();
        lim.prepare(48_000.0, 4_800);
        lim.process(&ctx(4_800), &mut [&mut l, &mut r], &[]);
        lim.reset();
        assert_eq!(lim.gain_reduction_db(), Some(0.0));
    }

    #[test]
    fn state_roundtrips() {
        let mut lim = Limiter::new();
        lim.set_param(&ParamId::from("ceiling"), -3.0);
        let state = lim.save_state();
        let mut d = Limiter::new();
        d.load_state(&state).unwrap();
        assert_eq!(d.get_param(&ParamId::from("ceiling")), Some(-3.0));
    }

    #[test]
    fn short_impulse_never_overshoots_ceiling_even_with_fast_release() {
        let mut lim = Limiter::new();
        lim.set_param(&ParamId::from("ceiling"), -6.0);
        lim.set_param(&ParamId::from("release"), 10.0);
        lim.prepare(48_000.0, 1024);

        let mut l = vec![0.0f32; 1024];
        l[100] = 2.0; // 单帧强脉冲
        let mut r = l.clone();
        lim.process(&ctx(1024), &mut [&mut l, &mut r], &[]);
        let ceiling = 10f32.powf(-6.0 / 20.0);
        let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak <= ceiling + 1e-4,
            "短脉冲不能因提前释放而过冲：peak={peak} > ceiling={ceiling}"
        );
    }

    #[test]
    fn catches_inter_sample_peaks_with_cubic_detector() {
        let mut lim = Limiter::new();
        lim.set_param(&ParamId::from("ceiling"), -1.0);
        lim.prepare(48_000.0, 4800);
        // fs/4 相移 45°：采样峰值 ~0.7071 < ceiling(0.891)，但采样间真峰值 = 1.0。
        let mut l: Vec<f32> = (0..4800)
            .map(|n| ((std::f64::consts::PI / 2.0) * n as f64 + std::f64::consts::PI / 4.0).sin() as f32)
            .collect();
        let mut r = l.clone();
        lim.process(&ctx(4800), &mut [&mut l, &mut r], &[]);
        assert!(
            lim.gain_reduction_db().unwrap() > 0.3,
            "应当检测到采样间峰值并触发衰减，gr={:?}",
            lim.gain_reduction_db()
        );
    }
}
