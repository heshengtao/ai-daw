#![forbid(unsafe_code)]

mod voice;

use ai_daw_plugin_api::{
    IoLayout, MidiEvent, NoteExpressionSupport, ParamId, ParamInfo, Plugin, PluginCapabilities,
    PluginDescriptor, PluginError, PluginKind, ProcessContext, TimedMidiEvent,
};
use voice::Voice;

const MAX_VOICES: usize = 16;

/// 一次 `process` 内不变的参数快照。
///
/// 在块开始时组装一次，回调内只读传递——音频线程不做任何分配、查表或字符串比较。
#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub wave: f32,
    pub sub: f32,
    pub pwm: f32,
    pub glide: f32,
    pub cutoff: f32,
    pub resonance: f32,
    pub filter_env: f32,
    pub key_follow: f32,
    pub hpf: f32,
    pub attack: f32,
    pub decay: f32,
    pub sustain: f32,
    pub release: f32,
    pub lfo_rate: f32,
    pub lfo_delay: f32,
    pub lfo_pitch: f32,
    pub lfo_filter: f32,
    pub gain: f32,
    /// 白噪声混合比（0 = 纯振荡器，1 = 纯噪声）。
    pub noise: f32,
    /// 位深 + 采样率压碎（8-bit / 音效）。
    pub crush: f32,
    /// 失谐伴振的量（弦乐 / 铺底 / 宽主音）。
    pub detune: f32,
    /// FM 相位调制深度。
    pub fm: f32,
    /// FM 调制器频率比。
    pub fm_ratio: f32,
    /// 起音音高扫的幅度（底鼓 / 音效 / 拨弦）。
    pub pitch_env: f32,
    /// 音高扫的时长（0..1 → 5 ms .. 2 s）。
    pub pitch_decay: f32,
    /// 滤波器输出类型（0 = 低通，1 = 带通，2 = 高通）。
    pub filter_type: f32,
    /// 滤波包络模式：0 = 跟随幅度包络（老行为），1 = 使用独立的 fADSR。
    pub filter_env_mode: f32,
    /// 独立滤波包络的四个段。
    pub f_attack: f32,
    pub f_decay: f32,
    pub f_sustain: f32,
    pub f_release: f32,
    /// LFO 模式：0 = 全局（老行为），1 = 每声部独立。
    pub lfo_mode: f32,
    /// 音高包络方向：0 = 从 +amount 下扫（老行为），1 = 从 0 上扫到 +amount。
    pub pitch_env_dir: f32,
    /// 声部分布宽度（0 = 单声道；>0 时和弦声部按左右交替展开）。
    pub spread: f32,
    /// 每声部的振荡器副本数（1..=4；1 = 老行为）。
    pub unison: f32,
    /// 过采样：0 = 关闭，1 = 2x（内部 2 倍采样 + 半带抽取）。
    pub oversample: f32,
}

/// 参数表：id、显示名、范围、默认值。
///
/// 顺序即 `save_state` 的字节顺序；新增参数一律**追加在末尾**，于是「状态比当前参数表短」时
/// 缺的那几个保持默认（见 `load_state`）。
const PARAM_TABLE: [(&str, &str, f32, f32, f32); 36] = [
    ("gain", "Level", 0.0, 1.0, 0.8),
    ("attack", "Attack", 0.0, 1.0, 0.01),
    ("release", "Release", 0.0, 4.0, 0.3),
    ("wave", "Wave", 0.0, 3.0, 2.0),
    ("sub", "Sub", 0.0, 1.0, 0.0),
    ("pwm", "PWM", 0.0, 1.0, 0.5),
    ("glide", "Glide", 0.0, 0.5, 0.0),
    ("cutoff", "Cutoff", 0.0, 1.0, 0.7),
    ("resonance", "Resonance", 0.0, 1.0, 0.15),
    ("filterEnv", "Filter Env", 0.0, 1.0, 0.35),
    ("keyFollow", "Key Follow", 0.0, 1.0, 0.5),
    ("hpf", "HPF", 0.0, 1.0, 0.0),
    ("decay", "Decay", 0.0, 2.0, 0.4),
    ("sustain", "Sustain", 0.0, 1.0, 0.75),
    ("lfoRate", "LFO Rate", 0.0, 1.0, 0.75),
    ("lfoDelay", "LFO Delay", 0.0, 1.0, 0.0),
    ("lfoPitch", "LFO Pitch", 0.0, 1.0, 0.0),
    ("lfoFilter", "LFO Filter", 0.0, 1.0, 0.0),
    // ---- 扩展音源能力（追加：老状态短一截时这些保持默认） ----
    ("noise", "Noise", 0.0, 1.0, 0.0),
    ("crush", "Crush", 0.0, 1.0, 0.0),
    ("detune", "Detune", 0.0, 1.0, 0.0),
    ("fm", "FM", 0.0, 1.0, 0.0),
    ("fmRatio", "FM Ratio", 0.5, 8.0, 2.0),
    ("pitchEnv", "Pitch Env", 0.0, 1.0, 0.0),
    ("pitchDecay", "Pitch Decay", 0.0, 1.0, 0.1),
    ("filterType", "Filter Type", 0.0, 2.0, 0.0),
    // ---- 音色设计扩展（继续追加；默认值全部是「老行为」，保证默认音色逐字节不变） ----
    ("filterEnvMode", "Filter Env Mode", 0.0, 1.0, 0.0),
    ("fAttack", "Filter Attack", 0.0, 1.0, 0.01),
    ("fDecay", "Filter Decay", 0.0, 2.0, 0.4),
    ("fSustain", "Filter Sustain", 0.0, 1.0, 0.75),
    ("fRelease", "Filter Release", 0.0, 4.0, 0.3),
    ("lfoMode", "LFO Mode", 0.0, 1.0, 0.0),
    ("pitchEnvDir", "Pitch Env Dir", 0.0, 1.0, 0.0),
    ("spread", "Spread", 0.0, 1.0, 0.0),
    ("unison", "Unison", 1.0, 4.0, 1.0),
    ("oversample", "Oversample", 0.0, 1.0, 0.0),
];

/// LFO 速率映射：0..1 → 0.05..20 Hz（指数，慢速区好调）。
pub(crate) fn lfo_hz(rate: f32) -> f64 {
    0.05 * 400f64.powf(rate as f64)
}

/// 声部分布：0 号声部永远居中（单音旋律不会被甩到一边），其余声部按左右交替展开。
///
/// 等功率声像并归一化到「pan=0 时左右都是 1.0」，所以 `spread = 0` 与老的单声道输出完全一致。
fn voice_gain(index: usize, spread: f32) -> (f32, f32) {
    if spread <= 0.0 || index == 0 {
        return (1.0, 1.0);
    }
    let pan = if index % 2 == 1 { spread } else { -spread };
    let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
    let (sin, cos) = angle.sin_cos();
    (
        cos * std::f32::consts::SQRT_2,
        sin * std::f32::consts::SQRT_2,
    )
}

/// 内置合成器：DCO（主振 + 副振）→ HPF → VCF → VCA 的复音减法合成器。
///
/// 「预设」不是另一套 DSP，而是同一套信号链配上不同的默认参数——注册表按预设 id 各注册一个
/// 工厂（见 `ai_daw_engine::registry`），工程里保存的 `params` 再覆盖默认值。
pub struct SynthPlugin {
    voices: [Voice; MAX_VOICES],
    sample_rate: f64,
    params: Params,
    /// 全局 LFO（老式模拟合成器只有一个）。
    lfo_phase: f64,
    /// 距最近一次按键的采样数：LFO 的淡入延迟用它。
    lfo_age: f64,
    /// 每通道（0..=15）上一次按键频率（滑音起点用）。
    last_freq: [Option<f64>; 16],
    /// 每通道延音踏板状态（CC64 >= 64）。
    sustain: [bool; 16],
    /// 每通道弯音（音分）：新声部继承它，逐音事件再覆盖。
    bend_cents: [f32; 16],
    /// 每通道调制轮（CC1 0..=1）。
    mod_wheel: [f32; 16],
    /// 每通道表情（CC11 0..=1，默认 1.0）。
    expression: [f32; 16],
    /// 每通道音量（CC7 0..=1，默认 1.0）。
    volume_cc: [f32; 16],
    /// 每通道明亮度滤波偏移（CC74，八度，默认 0.0）。
    brightness_octaves: [f32; 16],
    /// 该实例对外声明的插件 id（预设实例报自己的 id，而不是 `builtin.synth`）。
    id: &'static str,
    name: &'static str,
}

impl Default for SynthPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SynthPlugin {
    /// 构造合成器，使用全部默认参数。
    pub fn new() -> Self {
        Self::preset("builtin.synth", "Builtin Synth", &[])
    }

    /// 用给定的默认参数构造合成器（沿用默认 id）。
    pub fn with_params(gain: f32, attack: f32, release: f32) -> Self {
        Self::preset(
            "builtin.synth",
            "Builtin Synth",
            &[("gain", gain), ("attack", attack), ("release", release)],
        )
    }

    /// 用给定的 id / 名称 / 参数补丁构造一个预设实例。
    ///
    /// 补丁里没提到的参数取 [`default_params`] 的运行默认值。
    pub fn preset(id: &'static str, name: &'static str, patch: &[(&str, f32)]) -> Self {
        let mut synth = SynthPlugin {
            voices: [Voice::idle(); MAX_VOICES],
            sample_rate: 48_000.0,
            params: default_params(),
            lfo_phase: 0.0,
            lfo_age: 0.0,
            last_freq: [None; 16],
            sustain: [false; 16],
            bend_cents: [0.0; 16],
            mod_wheel: [0.0; 16],
            expression: [1.0; 16],
            volume_cc: [1.0; 16],
            brightness_octaves: [0.0; 16],
            id,
            name,
        };
        for (id, value) in patch {
            synth.set_param(&ParamId::from(*id), *value);
        }
        synth
    }

    fn alloc_voice_slot(&self) -> usize {
        if let Some(idle) = self.voices.iter().position(|v| v.stage == voice::Stage::Idle) {
            return idle;
        }
        if let Some((idx, _)) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| v.stage == voice::Stage::Release)
            .min_by(|(_, a), (_, b)| a.current_env().total_cmp(&b.current_env()))
        {
            return idx;
        }
        self.voices
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.current_env().total_cmp(&b.current_env()))
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn release_voice_on_channel(&mut self, ch: u8, note: u8) {
        let hold = self.sustain[(ch & 0x0F) as usize];
        for v in self
            .voices
            .iter_mut()
            .filter(|v| v.channel == ch && v.note == note)
        {
            if hold && v.stage != voice::Stage::Idle && v.stage != voice::Stage::Release {
                v.sustained = true;
            } else {
                v.sustained = false;
                v.note_off();
            }
        }
    }

    fn handle(&mut self, event: MidiEvent, channel: u8) {
        let ch_u8 = channel & 0x0F;
        let ch = ch_u8 as usize;
        match event {
            MidiEvent::NoteOn { note, velocity } => {
                if velocity == 0 {
                    self.release_voice_on_channel(ch_u8, note);
                    return;
                }
                let slot = self.alloc_voice_slot();
                let from_freq = self.last_freq[ch];
                self.voices[slot].note_on(note, velocity, ch_u8, from_freq, self.params.glide);
                self.last_freq[ch] = Some(voice::note_freq(note));
                // 新声部继承当前通道弯音；随后到来的逐音事件可以覆盖它。
                self.voices[slot].set_bend(self.bend_cents[ch]);
                // LFO 的延迟从「最近一次按键」重新计时。
                self.lfo_age = 0.0;
            }
            MidiEvent::NoteOff { note } => {
                self.release_voice_on_channel(ch_u8, note);
            }
            // 单音音量独立于力度：只改该声部的增益，不碰音色。
            MidiEvent::NoteVolume { note, value } => {
                for v in self
                    .voices
                    .iter_mut()
                    .filter(|v| v.channel == ch_u8 && v.note == note)
                {
                    v.set_volume(value);
                }
            }
            // 通道弯音：只弯该通道的声部。
            MidiEvent::PitchBend { cents } => {
                self.bend_cents[ch] = cents as f32;
                for v in self.voices.iter_mut().filter(|v| v.channel == ch_u8) {
                    v.set_bend(self.bend_cents[ch]);
                }
            }
            // 逐音弯音：只弯指定通道与音高。
            MidiEvent::NotePitch { note, cents } => {
                for v in self
                    .voices
                    .iter_mut()
                    .filter(|v| v.channel == ch_u8 && v.note == note)
                {
                    v.set_bend(cents as f32);
                }
            }
            MidiEvent::ControlChange { controller, value } => {
                let val = value.min(127);
                match controller {
                    1 => self.mod_wheel[ch] = val as f32 / 127.0,
                    7 => self.volume_cc[ch] = val as f32 / 127.0,
                    11 => self.expression[ch] = val as f32 / 127.0,
                    64 => {
                        let down = val >= 64;
                        self.sustain[ch] = down;
                        if !down {
                            for v in self
                                .voices
                                .iter_mut()
                                .filter(|v| v.channel == ch_u8 && v.sustained)
                            {
                                v.sustained = false;
                                v.note_off();
                            }
                        }
                    }
                    74 => self.brightness_octaves[ch] = (val as f32 - 64.0) / 64.0 * 3.0,
                    120 => {
                        self.sustain[ch] = false;
                        for v in self.voices.iter_mut().filter(|v| v.channel == ch_u8) {
                            v.force_stop();
                        }
                    }
                    123 => {
                        self.sustain[ch] = false;
                        for v in self.voices.iter_mut().filter(|v| v.channel == ch_u8) {
                            v.sustained = false;
                            v.note_off();
                        }
                    }
                    _ => {}
                }
            }
            // 能力位已如实报 false；真送到这里时也不假装有效果。
            MidiEvent::ChannelPressure { .. }
            | MidiEvent::PolyPressure { .. }
            | MidiEvent::ProgramChange { .. }
            | MidiEvent::NoteExpression { .. } => {}
        }
    }

    /// 当前参数值（按表的顺序）。
    fn values(&self) -> [f32; PARAM_TABLE.len()] {
        [
            self.params.gain,
            self.params.attack,
            self.params.release,
            self.params.wave,
            self.params.sub,
            self.params.pwm,
            self.params.glide,
            self.params.cutoff,
            self.params.resonance,
            self.params.filter_env,
            self.params.key_follow,
            self.params.hpf,
            self.params.decay,
            self.params.sustain,
            self.params.lfo_rate,
            self.params.lfo_delay,
            self.params.lfo_pitch,
            self.params.lfo_filter,
            self.params.noise,
            self.params.crush,
            self.params.detune,
            self.params.fm,
            self.params.fm_ratio,
            self.params.pitch_env,
            self.params.pitch_decay,
            self.params.filter_type,
            self.params.filter_env_mode,
            self.params.f_attack,
            self.params.f_decay,
            self.params.f_sustain,
            self.params.f_release,
            self.params.lfo_mode,
            self.params.pitch_env_dir,
            self.params.spread,
            self.params.unison,
            self.params.oversample,
        ]
    }
}

fn default_params() -> Params {
    Params {
        wave: 2.0,
        sub: 0.0,
        pwm: 0.5,
        glide: 0.0,
        cutoff: 0.7,
        resonance: 0.15,
        filter_env: 0.35,
        key_follow: 0.5,
        hpf: 0.0,
        attack: 0.01,
        decay: 0.4,
        sustain: 0.75,
        release: 0.3,
        lfo_rate: 0.75,
        lfo_delay: 0.0,
        lfo_pitch: 0.0,
        lfo_filter: 0.0,
        gain: 0.8,
        noise: 0.0,
        crush: 0.0,
        detune: 0.0,
        fm: 0.0,
        fm_ratio: 2.0,
        pitch_env: 0.0,
        pitch_decay: 0.1,
        filter_type: 0.0,
        filter_env_mode: 0.0,
        f_attack: 0.01,
        f_decay: 0.4,
        f_sustain: 0.75,
        f_release: 0.3,
        lfo_mode: 0.0,
        pitch_env_dir: 0.0,
        spread: 0.0,
        unison: 1.0,
        oversample: 0.0,
    }
}

impl Plugin for SynthPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: self.id.into(),
            name: self.name.into(),
            kind: PluginKind::Instrument,
            io: IoLayout {
                inputs: 0,
                outputs: 2,
            },
            // 内置合成器能单独处理单音音量（每个声部一个增益）；它的「界面」是前端那套
            // 合成器面板，不是原生窗口，因此 `has_editor` 为 false。
            capabilities: PluginCapabilities {
                midi_input: true,
                has_editor: false,
                channel_pitch_bend: true,
                // 这台合成器没有触后路由；如实报否，避免「写了却没反应」。
                channel_pressure: false,
                poly_pressure: false,
                program_change: false,
                per_note_channel: true,
                note_expression: NoteExpressionSupport {
                    volume: true,
                    tuning: true,
                    ..NoteExpressionSupport::default()
                },
            },
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        PARAM_TABLE
            .iter()
            .map(|(id, name, min, max, default)| {
                let mut info = ParamInfo::basic(*id, *name, *min, *max, *default, true);
                match *id {
                    "attack" | "decay" | "release" | "glide" | "fAttack" | "fDecay"
                    | "fRelease" => info.unit = Some("s".into()),
                    "gain" | "sub" | "pwm" | "cutoff" | "resonance" | "filterEnv" | "keyFollow"
                    | "hpf" | "sustain" | "lfoRate" | "lfoDelay" | "lfoPitch" | "lfoFilter"
                    | "noise" | "crush" | "detune" | "fm" | "pitchEnv" | "pitchDecay"
                    | "fSustain" | "spread" => info.unit = Some("0..1".into()),
                    "fmRatio" => info.unit = Some("×".into()),
                    "wave" => {
                        info.step_count = Some(3);
                        info.value_labels =
                            ["Saw", "Square", "Sine", "Triangle"].map(String::from).to_vec();
                    }
                    "filterType" => {
                        info.step_count = Some(2);
                        info.value_labels =
                            ["LowPass", "BandPass", "HighPass"].map(String::from).to_vec();
                    }
                    "filterEnvMode" => {
                        info.step_count = Some(1);
                        info.value_labels = ["Shared", "Independent"].map(String::from).to_vec();
                    }
                    "lfoMode" => {
                        info.step_count = Some(1);
                        info.value_labels = ["Global", "PerVoice"].map(String::from).to_vec();
                    }
                    "pitchEnvDir" => {
                        info.step_count = Some(1);
                        info.value_labels = ["Down", "Up"].map(String::from).to_vec();
                    }
                    "unison" => {
                        info.step_count = Some(3);
                        info.value_labels = ["1", "2", "3", "4"].map(String::from).to_vec();
                    }
                    "oversample" => {
                        info.step_count = Some(1);
                        info.value_labels = ["1x", "2x"].map(String::from).to_vec();
                    }
                    _ => {}
                }
                info
            })
            .collect()
    }

    fn format_param(&self, id: &ParamId, value: f32) -> Option<String> {
        let index = PARAM_TABLE.iter().position(|(k, ..)| *k == id.0.as_str())?;
        let (_, _, min, max, _) = PARAM_TABLE[index];
        let v = value.clamp(min, max);
        Some(match id.0.as_str() {
            "wave" => match v.round() as i32 {
                1 => "Square".into(),
                2 => "Sine".into(),
                3 => "Triangle".into(),
                _ => "Saw".into(),
            },
            "filterType" => match v.round() as i32 {
                1 => "BandPass".into(),
                2 => "HighPass".into(),
                _ => "LowPass".into(),
            },
            "filterEnvMode" => if v > 0.5 { "Independent" } else { "Shared" }.into(),
            "lfoMode" => if v > 0.5 { "PerVoice" } else { "Global" }.into(),
            "pitchEnvDir" => if v > 0.5 { "Up" } else { "Down" }.into(),
            "unison" => format!("{} voices", v.round().clamp(1.0, 4.0) as u32),
            "oversample" => if v > 0.5 { "2x" } else { "1x" }.into(),
            "cutoff" => format!("{:.0} Hz", 20.0 * 900.0f32.powf(v)),
            "lfoRate" => format!("{:.2} Hz", lfo_hz(v)),
            "attack" | "decay" | "release" | "glide" | "fAttack" | "fDecay" | "fRelease" => {
                format!("{v:.3} s")
            }
            "fmRatio" => format!("{v:.2}×"),
            _ => format!("{:.1}%", v * 100.0),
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
        let value = if value.is_finite() {
            value.clamp(min, max)
        } else {
            return;
        };
        let p = &mut self.params;
        match index {
            0 => p.gain = value,
            1 => p.attack = value,
            2 => p.release = value,
            3 => p.wave = value,
            4 => p.sub = value,
            5 => p.pwm = value,
            6 => p.glide = value,
            7 => p.cutoff = value,
            8 => p.resonance = value,
            9 => p.filter_env = value,
            10 => p.key_follow = value,
            11 => p.hpf = value,
            12 => p.decay = value,
            13 => p.sustain = value,
            14 => p.lfo_rate = value,
            15 => p.lfo_delay = value,
            16 => p.lfo_pitch = value,
            17 => p.lfo_filter = value,
            18 => p.noise = value,
            19 => p.crush = value,
            20 => p.detune = value,
            21 => p.fm = value,
            22 => p.fm_ratio = value,
            23 => p.pitch_env = value,
            24 => p.pitch_decay = value,
            25 => p.filter_type = value,
            26 => p.filter_env_mode = value,
            27 => p.f_attack = value,
            28 => p.f_decay = value,
            29 => p.f_sustain = value,
            30 => p.f_release = value,
            31 => p.lfo_mode = value,
            32 => p.pitch_env_dir = value,
            33 => p.spread = value,
            34 => p.unison = value,
            35 => p.oversample = value,
            _ => {}
        }
    }

    fn prepare(&mut self, sample_rate: f64, _block_size: usize) {
        self.sample_rate = sample_rate;
    }

    fn reset(&mut self) {
        self.voices = [Voice::idle(); MAX_VOICES];
        self.lfo_phase = 0.0;
        self.lfo_age = 0.0;
        self.last_freq = [None; 16];
        self.sustain = [false; 16];
        self.bend_cents = [0.0; 16];
        self.mod_wheel = [0.0; 16];
        self.expression = [1.0; 16];
        self.volume_cc = [1.0; 16];
        self.brightness_octaves = [0.0; 16];
    }

    fn process(
        &mut self,
        _ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        events: &[TimedMidiEvent],
    ) {
        let frames = audio.first().map_or(0, |c| c.len());
        let sr = self.sample_rate;
        let params = self.params;
        // 与采样无关的派生常量（滤波器阻尼、脉宽、FM/压碎/音高包络的系数）算一次就够：
        // 扩展后每采样要跑两个振荡器 + 一个调制器，能提出循环的量都要提出来。
        // 2x 过采样时，声部内部的包络 / 滤波 / 相位全部按 2 倍采样率推进。
        let oversample = if params.oversample > 0.5 { 2 } else { 1 };
        let block = voice::Block::new(&params, sr * oversample as f64);

        for frame in 0..frames {
            for ev in events.iter().filter(|e| e.frame as usize == frame) {
                self.handle(ev.event, ev.channel);
            }

            // ---- 全局 LFO：三角波，按 delay 淡入 ----
            self.lfo_phase = (self.lfo_phase + lfo_hz(params.lfo_rate) / sr).fract();
            let tri = 4.0 * (self.lfo_phase - 0.5).abs() - 1.0;
            let delay_samples = (params.lfo_delay as f64) * 2.0 * sr;
            let fade = if delay_samples <= 1.0 {
                1.0
            } else {
                (self.lfo_age / delay_samples).min(1.0)
            };
            self.lfo_age += 1.0;
            let lfo = (tri * fade) as f32;

            let mut left = 0.0f32;
            let mut right = 0.0f32;
            for (index, v) in self.voices.iter_mut().enumerate() {
                let ch = (v.channel & 0x0F) as usize;
                let sample = v.next_sample(
                    sr,
                    &params,
                    &block,
                    lfo,
                    self.mod_wheel[ch],
                    self.expression[ch],
                    self.volume_cc[ch],
                    self.brightness_octaves[ch],
                );
                let (gl, gr) = voice_gain(index, params.spread);
                left += sample * gl;
                right += sample * gr;
            }
            let left = (left * params.gain).clamp(-1.0, 1.0);
            let right = (right * params.gain).clamp(-1.0, 1.0);
            for (channel, buffer) in audio.iter_mut().enumerate() {
                buffer[frame] = match channel {
                    0 => left,
                    1 => right,
                    _ => (left + right) * 0.5,
                };
            }
        }
    }

    /// 状态 = 参数表顺序的 f32 小端序列。
    ///
    /// 前三个是 gain / attack / release，所以**老工程的 12 字节状态仍能读**（见 `load_state`）。
    fn save_state(&self) -> Vec<u8> {
        let values = self.values();
        let mut out = Vec::with_capacity(values.len() * 4);
        for v in values {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), PluginError> {
        // 只认**自己的**格式：参数表顺序的 f32 小端序列。老工程可能只存了前几个参数
        // （最短 12 字节 = gain / attack / release），所以「短」是合法的，「长」不是。
        //
        // 光看「够 12 字节」远远不够：状态可能是**另一件乐器**留下的——宿主换乐器时，
        // 上一件乐器的实例句柄要等这一轮重建之后才清理，它的二进制会被写进新乐器。
        // 把 VST3 鼓机的状态按 f32 解码，`gain` 恰好落在合法区间（`"VST3"` → 1.19e-8），
        // 钳制拦不住它：插件不报错、界面正常，却**整轨彻底无声**，而且状态进了工程 /
        // 会话缓存，重启也照样无声。
        //
        // 所以加两道指纹：**长度**不能超过整张参数表，**每个值**都必须落在该参数的合法
        // 区间里（真状态一定满足——写进去的时候就已经钳过）。认不出来就拒绝，参数保持
        // 默认：宁可回到出厂音色，也不要静音。
        const LEGACY_LEN: usize = 12; // gain / attack / release：老工程的形状
        let full = PARAM_TABLE.len() * 4;
        if state.len() < LEGACY_LEN || state.len() % 4 != 0 || state.len() > full {
            return Err(PluginError::InvalidState(format!(
                "内置合成器的状态应为 {LEGACY_LEN}..={full} 字节且按 f32 对齐，实际 {} 字节（可能来自另一件乐器）",
                state.len()
            )));
        }
        for (index, (_, _, min, max, _)) in PARAM_TABLE.iter().enumerate() {
            let start = index * 4;
            if start + 4 > state.len() {
                break;
            }
            let value = f32::from_le_bytes(state[start..start + 4].try_into().unwrap());
            if !value.is_finite() || value < *min || value > *max {
                return Err(PluginError::InvalidState(format!(
                    "第 {index} 个参数解出 {value}，不在 [{min}, {max}] 内"
                )));
            }
        }
        // 允许多余/缺失：按可用的个数恢复，多出来的忽略，少掉的保持默认。
        for (index, (id, ..)) in PARAM_TABLE.iter().enumerate() {
            let start = index * 4;
            if start + 4 > state.len() {
                break;
            }
            let value = f32::from_le_bytes(state[start..start + 4].try_into().unwrap());
            self.set_param(&ParamId::from(*id), value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_daw_plugin_api::{MidiEvent, Plugin, ProcessContext, TimedMidiEvent};

    fn ctx(block: usize) -> ProcessContext {
        ProcessContext {
            sample_rate: 48_000.0,
            block_size: block,
            tempo: 120.0,
            playing: true,
            ..ProcessContext::default()
        }
    }

    /// 跑若干块并返回峰值；`events` **只在第一块**送入（之后按键状态由包络自己维持）。
    fn peak_of(params: &[(&str, f32)], events: &[TimedMidiEvent], blocks: usize) -> f32 {
        let (peak, ..) = run(params, events, blocks);
        peak
    }

    /// 跑若干块，返回 (整段峰值, 均方根, 最后一块的峰值)。
    fn run(params: &[(&str, f32)], events: &[TimedMidiEvent], blocks: usize) -> (f32, f32, f32) {
        let mut s = SynthPlugin::new();
        for (id, value) in params {
            s.set_param(&ParamId::from(*id), *value);
        }
        s.prepare(48_000.0, 256);
        let mut peak = 0.0f32;
        let mut tail = 0.0f32;
        let mut square_sum = 0.0f64;
        let mut samples = 0u64;
        for block in 0..blocks {
            let mut l = [0.0f32; 256];
            let mut r = [0.0f32; 256];
            let evs = if block == 0 { events } else { &[] };
            s.process(&ctx(256), &mut [&mut l, &mut r], evs);
            tail = l.iter().fold(0.0f32, |a, b| a.max(b.abs()));
            peak = peak.max(tail);
            square_sum += l.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>();
            samples += l.len() as u64;
        }
        let rms = (square_sum / samples.max(1) as f64).sqrt() as f32;
        (peak, rms, tail)
    }

    #[test]
    fn silent_without_notes() {
        let mut s = SynthPlugin::new();
        s.prepare(48_000.0, 64);
        let mut l = [1.0f32; 64];
        let mut r = [1.0f32; 64];
        s.process(&ctx(64), &mut [&mut l, &mut r], &[]);
        assert!(l.iter().all(|x| *x == 0.0) && r.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn note_on_produces_signal_then_decays_after_note_off() {
        let mut s = SynthPlugin::new();
        s.prepare(48_000.0, 256);
        let mut l = [0.0f32; 256];
        let mut r = [0.0f32; 256];
        s.process(
            &ctx(256),
            &mut [&mut l, &mut r],
            &[TimedMidiEvent {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 69,
                    velocity: 100,
                },
            }],
        );
        let peak = l.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak > 0.05, "peak too low: {peak}");

        s.process(
            &ctx(256),
            &mut [&mut l, &mut r],
            &[TimedMidiEvent {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOff { note: 69 },
            }],
        );
        for _ in 0..2000 {
            let mut l = [0.0f32; 256];
            let mut r = [0.0f32; 256];
            s.process(&ctx(256), &mut [&mut l, &mut r], &[]);
        }
        let mut l = [0.0f32; 256];
        let mut r = [0.0f32; 256];
        s.process(&ctx(256), &mut [&mut l, &mut r], &[]);
        let peak = l.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak < 1e-4, "should have decayed to silence, peak={peak}");
    }

    #[test]
    fn note_volume_attenuates_independently_of_velocity() {
        let note_on = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 100,
            },
        }];
        let loud = peak_of(&[], &note_on, 1);
        let soft = peak_of(
            &[],
            &[
                TimedMidiEvent {
                    frame: 0,
                    channel: 0,
                    event: MidiEvent::NoteOn {
                        note: 69,
                        velocity: 100,
                    },
                },
                TimedMidiEvent {
                    frame: 0,
                    channel: 0,
                    event: MidiEvent::NoteVolume {
                        note: 69,
                        value: 64,
                    },
                },
            ],
            1,
        );
        assert!(soft < loud * 0.7, "volume must attenuate: {loud} -> {soft}");
    }

    /// 滤波器的截止真的在起作用：关小截止，输出必须明显变轻（高频被削掉）。
    #[test]
    fn cutoff_changes_the_signal() {
        let note_on = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        let open = peak_of(&[("cutoff", 1.0), ("filterEnv", 0.0)], &note_on, 4);
        let closed = peak_of(&[("cutoff", 0.05), ("filterEnv", 0.0)], &note_on, 4);
        assert!(
            closed < open * 0.5,
            "closing the filter must soften: {open} -> {closed}"
        );
    }

    /// 共振有意义：拉满共振，输出不会爆掉也不会静音。
    #[test]
    fn resonance_stays_stable() {
        let note_on = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 45,
                velocity: 127,
            },
        }];
        let peak = peak_of(
            &[("cutoff", 0.35), ("resonance", 1.0), ("filterEnv", 0.8)],
            &note_on,
            40,
        );
        assert!(peak > 0.01 && peak <= 1.0, "peak out of range: {peak}");
    }

    /// 每种波形都出声，且强弱关系符合各自的形状（峰值会被削波，所以比均方根）。
    #[test]
    fn waveforms_differ() {
        let note_on = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 57,
                velocity: 127,
            },
        }];
        let common: &[(&str, f32)] = &[("gain", 0.3), ("filterEnv", 0.0), ("cutoff", 1.0)];
        let rms = |wave: f32| {
            let mut params = common.to_vec();
            params.push(("wave", wave));
            run(&params, &note_on, 4).1
        };
        let (saw, square, sine, triangle) = (rms(0.0), rms(1.0), rms(2.0), rms(3.0));
        for (name, value) in [
            ("saw", saw),
            ("square", square),
            ("sine", sine),
            ("triangle", triangle),
        ] {
            assert!(value > 0.01, "{name} must sound: {value}");
        }
        // 方波(RMS=1) > 正弦(0.707) > 锯齿/三角(≈0.577)。
        assert!(square > sine * 1.15, "square vs sine: {square} / {sine}");
        assert!(
            sine > triangle * 1.1,
            "sine vs triangle: {sine} / {triangle}"
        );
    }

    /// 释音为 0 时按键一放就静音；延音为 0 时衰减完就静音。
    #[test]
    fn zero_sustain_ends_the_note_during_decay() {
        let note_on = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        let params = [("sustain", 0.0), ("decay", 0.05)];
        let (peak, _, _) = run(&params, &note_on, 1);
        assert!(peak > 0.01, "attack must sound");
        // 60 块 = 0.32 s，远长于 0.05 s 的衰减 → 尾音必须是静音。
        let (_, _, tail) = run(&params, &note_on, 60);
        assert!(tail < 0.001, "sustain=0 must decay to silence: {tail}");
    }

    #[test]
    fn renders_440hz_within_tolerance() {
        let mut s = SynthPlugin::new();
        // 正弦 + 全开截止，过零率才等于基频（锯齿的谐波会让过零变多）。
        s.set_param(&ParamId::from("wave"), 2.0);
        s.set_param(&ParamId::from("cutoff"), 1.0);
        s.set_param(&ParamId::from("filterEnv"), 0.0);
        s.set_param(&ParamId::from("decay"), 2.0);
        s.set_param(&ParamId::from("sustain"), 1.0);
        s.prepare(48_000.0, 48_000);
        let mut l = [0.0f32; 48_000];
        let mut r = [0.0f32; 48_000];
        s.process(
            &ctx(48_000),
            &mut [&mut l, &mut r],
            &[TimedMidiEvent {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 69,
                    velocity: 127,
                },
            }],
        );
        let crossings = l.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((crossings as i64 - 440).abs() <= 4, "crossings={crossings}");
    }

    /// `NotePitch` 必须真的把基频抬高：+200 音分 ≈ 493.9 Hz。
    #[test]
    fn note_pitch_bend_raises_the_frequency() {
        let mut s = SynthPlugin::new();
        s.set_param(&ParamId::from("wave"), 2.0);
        s.set_param(&ParamId::from("cutoff"), 1.0);
        s.set_param(&ParamId::from("filterEnv"), 0.0);
        s.set_param(&ParamId::from("decay"), 2.0);
        s.set_param(&ParamId::from("sustain"), 1.0);
        s.prepare(48_000.0, 48_000);
        let mut l = [0.0f32; 48_000];
        let mut r = [0.0f32; 48_000];
        s.process(
            &ctx(48_000),
            &mut [&mut l, &mut r],
            &[
                TimedMidiEvent {
                    frame: 0,
                    channel: 0,
                    event: MidiEvent::NoteOn {
                        note: 69,
                        velocity: 127,
                    },
                },
                TimedMidiEvent {
                    frame: 0,
                    channel: 0,
                    event: MidiEvent::NotePitch {
                        note: 69,
                        cents: 200,
                    },
                },
            ],
        );
        let crossings = l.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((crossings as i64 - 494).abs() <= 5, "crossings={crossings}");
    }

    #[test]
    fn state_roundtrips_every_param() {
        let mut s = SynthPlugin::new();
        s.set_param(&ParamId::from("gain"), 0.25);
        s.set_param(&ParamId::from("cutoff"), 0.33);
        s.set_param(&ParamId::from("wave"), 3.0);
        s.set_param(&ParamId::from("lfoPitch"), 0.5);
        let state = s.save_state();
        assert_eq!(state.len(), PARAM_TABLE.len() * 4);

        let mut t = SynthPlugin::new();
        t.load_state(&state).unwrap();
        for (id, ..) in PARAM_TABLE.iter() {
            assert_eq!(
                t.get_param(&ParamId::from(*id)),
                s.get_param(&ParamId::from(*id)),
                "{id}"
            );
        }
    }

    /// 老工程存的是 12 字节（gain / attack / release），必须仍然读得懂。
    #[test]
    fn legacy_twelve_byte_state_still_loads() {
        let mut state = Vec::new();
        state.extend_from_slice(&0.5f32.to_le_bytes());
        state.extend_from_slice(&0.2f32.to_le_bytes());
        state.extend_from_slice(&0.9f32.to_le_bytes());

        let mut t = SynthPlugin::new();
        t.load_state(&state).unwrap();
        assert_eq!(t.get_param(&ParamId::from("gain")), Some(0.5));
        assert_eq!(t.get_param(&ParamId::from("attack")), Some(0.2));
        assert_eq!(t.get_param(&ParamId::from("release")), Some(0.9));
        // 其余参数保持默认。
        assert_eq!(t.get_param(&ParamId::from("cutoff")), Some(0.7));
    }

    #[test]
    fn preset_reports_its_own_identity_and_defaults() {
        let s = SynthPlugin::preset(
            "builtin.synth.pad",
            "Pad",
            &[("gain", 0.5), ("attack", 0.4), ("release", 1.5)],
        );
        assert_eq!(s.descriptor().id, "builtin.synth.pad");
        assert_eq!(s.descriptor().name, "Pad");
        assert_eq!(s.get_param(&ParamId::from("gain")), Some(0.5));
        assert_eq!(s.get_param(&ParamId::from("attack")), Some(0.4));
        assert_eq!(s.get_param(&ParamId::from("release")), Some(1.5));
    }

    /// 参数越界被夹紧，非有限值被丢弃。
    #[test]
    fn params_are_clamped_and_reject_nan() {
        let mut s = SynthPlugin::new();
        s.set_param(&ParamId::from("cutoff"), 5.0);
        assert_eq!(s.get_param(&ParamId::from("cutoff")), Some(1.0));
        s.set_param(&ParamId::from("cutoff"), f32::NAN);
        assert_eq!(s.get_param(&ParamId::from("cutoff")), Some(1.0));
        // 未知参数名不得 panic。
        s.set_param(&ParamId::from("nope"), 1.0);
    }

    /// 默认音色必须是正弦（新手一上手就是一个干净的基础音）。
    #[test]
    fn default_wave_is_sine() {
        let s = SynthPlugin::new();
        assert_eq!(s.get_param(&ParamId::from("wave")), Some(2.0));
        // 参数表里 `wave` 的**元数据**默认值也必须是正弦（2.0），与运行值一致。
        let info = s
            .params()
            .into_iter()
            .find(|p| p.id == ParamId::from("wave"))
            .expect("参数表里应有 wave");
        assert_eq!(info.default, 2.0);
    }

    // ---- 扩展音源能力：逐参数量化断言 ----

    /// 渲染成一整段单声道样本（频谱/过零率这类分析用）。
    fn render(params: &[(&str, f32)], events: &[TimedMidiEvent], blocks: usize) -> Vec<f32> {
        let mut s = SynthPlugin::new();
        for (id, value) in params {
            s.set_param(&ParamId::from(*id), *value);
        }
        s.prepare(48_000.0, 256);
        let mut out = Vec::with_capacity(blocks * 256);
        for block in 0..blocks {
            let mut l = [0.0f32; 256];
            let mut r = [0.0f32; 256];
            let evs = if block == 0 { events } else { &[] };
            s.process(&ctx(256), &mut [&mut l, &mut r], evs);
            out.extend_from_slice(&l);
        }
        out
    }

    /// 渲染左右声道（用来验证声部分布）。
    fn render_stereo(
        params: &[(&str, f32)],
        events: &[TimedMidiEvent],
        blocks: usize,
    ) -> (Vec<f32>, Vec<f32>) {
        let mut s = SynthPlugin::new();
        for (id, value) in params {
            s.set_param(&ParamId::from(*id), *value);
        }
        s.prepare(48_000.0, 256);
        let mut left = Vec::with_capacity(blocks * 256);
        let mut right = Vec::with_capacity(blocks * 256);
        for block in 0..blocks {
            let mut l = [0.0f32; 256];
            let mut r = [0.0f32; 256];
            let evs = if block == 0 { events } else { &[] };
            s.process(&ctx(256), &mut [&mut l, &mut r], evs);
            left.extend_from_slice(&l);
            right.extend_from_slice(&r);
        }
        (left, right)
    }

    /// 上升过零次数：基频的粗略代理（纯净单音下 ≈ 基频 × 秒数）。
    fn crossings(data: &[f32]) -> usize {
        data.windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count()
    }

    /// 排序去重后相邻电平的**最小正间隔**：量化步长的直接度量（越小 = 越连续）。
    fn min_level_gap(data: &[f32]) -> f64 {
        let mut v: Vec<f64> = data.iter().map(|x| *x as f64).collect();
        v.sort_by(|a, b| a.partial_cmp(b).expect("样本必须有限"));
        v.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
        v.windows(2).map(|w| w[1] - w[0]).fold(f64::MAX, f64::min)
    }

    /// 稳定平顶的渲染配方：起音 0、延音 1、衰减拉长 → 包络恒为 1，VCA 只是个常数。
    fn flat() -> Vec<(&'static str, f32)> {
        vec![
            ("gain", 1.0),
            ("attack", 0.0),
            ("decay", 2.0),
            ("sustain", 1.0),
            ("cutoff", 1.0),
            ("filterEnv", 0.0),
            ("keyFollow", 0.0),
            ("wave", 2.0),
        ]
    }

    fn with(
        base: &[(&'static str, f32)],
        extra: &[(&'static str, f32)],
    ) -> Vec<(&'static str, f32)> {
        let mut out = base.to_vec();
        out.extend_from_slice(extra);
        out
    }

    /// 噪声是**混合**：`noise = 1` 得到纯噪声（宽带），`noise = 0` 是干净的正弦。
    #[test]
    fn noise_replaces_the_oscillator_with_broadband() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        let clean = render(&with(&flat(), &[("noise", 0.0)]), &note, 20);
        let noisy = render(&with(&flat(), &[("noise", 1.0)]), &note, 20);
        let (c, n) = (crossings(&clean), crossings(&noisy));
        // 440 Hz、20 块 ≈ 0.107 s → 干净正弦约 47 次过零。
        assert!(c < 60, "干净正弦不该有过多次过零：{c}");
        assert!(n > c * 8, "纯噪声应当异常频繁地过零：{c} -> {n}");
        // 带宽上去之后，能量不该同时崩掉。
        let rms = |d: &[f32]| {
            (d.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / d.len() as f64).sqrt()
        };
        assert!(rms(&noisy) > rms(&clean) * 0.5, "噪声不该比正弦轻太多");
    }

    /// 位深压碎真的在量化：电平的最小间隔变成量化档距，而不是连续值。
    ///
    /// 语义改过一次：早先是**降采样**（采样保持，会引入混叠），现在是与名字一致的**位深量化**
    /// ——`crush = 1` 对应 4 bit（16 档），与 NES 的 4 bit 音量同量级。
    #[test]
    fn crush_quantizes_the_output() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        let clean = render(&with(&flat(), &[("crush", 0.0)]), &note, 8);
        let crushed = render(&with(&flat(), &[("crush", 1.0)]), &note, 8);
        let (c, k) = (min_level_gap(&clean), min_level_gap(&crushed));
        assert!(c < 0.01, "未压碎的正弦电平应当基本连续：最小间隔 {c}");
        assert!(
            (k - 1.0 / 16.0).abs() < 1e-4,
            "拉满压碎后电平步长应当是 1/16（4 bit）：{k}"
        );
    }

    /// 压碎 = 0 时逐样本等于改版前的输出（新算子不许悄悄改变默认音色）。
    #[test]
    fn defaults_are_byte_for_byte_unchanged() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 60,
                velocity: 100,
            },
        }];
        // 只用改版前就存在的参数。
        let old = render(
            &[
                ("gain", 0.8),
                ("wave", 2.0),
                ("cutoff", 0.7),
                ("lfoPitch", 0.3),
            ],
            &note,
            6,
        );
        // 显式把新参数钉在默认值上，结果必须一致。
        let pinned = render(
            &[
                ("gain", 0.8),
                ("wave", 2.0),
                ("cutoff", 0.7),
                ("lfoPitch", 0.3),
                ("noise", 0.0),
                ("crush", 0.0),
                ("detune", 0.0),
                ("fm", 0.0),
                ("pitchEnv", 0.0),
                ("filterEnvMode", 0.0),
                ("fAttack", 0.01),
                ("fDecay", 0.4),
                ("fSustain", 0.75),
                ("fRelease", 0.3),
                ("lfoMode", 0.0),
                ("pitchEnvDir", 0.0),
                ("spread", 0.0),
                ("unison", 1.0),
                ("oversample", 0.0),
            ],
            &note,
            6,
        );
        assert_eq!(old, pinned, "新参数在默认值下不得改变输出");
    }

    /// 失谐靠**拍频**验证：两个失谐的振荡器会此消彼长，窗口峰值随之起伏。
    #[test]
    fn detune_beats_against_the_main_oscillator() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        // 拉满失谐 = +2% ≈ 34 音分 → 440 Hz 上约 8.8 Hz 拍频（周期 114 ms）。
        // 窗口必须**明显短于一个拍周期**，否则每个窗口的峰值都能赶上一次相长干涉，测不出起伏。
        let spread = |detune: f32| -> f32 {
            let data = render(&with(&flat(), &[("detune", detune)]), &note, 40);
            let windows = 16;
            let win = data.len() / windows;
            let peaks: Vec<f32> = (0..windows)
                .map(|i| {
                    data[i * win..(i + 1) * win]
                        .iter()
                        .fold(0.0f32, |a, b| a.max(b.abs()))
                })
                .collect();
            let (lo, hi) = (
                peaks.iter().cloned().fold(f32::MAX, f32::min),
                peaks.iter().cloned().fold(0.0f32, f32::max),
            );
            if hi <= 0.0 {
                0.0
            } else {
                lo / hi
            }
        };
        let dry = spread(0.0);
        let wet = spread(1.0);
        assert!(dry > 0.9, "不失谐时各窗口峰值应当基本一致：{dry}");
        assert!(wet < 0.5, "失谐应当产生明显的拍频起伏：{wet}");
    }

    /// FM 产生边带：同样的音高下，过零次数显著增多。
    #[test]
    fn fm_adds_sidebands() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        let clean = render(&with(&flat(), &[("fm", 0.0)]), &note, 20);
        let fm = render(&with(&flat(), &[("fm", 0.9), ("fmRatio", 3.0)]), &note, 20);
        let (c, m) = (crossings(&clean), crossings(&fm));
        assert!(m > c * 2, "FM 边带应当明显增加过零：{c} -> {m}");
    }

    /// FM 深度拉满也不许削波爆掉。
    #[test]
    fn extreme_fm_stays_bounded() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 45,
                velocity: 127,
            },
        }];
        let data = render(
            &with(
                &flat(),
                &[
                    ("fm", 1.0),
                    ("fmRatio", 8.0),
                    ("resonance", 1.0),
                    ("noise", 0.3),
                ],
            ),
            &note,
            10,
        );
        assert!(data.iter().all(|x| x.is_finite()), "不得出现 NaN / Inf");
        let peak = data.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak <= 1.0, "输出必须被限幅：{peak}");
    }

    /// 音高包络是**下扫**：前段过零率明显高于后段。
    #[test]
    fn pitch_envelope_sweeps_down() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 57,
                velocity: 127,
            },
        }];
        // pitchDecay = 0.5 → 0.005 × 400^0.5 = 0.1 s 扫完（+2 八度 → 0）。
        let data = render(
            &with(&flat(), &[("pitchEnv", 1.0), ("pitchDecay", 0.5)]),
            &note,
            40,
        );
        let head = crossings(&data[0..4800]);
        let tail = crossings(&data[5400..10200]);
        assert!(
            head > tail * 2,
            "起音应当是下扫：前段 {head} vs 后段 {tail}"
        );

        // 关掉音高包络则前后一致。
        let flat_data = render(&with(&flat(), &[("pitchEnv", 0.0)]), &note, 40);
        let (h2, t2) = (
            crossings(&flat_data[0..4800]),
            crossings(&flat_data[5400..10200]),
        );
        assert!(
            (h2 as i64 - t2 as i64).abs() <= 4,
            "关掉后前后应当一致：{h2} / {t2}"
        );
    }

    /// 独立滤波包络：幅度保持满延音时，滤波包络可以自己关掉（老版本做不到）。
    #[test]
    fn independent_filter_envelope_closes_while_amp_sustains() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 60,
                velocity: 127,
            },
        }];
        let base: Vec<(&'static str, f32)> = vec![
            ("gain", 0.8),
            ("attack", 0.0),
            ("decay", 2.0),
            ("sustain", 1.0),
            ("cutoff", 0.2),
            ("filterEnv", 1.0),
            ("keyFollow", 0.0),
            ("wave", 0.0),
            ("fAttack", 0.0),
            ("fDecay", 0.05),
            ("fSustain", 0.0),
            ("fRelease", 0.05),
        ];
        let rms = |d: &[f32]| {
            (d.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / d.len() as f64).sqrt()
        };
        let follow = render(&with(&base, &[("filterEnvMode", 0.0)]), &note, 30);
        let independent = render(&with(&base, &[("filterEnvMode", 1.0)]), &note, 30);
        let half = follow.len() / 2;
        assert!(
            rms(&follow[half..]) > rms(&independent[half..]) * 2.0,
            "独立滤波包络应当把尾音关暗：follow={} independent={}",
            rms(&follow[half..]),
            rms(&independent[half..])
        );
    }

    /// 音高包络现在也能**上扫**（`pitchEnvDir = 1`）：后段频率明显高于前段。
    #[test]
    fn pitch_envelope_can_sweep_up() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 57,
                velocity: 127,
            },
        }];
        let data = render(
            &with(
                &flat(),
                &[("pitchEnv", 1.0), ("pitchDecay", 0.5), ("pitchEnvDir", 1.0)],
            ),
            &note,
            40,
        );
        let head = crossings(&data[0..4800]);
        let tail = crossings(&data[5400..10200]);
        assert!(
            tail > head * 3 / 2,
            "起音应当是上扫：前段 {head} vs 后段 {tail}"
        );
    }

    /// 4 副本 unison 必须有限、限幅，而且确实改变波形。
    #[test]
    fn unison_stays_bounded_and_changes_the_waveform() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 57,
                velocity: 127,
            },
        }];
        let single = render(
            &with(&flat(), &[("unison", 1.0), ("detune", 0.5)]),
            &note,
            20,
        );
        let stack = render(
            &with(&flat(), &[("unison", 4.0), ("detune", 0.5)]),
            &note,
            20,
        );
        assert!(stack.iter().all(|x| x.is_finite()), "不得出现 NaN / Inf");
        let peak = stack.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(
            peak > 0.01 && peak <= 1.0,
            "unison 输出必须有限且限幅：{peak}"
        );
        assert_ne!(single, stack, "4 副本 unison 应当与单振不同");
    }

    /// 声部分布：`spread = 0` 必须保持老的单声道输出；和弦在 `spread > 0` 时左右不同。
    #[test]
    fn spread_pans_chord_voices_and_is_mono_at_zero() {
        let events = [
            TimedMidiEvent {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            TimedMidiEvent {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 64,
                    velocity: 100,
                },
            },
            TimedMidiEvent {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 67,
                    velocity: 100,
                },
            },
        ];
        let mono = with(&flat(), &[("spread", 0.0)]);
        let (l0, r0) = render_stereo(&mono, &events, 8);
        assert_eq!(l0, r0, "spread=0 必须与老的单声道输出一致");

        let wide = with(&flat(), &[("spread", 1.0)]);
        let (l1, r1) = render_stereo(&wide, &events, 8);
        assert!(
            l1.iter().zip(&r1).any(|(a, b)| a != b),
            "和弦在 spread>0 时应当被展开到左右"
        );
    }

    /// 2x 过采样：高 FM 下仍然有限、限幅、出声。
    #[test]
    fn oversampling_stays_bounded_and_sounds() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 45,
                velocity: 127,
            },
        }];
        let data = render(
            &with(
                &flat(),
                &[("fm", 1.0), ("fmRatio", 8.0), ("oversample", 1.0)],
            ),
            &note,
            20,
        );
        assert!(data.iter().all(|x| x.is_finite()), "不得出现 NaN / Inf");
        let peak = data.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak > 0.01 && peak <= 1.0, "过采样输出：{peak}");
    }

    /// 每声部 LFO 模式必须真的在调制（不是静音、不是坏值）。
    #[test]
    fn per_voice_lfo_modulates() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 69,
                velocity: 127,
            },
        }];
        let flat_pitch = render(&with(&flat(), &[("lfoPitch", 0.0)]), &note, 40);
        let vibrato = render(
            &with(
                &flat(),
                &[("lfoMode", 1.0), ("lfoPitch", 1.0), ("lfoRate", 1.0)],
            ),
            &note,
            40,
        );
        assert!(vibrato.iter().all(|x| x.is_finite()));
        assert_ne!(flat_pitch, vibrato, "每声部 LFO 应当产生颤音");
    }

    /// 高通真的把低频削掉：同一颗低音用高通播会明显更轻。
    #[test]
    fn filter_type_high_pass_removes_the_low_end() {
        let note = [TimedMidiEvent {
            frame: 0,
            channel: 0,
            event: MidiEvent::NoteOn {
                note: 40,
                velocity: 127,
            },
        }];
        let rms = |data: &[f32]| {
            (data.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / data.len() as f64).sqrt()
        };
        let base = with(&flat(), &[("cutoff", 0.5), ("wave", 0.0)]);
        let lp = rms(&render(&with(&base, &[("filterType", 0.0)]), &note, 20));
        let hp = rms(&render(&with(&base, &[("filterType", 2.0)]), &note, 20));
        assert!(lp > 0.05, "低通下低音应当有能量：{lp}");
        assert!(hp < lp * 0.5, "高通应当把低音压下去：{lp} -> {hp}");
    }

    /// 新增参数也要能往返。
    #[test]
    fn state_roundtrips_the_extended_params() {
        let mut s = SynthPlugin::new();
        for (id, value) in [
            ("noise", 0.42),
            ("crush", 0.13),
            ("detune", 0.77),
            ("fm", 0.31),
            ("fmRatio", 5.5),
            ("pitchEnv", 0.61),
            ("pitchDecay", 0.23),
            ("filterType", 2.0),
            ("filterEnvMode", 1.0),
            ("fAttack", 0.05),
            ("fDecay", 0.33),
            ("fSustain", 0.44),
            ("fRelease", 0.55),
            ("lfoMode", 1.0),
            ("pitchEnvDir", 1.0),
            ("spread", 0.66),
            ("unison", 3.0),
            ("oversample", 1.0),
        ] {
            s.set_param(&ParamId::from(id), value);
        }
        let state = s.save_state();
        let mut t = SynthPlugin::new();
        t.load_state(&state).unwrap();
        for (id, ..) in PARAM_TABLE.iter() {
            assert_eq!(
                t.get_param(&ParamId::from(*id)),
                s.get_param(&ParamId::from(*id)),
                "{id}"
            );
        }
    }

    /// 老工程的状态（只有前 26 个参数）必须照读，新增参数保持默认。
    #[test]
    fn shorter_state_keeps_new_params_at_defaults() {
        let mut s = SynthPlugin::new();
        s.set_param(&ParamId::from("noise"), 0.9);
        let state = s.save_state();
        let short = &state[..26 * 4]; // 音色设计扩展之前的参数表长度

        let mut t = SynthPlugin::new();
        t.load_state(short).unwrap();
        assert_eq!(
            t.get_param(&ParamId::from("noise")),
            Some(0.9),
            "老的参数照读"
        );
        for (id, expected) in [
            ("filterEnvMode", 0.0),
            ("fAttack", 0.01),
            ("fDecay", 0.4),
            ("fSustain", 0.75),
            ("fRelease", 0.3),
            ("lfoMode", 0.0),
            ("pitchEnvDir", 0.0),
            ("spread", 0.0),
            ("unison", 1.0),
            ("oversample", 0.0),
        ] {
            assert_eq!(
                t.get_param(&ParamId::from(id)),
                Some(expected),
                "缺失的新参数 {id} 应保持默认"
            );
        }
    }

    /// **别的乐器**的状态（VST3 / CLAP 的二进制）绝不能被当成参数表读进来。
    ///
    /// 真实故障：轨道上原本是 VST3 鼓机，换成内置合成器后，宿主把鼓机的状态写了进来
    /// （换乐器时旧实例句柄还没清理）。`"VST3"` 这四个字节按 f32 读是 1.19e-8 —— 恰好
    /// 落在 gain 的合法区间里，钳制拦不住，于是**整轨无声**；状态还会进工程 / 会话缓存，
    /// 重启也不好，切个预设（写 `params`）才会恢复。
    #[test]
    fn foreign_state_is_rejected_and_keeps_the_synth_audible() {
        // 两种形状都要挡住：长的（远超一张参数表）与短的（长度像，但值不像）。
        let mut long: Vec<u8> = b"VST3HOST_STATE\x00\x00\x01\x00".to_vec();
        long.resize(512, 0);
        let short: Vec<u8> = b"VST3HOST_STATE\x00\x00\x01\x00".to_vec();

        let cases: [(&str, Vec<u8>); 2] = [("长", long), ("短", short)];
        for (name, blob) in cases {
            let mut s = SynthPlugin::new();
            s.prepare(48_000.0, 256);
            assert!(s.load_state(&blob).is_err(), "{name}状态必须被拒绝");

            // 拒绝之后参数保持默认（gain = 0.8）→ 按下键依然出声。
            let mut l = [0.0f32; 256];
            let mut r = [0.0f32; 256];
            s.process(
                &ctx(256),
                &mut [&mut l, &mut r],
                &[TimedMidiEvent {
                    frame: 0,
                    channel: 0,
                    event: MidiEvent::NoteOn {
                        note: 69,
                        velocity: 100,
                    },
                }],
            );
            let peak = l.iter().fold(0.0f32, |a, b| a.max(b.abs()));
            assert!(peak > 0.05, "{name}状态被拒后必须仍然出声，peak={peak}");
        }
    }

    #[test]
    fn cc64_sustain_holds_note_until_pedal_released() {
        let mut s = SynthPlugin::new();
        s.set_param(&"release".into(), 0.005);
        s.prepare(48_000.0, 256);
        let mut l = [0.0f32; 256];
        let mut r = [0.0f32; 256];
        // 踩下延音踏板并按下音符后立刻松键。
        s.process(
            &ctx(256),
            &mut [&mut l, &mut r],
            &[
                TimedMidiEvent::on_main(
                    0,
                    MidiEvent::ControlChange {
                        controller: 64,
                        value: 127,
                    },
                ),
                TimedMidiEvent::on_main(
                    0,
                    MidiEvent::NoteOn {
                        note: 60,
                        velocity: 100,
                    },
                ),
                TimedMidiEvent::on_main(16, MidiEvent::NoteOff { note: 60 }),
            ],
        );
        // 再渲染 20 ms（远超 5 ms release）：踏板仍踩住，应继续发声。
        let mut l2 = [0.0f32; 1024];
        let mut r2 = [0.0f32; 1024];
        s.process(&ctx(1024), &mut [&mut l2, &mut r2], &[]);
        let held_peak = l2[800..].iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(held_peak > 0.05, "延音踏板踩住时松键应继续保持，peak={held_peak}");

        // 松开踏板后快速进入释放并归零。
        let mut l3 = [0.0f32; 1024];
        let mut r3 = [0.0f32; 1024];
        s.process(
            &ctx(1024),
            &mut [&mut l3, &mut r3],
            &[TimedMidiEvent::on_main(
                0,
                MidiEvent::ControlChange {
                    controller: 64,
                    value: 0,
                },
            )],
        );
        let tail_peak = l3[800..].iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(tail_peak < 1e-4, "松开踏板后应衰减静音，tail_peak={tail_peak}");
    }

    #[test]
    fn cc11_expression_and_per_channel_bend_work_independently() {
        let render = |events: &[TimedMidiEvent]| {
            let mut s = SynthPlugin::new();
            s.prepare(48_000.0, 512);
            let mut l = [0.0f32; 512];
            let mut r = [0.0f32; 512];
            s.process(&ctx(512), &mut [&mut l, &mut r], events);
            l.to_vec()
        };
        let full = render(&[TimedMidiEvent {
            frame: 0,
            channel: 1,
            event: MidiEvent::NoteOn {
                note: 60,
                velocity: 100,
            },
        }]);
        let half = render(&[
            TimedMidiEvent {
                frame: 0,
                channel: 1,
                event: MidiEvent::ControlChange {
                    controller: 11,
                    value: 64,
                },
            },
            TimedMidiEvent {
                frame: 0,
                channel: 1,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
        ]);
        let rms = |buf: &[f32]| (buf.iter().map(|x| x * x).sum::<f32>() / buf.len() as f32).sqrt();
        assert!(rms(&half) < rms(&full) * 0.6, "CC11 应缩放通道音量");

        // 通道 2 的弯音不应弯到通道 1 的音符。
        let ch1_with_ch2_bend = render(&[
            TimedMidiEvent {
                frame: 0,
                channel: 1,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            TimedMidiEvent {
                frame: 0,
                channel: 2,
                event: MidiEvent::PitchBend { cents: 200 },
            },
        ]);
        assert_eq!(ch1_with_ch2_bend, full, "通道 2 弯音不应影响通道 1");
    }

    #[test]
    fn glide_reaches_target_in_requested_time_from_idle_voice() {
        let mut s = SynthPlugin::new();
        s.set_param(&"glide".into(), 0.1); // 100 ms
        s.prepare(48_000.0, 4800);
        let mut l = [0.0f32; 4800];
        let mut r = [0.0f32; 4800];
        // 先触发 A3 (220 Hz) 再松开，随后触发 A4 (440 Hz)：新声部用空闲槽也应从 220 滑到 440。
        s.process(
            &ctx(4800),
            &mut [&mut l, &mut r],
            &[
                TimedMidiEvent::on_main(
                    0,
                    MidiEvent::NoteOn {
                        note: 57,
                        velocity: 100,
                    },
                ),
                TimedMidiEvent::on_main(240, MidiEvent::NoteOff { note: 57 }),
                TimedMidiEvent::on_main(
                    2400,
                    MidiEvent::NoteOn {
                        note: 69,
                        velocity: 100,
                    },
                ),
            ],
        );
        let active_stage = s
            .voices
            .iter()
            .find(|v| v.stage != voice::Stage::Idle && v.note == 69)
            .unwrap()
            .stage;
        // 50 ms（2400 样本）后应已经接近 440 Hz（tau = 25 ms，exp(-2) ≈ 0.135 -> ~410 Hz）。
        let mut l2 = [0.0f32; 2400];
        let mut r2 = [0.0f32; 2400];
        s.process(&ctx(2400), &mut [&mut l2, &mut r2], &[]);
        let active_after_stage = s
            .voices
            .iter()
            .find(|v| v.stage != voice::Stage::Idle && v.note == 69)
            .unwrap()
            .stage;
        let crossings = |buf: &[f32]| buf.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        let c_start = crossings(&l[2400..3000]);
        let c_end = crossings(&l2[1800..2400]);
        assert!(
            c_end > c_start,
            "滑音应随时间升高音高：c_start={c_start}, c_end={c_end}, stage={active_stage:?}/{active_after_stage:?}"
        );
    }
}
