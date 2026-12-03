use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use ai_daw_plugin_api::{
    IoLayout, MidiEvent, ParamId, ParamInfo, Plugin, PluginDescriptor, PluginError, PluginKind,
    ProcessContext, TimedMidiEvent,
};

use crate::model::MixerChannel;
use crate::registry::{PluginRegistry, PluginSlot};
use crate::schedule::{
    LaneTarget, PitchSpan, ScheduledAudioClip, ScheduledEvents, ScheduledLane, ScheduledMidi,
    ScheduledSend,
};
use crate::stretch::Stretcher;
use crate::tempo::TempoMap;
use crate::transport::TransportCommand;

/// 重建播放器时可以**搬过去**的插件实例。
///
/// 实例上挂着两样重建会丢掉的东西：外部插件的内部补丁（旋钮 / 预设），以及已打开的原生界面
/// 窗口（窗口绑定在实例上）。所以结构性变更（改效果链、移动片段……）在重建前先把实例取出来，
/// 新建播放器时原样复用——**配置不重置、窗口不关闭**。
#[derive(Default)]
pub struct ReusableInstances {
    /// 轨道 → 乐器实例。
    pub instruments: HashMap<crate::model::TrackId, Box<dyn Plugin>>,
    /// 轨道 → 效果链实例（整条链）。
    pub effects: HashMap<crate::model::TrackId, Vec<Box<dyn Plugin>>>,
}

/// 「回收槽」：宿主在重建前装上一个发送端；回调收到 [`TransportCommand::YieldInstances`]
/// 时取走它，把实例发送出来。
pub type YieldSink = Arc<Mutex<Option<Sender<ReusableInstances>>>>;

/// 建一个空的回收槽（离线渲染 / 测试用：没有重建，也就没人来取）。
fn empty_yield_sink() -> YieldSink {
    Arc::new(Mutex::new(None))
}

/// dB → 线性增益。推子拉到底（`<= MIN_GAIN_DB`，含 `-inf`）时返回严格 0.0（完全静音）。
pub(crate) fn db_to_linear(db: f32) -> f32 {
    if db <= MixerChannel::MIN_GAIN_DB {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// 声像 → (左, 右) 增益（按指定声像律计算）。
fn pan_gains(pan: f32, law: crate::model::PanLaw) -> (f32, f32) {
    let pan = MixerChannel::normalize_pan(pan);
    match law {
        crate::model::PanLaw::Linear => ((1.0 - pan).clamp(0.0, 1.0), (1.0 + pan).clamp(0.0, 1.0)),
        crate::model::PanLaw::EqualPower3db => {
            let theta = (pan + 1.0) * 0.5 * std::f32::consts::FRAC_PI_2;
            (theta.cos(), theta.sin())
        }
        crate::model::PanLaw::EqualPower45db => {
            let t = (pan + 1.0) * 0.5;
            let theta = t * std::f32::consts::FRAC_PI_2;
            (((1.0 - t) * theta.cos()).sqrt(), (t * theta.sin()).sqrt())
        }
        crate::model::PanLaw::EqualPower0db => {
            let theta = (pan + 1.0) * 0.5 * std::f32::consts::FRAC_PI_2;
            (
                theta.cos() * std::f32::consts::SQRT_2,
                theta.sin() * std::f32::consts::SQRT_2,
            )
        }
    }
}

#[inline]
fn smooth_gain_step(cur: f32, target: f32, coef: f32) -> f32 {
    if (target - cur).abs() < 1e-6 {
        target
    } else {
        cur + coef * (target - cur)
    }
}

/// 每块最多送几个试听音。
///
/// 试听音走的是和参数一样的实时通道，队列里攒不下就直接丢——宁可丢一个试听音，
/// 也不能在音频线程里给 `Vec` 扩容。容量在构造时预留好。
const AUDITION_CAPACITY: usize = 64;

/// 「跨过播放头」的音最多补发几个（每条轨）。
///
/// 循环回卷 / 播放中途定位之后，起点在新的播放头之前、但还没收尾的音必须重新起音：
/// 事件游标只保留 `frame >= 新位置` 的事件，这些音的 `NoteOn` 已经算「过去」了，不补发
/// 就永远不再触发——听感正是「循环之后开头的第一个音没声音」。容量在构造时预留好，
/// 音频线程里绝不扩容；真的超过（几十个音同时跨过循环点）就丢掉多出来的，绝不卡回调。
const CHASE_CAPACITY: usize = 64;

/// 回扫跨度表的硬上限（兜底用）。
///
/// 正常情况下前缀最大 `end_frame` 会立刻让回扫停下来；只有「几十秒长音 + 极密音符」
/// 的工程才可能扫到这里。它在音频线程上运行，必须有界。
const CHASE_SCAN_LIMIT: usize = 4096;

/// 一个音符在时间轴上的绝对跨度（控制侧从定帧事件表里配对出来）。
///
/// 只服务于「回卷 / 定位后补发」：`start_frame` 在播放头之前、`end_frame` 仍在之后的音，
/// 要在新位置的第 0 帧重新起音。`velocity` 取的是原 `NoteOn` 的（可能已被音量折叠过）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NoteSpan {
    start_frame: u64,
    end_frame: u64,
    channel: u8,
    note: u8,
    velocity: u8,
}

/// 从定帧事件表里配对出音符跨度（`NoteOn` → 它自己的 `NoteOff`），按起点升序返回。
///
/// 配对规则：同 `(通道, 音高)` 取**最近一个还没收尾**的 `NoteOn`（LIFO）。这正好对应
/// 同音高重叠的常见写法（连奏 / 自带尾音的音色），也保证一个 `NoteOff` 只关掉一个跨度。
///
/// 第二个返回值是 `end_frame` 的前缀最大值：[`Player::fill_chase`] 回扫时一旦它早于播放头，
/// 更早的跨度就不可能还在响，可以立刻停。
///
/// 只在构造播放器时调用（控制侧，允许分配）。
fn note_spans(events: &[ScheduledMidi]) -> (Vec<NoteSpan>, Vec<u64>) {
    let mut pending: Vec<NoteSpan> = Vec::new();
    let mut spans: Vec<NoteSpan> = Vec::new();
    for event in events {
        match event.event {
            MidiEvent::NoteOn { note, velocity } => pending.push(NoteSpan {
                start_frame: event.frame,
                end_frame: event.frame,
                channel: event.channel,
                note,
                velocity,
            }),
            MidiEvent::NoteOff { note } => {
                let channel = event.channel;
                if let Some(index) = pending
                    .iter()
                    .rposition(|span| span.note == note && span.channel == channel)
                {
                    let mut span = pending.swap_remove(index);
                    span.end_frame = event.frame.max(span.start_frame);
                    spans.push(span);
                }
            }
            _ => {}
        }
    }
    spans.sort_unstable_by_key(|span| span.start_frame);
    let mut running = 0u64;
    let mut max_end: Vec<u64> = Vec::with_capacity(spans.len());
    for span in &spans {
        running = running.max(span.end_frame);
        max_end.push(running);
    }
    (spans, max_end)
}

/// 把「单音音量」折进力度：**仅**用于不支持 per-note 音量的插件。
///
/// 非折叠插件（如内置合成器、将来支持 Note Expression 的宿主插件）会独立收到 `NoteVolume`；
/// 其余插件只能接受「力度乘法合成」这一兼容表达，否则该音会丢掉音量信息。
/// 折叠在构造播放器时一次完成——`process_block` 里不做任何分配或变换。
fn fold_note_volume(events: &mut Vec<ScheduledMidi>) {
    // 键是 `(通道, 音高)`：MPE 下同一个音高可能同时出现在多条通道上。
    let mut pending: HashMap<(u8, u8), usize> = HashMap::new();
    let mut out: Vec<ScheduledMidi> = Vec::with_capacity(events.len());
    for e in events.drain(..) {
        let channel = e.channel;
        match e.event {
            MidiEvent::NoteOn { note, .. } => {
                pending.insert((channel, note), out.len());
                out.push(e);
            }
            MidiEvent::NoteOff { note } => {
                pending.remove(&(channel, note));
                out.push(e);
            }
            MidiEvent::NoteVolume { note, value } => {
                if let Some(&on) = pending.get(&(channel, note)) {
                    if let MidiEvent::NoteOn { velocity, .. } = out[on].event {
                        let folded = if velocity == 0 || value == 0 {
                            0
                        } else {
                            (velocity as u32 * value as u32 / 127).clamp(1, 127) as u8
                        };
                        out[on].event = MidiEvent::NoteOn {
                            note,
                            velocity: folded,
                        };
                    }
                }
                // 折叠后不再转发 NoteVolume。
            }
            MidiEvent::ControlChange { .. } => out.push(e),
            // 音高事件与音量无关，原样保留；逐音→通道的折叠在 `fold_note_pitch` 里做。
            MidiEvent::PitchBend { .. } | MidiEvent::NotePitch { .. } => out.push(e),
            // 其余表达与音量无关，原样保留。
            MidiEvent::ChannelPressure { .. }
            | MidiEvent::PolyPressure { .. }
            | MidiEvent::ProgramChange { .. }
            | MidiEvent::NoteExpression { .. } => out.push(e),
        }
    }
    *events = out;
}

/// 把逐音音高表达折叠成通道弯音：**仅**用于不支持 per-note 音高的插件。
///
/// 通道弯音（MIDI 1.0）同一时刻只能表达一个音高，所以重叠音符用「**最晚起音的音符主导**」
/// 规则：同一帧上所有正在响的表达音符里，起音最晚的那个生效；它结束时立刻切到下一个。
/// 这条规则是确定的，构建播放器时一次算完，`process_block` 里不做任何变换。
fn fold_note_pitch(
    events: &mut Vec<ScheduledMidi>,
    spans: &[PitchSpan],
    tempo_map: &TempoMap,
    sample_rate: f64,
) {
    if spans.is_empty() {
        return;
    }

    // 按通道分组：MPE 下每个成员通道有自己的弯音，不能混在一起。
    let mut channels: Vec<u8> = spans.iter().map(|span| span.channel).collect();
    channels.sort_unstable();
    channels.dedup();

    // 采样点 = 该通道已有的 `NotePitch` 帧 + 该通道每个 span 的起止帧。
    let mut frames: Vec<Vec<u64>> = vec![Vec::new(); 16];
    for e in events.iter() {
        if matches!(e.event, MidiEvent::NotePitch { .. }) {
            if let Some(slot) = frames.get_mut(e.channel as usize) {
                slot.push(e.frame);
            }
        }
    }
    for span in spans {
        if let Some(slot) = frames.get_mut(span.channel as usize) {
            slot.push(span.start_frame);
            slot.push(span.end_frame);
        }
    }

    let mut out: Vec<ScheduledMidi> = Vec::with_capacity(events.len() + spans.len() * 2);
    for e in events.drain(..) {
        if !matches!(e.event, MidiEvent::NotePitch { .. }) {
            out.push(e);
        }
    }

    for channel in channels {
        let Some(channel_frames) = frames.get_mut(channel as usize) else {
            continue;
        };
        channel_frames.sort_unstable();
        channel_frames.dedup();
        let channel_spans: Vec<&PitchSpan> = spans
            .iter()
            .filter(|span| span.channel == channel)
            .collect();

        let mut last: Option<i16> = None;
        for &frame in channel_frames.iter() {
            let beat = tempo_map.seconds_to_beats(frame as f64 / sample_rate);
            // 主导 = 起音最晚；起音相同则音高更高的优先（确定性的平局规则）。
            let dominant = channel_spans
                .iter()
                .copied()
                .filter(|span| span.start_frame <= frame && frame < span.end_frame)
                .max_by(|a, b| {
                    a.start_frame
                        .cmp(&b.start_frame)
                        .then_with(|| a.note.cmp(&b.note))
                });
            let cents = dominant
                .map(|span| {
                    let duration = tempo_map.seconds_to_beats(span.end_frame as f64 / sample_rate)
                        - span.start_beat;
                    span.expr
                        .cents_at(beat - span.start_beat, duration.max(0.0))
                        .round() as i16
                })
                .unwrap_or(0);
            if last == Some(cents) {
                continue;
            }
            last = Some(cents);
            out.push(ScheduledMidi {
                frame,
                channel,
                event: MidiEvent::PitchBend { cents },
            });
        }
    }

    out.sort_by_key(|e| e.frame);
    *events = out;
}

/// 把复音压力折叠成通道压力：**仅**用于「不支持复音压力、但支持通道触后」的插件。
///
/// 同通道取当前所有按住音符的最大压力；压力变化才发事件。构建期一次算完，实时路径不变换。
fn fold_poly_pressure(events: &mut Vec<ScheduledMidi>) {
    use std::collections::HashMap;

    // 每个通道：正在发声的音 → 压力。
    let mut active: Vec<HashMap<u8, u8>> = vec![HashMap::new(); 16];
    let mut last: [Option<u8>; 16] = [None; 16];
    let mut out: Vec<ScheduledMidi> = Vec::with_capacity(events.len());
    for e in events.drain(..) {
        let channel = e.channel.min(15);
        match e.event {
            MidiEvent::NoteOn { note, .. } => {
                out.push(e);
                let slot = &mut active[channel as usize];
                slot.entry(note).or_insert(0);
            }
            MidiEvent::NoteOff { note } => {
                let slot = &mut active[channel as usize];
                slot.remove(&note);
                out.push(e);
            }
            MidiEvent::PolyPressure { note, value } => {
                active[channel as usize].insert(note, value.min(127));
                // 折叠后不再转发 PolyPressure。
            }
            _ => {
                out.push(e);
                continue;
            }
        }
        // 每次音符/压力变化后重算该通道的最大压力。
        let max = active[channel as usize]
            .values()
            .copied()
            .max()
            .unwrap_or(0);
        if last[channel as usize] == Some(max) {
            continue;
        }
        // 还没有任何压力、且压力为 0：不用无端发一条 0。
        if max == 0 && last[channel as usize].is_none() {
            continue;
        }
        last[channel as usize] = Some(max);
        out.push(ScheduledMidi {
            frame: e.frame,
            channel,
            event: MidiEvent::ChannelPressure { value: max },
        });
    }
    *events = out;
}

/// 效果链里的**占位**：工程声明了这个条目，但它装不上（注册表里没有），或类型不是效果器。
///
/// 它**必须留在链里**，不能像以前那样 `continue` 跳过：`fx<i>` 自动化与
/// `set_effect_param(track, index, …)` 都是按**声明链的下标**寻址的，一旦有条目被跳过，
/// 后面所有效果器的下标都会整体前移——自动化就会写到**别的**效果器上（或静默失效）。
///
/// 处理上等同于「这条不在链上」：`process` 什么都不做，音频原样透传。
struct Bypass;

impl Plugin for Bypass {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "engine.bypass".into(),
            name: "Bypass".into(),
            kind: PluginKind::Effect,
            io: IoLayout {
                inputs: 2,
                outputs: 2,
            },
            capabilities: Default::default(),
        }
    }
    fn params(&self) -> Vec<ParamInfo> {
        Vec::new()
    }
    fn get_param(&self, _id: &ParamId) -> Option<f32> {
        None
    }
    fn set_param(&mut self, _id: &ParamId, _value: f32) {}
    fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
    fn reset(&mut self) {}
    fn process(
        &mut self,
        _ctx: &ProcessContext,
        _audio: &mut [&mut [f32]],
        _events: &[TimedMidiEvent],
    ) {
        // 透传：链上占个位，不碰音频。
    }
    fn save_state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
        Ok(())
    }
}

/// 一条音频片段的运行期状态。
struct AudioPlayback {
    clip: ScheduledAudioClip,
    /// 素材内的当前帧位置（`stretch` 为 `None` 时用；用 `f64` 累加避免整数漂移）。
    cursor: f64,
    /// 变速 / 升降调读指针（`rate == 1 && pitch == 0` 时为 `None`，走原速直读）。
    stretch: Option<Box<Stretcher>>,
}

/// 节拍器咔哒声的时长（秒）。
const CLICK_SECONDS: f64 = 0.02;

/// 片段在 `position` 帧时，素材内的播放位置（源帧）。
///
/// **与工程 BPM 解耦**：每过一个输出帧前进 `rate × source_ratio` 个源帧（`rate` 是片段自己的
/// 参数，`source_ratio` 是素材率/工程率）——改工程速度**不会**改变这个比值，因此音频不变速变调。
fn audio_cursor(clip: &ScheduledAudioClip, position: u64) -> f64 {
    let offset = clip.offset_frames as f64;
    let end = (clip.offset_frames + clip.source_window_frames) as f64;
    if position <= clip.start_frame {
        return offset;
    }
    if position >= clip.end_frame {
        return end;
    }
    let step = clip.rate * clip.source_ratio;
    (offset + (position - clip.start_frame) as f64 * step).clamp(offset, end)
}

/// 把音频片段的读指针**按时间轴**推进到 `position`（不改输出）。
///
/// 静音 / 被别轨独奏压掉时，`process_block` 会整轨跳过；但**时间轴不该被跳过**：读指针若
/// 不跟着走，解除静音后片段会从「按下静音那一刻」接着放，与同一时间轴上正在播放的其它
/// 片段错位（听上去就是这轨整体晚了一截）。MIDI 那边早就用「游标照常推进」处理同一件事
/// （见 `process_block` 里事件游标的注释）。
///
/// 实时安全：只做算术与 `Stretcher::seek`（复用既有缓冲，不分配）。
fn advance_audio_clip(playback: &mut AudioPlayback, position: u64) {
    let clip = &playback.clip;
    if position <= clip.start_frame {
        return;
    }
    if let Some(st) = playback.stretch.as_mut() {
        // WSOLA 的读指针按「片段内输出帧」定位；越过方框末端后定位到末端即可
        // （`next_frame` 随后会报告素材放完）。
        st.seek(position.min(clip.end_frame) - clip.start_frame);
    } else {
        playback.cursor = audio_cursor(clip, position);
    }
}

/// `rate`/`pitch` 都缺省时返回 `None`（走直读，零开销）；否则建一个 WSOLA 读指针。
fn make_stretcher(clip: &ScheduledAudioClip) -> Option<Box<Stretcher>> {
    let unity = (clip.rate - 1.0).abs() < 1e-9 && clip.pitch_semitones.abs() < 1e-9;
    if unity {
        return None;
    }
    Some(Box::new(Stretcher::new(
        clip.audio.clone(),
        clip.offset_frames,
        clip.source_window_frames,
        clip.rate,
        clip.pitch_semitones,
        clip.source_ratio,
    )))
}

/// 线性插值取一帧（交错 f32；`channels` 为 1 或 2）。
///
/// 实时安全：纯乘加，不分配。越界读按 0 处理——素材末尾自然衰减，而不是爆音。
#[inline]
fn lerp_frame(samples: &[f32], channels: usize, pos: f64) -> (f32, f32) {
    let base = pos.floor();
    let t = (pos - base) as f32;
    let i0 = base as usize;
    let read = |i: usize| -> (f32, f32) {
        let at = i * channels;
        if channels <= 1 {
            let v = samples.get(at).copied().unwrap_or(0.0);
            (v, v)
        } else {
            (
                samples.get(at).copied().unwrap_or(0.0),
                samples.get(at + 1).copied().unwrap_or(0.0),
            )
        }
    };
    let (l0, r0) = read(i0);
    let (l1, r1) = read(i0 + 1);
    (l0 + (l1 - l0) * t, r0 + (r1 - r0) * t)
}

/// 往 `out`（交错立体声）的 `start` 帧处叠加一声节拍器咔哒：指数衰减正弦，重音更高更响。
///
/// 实时安全：纯乘加，不分配。
fn add_click(out: &mut [f32], start: usize, len: usize, sr: f64, accent: bool) {
    let freq = if accent { 1600.0 } else { 1000.0 };
    let amp = if accent { 0.5 } else { 0.26 };
    for i in 0..len {
        let idx = (start + i) * 2;
        if idx + 1 >= out.len() {
            break;
        }
        let t = i as f64 / sr;
        let env = (-t / 0.006).exp();
        let s = (amp * env * (std::f64::consts::TAU * freq * t).sin()) as f32;
        out[idx] += s;
        out[idx + 1] += s;
    }
}

/// 把一条音频片段按帧**相加**进 `left/right`。
///
/// 调用点在「乐器之后、效果链之前」：于是音频片段与 MIDI 一样经过轨道效果链、轨道
/// 增益/声像与 master 增益。实时安全：只做乘加与游标推进，不分配。
fn mix_audio_clip(
    playback: &mut AudioPlayback,
    block_start: u64,
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    let start_frame = playback.clip.start_frame;
    let end_frame = playback.clip.end_frame;
    // 变速 / 升降调：交给 WSOLA 读指针。
    if let Some(st) = playback.stretch.as_mut() {
        for i in 0..frames {
            let frame = block_start + i as u64;
            if frame < start_frame {
                continue;
            }
            if frame >= end_frame {
                break;
            }
            match st.next_frame() {
                Some((l, r)) => {
                    left[i] += l;
                    right[i] += r;
                }
                None => break, // 素材放完
            }
        }
        return;
    }
    // 直读（`rate == 1 && pitch == 0`）。步进仍要带上 `source_ratio`：素材采样率与工程采样率
    // 不同时，这一步就是**采样率换算**（靠 `lerp_frame` 插值），时长与音高都不变。
    let end = (playback.clip.offset_frames + playback.clip.source_window_frames) as f64;
    let step = playback.clip.rate * playback.clip.source_ratio;
    let channels = playback.clip.audio.channels;
    let samples: &[f32] = &playback.clip.audio.samples;
    let mut cursor = playback.cursor;
    for i in 0..frames {
        let frame = block_start + i as u64;
        if frame < start_frame {
            continue;
        }
        if frame >= end_frame || cursor >= end {
            break; // 方框到头，或素材放完（v1 不循环）
        }
        let (l, r) = lerp_frame(samples, channels, cursor);
        left[i] += l;
        right[i] += r;
        cursor += step;
    }
    playback.cursor = cursor;
}

fn push_rpn_sequence(
    out: &mut Vec<TimedMidiEvent>,
    channel: u8,
    msb: u8,
    lsb: u8,
    data_msb: u8,
    data_lsb: Option<u8>,
) {
    let ch = channel & 0x0F;
    out.push(TimedMidiEvent {
        frame: 0,
        channel: ch,
        event: MidiEvent::ControlChange {
            controller: 101,
            value: msb,
        },
    });
    out.push(TimedMidiEvent {
        frame: 0,
        channel: ch,
        event: MidiEvent::ControlChange {
            controller: 100,
            value: lsb,
        },
    });
    out.push(TimedMidiEvent {
        frame: 0,
        channel: ch,
        event: MidiEvent::ControlChange {
            controller: 6,
            value: data_msb.min(127),
        },
    });
    if let Some(d_lsb) = data_lsb {
        out.push(TimedMidiEvent {
            frame: 0,
            channel: ch,
            event: MidiEvent::ControlChange {
                controller: 38,
                value: d_lsb.min(127),
            },
        });
    }
    out.push(TimedMidiEvent {
        frame: 0,
        channel: ch,
        event: MidiEvent::ControlChange {
            controller: 101,
            value: 127,
        },
    });
    out.push(TimedMidiEvent {
        frame: 0,
        channel: ch,
        event: MidiEvent::ControlChange {
            controller: 100,
            value: 127,
        },
    });
}

/// 实时安全的立体声定长延迟线（用于插件延迟补偿 PDC）。
struct StereoDelayLine {
    left: Vec<f32>,
    right: Vec<f32>,
    write: usize,
    delay: usize,
}

impl StereoDelayLine {
    fn new(delay: usize) -> Self {
        if delay == 0 {
            return Self {
                left: Vec::new(),
                right: Vec::new(),
                write: 0,
                delay: 0,
            };
        }
        Self {
            left: vec![0.0; delay],
            right: vec![0.0; delay],
            write: 0,
            delay,
        }
    }

    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.write = 0;
    }

    #[inline]
    fn process_sample(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.delay == 0 {
            return (l, r);
        }
        let idx = self.write;
        let out_l = self.left[idx];
        let out_r = self.right[idx];
        self.left[idx] = l;
        self.right[idx] = r;
        self.write = if idx + 1 >= self.delay { 0 } else { idx + 1 };
        (out_l, out_r)
    }
}

struct TrackVoice {
    track_id: crate::model::TrackId,
    /// 乐器。轨道没挂乐器（或插件缺失）时为空——该轨只剩音频片段，仍然要出声。
    plugin: Option<Box<dyn Plugin>>,
    /// 效果链（乐器输出 → effects[0] → …）。构造时定长，`process_block` 内不增删。
    effects: Vec<Box<dyn Plugin>>,
    events: Vec<ScheduledMidi>,
    cursor: usize,
    /// 本轨所有音符的跨度表（按 `start_frame` 升序，构造时算好）。
    spans: Vec<NoteSpan>,
    /// `spans` 的前缀最大 `end_frame`（与 `spans` 等长）：回扫时用来提前停。
    span_max_end: Vec<u64>,
    /// 下一次处理本轨时要在第 0 帧补发的音：`seek` 里填，`process_block` 里消费。
    chase: Vec<NoteSpan>,
    /// 音频片段（构造时定长；播放时只推进游标）。
    audio: Vec<AudioPlayback>,
    /// 自动化车道（可实时更新）。
    lanes: Vec<ScheduledLane>,
    /// 发送（目标为轨道下标；可实时更新）。
    sends: Vec<ScheduledSend>,
    /// 子混音输出目标（轨道下标）；`None` = 直接送 Master 总输出。
    output: Option<usize>,
    /// 混音参数（可实时更新，不必重建事件表）。
    gain_db: f32,
    pan: f32,
    mute: bool,
    solo: bool,
    /// 由 `refresh_mix` 推出的「本轨当前是否发声」。
    audible: bool,
    left_gain: f32,
    right_gain: f32,
    cur_left_gain: f32,
    cur_right_gain: f32,
    /// seek / 静音后需要在本块开头补一条「弯音归零」，避免旧弯音残留。
    pitch_dirty: bool,
    /// 首块或 reset 后需在音符前下发 RPN 0,6 (MPE MCM) 与 RPN 0,0 (弯音范围)。
    midi_init_dirty: bool,
    /// 轨道的弯音范围（半音）与可选 MPE 配置。
    pitch_bend_range: f32,
    mpe: Option<crate::model::MpeConfig>,
    /// 每条（通道 0..15，CC 0..127）上一次发出的值（-1 = 尚未发过）：避免每块重复送同一个值。
    ///
    /// 插件被 `reset()`（seek / 静音）后要清回 -1，否则恢复播放时 CC 状态会丢。
    cc_last: [[i16; 128]; 16],
    /// 每条通道上一次发出的压力值（-1 = 尚未发过）。
    at_last: [i16; 16],
    /// 插件是否能接收通道触后；不支持时 `at:` 车道直接跳过。
    supports_channel_pressure: bool,
    /// 每个效果器是否启用（可在音频线程就地切换，不必重建）。
    effect_enabled: Vec<bool>,
    /// 每个效果器对应的**键缓冲下标**（`None` = 没接侧链，或插件不支持）。
    effect_key_buf: Vec<Option<usize>>,
    /// 本轨在电平表里的槽位（= 工程轨道序号）。
    meter_slot: usize,
    /// PDC 输出延迟线（使本轨到达目标总线/Master 的累积延迟与并联路径对齐）。
    pdc_out: StereoDelayLine,
    /// 每个 send 对应的 PDC 延迟线（与 `sends` 一一对应）。
    send_pdc: Vec<StereoDelayLine>,
    /// 仅作为侧链触发源（跳过发送到非侧链总线与电平表）。
    sidechain_only: bool,
    /// 本轨输出不写入 `out` / 非侧链 `bus_in`（当 `sidechain_only` 且下游不是 `sidechain_only` 时为 true）。
    suppress_output: bool,
}

/// 实时安全的逐块播放器：构造后 `process_block` 不再分配内存。
///
/// 混音参数（增益 / 声像 / 静音 / 独奏）保存在播放器内部并可通过
/// [`TransportCommand::SetTrackMix`] 实时更新——这是拖动推子不会打断音频的原因。
pub struct Player {
    tracks: Vec<TrackVoice>,
    sample_rate: f64,
    tempo: f64,
    /// 速度分段落点（帧 → BPM，升序）；逐块取当前速度用。
    tempo_points: Vec<(u64, f64)>,
    /// 当前所处速度分段的游标。
    tempo_cursor: usize,
    position: u64,
    end_frame: u64,
    playing: bool,
    /// 循环播放开关。`Player` 自己不改位置；「到边界回卷」由宿主执行。
    looping: bool,
    /// 播放范围起点（帧）。`loop_end > loop_start` 才算有效范围，否则是「整首」。
    loop_start: u64,
    /// 播放范围终点（帧）；到达此帧由宿主回卷到 `loop_start`。
    loop_end: u64,
    /// 节拍器开关（运行时，不写入工程）；只在播放时出声。
    metronome: bool,
    /// 下一个要打点的整数拍（节拍器用）。
    next_beat: i64,
    master_gain_db: f32,
    master_pan: f32,
    master_left: f32,
    master_right: f32,
    cur_master_left: f32,
    cur_master_right: f32,
    pan_law: crate::model::PanLaw,
    gain_smooth_coef: f32,
    scratch_left: Vec<f32>,
    scratch_right: Vec<f32>,
    scratch_events: Vec<TimedMidiEvent>,
    /// 待送达的试听音（界面上的键盘按下的音），下一块开头送进对应轨道。
    audition: Vec<(crate::model::TrackId, MidiEvent)>,
    /// 重建播放器前，宿主在这里放一个发送端；回调收到 `YieldInstances` 时把实例交出去。
    yield_sink: YieldSink,
    /// 每轨的**总线输入**累加缓冲（交错立体声，长度 `2 * max_block`）。
    ///
    /// 处理顺序保证「来源在前、目标在后」，于是目标轨看到的总线输入已经汇总完毕。
    bus_in: Vec<Vec<f32>>,
    /// 处理顺序（轨道下标）。
    order: Vec<usize>,
    /// 速度表（自动化按拍求值）。
    tempo_map: TempoMap,
    /// 是否有任何自动化车道（没有就跳过每块的混音重算）。
    has_automation: bool,
    /// 电平表（音频线程写、界面线程读）。测试里是一张空表，读出来全零。
    meter: Arc<crate::meter::MeterBank>,
    /// 主总线插入链（总加之后、master 推子之前）。
    master_effects: Vec<Box<dyn Plugin>>,
    /// 主总线每个效果器是否启用。
    master_enabled: Vec<bool>,
    /// 主总线每个效果器的键缓冲下标。
    master_key_buf: Vec<Option<usize>>,
    /// 侧链键缓冲：每个接了侧链的效果器一条，**平面**存放（左、右两个声道）。
    key_bufs: Vec<[Vec<f32>; 2]>,
    /// 每条键缓冲的来源轨道下标（与 `key_bufs` 一一对应）。
    key_sources: Vec<usize>,
    /// 每条键缓冲对应的 PDC 延迟线（使侧链信号与目标效果器的主信号对齐）。
    key_pdc: Vec<StereoDelayLine>,
    /// 独奏传播用的临时位图（预分配，避免音频线程分配）。
    solo_mask: Vec<bool>,
}

impl Player {
    /// 界面上的键盘按下的试听音：下一块的第 0 帧直接送给那条轨道的乐器。
    ///
    /// 走的是和参数同一条实时通道。队列满就丢——试听音不值得让音频线程扩容。
    fn push_audition(&mut self, track: crate::model::TrackId, note: u8, velocity: u8, on: bool) {
        let event = if on {
            MidiEvent::NoteOn { note, velocity }
        } else {
            MidiEvent::NoteOff { note }
        };
        self.push_audition_event(track, event);
    }

    /// 试听事件统一入口：队列满就丢，试听不值得让音频线程扩容。
    fn push_audition_event(&mut self, track: crate::model::TrackId, event: MidiEvent) {
        if self.audition.len() >= AUDITION_CAPACITY {
            return;
        }
        self.audition.push((track, event));
    }

    /// `max_block` 为回调可能请求的最大帧数；所有 scratch 缓冲按此预留，避免回调内分配。
    ///
    /// `scratch_events` 的上界不是帧数而是「单轨事件总数」：一个块最多只能取走某轨尚未
    /// 消费的事件，因此事件数不会超过该轨事件表的总长度，也就不可能超过各轨长度的最大值。
    pub fn new(
        schedule: ScheduledEvents,
        registry: &PluginRegistry,
        sample_rate: f64,
        max_block: usize,
    ) -> Self {
        Self::with_carried(
            schedule,
            registry,
            sample_rate,
            max_block,
            ReusableInstances::default(),
            empty_yield_sink(),
        )
    }

    /// 与 [`Player::new`] 相同，另外复用调用方交来的插件实例，并装上重建用的回收槽。
    ///
    /// 「复用」是保住插件状态与界面窗口的关键：只有 **plugin id 一致**的实例才会被搬过来
    /// （乐器按 id 单个比对，效果链按整条链的 id 序列比对）。对不上的旧实例在**控制侧**释放。
    pub fn with_carried(
        schedule: ScheduledEvents,
        registry: &PluginRegistry,
        sample_rate: f64,
        max_block: usize,
        mut carried: ReusableInstances,
        yield_sink: YieldSink,
    ) -> Self {
        let tempo = schedule.tempo;
        let tempo_points = schedule.tempo_points.clone();
        let end_frame = schedule.end_frame;
        let master = schedule.master;
        let pan_law = schedule.pan_law;
        let gain_smooth_coef = (1.0 - (-1.0 / (0.002 * sample_rate.max(1.0))).exp()) as f32;
        let tempo_map = schedule.tempo_map.clone();
        // 处理顺序：由调度表给出；万一不是完整排列，退回顺序处理（绝不让某轨被漏掉）。
        let order: Vec<usize> = if schedule.order.len() == schedule.tracks.len() {
            schedule.order.clone()
        } else {
            (0..schedule.tracks.len()).collect()
        };
        let has_automation = schedule.tracks.iter().any(|t| !t.lanes.is_empty());
        // 单块内某轨最多发出的事件数 = 该轨事件总数上界（游标单调前进，每块只消费一次）。
        // +1 给 seek / 静音后的弯音归零事件。
        let max_track_events = schedule
            .tracks
            .iter()
            .map(|t| t.events.len() + 1)
            .max()
            .unwrap_or(0);
        // 每块最多给每条 CC / 通道压力车道发一个事件；实时 `SetAutomation` 还能再加 4 条车道
        // （见下面的 `lanes.reserve(4)`），预留时要一起算上，音频线程才不会扩容。
        let max_cc_lanes = schedule
            .tracks
            .iter()
            .map(|t| {
                t.lanes
                    .iter()
                    .filter(|lane| {
                        matches!(
                            lane.param,
                            LaneTarget::ControlChange { .. } | LaneTarget::ChannelPressure(_)
                        )
                    })
                    .count()
            })
            .max()
            .unwrap_or(0);
        let mut tracks = Vec::with_capacity(schedule.tracks.len());
        // 侧链键缓冲：一边遍历轨道一边分配（控制侧，允许分配），下标与 `key_sources` 对齐。
        let mut key_bufs: Vec<[Vec<f32>; 2]> = Vec::new();
        let mut key_sources: Vec<usize> = Vec::new();
        let mut key_dest_track: Vec<Option<usize>> = Vec::new();
        for st in &schedule.tracks {
            // 乐器是**可选**的：没挂乐器（或插件缺失）的轨道仍然存在，只为它的音频片段出声。
            let instrument = st.instrument.as_ref();
            // 优先复用搬过来的实例（保住插件内部状态与已打开的界面窗口）；id 变了才新建。
            let mut reused_instrument = false;
            let mut plugin: Option<Box<dyn Plugin>> = instrument.and_then(|instance| {
                if let Some(existing) = carried.instruments.remove(&st.track_id) {
                    // 占位不复用：目录扫描完成后再重建时，真插件已经到位，复用占位会把它挡在
                    // 门外（实例建不出来 → 界面句柄登记不上 → 打开界面报「没有可打开的插件界面」）。
                    if !existing.is_placeholder() && existing.descriptor().id == instance.plugin_id
                    {
                        reused_instrument = true;
                        return Some(existing);
                    }
                    // 占位、或 id 不匹配的旧实例在**控制侧**释放，不带进新播放器。
                }
                registry.create(&instance.plugin_id, st.track_id, PluginSlot::Instrument)
            });
            // 不支持 per-note 音量的插件：把音量折进力度，保住旧听感。
            let mut events = st.events.clone();
            if let (Some(p), Some(instance)) = (plugin.as_mut(), instrument) {
                p.prepare(sample_rate, max_block);
                p.set_pitch_bend_range(st.pitch_bend_range);
                // 只有**新建**的实例才需要 `load_state` 还原工程存的二进制状态；
                // 复用的活实例本来就带着最新状态（再调 `load_state` 会让 Kontakt 等大插件
                // 停处理并重载音色库，造成卡顿甚至丢状态）。
                if !reused_instrument && !instance.state.is_empty() {
                    let _ = p.load_state(&instance.state);
                }
                for (id, value) in &instance.params {
                    p.set_param(&id.clone().into(), *value);
                }
            }
            // 能力探测一次，后面所有折叠/降级都用这一份。
            let capabilities = plugin
                .as_ref()
                .map(|p| p.descriptor().capabilities)
                .unwrap_or_default();
            if !capabilities.per_note_volume() {
                fold_note_volume(&mut events);
            }
            // 音高表达：插件支持逐音（VST3 Tuning / 内置合成器）就保留 `NotePitch`；
            // 否则按通道折叠成弯音。折叠在控制侧一次完成，实时路径不再变换。
            if !capabilities.per_note_pitch() && !st.pitch_spans.is_empty() {
                fold_note_pitch(&mut events, &st.pitch_spans, &tempo_map, sample_rate);
            }
            // 复音压力：插件不支持时退化成通道压力（同通道取最大），两者都不支持就丢弃。
            if !capabilities.poly_pressure {
                if capabilities.channel_pressure {
                    fold_poly_pressure(&mut events);
                } else {
                    events.retain(|e| !matches!(e.event, MidiEvent::PolyPressure { .. }));
                }
            }
            if !capabilities.channel_pressure {
                events.retain(|e| !matches!(e.event, MidiEvent::ChannelPressure { .. }));
            }
            if !capabilities.program_change {
                events.retain(|e| !matches!(e.event, MidiEvent::ProgramChange { .. }));
            }
            // 效果链：只收「效果」类插件。缺失或类型不符的条目**用占位顶住**，不能丢——
            // `fx<i>` 自动化按**声明链下标**寻址，跳过任何一个都会让后面的下标前移。占位是
            // 透传的，等于「这条不在链上」，但下标仍然对齐声明链。
            //
            // 复用旧实例的条件是**整条链的 id 序列完全一致**：顺序或组成一变，实例就对不上号。
            // 对不上的旧链在这里（控制侧）释放。
            let mut carried_chain: Vec<Option<Box<dyn Plugin>>> = carried
                .effects
                .remove(&st.track_id)
                .unwrap_or_default()
                .into_iter()
                .map(Some)
                .collect();
            let reuse_chain = carried_chain.len() == st.effects.len()
                && carried_chain
                    .iter()
                    .flatten()
                    .zip(&st.effects)
                    .all(|(plugin, fx)| plugin.descriptor().id == fx.plugin_id);
            let mut effects: Vec<Box<dyn Plugin>> = Vec::with_capacity(st.effects.len());
            for (index, fx) in st.effects.iter().enumerate() {
                let mut fx_plugin = if reuse_chain {
                    carried_chain[index].take().expect("复用链长度已校验")
                } else {
                    match registry.create(&fx.plugin_id, st.track_id, PluginSlot::Effect(index)) {
                        Some(plugin) => plugin,
                        // 装不上（注册表里没有）：占位，别丢——见 [`Bypass`] 的说明。
                        None => {
                            effects.push(Box::new(Bypass));
                            continue;
                        }
                    }
                };
                if fx_plugin.descriptor().kind != PluginKind::Effect {
                    // 类型不符（如乐器插在效果位）：实例在这里（控制侧）丢掉，改用占位顶住。
                    effects.push(Box::new(Bypass));
                    continue;
                }
                fx_plugin.prepare(sample_rate, max_block);
                if !reuse_chain && !fx.state.is_empty() {
                    let _ = fx_plugin.load_state(&fx.state);
                }
                for (id, value) in &fx.params {
                    fx_plugin.set_param(&id.clone().into(), *value);
                }
                effects.push(fx_plugin);
            }
            // 旁通与侧链：都按**声明链下标**对齐（占位也占一个位置，自动化与槽位才不会错位）。
            let effect_enabled: Vec<bool> = st.effects.iter().map(|fx| fx.enabled).collect();
            let mut effect_key_buf: Vec<Option<usize>> = Vec::with_capacity(effects.len());
            for (index, fx) in effects.iter().enumerate() {
                let source = st.effect_keys.get(index).copied().flatten();
                // 插件不支持侧链（`sidechain_channels() == 0`）就当作没接：键缓冲不必分配。
                match source {
                    Some(source) if fx.sidechain_channels() > 0 => {
                        key_bufs.push([vec![0.0; max_block], vec![0.0; max_block]]);
                        key_sources.push(source);
                        key_dest_track.push(Some(tracks.len()));
                        effect_key_buf.push(Some(key_bufs.len() - 1));
                    }
                    _ => effect_key_buf.push(None),
                }
            }
            // 音频片段：素材已在调度前加载好，这里只克隆 `Arc` 并定出初始游标。
            let audio: Vec<AudioPlayback> = st
                .audio_clips
                .iter()
                .map(|clip| AudioPlayback {
                    stretch: make_stretcher(clip),
                    cursor: audio_cursor(clip, 0),
                    clip: clip.clone(),
                })
                .collect();
            // 自动化车道：克隆 + 预留几格，实时 `SetAutomation` 会 push 新车道，不能因此扩容
            // （音频线程不分配）。
            let mut lanes = st.lanes.clone();
            lanes.reserve(4);
            // 插件参数车道在这里（**控制侧**，可以分配）采集「自动化接管前」的静态值：此刻实
            // 例已就绪、静态参数也已写入。移除曲线时靠它把参数写回——否则插件会停在最后一次
            // 求值处（`GainDb` / `Pan` 的快照恒为 `None`，无需采集）。
            for lane in lanes.iter_mut() {
                match &lane.param {
                    LaneTarget::Instrument(param) => {
                        lane.static_value = plugin.as_ref().and_then(|p| p.get_param(param));
                    }
                    LaneTarget::Effect { index, param } => {
                        lane.static_value = effects.get(*index).and_then(|fx| fx.get_param(param));
                    }
                    LaneTarget::GainDb
                    | LaneTarget::Pan
                    | LaneTarget::ControlChange { .. }
                    | LaneTarget::ChannelPressure(_) => {}
                }
            }
            // 音符跨度表：把定帧事件表里的 NoteOn / NoteOff 配对出来（控制侧一次算完），
            // 回卷 / 定位时据此补发「跨过播放头」的音。事件已按帧排序，配对按 LIFO 即可。
            let (spans, span_max_end) = note_spans(&events);
            tracks.push(TrackVoice {
                track_id: st.track_id,
                plugin,
                effects,
                events,
                cursor: 0,
                spans,
                span_max_end,
                chase: Vec::with_capacity(CHASE_CAPACITY),
                audio,
                lanes,
                sends: st.sends.clone(),
                output: st.output,
                gain_db: st.mixer.gain_db,
                pan: st.mixer.pan,
                mute: st.mixer.mute,
                solo: st.mixer.solo,
                // 初值故意留 false：`refresh_mix` 首次调用时若本轨应发声也不会误触发 reset。
                audible: false,
                left_gain: 0.0,
                right_gain: 0.0,
                cur_left_gain: 0.0,
                cur_right_gain: 0.0,
                pitch_dirty: false,
                midi_init_dirty: true,
                pitch_bend_range: st.pitch_bend_range,
                mpe: st.mpe,
                cc_last: [[-1; 128]; 16],
                at_last: [-1; 16],
                supports_channel_pressure: capabilities.channel_pressure,
                effect_enabled,
                effect_key_buf,
                meter_slot: tracks.len(),
                pdc_out: StereoDelayLine::new(0),
                send_pdc: Vec::new(),
                sidechain_only: st.sidechain_only,
                suppress_output: st.sidechain_only
                    && !st
                        .output
                        .is_some_and(|dst| schedule.tracks.get(dst).is_some_and(|t| t.sidechain_only)),
            });
        }
        // 主总线插入链：用 `TrackId(0)` 作为「没有轨道」的哨兵（轨道 id 从 1 起），
        // 这样外部插件的界面句柄仍能按「轨道 + 槽位」唯一寻址。
        let master_track = crate::model::TrackId(0);
        let mut carried_master: Vec<Option<Box<dyn Plugin>>> = carried
            .effects
            .remove(&master_track)
            .unwrap_or_default()
            .into_iter()
            .map(Some)
            .collect();
        let reuse_master = carried_master.len() == schedule.master_effects.len()
            && carried_master
                .iter()
                .flatten()
                .zip(&schedule.master_effects)
                .all(|(plugin, fx)| plugin.descriptor().id == fx.plugin_id);
        let mut master_effects: Vec<Box<dyn Plugin>> =
            Vec::with_capacity(schedule.master_effects.len());
        for (index, fx) in schedule.master_effects.iter().enumerate() {
            let mut plugin = if reuse_master {
                carried_master[index].take().expect("复用链长度已校验")
            } else {
                match registry.create(&fx.plugin_id, master_track, PluginSlot::Effect(index)) {
                    Some(plugin) => plugin,
                    None => {
                        master_effects.push(Box::new(Bypass));
                        continue;
                    }
                }
            };
            if plugin.descriptor().kind != PluginKind::Effect {
                master_effects.push(Box::new(Bypass));
                continue;
            }
            plugin.prepare(sample_rate, max_block);
            if !fx.state.is_empty() {
                let _ = plugin.load_state(&fx.state);
            }
            for (id, value) in &fx.params {
                plugin.set_param(&id.clone().into(), *value);
            }
            master_effects.push(plugin);
        }
        let master_enabled: Vec<bool> = schedule.master_effects.iter().map(|fx| fx.enabled).collect();
        let mut master_key_buf: Vec<Option<usize>> = Vec::with_capacity(master_effects.len());
        for (index, fx) in master_effects.iter().enumerate() {
            let source = schedule.master_effect_keys.get(index).copied().flatten();
            match source {
                Some(source) if fx.sidechain_channels() > 0 => {
                    key_bufs.push([vec![0.0; max_block], vec![0.0; max_block]]);
                    key_sources.push(source);
                    key_dest_track.push(None);
                    master_key_buf.push(Some(key_bufs.len() - 1));
                }
                _ => master_key_buf.push(None),
            }
        }
        let track_count = tracks.len();
        // 计算各轨的插件处理延迟，并在有向无环路由图上按拓扑序传播以对齐所有并联路径（PDC）。
        let mut own_lat = vec![0usize; track_count];
        for (i, t) in tracks.iter().enumerate() {
            let inst_lat = t.plugin.as_ref().map_or(0, |p| p.latency_samples());
            let fx_lat: usize = t
                .effects
                .iter()
                .enumerate()
                .map(|(fi, fx)| {
                    if t.effect_enabled.get(fi).copied().unwrap_or(true) {
                        fx.latency_samples()
                    } else {
                        0
                    }
                })
                .sum();
            own_lat[i] = inst_lat.saturating_add(fx_lat);
        }
        let mut bus_arrival = vec![0usize; track_count];
        let mut cum_out = vec![0usize; track_count];
        let mut master_arrival = 0usize;
        for &idx in &order {
            cum_out[idx] = bus_arrival[idx].saturating_add(own_lat[idx]);
            if let Some(dst) = tracks[idx].output {
                bus_arrival[dst] = bus_arrival[dst].max(cum_out[idx]);
            } else {
                master_arrival = master_arrival.max(cum_out[idx]);
            }
            for s in &tracks[idx].sends {
                bus_arrival[s.target_index] = bus_arrival[s.target_index].max(cum_out[idx]);
            }
        }
        for (idx, track) in tracks.iter_mut().enumerate() {
            let dst_arrival = track
                .output
                .map(|dst| bus_arrival[dst])
                .unwrap_or(master_arrival);
            track.pdc_out = StereoDelayLine::new(dst_arrival.saturating_sub(cum_out[idx]));
            track.send_pdc = track
                .sends
                .iter()
                .map(|s| StereoDelayLine::new(bus_arrival[s.target_index].saturating_sub(cum_out[idx])))
                .collect();
        }
        let mut key_pdc = Vec::with_capacity(key_bufs.len());
        for (buf, source) in key_sources.iter().enumerate() {
            let target_arrival = key_dest_track[buf]
                .map(|dst| bus_arrival[dst])
                .unwrap_or(master_arrival);
            key_pdc.push(StereoDelayLine::new(
                target_arrival.saturating_sub(cum_out[*source]),
            ));
        }

        let mut player = Player {
            bus_in: vec![vec![0.0f32; max_block * 2]; tracks.len()],
            tracks,
            sample_rate,
            tempo,
            tempo_points,
            tempo_cursor: 0,
            position: 0,
            end_frame,
            playing: false,
            looping: false,
            loop_start: 0,
            loop_end: 0,
            metronome: false,
            next_beat: 0,
            master_gain_db: master.gain_db,
            master_pan: master.pan,
            master_left: 1.0,
            master_right: 1.0,
            cur_master_left: 1.0,
            cur_master_right: 1.0,
            pan_law,
            gain_smooth_coef,
            scratch_left: vec![0.0; max_block],
            scratch_right: vec![0.0; max_block],
            scratch_events: Vec::with_capacity(
                // +16：seek / 静音后要给 16 条通道各补一条弯音归零；+160：首块 RPN 0,6 / RPN 0,0（16 通道）。
                // +CHASE_CAPACITY：回卷 / 定位后补发的跨过播放头的音。
                max_track_events.max(64)
                    + AUDITION_CAPACITY
                    + max_cc_lanes
                    + 16
                    + 160
                    + CHASE_CAPACITY,
            ),
            audition: Vec::with_capacity(AUDITION_CAPACITY),
            yield_sink,
            order,
            tempo_map,
            has_automation,
            meter: Arc::new(crate::meter::MeterBank::new()),
            master_effects,
            master_enabled,
            master_key_buf,
            key_bufs,
            key_sources,
            key_pdc,
            solo_mask: vec![false; track_count],
        };
        player.refresh_mix();
        player.snap_gain_smoothers();
        player
    }

    fn snap_gain_smoothers(&mut self) {
        for track in self.tracks.iter_mut() {
            track.cur_left_gain = track.left_gain;
            track.cur_right_gain = track.right_gain;
        }
        self.cur_master_left = self.master_left;
        self.cur_master_right = self.master_right;
    }

    /// 当前是否正在播放。
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// 当前是否开启循环播放。
    pub fn is_looping(&self) -> bool {
        self.looping
    }

    /// 当前生效的播放范围（帧）。`None` = 没设范围（循环时按「整首」处理）。
    pub fn loop_range(&self) -> Option<(u64, u64)> {
        if self.loop_end > self.loop_start {
            Some((self.loop_start, self.loop_end))
        } else {
            None
        }
    }

    /// 播放头到达此帧就该回卷 / 停下；`0` = 无边界。
    ///
    /// 开循环且设了范围 → 用范围终点（哪怕它越过工程正文，用户明确要求循环那一段）；
    /// 否则 → 用工程结尾。宿主（实时回调 / 离线渲染）据此判断，`Player` 自身不改位置。
    pub fn playback_end_frame(&self) -> u64 {
        if self.looping {
            if let Some((_, end)) = self.loop_range() {
                return end;
            }
        }
        self.end_frame
    }

    /// 当前是否开启节拍器。
    pub fn is_metronome(&self) -> bool {
        self.metronome
    }

    /// 当前位置（自播放起点起的帧数）。
    pub fn position_frames(&self) -> u64 {
        self.position
    }

    /// 工程内容结束帧（自播放起点起）；0 表示未设置。
    ///
    /// `Player` 自身不会在到达此帧时停止 —— 是否「播放到结尾即停」由宿主（如实时
    /// 回调或离线渲染循环）决定。离线渲染因此可以越过工程正文继续渲染音符释放/衰减
    /// 的尾音，避免结尾处的爆音。
    pub fn end_frame(&self) -> u64 {
        self.end_frame
    }

    /// 重算节拍器的「下一个要打点的拍」：从播放头所在 / 之后的下一个整数拍开始。
    fn reset_next_beat(&mut self) {
        let beat = self
            .tempo_map
            .seconds_to_beats(self.position as f64 / self.sample_rate);
        self.next_beat = beat.ceil() as i64;
    }

    /// 定位到指定帧：重置所有插件并重算事件游标。
    ///
    /// **跨过新位置的音会被补发**（见 [`Player::fill_chase`]）：起点在新的播放头之前、
    /// 但还没收尾的音，要在新位置的第 0 帧重新起音。不补发的话它们的 `NoteOn` 已经算
    /// 「过去」了——事件游标只保留 `frame >= 新位置` 的事件，而这些音在循环回卷之后
    /// **每一圈**都不会再响（听感就是「循环之后开头的第一个音消失」）。
    pub fn seek(&mut self, frame: u64) {
        self.position = frame;
        self.tempo_cursor = self
            .tempo_points
            .partition_point(|(f, _)| *f <= frame)
            .saturating_sub(1);
        self.reset_next_beat();
        for track in self.tracks.iter_mut() {
            track.cursor = track.events.partition_point(|e| e.frame < frame);
            if let Some(plugin) = track.plugin.as_mut() {
                plugin.reset();
            }
            // 插件内部可能保留旧的弯音 / CC 状态；下一块开头补一条归零并重发 CC。
            track.pitch_dirty = true;
            track.midi_init_dirty = true;
            track.cc_last = [[-1; 128]; 16];
            track.at_last = [-1; 16];
            track.pdc_out.reset();
            for d in track.send_pdc.iter_mut() {
                d.reset();
            }
            track.chase.clear();
            // 音频片段的游标同样要跟着播放头重算，否则定位后片段会错位。
            for playback in track.audio.iter_mut() {
                playback.cursor = audio_cursor(&playback.clip, frame);
                if let Some(st) = playback.stretch.as_mut() {
                    st.seek(frame.saturating_sub(playback.clip.start_frame));
                }
            }
        }
        for d in self.key_pdc.iter_mut() {
            d.reset();
        }
        self.snap_gain_smoothers();
        self.fill_chase();
    }

    /// 填「第 0 帧要补发的音」：起点在播放头之前、收尾仍在之后的音。
    ///
    /// 循环播放的无缝性靠这一步：回卷只是把游标挪到 `loop_start`，而游标只认
    /// `frame >= loop_start` 的事件——凡是**在循环点之前起音**的音（正拍上差一个采样也算，
    /// 扫弦 / 手感偏移也一样），它的 `NoteOn` 永远不会再发，`NoteOff` 却照发。补发之后，
    /// 那个音在新一圈的第 0 帧重新起音，`NoteOff` 照旧由时间轴送出，听起来是连续的。
    ///
    /// 只补**最后起音**的那个：同 `(通道, 音高)` 上更早的跨度已经被后来的同音盖住，
    /// 补两次只会让插件收到重复的 `NoteOn`。
    ///
    /// 实时安全：只读预计算的跨度表，往预分配的 `chase` 里 push；回扫有硬上限，不分配。
    fn fill_chase(&mut self) {
        let frame = self.position;
        for track in self.tracks.iter_mut() {
            track.chase.clear();
            // 不可听的轨道不补发：它的声部本来就要被收掉，补发了也听不到，
            // 反而会在解除静音时冒出一个过时的音。
            if !track.audible || track.spans.is_empty() {
                continue;
            }
            // 起点严格早于播放头的跨度，最后一个候选的下标。
            let mut index = track.spans.partition_point(|span| span.start_frame < frame);
            let mut scanned = 0usize;
            while index > 0 && scanned < CHASE_SCAN_LIMIT {
                let slot = index - 1;
                // 前缀最大 end 都已经不在播放头之后 → 更早的跨度不可能还在响。
                if track.span_max_end[slot] <= frame {
                    break;
                }
                let span = track.spans[slot];
                index -= 1;
                scanned += 1;
                if span.end_frame <= frame {
                    continue;
                }
                if track
                    .chase
                    .iter()
                    .any(|other| other.channel == span.channel && other.note == span.note)
                {
                    continue;
                }
                if track.chase.len() >= CHASE_CAPACITY {
                    break;
                }
                track.chase.push(span);
            }
        }
    }

    /// 重新计算各轨的可听性与左右增益，并更新总输出。
    ///
    /// 独奏语义：只要有任意一轨独奏，只有**独奏轨与它的下游**（发送目标 / 总线）发声。
    /// 早先的「其余轨道全静音」会把独奏轨的混响总线一起哑掉——于是 solo 一条人声，空间感
    /// 也没了。下游跟随是主流 DAW 的行为（Pro Tools / Cubase / Logic 都如此）。
    ///
    /// 可听性发生变化时重置插件，避免解除静音后残留悬挂的声部（音符的 NoteOff 可能已被丢弃）。
    ///
    /// 实时安全：只做算术与字段写入，不分配内存（`solo_mask` 在构造时分配好）。
    fn refresh_mix(&mut self) {
        // 自动化按「拍」求值：把当前帧位置换算成拍（速度表支持分段速度）。
        let beats = self
            .tempo_map
            .seconds_to_beats(self.position as f64 / self.sample_rate);
        let any_solo = self.tracks.iter().any(|t| t.solo);
        if any_solo {
            self.solo_mask.iter_mut().for_each(|m| *m = false);
            for (index, track) in self.tracks.iter().enumerate() {
                if track.solo {
                    self.solo_mask[index] = true;
                }
            }
            // Pass 1（上游）：直接 solo 的是总线轨时，把它所有上游馈入轨（output 或 active send）也标亮。
            // 必须在下游传播前跑完：否则 solo 子轨 → 标亮父总线 → 误反推父总线的其余子轨。
            loop {
                let mut changed = false;
                for index in 0..self.tracks.len() {
                    if self.solo_mask[index] {
                        continue;
                    }
                    let feeds_soloed_output = self.tracks[index]
                        .output
                        .is_some_and(|dst| self.solo_mask.get(dst).copied().unwrap_or(false));
                    let feeds_soloed_send = self.tracks[index].sends.iter().any(|s| {
                        !s.mute && self.solo_mask.get(s.target_index).copied().unwrap_or(false)
                    });
                    if feeds_soloed_output || feeds_soloed_send {
                        self.solo_mask[index] = true;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            // Pass 2（下游）：被独奏轨送去的总线 / output 目标也要响，否则 solo 时听不到混响或子混音母线。
            loop {
                let mut changed = false;
                for index in 0..self.tracks.len() {
                    if !self.solo_mask[index] {
                        continue;
                    }
                    if let Some(out_idx) = self.tracks[index].output {
                        if let Some(flag) = self.solo_mask.get_mut(out_idx) {
                            if !*flag {
                                *flag = true;
                                changed = true;
                            }
                        }
                    }
                    for send in self.tracks[index].sends.iter() {
                        if let Some(flag) = self.solo_mask.get_mut(send.target_index) {
                            if !*flag {
                                *flag = true;
                                changed = true;
                            }
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        for (index, track) in self.tracks.iter_mut().enumerate() {
            let want = !track.mute
                && (!any_solo || self.solo_mask.get(index).copied().unwrap_or(false));
            if track.audible && !want {
                if let Some(plugin) = track.plugin.as_mut() {
                    plugin.reset();
                }
                track.pitch_dirty = true;
                track.midi_init_dirty = true;
                track.cc_last = [[-1; 128]; 16];
                track.at_last = [-1; 16];
                track.pdc_out.reset();
                for d in track.send_pdc.iter_mut() {
                    d.reset();
                }
            }
            // 不可听时不留补发：等它恢复可听，那个播放头早就过去了（补发会冒出一个
            // 没头没尾的音）。
            if !want {
                track.chase.clear();
            }
            track.audible = want;
            // 自动化**覆盖**推子值（读取模式）：有曲线的参数以曲线为准。
            // 拆字段借用：车道只读、插件实例可变，两者是不同字段，可以同时借。
            //
            // 覆盖只作用于**本次混音计算**：`gain_db` / `pan` 字段本身绝不能被写回——那条车道
            // 被移除（或曲线求值失败）后必须回到用户的推子值，写回会把推子值永久吃掉。
            let (mix_gain_db, mix_pan) = {
                let TrackVoice {
                    lanes,
                    plugin,
                    effects,
                    gain_db,
                    pan,
                    ..
                } = track;
                let (mut mix_gain_db, mut mix_pan) = (*gain_db, *pan);
                for lane in lanes.iter() {
                    let Some(value) = lane.value_at(beats) else {
                        continue;
                    };
                    match &lane.param {
                        LaneTarget::GainDb => mix_gain_db = MixerChannel::normalize_gain_db(value),
                        LaneTarget::Pan => mix_pan = MixerChannel::normalize_pan(value),
                        // CC / 通道压力是 MIDI 事件，不走混音计算；由 `process_block` 逐块送给乐器。
                        LaneTarget::ControlChange { .. } | LaneTarget::ChannelPressure(_) => {}
                        LaneTarget::Instrument(param) => {
                            if let Some(p) = plugin.as_mut() {
                                p.set_param(param, value);
                            }
                        }
                        LaneTarget::Effect { index, param } => {
                            if let Some(fx) = effects.get_mut(*index) {
                                fx.set_param(param, value);
                            }
                        }
                    }
                }
                (mix_gain_db, mix_pan)
            };
            let gain = db_to_linear(mix_gain_db);
            let (l, r) = pan_gains(mix_pan, self.pan_law);
            track.left_gain = gain * l;
            track.right_gain = gain * r;
        }
        let master = db_to_linear(self.master_gain_db);
        let (l, r) = pan_gains(self.master_pan, self.pan_law);
        self.master_left = master * l;
        self.master_right = master * r;
    }

    /// 让所有音源立刻停止发声（等价于 all-notes-off）。
    ///
    /// 重置乐器**与效果链**（延迟/混响不清的话同样会继续响），并丢掉还没送达的试听音。
    /// 插件实例本身**不销毁**：界面上的键盘、插件自己的界面预览都还要靠它出声。
    ///
    /// 这里也是「暂停即静音」的实现：不这么做的话，暂停时那个音的 NoteOff 永远送不到，
    /// 插件会一直挂着它。
    fn silence(&mut self) {
        for track in self.tracks.iter_mut() {
            if let Some(plugin) = track.plugin.as_mut() {
                plugin.reset();
            }
            for fx in track.effects.iter_mut() {
                fx.reset();
            }
            track.pitch_dirty = true;
            track.midi_init_dirty = true;
            track.cc_last = [[-1; 128]; 16];
            track.at_last = [-1; 16];
            track.pdc_out.reset();
            for d in track.send_pdc.iter_mut() {
                d.reset();
            }
            // 补发列表跟着静音一起丢：声部都收掉了，再补发只会冒出一个没头没尾的音。
            track.chase.clear();
        }
        for d in self.key_pdc.iter_mut() {
            d.reset();
        }
        // 主总线插入链也要清：限幅器/压缩器的包络与延迟线不清，暂停后会继续出尾音。
        for fx in self.master_effects.iter_mut() {
            fx.reset();
        }
        self.audition.clear();
    }

    /// 应用一条传输命令。
    pub fn apply_command(&mut self, command: TransportCommand) {
        match command {
            TransportCommand::Play => {
                // 已经停在边界上：再按播放应当从边界起点重播，而不是「按了没反应」。
                // 宿主在播到边界时会暂停（位置留在边界），这条判断就是它的配对。
                let boundary = self.playback_end_frame();
                if boundary > 0 && self.position >= boundary {
                    // 开了循环且有范围 → 从范围起点起播；否则照旧回到 0。
                    let restart = if self.looping {
                        self.loop_range().map(|(start, _)| start).unwrap_or(0)
                    } else {
                        0
                    };
                    self.seek(restart);
                }
                self.playing = true;
            }
            // 暂停 = **静音**。只把 `playing` 置 false 是不够的：长音的 NoteOff 再也送不到，
            // 插件会一直挂着那个音——听上去就是「暂停了还在响」。所以顺手把音收掉。
            TransportCommand::Pause => {
                self.playing = false;
                self.silence();
            }
            TransportCommand::Stop => {
                self.playing = false;
                self.seek(0);
                self.silence();
            }
            TransportCommand::Seek { frame } => self.seek(frame),
            TransportCommand::SetTrackMix {
                track,
                gain_db,
                pan,
                mute,
                solo,
            } => {
                let mut touched = false;
                for voice in self.tracks.iter_mut() {
                    if voice.track_id == track {
                        voice.gain_db = MixerChannel::normalize_gain_db(gain_db);
                        voice.pan = MixerChannel::normalize_pan(pan);
                        voice.mute = mute;
                        voice.solo = solo;
                        touched = true;
                    }
                }
                if touched {
                    self.refresh_mix();
                }
            }
            TransportCommand::SetMasterGain { gain_db } => {
                self.master_gain_db = MixerChannel::normalize_gain_db(gain_db);
                self.refresh_mix();
            }
            TransportCommand::SetAutomation {
                track,
                target,
                points,
            } => {
                // 目标已在控制侧解析好；这里就地过滤 + 排序（`retain` / `sort_unstable_by`
                // 都不分配），再整体替换该目标的车道——音频线程因此不必扩容。
                //
                // 插件参数（`inst:` / `fx<i>:`）是**直接写进插件实例**的，所以移除车道时要先按
                // 车道上记的静态值写回插件，否则插件会停在最后一次求值处——与设计要求的「读取模式」
                // （移除曲线即回到参数静态值）不符。替换（新 points）**不**写回：曲线接管期间插件
                // 不该被静态值打断。
                let mut points = points;
                points.retain(|p| p.beat.is_finite() && p.value.is_finite());
                points.sort_unstable_by(|a, b| {
                    a.beat
                        .partial_cmp(&b.beat)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let empty = points.is_empty();
                for voice in self.tracks.iter_mut() {
                    if voice.track_id != track {
                        continue;
                    }
                    // 拆字段借用：车道只读 / 只 retain，插件实例可变，两者是不同字段，可同时借。
                    let TrackVoice {
                        lanes,
                        plugin,
                        effects,
                        ..
                    } = voice;
                    if empty {
                        // 移除：先按快照把静态值写回活实例，再丢弃车道。
                        for lane in lanes.iter() {
                            if lane.param != target {
                                continue;
                            }
                            let Some(value) = lane.static_value else {
                                continue;
                            };
                            match &lane.param {
                                LaneTarget::Instrument(param) => {
                                    if let Some(p) = plugin.as_mut() {
                                        p.set_param(param, value);
                                    }
                                }
                                LaneTarget::Effect { index, param } => {
                                    if let Some(fx) = effects.get_mut(*index) {
                                        fx.set_param(param, value);
                                    }
                                }
                                LaneTarget::GainDb
                                | LaneTarget::Pan
                                | LaneTarget::ControlChange { .. }
                                | LaneTarget::ChannelPressure(_) => {}
                            }
                        }
                        lanes.retain(|lane| lane.param != target);
                    } else {
                        // 替换 / 新增：保留已有车道的静态值快照；新车道就地采集当前插件值
                        // （`get_param` 返回 `f32`，不分配，值随车道 push 进预留好的容量）。
                        let mut static_value = lanes
                            .iter()
                            .find(|lane| lane.param == target)
                            .and_then(|lane| lane.static_value);
                        if static_value.is_none() {
                            static_value = match &target {
                                LaneTarget::Instrument(param) => {
                                    plugin.as_ref().and_then(|p| p.get_param(param))
                                }
                                LaneTarget::Effect { index, param } => {
                                    effects.get(*index).and_then(|fx| fx.get_param(param))
                                }
                                LaneTarget::GainDb
                                | LaneTarget::Pan
                                | LaneTarget::ControlChange { .. }
                                | LaneTarget::ChannelPressure(_) => None,
                            };
                        }
                        lanes.retain(|lane| lane.param != target);
                        lanes.push(ScheduledLane {
                            param: target,
                            points: std::mem::take(&mut points),
                            static_value,
                        });
                    }
                    break;
                }
                self.has_automation = self.tracks.iter().any(|t| !t.lanes.is_empty());
                self.refresh_mix();
            }
            TransportCommand::Audition {
                track,
                note,
                velocity,
                on,
            } => {
                self.push_audition(track, note, velocity, on);
            }
            TransportCommand::AuditionEvents { track, events } => {
                for event in events {
                    self.push_audition_event(track, event);
                }
            }
            TransportCommand::SetLoop(on) => self.looping = on,
            TransportCommand::SetLoopRange { start, end } => {
                // `end <= start` = 取消范围。归一化写回 0，让 `loop_range()` 只有一种「无范围」表示。
                if end > start {
                    self.loop_start = start;
                    self.loop_end = end;
                } else {
                    self.loop_start = 0;
                    self.loop_end = 0;
                }
            }
            TransportCommand::SetMetronome(on) => {
                self.metronome = on;
                self.reset_next_beat();
            }
            TransportCommand::YieldInstances => self.yield_instances(),
            TransportCommand::SetParam {
                track,
                effect,
                param,
                value,
            } => {
                // 非有限值会让插件内部出现 NaN，直接拒绝。
                if !value.is_finite() {
                    return;
                }
                // 参数名已在控制侧分配好，这里只做移动——实时路径不分配内存。
                let id = ParamId(param);
                for voice in self.tracks.iter_mut().filter(|v| v.track_id == track) {
                    match effect {
                        None => {
                            if let Some(plugin) = voice.plugin.as_mut() {
                                plugin.set_param(&id, value);
                            }
                        }
                        Some(index) => {
                            if let Some(fx) = voice.effects.get_mut(index) {
                                fx.set_param(&id, value);
                            }
                        }
                    }
                }
            }
            TransportCommand::SetEffectEnabled {
                track,
                effect,
                enabled,
            } => {
                for voice in self.tracks.iter_mut().filter(|v| v.track_id == track) {
                    if let Some(slot) = voice.effect_enabled.get_mut(effect) {
                        *slot = enabled;
                    }
                }
            }
            TransportCommand::SetMasterEffectParam {
                effect,
                param,
                value,
            } => {
                if !value.is_finite() {
                    return;
                }
                let id = ParamId(param);
                if let Some(fx) = self.master_effects.get_mut(effect) {
                    fx.set_param(&id, value);
                }
            }
            TransportCommand::SetMasterEffectEnabled { effect, enabled } => {
                if let Some(slot) = self.master_enabled.get_mut(effect) {
                    *slot = enabled;
                }
            }
        }
    }

    /// 换一张电平表（宿主在构建后调用；测试不调用，用的是空表）。
    pub fn set_meter(&mut self, meter: Arc<crate::meter::MeterBank>) {
        self.meter = meter;
    }

    /// 把当前**活着的**实例交给宿主预置的回收槽（见 [`ReusableInstances`]）。
    ///
    /// 没有回收槽（离线渲染 / 测试）就什么都不做。交出之后本播放器已无插件，但宿主马上会
    /// 把它连同底层流一起丢弃，所以这段空窗只持续到下一块。
    fn yield_instances(&mut self) {
        let Some(sink) = self.yield_sink.lock().unwrap().take() else {
            return;
        };
        let mut carried = ReusableInstances::default();
        for voice in &mut self.tracks {
            if let Some(mut plugin) = voice.plugin.take() {
                // 这里正是**音频线程**：让插件把处理停掉，之后重建方才能安全地复用/重激活它。
                plugin.release_processing();
                carried.instruments.insert(voice.track_id, plugin);
            }
            if !voice.effects.is_empty() {
                let mut chain = std::mem::take(&mut voice.effects);
                for plugin in chain.iter_mut() {
                    plugin.release_processing();
                }
                carried.effects.insert(voice.track_id, chain);
            }
        }
        // 主总线插入链同样要交出去（用 `TrackId(0)` 这个哨兵，与构建时一致）。
        if !self.master_effects.is_empty() {
            let mut chain = std::mem::take(&mut self.master_effects);
            for plugin in chain.iter_mut() {
                plugin.release_processing();
            }
            carried
                .effects
                .insert(crate::model::TrackId(0), chain);
        }
        // 接收端已经走了（宿主放弃等待）也无所谓：实例就地释放，重建照常进行。
        let _ = sink.send(carried);
    }

    /// 从无锁队列取出所有待处理传输命令并应用。
    pub fn drain_commands(&mut self, receiver: &mut crate::command_queue::CommandReceiver) {
        receiver.drain(|command| self.apply_command(command));
    }

    /// 填充一个交错立体声块（`out.len() >= frames * 2`）。实时安全：不分配内存。
    ///
    /// 纯 DSP：只渲染 `frames` 帧并推进 `position`，绝不自行改变 `playing`（到达
    /// `end_frame` 也不会停止）；「播到结尾即停」是宿主的策略。
    ///
    /// **停止时也照样跑插件**（只是不发时间线上的事件、不推进位置）：插件界面上的虚拟键盘、
    /// 试听按钮、以及效果器的尾音都在插件**内部**发声，宿主不调用 `process` 就什么也听不到。
    /// 代价是空闲时也要占一点 CPU——这是「点插件键盘立刻有声音」换来的。
    pub fn process_block(&mut self, out: &mut [f32], frames: usize) {
        debug_assert!(out.len() >= frames * 2);
        let out = &mut out[..frames * 2];
        out.fill(0.0);

        // 有自动化时逐块重算混音（自动化曲线随时间变化）。没有则跳过——省掉每块的遍历。
        if self.has_automation {
            self.refresh_mix();
        }

        let playing = self.playing;
        let block_start = self.position;
        let block_end = block_start + frames as u64;
        // CC 自动化按块求值：先把本块起点换算成拍（速度表支持分段速度）。
        let block_beats = self
            .tempo_map
            .seconds_to_beats(block_start as f64 / self.sample_rate);

        while self.tempo_cursor + 1 < self.tempo_points.len()
            && self.tempo_points[self.tempo_cursor + 1].0 <= block_start
        {
            self.tempo_cursor += 1;
        }
        let tempo = self
            .tempo_points
            .get(self.tempo_cursor)
            .map(|(_, bpm)| *bpm)
            .unwrap_or(self.tempo);

        let (time_sig_num, time_sig_den) = self.tempo_map.meter_at(block_beats);
        let (bar_number, bar_start_ppq) = self.tempo_map.bar_info_at(block_beats);
        let (loop_start_ppq, loop_end_ppq) = if self.loop_end > self.loop_start {
            (
                self.tempo_map
                    .seconds_to_beats(self.loop_start as f64 / self.sample_rate),
                self.tempo_map
                    .seconds_to_beats(self.loop_end as f64 / self.sample_rate),
            )
        } else {
            (
                0.0,
                self.tempo_map
                    .seconds_to_beats(self.end_frame as f64 / self.sample_rate),
            )
        };

        let ctx = ProcessContext {
            sample_rate: self.sample_rate,
            block_size: frames,
            tempo,
            playing,
            time_sig_num,
            time_sig_den,
            ppq_position: block_beats,
            bar_start_ppq,
            bar_number,
            sample_position: block_start as i64,
            looping: self.looping,
            loop_start_ppq,
            loop_end_ppq,
        };

        let gain_smooth_coef = self.gain_smooth_coef;
        let Player {
            tracks,
            bus_in,
            order,
            scratch_left,
            scratch_right,
            scratch_events,
            audition,
            meter,
            key_bufs,
            key_sources,
            key_pdc,
            master_effects,
            master_enabled,
            master_key_buf,
            ..
        } = self;

        // 立体声长度：总线输入缓冲按它切片。
        let stereo = frames * 2;

        // 键缓冲每块清零：源轨只往里**累加**，不清的话上一块的能量会一直留着。
        // 块比预分配还大时按需扩容（与 scratch 同一策略：正常路径上永不发生）。
        for buf in key_bufs.iter_mut() {
            if buf[0].len() < frames {
                buf[0].resize(frames, 0.0);
            }
            if buf[1].len() < frames {
                buf[1].resize(frames, 0.0);
            }
            buf[0][..frames].fill(0.0);
            buf[1][..frames].fill(0.0);
        }

        // 按拓扑顺序逐轨处理：**被发送的目标排在其来源之后**，所以轮到一条总线时，
        // 上游送来的信号已经全部累加进 `bus_in[idx]`。
        for &idx in order.iter() {
            let track = &mut tracks[idx];

            // 即便本轨当前不可听，也要推进事件游标：否则解除静音时会把积压的历史
            // 音符一次性补发出去。停止时游标原地不动，恢复播放才不会跳音。
            scratch_events.clear();
            // 首块或复位后在音符前自动下发 RPN 0,6（MPE MCM）与 RPN 0,0（弯音范围）。
            if track.audible && track.midi_init_dirty {
                track.midi_init_dirty = false;
                if track.plugin.is_some() {
                    let total_cents = (track.pitch_bend_range * 100.0)
                        .round()
                        .clamp(1.0, 4800.0) as u32;
                    let semi = (total_cents / 100) as u8;
                    let rem = (total_cents % 100) as u8;
                    if let Some(mpe) = track.mpe {
                        let (master_ch, members) = match mpe.zone {
                            crate::model::MpeZone::Lower => (0u8, 1u8..=mpe.channels),
                            crate::model::MpeZone::Upper => {
                                (15u8, 15u8.saturating_sub(mpe.channels)..=14u8)
                            }
                        };
                        push_rpn_sequence(scratch_events, master_ch, 0, 6, mpe.channels, None);
                        push_rpn_sequence(scratch_events, master_ch, 0, 0, semi, Some(rem));
                        for ch in members {
                            push_rpn_sequence(scratch_events, ch, 0, 0, semi, Some(rem));
                        }
                    } else if (track.pitch_bend_range - 2.0).abs() > 0.01 {
                        push_rpn_sequence(scratch_events, 0, 0, 0, semi, Some(rem));
                    }
                }
            }
            // seek / 静音后补一条弯音归零：插件内部可能还停在上一次的弯音位置。
            // 不可听时先记着，等真正开始处理这一轨的那一块再发（否则事件被 continue 丢掉）。
            if track.audible && track.pitch_dirty {
                track.pitch_dirty = false;
                // MPE 下每条成员通道都有自己的弯音，归零要覆盖全部通道。
                for channel in 0..16u8 {
                    scratch_events.push(TimedMidiEvent {
                        frame: 0,
                        channel,
                        event: MidiEvent::PitchBend { cents: 0 },
                    });
                }
            }
            // 回卷 / 定位跨过来的音：在新位置的第 0 帧补发 NoteOn。
            //
            // 这是「无缝循环」缺一不可的一步：`seek` 只把游标挪到新的播放头，起点在它之前
            // 的音就再也收不到 NoteOn 了（游标只认 `frame >= 播放头` 的事件）。补发放在
            // 弯音归零之后、时间轴事件之前——同一帧里先归零弯音，再起音。
            if playing && track.audible && !track.chase.is_empty() {
                for span in track.chase.drain(..) {
                    scratch_events.push(TimedMidiEvent {
                        frame: 0,
                        channel: span.channel,
                        event: MidiEvent::NoteOn {
                            note: span.note,
                            velocity: span.velocity,
                        },
                    });
                }
            }
            // MIDI CC / 通道压力自动化：逐块采样（约块率），只发**变化**的值。
            // 它必须作为 MIDI 事件送进乐器，而不是混音参数——延音踏板、调制轮、
            // 表情、明亮度、触后这些都由音源自己在内部解释；标准 MIDI，无需插件改造。
            if playing && track.audible {
                for lane in track.lanes.iter() {
                    let Some(value) = lane.value_at(block_beats) else {
                        continue;
                    };
                    if !value.is_finite() {
                        continue;
                    }
                    let value = value.round().clamp(0.0, 127.0) as i16;
                    match &lane.param {
                        LaneTarget::ControlChange {
                            channel,
                            controller,
                        } => {
                            let ch = (*channel).min(15);
                            let slot = &mut track.cc_last[ch as usize][*controller as usize];
                            if *slot == value {
                                continue;
                            }
                            *slot = value;
                            scratch_events.push(TimedMidiEvent {
                                frame: 0,
                                channel: ch,
                                event: MidiEvent::ControlChange {
                                    controller: *controller,
                                    value: value as u8,
                                },
                            });
                        }
                        LaneTarget::ChannelPressure(channel) if track.supports_channel_pressure => {
                            let channel = (*channel).min(15);
                            let slot = &mut track.at_last[channel as usize];
                            if *slot == value {
                                continue;
                            }
                            *slot = value;
                            scratch_events.push(TimedMidiEvent {
                                frame: 0,
                                channel,
                                event: MidiEvent::ChannelPressure { value: value as u8 },
                            });
                        }
                        _ => {}
                    }
                }
            }
            if playing {
                while let Some(ev) = track.events.get(track.cursor).copied() {
                    if ev.frame >= block_end {
                        break;
                    }
                    if ev.frame >= block_start {
                        scratch_events.push(TimedMidiEvent {
                            frame: (ev.frame - block_start) as u32,
                            channel: ev.channel,
                            event: ev.event,
                        });
                    }
                    track.cursor += 1;
                }
            }

            // 试听音（界面上的键盘）与传输无关：停了也能弹。
            for (id, event) in audition.iter() {
                if *id == track.track_id {
                    scratch_events.push(TimedMidiEvent {
                        frame: 0,
                        channel: 0,
                        event: *event,
                    });
                }
            }

            if bus_in[idx].len() < stereo {
                bus_in[idx].resize(stereo, 0.0);
            }

            if !track.audible {
                // 不可听：丢弃累积到的总线输入（被静音的总线不该把上游信号透出去）。
                bus_in[idx][..stereo].fill(0.0);
                // 音频片段的读指针必须继续跟着时间轴走：静音 / 独奏只该让这一轨**不出声**，
                // 不该把它从时间轴上摘下来。否则解除静音时片段从冻结处接着放，与正在播放的
                // 其它片段错位（回归：`muting_or_soloing_mid_playback_keeps_audio_clips_on_the_timeline`）。
                if playing {
                    for playback in track.audio.iter_mut() {
                        advance_audio_clip(playback, block_end);
                    }
                }
                continue;
            }

            if scratch_left.len() < frames {
                scratch_left.resize(frames, 0.0);
            }
            if scratch_right.len() < frames {
                scratch_right.resize(frames, 0.0);
            }
            let left = &mut scratch_left[..frames];
            let right = &mut scratch_right[..frames];
            left.fill(0.0);
            right.fill(0.0);

            // 先把「总线输入」并入本轨（本轨作为总线时这里就是上游汇总来的信号）。
            {
                let incoming = &mut bus_in[idx][..stereo];
                for i in 0..frames {
                    left[i] += incoming[i * 2];
                    right[i] += incoming[i * 2 + 1];
                }
                incoming.fill(0.0);
            }

            // 乐器（可选）与音频片段**相加**（缓冲此前已清零），再一起过效果链：
            // 于是音频片段与 MIDI 一样经过轨道效果、轨道增益/声像与 master 增益。
            if let Some(plugin) = track.plugin.as_mut() {
                plugin.process(&ctx, &mut [&mut left[..], &mut right[..]], scratch_events);
            }
            // 音频片段是**时间轴内容**：暂停时不出声（与「插件仍然跑、好让界面键盘与尾音能发声」
            // 不同——音频片段没有这种需求）。
            if playing {
                for playback in track.audio.iter_mut() {
                    mix_audio_clip(playback, block_start, frames, left, right);
                }
            }
            // 效果链：输入就是上一级的输出（就地处理）。效果器不收 MIDI 事件。
            // 旁通的槽位直接跳过（实例与状态保留），接侧链的槽位把键缓冲递给它。
            {
                let TrackVoice {
                    effects,
                    effect_enabled,
                    effect_key_buf,
                    ..
                } = track;
                for (index, fx) in effects.iter_mut().enumerate() {
                    if !effect_enabled.get(index).copied().unwrap_or(true) {
                        continue;
                    }
                    match effect_key_buf.get(index).copied().flatten() {
                        Some(buf) => {
                            let key: [&[f32]; 2] =
                                [&key_bufs[buf][0][..frames], &key_bufs[buf][1][..frames]];
                            fx.process_with_sidechain(
                                &ctx,
                                &mut [&mut left[..], &mut right[..]],
                                &[],
                                Some(&key),
                            );
                        }
                        None => {
                            fx.process(&ctx, &mut [&mut left[..], &mut right[..]], &[]);
                        }
                    }
                }
            }

            // 推子后的信号：经逐样本增益平滑与 PDC 对齐后送到指定子混音总线或 master，并按发送**复制**一份到目标总线。
            let gl_target = track.left_gain;
            let gr_target = track.right_gain;
            let start_gl = track.cur_left_gain;
            let start_gr = track.cur_right_gain;
            let mut cur_gl = start_gl;
            let mut cur_gr = start_gr;
            let mut peak_l = 0.0f32;
            let mut peak_r = 0.0f32;
            if track.suppress_output {
                for _ in 0..frames {
                    cur_gl = smooth_gain_step(cur_gl, gl_target, gain_smooth_coef);
                    cur_gr = smooth_gain_step(cur_gr, gr_target, gain_smooth_coef);
                }
            } else if let Some(target_idx) = track.output {
                if bus_in[target_idx].len() < stereo {
                    bus_in[target_idx].resize(stereo, 0.0);
                }
                let dest = &mut bus_in[target_idx][..stereo];
                for i in 0..frames {
                    cur_gl = smooth_gain_step(cur_gl, gl_target, gain_smooth_coef);
                    cur_gr = smooth_gain_step(cur_gr, gr_target, gain_smooth_coef);
                    let (dl, dr) = track.pdc_out.process_sample(left[i] * cur_gl, right[i] * cur_gr);
                    dest[i * 2] += dl;
                    dest[i * 2 + 1] += dr;
                    peak_l = peak_l.max(dl.abs());
                    peak_r = peak_r.max(dr.abs());
                }
            } else {
                for i in 0..frames {
                    cur_gl = smooth_gain_step(cur_gl, gl_target, gain_smooth_coef);
                    cur_gr = smooth_gain_step(cur_gr, gr_target, gain_smooth_coef);
                    let (dl, dr) = track.pdc_out.process_sample(left[i] * cur_gl, right[i] * cur_gr);
                    out[i * 2] += dl;
                    out[i * 2 + 1] += dr;
                    peak_l = peak_l.max(dl.abs());
                    peak_r = peak_r.max(dr.abs());
                }
            }
            track.cur_left_gain = cur_gl;
            track.cur_right_gain = cur_gr;
            if !track.sidechain_only {
                for (si, send) in track.sends.iter().enumerate() {
                    if send.mute {
                        continue;
                    }
                    let gain = send.gain;
                    // 预推子取点在效果链之后、推子之前——推子拉到底也照样送。
                    let mut s_gl = if send.pre { 1.0f32 } else { start_gl };
                    let mut s_gr = if send.pre { 1.0f32 } else { start_gr };
                    let (t_gl, t_gr) = if send.pre { (1.0f32, 1.0f32) } else { (gl_target, gr_target) };
                    let dest = &mut bus_in[send.target_index][..stereo];
                    let delay = track.send_pdc.get_mut(si);
                    if let Some(delay) = delay {
                        for i in 0..frames {
                            s_gl = smooth_gain_step(s_gl, t_gl, gain_smooth_coef);
                            s_gr = smooth_gain_step(s_gr, t_gr, gain_smooth_coef);
                            let (dl, dr) = delay.process_sample(left[i] * s_gl * gain, right[i] * s_gr * gain);
                            dest[i * 2] += dl;
                            dest[i * 2 + 1] += dr;
                        }
                    } else {
                        for i in 0..frames {
                            s_gl = smooth_gain_step(s_gl, t_gl, gain_smooth_coef);
                            s_gr = smooth_gain_step(s_gr, t_gr, gain_smooth_coef);
                            dest[i * 2] += left[i] * s_gl * gain;
                            dest[i * 2 + 1] += right[i] * s_gr * gain;
                        }
                    }
                }
            }
            // 侧链键：把本轨的**推子后**信号复制给所有以本轨为源的键缓冲。
            for (buf, source) in key_sources.iter().enumerate() {
                if *source != idx {
                    continue;
                }
                let mut k_gl = start_gl;
                let mut k_gr = start_gr;
                if let Some(delay) = key_pdc.get_mut(buf) {
                    for i in 0..frames {
                        k_gl = smooth_gain_step(k_gl, gl_target, gain_smooth_coef);
                        k_gr = smooth_gain_step(k_gr, gr_target, gain_smooth_coef);
                        let (dl, dr) = delay.process_sample(left[i] * k_gl, right[i] * k_gr);
                        key_bufs[buf][0][i] += dl;
                        key_bufs[buf][1][i] += dr;
                    }
                } else {
                    for i in 0..frames {
                        k_gl = smooth_gain_step(k_gl, gl_target, gain_smooth_coef);
                        k_gr = smooth_gain_step(k_gr, gr_target, gain_smooth_coef);
                        key_bufs[buf][0][i] += left[i] * k_gl;
                        key_bufs[buf][1][i] += right[i] * k_gr;
                    }
                }
            }
            // 电平表：推子后、进 master 之前——表头显示的就是这条轨真正送出去的东西。
            if !track.suppress_output {
                let gr_db = track
                    .effects
                    .iter()
                    .filter_map(|fx| fx.gain_reduction_db())
                    .fold(0.0f32, f32::max);
                meter.publish_track(track.meter_slot, peak_l, peak_r, gr_db);
            }
        }

        // 主总线插入链：先反交错到 scratch，跑链，再交错回去乘推子。
        // 顺序是「总加 → 插入 → 推子」：推子始终是最后的整体电平（与 Cubase / Pro Tools 一致）。
        if !master_effects.is_empty() {
            if scratch_left.len() < frames {
                scratch_left.resize(frames, 0.0);
            }
            if scratch_right.len() < frames {
                scratch_right.resize(frames, 0.0);
            }
            for i in 0..frames {
                scratch_left[i] = out[i * 2];
                scratch_right[i] = out[i * 2 + 1];
            }
            let (left, right) = (&mut scratch_left[..frames], &mut scratch_right[..frames]);
            for (index, fx) in master_effects.iter_mut().enumerate() {
                if !master_enabled.get(index).copied().unwrap_or(true) {
                    continue;
                }
                match master_key_buf.get(index).copied().flatten() {
                    Some(buf) => {
                        let key: [&[f32]; 2] =
                            [&key_bufs[buf][0][..frames], &key_bufs[buf][1][..frames]];
                        fx.process_with_sidechain(
                            &ctx,
                            &mut [&mut left[..], &mut right[..]],
                            &[],
                            Some(&key),
                        );
                    }
                    None => {
                        fx.process(&ctx, &mut [&mut left[..], &mut right[..]], &[]);
                    }
                }
            }
            for i in 0..frames {
                out[i * 2] = left[i];
                out[i * 2 + 1] = right[i];
            }
        }

        // 总输出在「所有轨道混合之后」施加（逐样本平滑）。
        let ml_target = self.master_left;
        let mr_target = self.master_right;
        let mut ml = self.cur_master_left;
        let mut mr = self.cur_master_right;
        let mut master_peak_l = 0.0f32;
        let mut master_peak_r = 0.0f32;
        for frame in out.chunks_exact_mut(2) {
            ml = smooth_gain_step(ml, ml_target, gain_smooth_coef);
            mr = smooth_gain_step(mr, mr_target, gain_smooth_coef);
            frame[0] *= ml;
            frame[1] *= mr;
            master_peak_l = master_peak_l.max(frame[0].abs());
            master_peak_r = master_peak_r.max(frame[1].abs());
        }
        self.cur_master_left = ml;
        self.cur_master_right = mr;
        let master_gr = master_effects
            .iter()
            .filter_map(|fx| fx.gain_reduction_db())
            .fold(0.0f32, f32::max);
        meter.publish_master(master_peak_l, master_peak_r, master_gr);

        // 节拍器：按速度表在整数拍上打点（重音在小节头）。加在**总输出之后**——不受推子 /
        // 静音影响，永远听得见。只在播放时出声。
        if self.metronome && playing {
            let sr = self.sample_rate;
            let click_len = (CLICK_SECONDS * sr) as usize;
            let last_beat = self.tempo_map.seconds_to_beats(block_end as f64 / sr);
            while (self.next_beat as f64) <= last_beat + 1e-9 {
                let frame =
                    (self.tempo_map.beats_to_seconds(self.next_beat as f64) * sr).round() as i64;
                if frame >= block_end as i64 {
                    break;
                }
                let off = frame
                    .max(block_start as i64)
                    .saturating_sub(block_start as i64) as usize;
                let num = self.tempo_map.meter_at(self.next_beat as f64).0.max(1) as i64;
                add_click(out, off, click_len, sr, self.next_beat.rem_euclid(num) == 0);
                self.next_beat += 1;
            }
        }

        // 试听音只在本块送一次：没匹配到任何轨道的也一并丢掉。
        self.audition.clear();

        if playing {
            self.position = block_end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        AutomationLane, AutomationPoint, Clip, ClipId, Note, PluginInstance, Project, Send, Track,
        TrackId,
    };
    use crate::registry::PluginRegistry;
    use crate::schedule::ScheduledEvents;
    use crate::transport::TransportCommand;
    use ai_daw_plugin_api::{IoLayout, ParamId, ParamInfo, PluginDescriptor, PluginError};

    /// 测试用「参数即电平」插件：`level` 参数就是输出。
    ///
    /// **一个结构兼两种角色**（音源 / 效果器），两个自动化测试共用同一份夹具——
    /// 注册表按 plugin id 建实例，所以两个角色各注册一个 id、各自指定 `kind`。
    struct ParamLevel {
        level: f32,
        kind: PluginKind,
    }

    impl Plugin for ParamLevel {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "test.paramlevel".into(),
                name: "ParamLevel".into(),
                kind: self.kind,
                // 音源没有输入总线，效果器有。
                io: IoLayout {
                    inputs: if self.kind == PluginKind::Effect {
                        2
                    } else {
                        0
                    },
                    outputs: 2,
                },
                capabilities: Default::default(),
            }
        }
        fn params(&self) -> Vec<ParamInfo> {
            vec![ParamInfo::basic("level", "Level", 0.0, 1.0, 0.0, true)]
        }
        fn get_param(&self, _id: &ParamId) -> Option<f32> {
            Some(self.level)
        }
        fn set_param(&mut self, id: &ParamId, value: f32) {
            if id.0 == "level" {
                self.level = value;
            }
        }
        fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
        fn reset(&mut self) {}
        fn process(
            &mut self,
            _ctx: &ProcessContext,
            audio: &mut [&mut [f32]],
            _events: &[TimedMidiEvent],
        ) {
            for channel in audio.iter_mut() {
                match self.kind {
                    // 音源：把缓冲直接写成参数值。
                    PluginKind::Instrument => channel.fill(self.level),
                    // 效果器：就地乘上参数值。
                    PluginKind::Effect => {
                        for sample in channel.iter_mut() {
                            *sample *= self.level;
                        }
                    }
                }
            }
        }
        fn save_state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
            Ok(())
        }
    }

    /// 测试用效果器：把信号砍半（就地处理，与引擎契约一致）。
    struct HalfGain;

    impl Plugin for HalfGain {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "test.half".into(),
                name: "Half".into(),
                kind: PluginKind::Effect,
                io: IoLayout {
                    inputs: 2,
                    outputs: 2,
                },
                capabilities: Default::default(),
            }
        }
        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }
        fn get_param(&self, _id: &ParamId) -> Option<f32> {
            None
        }
        fn set_param(&mut self, _id: &ParamId, _value: f32) {}
        fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
        fn reset(&mut self) {}
        fn process(
            &mut self,
            _ctx: &ProcessContext,
            audio: &mut [&mut [f32]],
            _events: &[TimedMidiEvent],
        ) {
            for channel in audio.iter_mut() {
                for sample in channel.iter_mut() {
                    *sample *= 0.5;
                }
            }
        }
        fn save_state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
            Ok(())
        }
    }

    /// 输出电平由**状态**决定的音源：用来验证「工程里记的插件状态会在创建实例时还原」。
    struct StateTone {
        level: f32,
    }

    impl Plugin for StateTone {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "test.stateful".into(),
                name: "Stateful".into(),
                kind: PluginKind::Instrument,
                io: IoLayout {
                    inputs: 0,
                    outputs: 2,
                },
                capabilities: Default::default(),
            }
        }
        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }
        fn get_param(&self, _id: &ParamId) -> Option<f32> {
            None
        }
        fn set_param(&mut self, _id: &ParamId, _value: f32) {}
        fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
        fn reset(&mut self) {}
        fn process(
            &mut self,
            _ctx: &ProcessContext,
            audio: &mut [&mut [f32]],
            _events: &[TimedMidiEvent],
        ) {
            for channel in audio.iter_mut() {
                channel.fill(self.level);
            }
        }
        fn save_state(&self) -> Vec<u8> {
            vec![(self.level * 255.0) as u8]
        }
        fn load_state(&mut self, state: &[u8]) -> Result<(), PluginError> {
            self.level = state.first().copied().unwrap_or(0) as f32 / 255.0;
            Ok(())
        }
    }

    fn project() -> Project {
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        p.tracks.push(Track {
            meta: None,
            output: None,
            id: TrackId(1),
            name: "Lead".into(),
            instrument: Some(PluginInstance {
                plugin_id: "builtin.synth".into(),
                params: Default::default(),
                state: vec![],
                enabled: true,
                sidechain: None,
            }),
            effects: vec![],
            clips: vec![Clip {
                id: ClipId(1),
                start: 0.0,
                length: 1.0,
                notes: vec![Note {
                    id: 0,
                    channel: None,
                    pressure: None,
                    pitch: 69,
                    start: 0.0,
                    duration: 0.5,
                    velocity: 100,
                    volume: 127,
                    offset: 0.0,
                    legato: false,
                    expr: crate::model::PitchExpression::NONE,
                    lyric: None,
                }],
                audio: None,
            }],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![],
        });
        p
    }

    fn schedule() -> ScheduledEvents {
        ScheduledEvents::from_project(&project(), 48_000.0)
    }

    fn peak(out: &[f32]) -> f32 {
        out.iter().fold(0.0f32, |a, b| a.max(b.abs()))
    }

    #[test]
    fn fold_note_volume_merges_volume_into_the_note_on_and_drops_the_event() {
        let mut events = vec![
            ScheduledMidi {
                frame: 10,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 10,
                channel: 0,
                event: MidiEvent::NoteVolume {
                    note: 60,
                    value: 64,
                },
            },
            ScheduledMidi {
                frame: 20,
                channel: 0,
                event: MidiEvent::NoteOff { note: 60 },
            },
        ];
        fold_note_volume(&mut events);
        assert_eq!(events.len(), 2, "NoteVolume 必须被折叠掉");
        // 100 × 64 / 127 ≈ 50。
        assert!(matches!(
            events[0].event,
            MidiEvent::NoteOn {
                note: 60,
                velocity: 50
            }
        ));
        assert!(matches!(events[1].event, MidiEvent::NoteOff { note: 60 }));
    }

    #[test]
    fn fold_note_pitch_turns_per_note_expression_into_channel_bend() {
        let project = crate::model::Project::new("p");
        let map = TempoMap::from_transport(&project.transport);
        let mut events = vec![
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::NotePitch { note: 60, cents: 0 },
            },
            ScheduledMidi {
                frame: 10,
                channel: 0,
                event: MidiEvent::NotePitch {
                    note: 60,
                    cents: 100,
                },
            },
            ScheduledMidi {
                frame: 20,
                channel: 0,
                event: MidiEvent::NotePitch { note: 60, cents: 0 },
            },
            ScheduledMidi {
                frame: 20,
                channel: 0,
                event: MidiEvent::NoteOff { note: 60 },
            },
        ];
        let spans = vec![PitchSpan {
            channel: 0,
            note: 60,
            start_frame: 0,
            end_frame: 20,
            start_beat: 0.0,
            // bend_time = 0 → 起音就在目标音高，便于断言。
            expr: crate::model::PitchExpression {
                bend_to: 100,
                ..crate::model::PitchExpression::NONE
            },
        }];
        fold_note_pitch(&mut events, &spans, &map, 48_000.0);

        assert!(
            !events
                .iter()
                .any(|e| matches!(e.event, MidiEvent::NotePitch { .. })),
            "逐音事件应被折叠掉"
        );
        let bends: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiEvent::PitchBend { cents } => Some((e.frame, cents)),
                _ => None,
            })
            .collect();
        assert_eq!(bends, vec![(0, 100), (20, 0)], "起音弯曲、收音归零");
    }

    #[test]
    fn overlapping_pitch_expression_is_won_by_the_latest_note() {
        let project = crate::model::Project::new("p");
        let map = TempoMap::from_transport(&project.transport);
        let mut events = vec![
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 10,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 64,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 30,
                channel: 0,
                event: MidiEvent::NoteOff { note: 64 },
            },
            ScheduledMidi {
                frame: 20,
                channel: 0,
                event: MidiEvent::NoteOff { note: 60 },
            },
        ];
        let spans = vec![
            PitchSpan {
                channel: 0,
                note: 60,
                start_frame: 0,
                end_frame: 20,
                start_beat: 0.0,
                expr: crate::model::PitchExpression {
                    bend_to: 100,
                    ..crate::model::PitchExpression::NONE
                },
            },
            PitchSpan {
                channel: 0,
                note: 64,
                start_frame: 10,
                end_frame: 30,
                start_beat: 0.0,
                expr: crate::model::PitchExpression {
                    bend_to: -100,
                    ..crate::model::PitchExpression::NONE
                },
            },
        ];
        fold_note_pitch(&mut events, &spans, &map, 48_000.0);
        let bends: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiEvent::PitchBend { cents } => Some((e.frame, cents)),
                _ => None,
            })
            .collect();
        // 0–10: 60 号音 +100；10–30: 后起音的 64 号音 −100；30 之后归零。
        assert_eq!(bends, vec![(0, 100), (10, -100), (30, 0)]);
    }

    #[test]
    fn effect_chain_processes_the_instrument_output() {
        let mut registry = PluginRegistry::with_builtins();
        registry.register("test.half", |_track, _slot| Box::new(HalfGain));

        let peak_with = |effects: Vec<PluginInstance>| {
            let mut p = project();
            p.tracks[0].effects = effects;
            let schedule = ScheduledEvents::from_project(&p, 48_000.0);
            let mut player = Player::new(schedule, &registry, 48_000.0, 512);
            player.apply_command(TransportCommand::Play);
            let mut out = vec![0.0f32; 512 * 2];
            player.process_block(&mut out, 512);
            peak(&out)
        };

        let dry = peak_with(vec![]);
        let wet = peak_with(vec![PluginInstance {
            plugin_id: "test.half".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        }]);
        assert!(dry > 0.01, "baseline must be audible: {dry}");
        assert!(
            wet < dry * 0.75,
            "效果链必须作用在乐器输出上：{dry} -> {wet}"
        );
    }

    /// 工程里记的 `PluginInstance::state` 必须在新实例创建时还原。
    ///
    /// 这是「改效果链 / 移动片段不会再重置乐器配置」的底层保证：结构变更会重建播放器，
    /// 外部插件的内部补丁只存在于实例里，只能靠这份状态带过去。
    #[test]
    fn instrument_state_is_restored_when_the_instance_is_created() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.stateful".into(),
            params: Default::default(),
            // 255 → level 1.0：状态被还原时整块输出都是满幅。
            state: vec![255],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);

        assert!(
            peak(&out) > 0.9,
            "工程里记的插件状态没有在实例创建时还原（峰值 {}）",
            peak(&out)
        );
    }

    /// 重建播放器时必须**复用**搬过来的实例：插件的内部补丁与已打开的原生界面窗口都挂在
    /// 对象身份上，重建出一个新对象等于把它们全丢了。
    #[test]
    fn carried_instrument_is_reused_instead_of_recreated() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });

        // 旧实例带着**只存在于实例里**的状态（level = 0.8）；工程并没有记它。
        let mut carried = ReusableInstances::default();
        carried
            .instruments
            .insert(TrackId(1), Box::new(StateTone { level: 0.8 }));

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.stateful".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::with_carried(
            schedule,
            &registry,
            48_000.0,
            512,
            carried,
            super::empty_yield_sink(),
        );
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);

        assert!(
            (peak(&out) - 0.8).abs() < 0.05,
            "应当复用带状态的旧实例，而不是新建默认实例（峰值 {}）",
            peak(&out)
        );
    }

    /// 乐器被换成**另一个 plugin id** 时不能复用旧实例：实例与工程对不上号。
    #[test]
    fn carried_instrument_is_dropped_when_the_plugin_id_changed() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });
        registry.register("test.other", |_track, _slot| {
            Box::new(StateTone { level: 0.25 })
        });

        let mut carried = ReusableInstances::default();
        carried
            .instruments
            .insert(TrackId(1), Box::new(StateTone { level: 0.8 }));

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.other".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::with_carried(
            schedule,
            &registry,
            48_000.0,
            512,
            carried,
            super::empty_yield_sink(),
        );
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);

        assert!(
            (peak(&out) - 0.25).abs() < 0.05,
            "plugin id 变了就必须新建实例（峰值 {}）",
            peak(&out)
        );
    }

    /// 目录扫描完成后再重建时，**缺失占位不能被复用**：真插件已经到位，复用占位会让它建不
    /// 出来，界面「打开」就报「这个槽位没有可打开的插件界面」。占位必须被丢掉、按注册表重建。
    #[test]
    fn missing_placeholder_is_not_reused_once_the_real_plugin_is_available() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });

        // 旧实例是「插件缺失」的静音占位：descriptor id 与真插件相同，但不是真插件。
        let mut carried = ReusableInstances::default();
        carried
            .instruments
            .insert(TrackId(1), crate::registry::missing_plugin("test.stateful"));

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.stateful".into(),
            params: Default::default(),
            // 真插件建出来时会还原成 level 1.0；占位 load_state 是空操作，复用了就一直是静音。
            state: vec![255],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::with_carried(
            schedule,
            &registry,
            48_000.0,
            512,
            carried,
            super::empty_yield_sink(),
        );
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);

        assert!(
            peak(&out) > 0.9,
            "缺失占位被复用了——真插件没有建出来（峰值 {}）",
            peak(&out)
        );
    }

    /// 复用搬过来的乐器实例时，绝不能再对它调 `load_state`：活实例本来就带着最新状态，
    /// 对采样器类插件重复 `load_state` 会停用组件并重新加载音色。
    #[test]
    fn reused_carried_instrument_skips_load_state() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct SpyPlugin {
            loaded: Arc<AtomicBool>,
        }
        impl Plugin for SpyPlugin {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.spy".into(),
                    name: "Spy".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: Default::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _id: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _id: &ParamId, _value: f32) {}
            fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _ctx: &ProcessContext,
                _audio: &mut [&mut [f32]],
                _events: &[TimedMidiEvent],
            ) {
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
                self.loaded.store(true, Ordering::SeqCst);
                Ok(())
            }
        }

        let loaded = Arc::new(AtomicBool::new(false));
        let registry = PluginRegistry::new();
        let mut carried = ReusableInstances::default();
        carried.instruments.insert(
            TrackId(1),
            Box::new(SpyPlugin {
                loaded: Arc::clone(&loaded),
            }),
        );

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.spy".into(),
            params: Default::default(),
            state: vec![1, 2, 3, 4],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let _player = Player::with_carried(
            schedule,
            &registry,
            48_000.0,
            512,
            carried,
            super::empty_yield_sink(),
        );
        assert!(
            !loaded.load(Ordering::SeqCst),
            "复用的乐器实例不应当再次调用 load_state"
        );
    }

    /// 回调收到 `YieldInstances` 时把实例交出来——这是「跨重建保住实例」的通道。
    #[test]
    fn yield_instances_hands_the_live_instances_back() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.5 })
        });

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.stateful".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);

        let sink: YieldSink = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (tx, rx) = std::sync::mpsc::channel();
        *sink.lock().unwrap() = Some(tx);

        let mut player = Player::with_carried(
            schedule,
            &registry,
            48_000.0,
            512,
            ReusableInstances::default(),
            sink,
        );
        player.apply_command(TransportCommand::YieldInstances);

        let carried = rx.recv().expect("回调必须把实例交出来");
        assert!(
            carried.instruments.contains_key(&TrackId(1)),
            "乐器实例应当被交出，供重建后的播放器复用"
        );
    }

    /// 效果链里放一个「非效果」插件（如乐器）：必须被跳过，而不是静音整条链。
    #[test]
    fn non_effect_plugin_in_the_chain_is_skipped_not_muted() {
        let registry = PluginRegistry::with_builtins();
        let mut p = project();
        p.tracks[0].effects = vec![PluginInstance {
            plugin_id: "builtin.synth".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        }];
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "乐器插在效果位不得让整条链静音");
    }

    #[test]
    fn a_missing_effect_keeps_the_following_effects_index_stable() {
        // 声明链：[装不上的效果器, test.param.effect]——`fx1:level` 必须落到**第二个**（有效的）那个。
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });
        registry.register("test.param.effect", |_track, _slot| {
            Box::new(ParamLevel {
                level: 1.0,
                kind: PluginKind::Effect,
            })
        });
        // 刻意不注册 "test.missing.effect"。

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut t = tone_track(1, "T", 255); // 乐器满幅 1.0
        t.effects = vec![
            PluginInstance {
                plugin_id: "test.missing.effect".into(),
                params: Default::default(),
                state: vec![],
                enabled: true,
                sidechain: None,
            },
            PluginInstance {
                plugin_id: "test.param.effect".into(),
                params: [("level".to_string(), 0.25)].into_iter().collect(),
                state: vec![],
                enabled: true,
                sidechain: None,
            },
        ];
        t.automation = vec![AutomationLane {
            param: "fx1:level".into(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: 0.5,
            }],
        }];
        p.tracks.push(t);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        assert_eq!(schedule.tracks[0].effects.len(), 2, "声明链原样入表");
        assert_eq!(schedule.tracks[0].lanes.len(), 1, "fx1: 在链内");
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        // 1.0 经过第二个效果器的 level（自动化 0.5 覆盖静态 0.25）。
        assert!(
            (peak(&out) - 0.5).abs() < 0.05,
            "缺失效果器不得让后面的下标前移（峰值 {}）",
            peak(&out)
        );
    }

    /// 实时参数变更直接作用于已装载的实例，不重建播放器。
    #[test]
    fn live_param_change_alters_output_without_rebuild() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut loud = vec![0.0f32; 512 * 2];
        player.process_block(&mut loud, 512);
        let baseline = peak(&loud);
        assert!(baseline > 0.01, "baseline must be audible");

        // 把乐器增益压到 0.05，然后从头再播放一个块。
        player.apply_command(TransportCommand::SetParam {
            track: TrackId(1),
            effect: None,
            param: "gain".into(),
            value: 0.05,
        });
        player.apply_command(TransportCommand::Seek { frame: 0 });
        player.apply_command(TransportCommand::Play);
        let mut quiet = vec![0.0f32; 512 * 2];
        player.process_block(&mut quiet, 512);
        assert!(
            peak(&quiet) < baseline * 0.5,
            "instrument gain must apply live: {baseline} -> {}",
            peak(&quiet)
        );
    }

    /// 界面上的试听音（合成器界面里的键盘）：停止时也要能弹响。
    #[test]
    fn audition_notes_sound_while_stopped() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 24_000);
        let mut out = vec![0.0f32; 512 * 2];

        player.process_block(&mut out, 512);
        assert_eq!(peak(&out), 0.0, "没按键时应当是静的");

        player.apply_command(TransportCommand::Audition {
            track: TrackId(1),
            note: 69,
            velocity: 120,
            on: true,
        });
        player.process_block(&mut out, 512);
        let first = peak(&out);
        assert!(first > 0.01, "试听音必须发声: {first}");

        out.fill(0.0);
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "松开之前应当持续发声");
        assert!(!player.is_playing(), "试听不该启动传输");

        // 松开 → 走释音，几百毫秒后静音。
        player.apply_command(TransportCommand::Audition {
            track: TrackId(1),
            note: 69,
            velocity: 0,
            on: false,
        });
        for _ in 0..400 {
            player.process_block(&mut out, 512);
        }
        assert!(peak(&out) < 0.001, "松开后要停下来");
    }

    /// 奏法切换序列走同一条试听通道：下一块就能听到结果。
    #[test]
    fn audition_events_are_delivered() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 24_000);
        let mut out = vec![0.0f32; 512 * 2];

        player.apply_command(TransportCommand::AuditionEvents {
            track: TrackId(1),
            events: vec![MidiEvent::NoteOn {
                note: 69,
                velocity: 120,
            }],
        });
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01);
    }

    /// 节拍器：每拍一声，重音在小节头；拍中间安静；不写进工程。
    #[test]
    fn metronome_clicks_every_beat_with_downbeat_accent() {
        let sr = 48_000.0;
        let mut p = Project::new("p");
        p.transport.tempo = 120.0; // 1 拍 = 0.5 s = 24000 帧
        let schedule = ScheduledEvents::from_project(&p, sr);
        let mut player = Player::new(schedule, &PluginRegistry::with_builtins(), sr, 1024);
        player.apply_command(TransportCommand::SetMetronome(true));
        player.apply_command(TransportCommand::Play);

        let total = 72_000usize; // 3 拍
        let mut out = vec![0.0f32; total * 2];
        let mut off = 0usize;
        while off < total {
            let n = 1024.min(total - off);
            player.process_block(&mut out[off * 2..(off + n) * 2], n);
            off += n;
        }
        let peak_at = |f: usize| {
            out[f * 2..(f + 1_000) * 2]
                .iter()
                .map(|v| v.abs())
                .fold(0.0f32, f32::max)
        };
        assert!(peak_at(0) > 0.05, "第 1 拍应有咔哒");
        assert!(peak_at(24_000) > 0.05, "第 2 拍应有咔哒");
        assert!(peak_at(48_000) > 0.05, "第 3 拍应有咔哒");
        assert!(peak_at(12_000) < 1e-6, "拍中间应安静");
        // 小节头是重音：比弱拍响。
        assert!(peak_at(0) > peak_at(24_000), "小节头应有重音");
    }

    /// 循环开关本身不改变播放状态与位置，只是被记下来。
    #[test]
    fn set_loop_toggles_the_flag_without_touching_playback() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        assert!(!player.is_looping(), "默认不循环");
        player.apply_command(TransportCommand::SetLoop(true));
        assert!(player.is_looping());
        assert!(!player.is_playing(), "开关不该启动播放");
        assert_eq!(player.position_frames(), 0, "开关不该移动位置");
        player.apply_command(TransportCommand::SetLoop(false));
        assert!(!player.is_looping());
    }

    /// 播放范围：归一化（`end <= start` = 取消）、边界取值、以及关循环时范围不生效。
    #[test]
    fn loop_range_normalizes_and_overrides_the_boundary() {
        // `schedule()` 里的片段长 1.0 拍 @120BPM = 0.5 s = 24000 帧（48 kHz）。
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        let project_end = player.end_frame();
        assert!(project_end > 0, "工程结尾应当由片段长度推出");

        assert_eq!(player.loop_range(), None, "默认没有范围");
        assert_eq!(
            player.playback_end_frame(),
            project_end,
            "没范围时边界就是工程结尾"
        );

        // 无效范围（end <= start）→ 视同没设，而不是「一个空区间」。
        player.apply_command(TransportCommand::SetLoopRange {
            start: 9600,
            end: 9600,
        });
        assert_eq!(player.loop_range(), None);
        player.apply_command(TransportCommand::SetLoopRange {
            start: 9600,
            end: 100,
        });
        assert_eq!(player.loop_range(), None);

        // 有效范围：开循环时边界被范围终点顶替。
        player.apply_command(TransportCommand::SetLoopRange {
            start: 4800,
            end: 9600,
        });
        assert_eq!(player.loop_range(), Some((4800, 9600)));
        assert_eq!(
            player.playback_end_frame(),
            project_end,
            "没开循环时范围不生效"
        );
        player.apply_command(TransportCommand::SetLoop(true));
        assert_eq!(player.playback_end_frame(), 9600, "开循环后边界是范围终点");

        // 关掉循环 → 范围仍在（只是不生效），重新打开就恢复。
        player.apply_command(TransportCommand::SetLoop(false));
        assert_eq!(player.loop_range(), Some((4800, 9600)));
        assert_eq!(player.playback_end_frame(), project_end);
    }

    /// 停在边界上再按播放：有范围时从**范围起点**起播，而不是回到 0。
    #[test]
    fn play_after_stopping_at_the_range_end_restarts_from_the_range_start() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        player.apply_command(TransportCommand::SetLoop(true));
        player.apply_command(TransportCommand::SetLoopRange {
            start: 4800,
            end: 9600,
        });

        // 模拟宿主：播到边界即暂停（位置留在边界）。
        player.apply_command(TransportCommand::Seek { frame: 9600 });
        player.apply_command(TransportCommand::Pause);
        assert_eq!(player.position_frames(), 9600);

        player.apply_command(TransportCommand::Play);
        assert_eq!(player.position_frames(), 4800, "应当从范围起点重播");
        assert!(player.is_playing());
    }

    #[test]
    fn silent_until_play() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        let mut out = vec![1.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(out.iter().all(|s| *s == 0.0));
        assert!(!player.is_playing());
    }

    /// 停止时插件**仍然要被调用**。
    ///
    /// 插件界面上的虚拟键盘、试听按钮、效果器尾音都是在插件内部发声的，宿主不跑
    /// `process` 就什么都听不到——这正是「打开插件界面点键盘没声音」的原因。
    #[test]
    fn keeps_plugins_running_while_stopped() {
        /// 测试用「自鸣」插件：不管有没有事件都往外送信号，模拟插件内部的试听键盘。
        struct Drone;

        impl Plugin for Drone {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.drone".into(),
                    name: "Drone".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: Default::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _id: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _id: &ParamId, _value: f32) {}
            fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _ctx: &ProcessContext,
                audio: &mut [&mut [f32]],
                _events: &[TimedMidiEvent],
            ) {
                for channel in audio.iter_mut() {
                    channel.fill(0.5);
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
                Ok(())
            }
        }

        let mut registry = PluginRegistry::new();
        registry.register("test.drone", |_track, _slot| Box::new(Drone));
        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance {
            plugin_id: "test.drone".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 24_000);

        // 没按播放：时间线不动，但插件照跑 → 听得到。
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "停止时也要能听到插件自己发出的声音");
        assert_eq!(player.position_frames(), 0, "停止时位置不得推进");
        assert!(!player.is_playing());

        // 光标没动 → 恢复播放时音符照常按时间线发出。
        player.apply_command(TransportCommand::Play);
        player.process_block(&mut out, 512);
        assert_eq!(player.position_frames(), 512);
        assert!(player.is_playing());
    }

    #[test]
    fn plays_and_advances_position() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(out.iter().any(|s| s.abs() > 0.01), "should be audible");
        assert_eq!(player.position_frames(), 512);
    }

    #[test]
    fn stop_pauses_and_rewinds() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        player.apply_command(TransportCommand::Stop);
        assert!(!player.is_playing());
        assert_eq!(player.position_frames(), 0);
    }

    #[test]
    fn seek_moves_cursor_without_playing_early_notes() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        // Note ends at beat 0.5 = 0.25s = 12000 frames; seek past it -> silence.
        player.apply_command(TransportCommand::Seek { frame: 20_000 });
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(player.position_frames(), 20_512);
    }

    /// 定位 / 回卷跨过音符：起点在播放头之前、还没收尾的音必须在第 0 帧补发 `NoteOn`。
    ///
    /// 这是「循环之后开头的第一个音没声音」的回归测试：回卷只是把事件游标挪到区间起点，
    /// 而游标只认 `frame >= 起点` 的事件——起点之前起音的音本来只会被时间轴扫过一次，
    /// 之后每一圈都收不到 `NoteOn`（`NoteOff` 却照发），听感就是那个音永远消失。
    #[test]
    fn seek_retriggers_notes_that_straddle_the_new_position() {
        struct NoteRecorder {
            log: Arc<Mutex<Vec<(u32, MidiEvent)>>>,
        }

        impl Plugin for NoteRecorder {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.notes".into(),
                    name: "Note Recorder".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: Default::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _id: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _id: &ParamId, _value: f32) {}
            fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _ctx: &ProcessContext,
                _audio: &mut [&mut [f32]],
                events: &[TimedMidiEvent],
            ) {
                let mut log = self.log.lock().unwrap();
                for event in events {
                    if matches!(
                        event.event,
                        MidiEvent::NoteOn { .. } | MidiEvent::NoteOff { .. }
                    ) {
                        log.push((event.frame, event.event));
                    }
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
                Ok(())
            }
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let mut registry = PluginRegistry::new();
        registry.register("test.notes", move |_track, _slot| {
            Box::new(NoteRecorder {
                log: Arc::clone(&sink),
            })
        });

        // 120 BPM → 1 拍 = 0.5 s = 24000 帧。一个第 0 拍起、长 2 拍（0..48000）的音。
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut track = tone_track(1, "T", 255);
        track.instrument = Some(PluginInstance {
            plugin_id: "test.notes".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        track.clips.push(Clip {
            id: ClipId(1),
            start: 0.0,
            length: 4.0,
            notes: vec![Note {
                id: 0,
                channel: None,
                pressure: None,
                pitch: 69,
                start: 0.0,
                duration: 2.0,
                velocity: 100,
                volume: 127,
                offset: 0.0,
                legato: false,
                expr: crate::model::PitchExpression::NONE,
                lyric: None,
            }],
            audio: None,
        });
        p.tracks.push(track);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);

        // 定位到音符中间（第 1 拍 = 24000 帧）：这个音必须被补发。
        player.apply_command(TransportCommand::Seek { frame: 24_000 });
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        {
            let log = log.lock().unwrap();
            assert!(
                log.iter().any(|(frame, event)| *frame == 0
                    && matches!(
                        event,
                        MidiEvent::NoteOn {
                            note: 69,
                            velocity: 100
                        }
                    )),
                "跨过播放头的音必须在第 0 帧补发，实际收到 {log:?}"
            );
            assert!(
                !log
                    .iter()
                    .any(|(_, event)| matches!(event, MidiEvent::NoteOff { .. })),
                "补发不能顺手把 NoteOff 提前发出去"
            );
        }

        // 定位到音符已经收尾之后：不该补发（否则会冒出一个没头没尾的音）。
        log.lock().unwrap().clear();
        player.apply_command(TransportCommand::Seek { frame: 60_000 });
        player.process_block(&mut out, 512);
        assert!(log.lock().unwrap().is_empty(), "已经收尾的音不该补发");
    }

    #[test]
    fn drain_commands_applies_queued_transport_commands() {
        let mut player = Player::new(schedule(), &PluginRegistry::with_builtins(), 48_000.0, 512);
        let (mut tx, mut rx) = crate::command_queue::command_queue(8);
        assert!(tx.send(TransportCommand::Seek { frame: 1_024 }));
        assert!(tx.send(TransportCommand::Play));
        player.drain_commands(&mut rx);
        assert!(player.is_playing());
        assert_eq!(player.position_frames(), 1_024);
        // Draining an empty queue must leave the transport untouched.
        player.drain_commands(&mut rx);
        assert!(player.is_playing());
        assert_eq!(player.position_frames(), 1_024);
    }

    /// 播放中途静音：同一位置继续推进，但输出立刻变成静音；解除静音后重新发声。
    #[test]
    fn live_mute_silences_and_unmute_restores_output() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);

        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "baseline must be audible");

        // 立刻静音：后面的块必须全零。
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: true,
            solo: false,
        });
        out.fill(1.0);
        player.process_block(&mut out, 512);
        assert_eq!(peak(&out), 0.0, "muted track must be silent");
        // 位置照常推进（静音不等于停止）。
        assert_eq!(player.position_frames(), 1_024);

        // 解除静音：音符已经过去（0.5 拍 = 12000 帧内），所以先 seek 回起点再验证。
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        player.apply_command(TransportCommand::Seek { frame: 0 });
        player.apply_command(TransportCommand::Play);
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "unmuted track must sound again");
    }

    /// 暂停 = **静音**：挂着的长音必须立刻停掉。
    ///
    /// 只把 `playing` 置 false 的话，那个音的 NoteOff 永远送不到，插件会一直挂着它——
    /// 听上去就是「暂停了还在响」。
    #[test]
    fn pause_silences_sustained_notes() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);

        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "播放中必须出声（否则这条测试没有意义）");

        player.apply_command(TransportCommand::Pause);
        assert!(!player.is_playing());
        out.fill(1.0);
        player.process_block(&mut out, 512);
        assert_eq!(peak(&out), 0.0, "暂停之后必须完全静音");
    }

    /// 「0 dB 推子 + 声像居中 + master 居中」= **单位增益**。
    ///
    /// 曾经的等功率律会让轨道与 master 各掉 3 dB，整链 −6 dB：导入一段满幅素材会明显变轻。
    #[test]
    fn centered_pan_and_zero_fader_are_unity_gain() {
        let registry = PluginRegistry::with_builtins();
        let player = Player::new(schedule(), &registry, 48_000.0, 512);
        let track = &player.tracks[0];
        assert!(
            (track.left_gain - 1.0).abs() < 1e-6,
            "左增益应为 1，实际 {}",
            track.left_gain
        );
        assert!(
            (track.right_gain - 1.0).abs() < 1e-6,
            "右增益应为 1，实际 {}",
            track.right_gain
        );
        assert!(
            (player.master_left - 1.0).abs() < 1e-6,
            "master 左应为 1，实际 {}",
            player.master_left
        );
        assert!(
            (player.master_right - 1.0).abs() < 1e-6,
            "master 右应为 1，实际 {}",
            player.master_right
        );
    }

    /// 声像硬偏（线性 balance）：一侧保留、另一侧归零。
    #[test]
    fn hard_pan_keeps_one_side_and_mutes_the_other() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 1.0,
            mute: false,
            solo: false,
        });
        assert_eq!(player.tracks[0].left_gain, 0.0, "硬右应当把左声道清零");
        assert!((player.tracks[0].right_gain - 1.0).abs() < 1e-6);
    }

    #[test]
    fn live_gain_change_scales_output_without_rebuild() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut loud = vec![0.0f32; 512 * 2];
        player.process_block(&mut loud, 512);
        let baseline = peak(&loud);

        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: -20.0,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        player.apply_command(TransportCommand::Seek { frame: 0 });
        player.apply_command(TransportCommand::Play);
        let mut quiet = vec![0.0f32; 512 * 2];
        player.process_block(&mut quiet, 512);
        let quieter = peak(&quiet);

        // -20 dB ≈ 0.1 倍。允许一定裕度（首块包络尚未到达稳态）。
        assert!(
            quieter < baseline * 0.5,
            "gain must drop: {baseline} -> {quieter}"
        );
    }

    #[test]
    fn solo_mutes_every_other_track() {
        let mut p = project();
        p.tracks.push(Track {
            meta: None,
            output: None,
            id: TrackId(2),
            name: "Bass".into(),
            instrument: Some(PluginInstance {
                plugin_id: "builtin.synth".into(),
                params: Default::default(),
                state: vec![],
                enabled: true,
                sidechain: None,
            }),
            effects: vec![],
            clips: vec![Clip {
                id: ClipId(2),
                start: 0.0,
                length: 1.0,
                notes: vec![Note {
                    id: 0,
                    channel: None,
                    pressure: None,
                    pitch: 40,
                    start: 0.0,
                    duration: 0.5,
                    velocity: 100,
                    volume: 127,
                    offset: 0.0,
                    legato: false,
                    expr: crate::model::PitchExpression::NONE,
                    lyric: None,
                }],
                audio: None,
            }],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![],
        });
        let registry = PluginRegistry::with_builtins();
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);

        // 只让第 2 轨独奏，第 1 轨应当被压掉；第 2 轨仍然发声。
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(2),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: true,
        });
        assert!(!player.tracks[0].audible);
        assert!(player.tracks[1].audible);

        // 取消独奏后两轨都恢复。
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(2),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        assert!(player.tracks[0].audible && player.tracks[1].audible);
    }

    #[test]
    fn master_gain_scales_the_sum() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        let baseline = peak(&out);

        player.apply_command(TransportCommand::SetMasterGain { gain_db: -20.0 });
        player.apply_command(TransportCommand::Seek { frame: 0 });
        player.apply_command(TransportCommand::Play);
        let mut out2 = vec![0.0f32; 512 * 2];
        player.process_block(&mut out2, 512);
        assert!(peak(&out2) < baseline * 0.5);
    }

    /// 播到结尾后再按播放：必须从头重播，而不是「按了没反应」。
    #[test]
    fn play_after_the_end_restarts_from_the_beginning() {
        let registry = PluginRegistry::with_builtins();
        // 片段长 1 拍 @120bpm/48kHz = 24000 帧，正好等于 end_frame。
        let mut player = Player::new(schedule(), &registry, 48_000.0, 24_000);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 24_000 * 2];
        player.process_block(&mut out, 24_000);
        assert_eq!(player.position_frames(), player.end_frame());

        // 宿主策略：到达结尾即暂停（位置留在结尾）。
        player.apply_command(TransportCommand::Pause);
        assert!(!player.is_playing());
        assert_eq!(player.position_frames(), 24_000);

        // 再按播放 → 回到起点并重新发声。
        player.apply_command(TransportCommand::Play);
        assert_eq!(player.position_frames(), 0, "must rewind before restarting");
        assert!(player.is_playing());
        let mut again = vec![0.0f32; 512 * 2];
        player.process_block(&mut again, 512);
        assert!(peak(&again) > 0.01, "restart must be audible");
    }

    /// 起点处的 Play 不得多此一举地 seek（否则离线渲染的逐位一致性会被破坏）。
    #[test]
    fn play_at_the_start_does_not_rewind() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Seek { frame: 100 });
        player.apply_command(TransportCommand::Play);
        assert_eq!(player.position_frames(), 100);
    }

    #[test]
    fn unknown_track_in_mix_command_is_ignored() {
        let registry = PluginRegistry::with_builtins();
        let mut player = Player::new(schedule(), &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(999),
            gain_db: -60.0,
            pan: 0.0,
            mute: true,
            solo: false,
        });
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(peak(&out) > 0.01, "不存在的轨道不得影响既有轨道");
    }

    /// 造一条只有 `test.stateful` 音源的轨道，电平由 `state[0]` 决定（满幅或 0）。
    fn tone_track(id: u64, name: &str, state: u8) -> Track {
        Track {
            meta: None,
            output: None,
            id: TrackId(id),
            name: name.into(),
            instrument: Some(PluginInstance {
                plugin_id: "test.stateful".into(),
                params: Default::default(),
                state: vec![state],
                enabled: true,
                sidechain: None,
            }),
            effects: vec![],
            clips: vec![],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![],
        }
    }

    /// 发送把**推子后**信号复制进目标总线：master = 源轨直连 + 总线汇总。
    #[test]
    fn a_send_copies_the_post_fader_signal_into_the_bus() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut src = tone_track(1, "Src", 128); // ≈ 0.5
        src.sends = vec![Send {
            target: TrackId(2),
            gain_db: 0.0,
            mode: Default::default(),
            mute: false,
        }];
        let bus = tone_track(2, "Bus", 0);
        let mut bus = bus;
        bus.instrument = None; // 总线本身不出声，只汇总
        p.tracks.push(src);
        p.tracks.push(bus);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        assert_eq!(schedule.order, vec![0, 1], "总线排在来源之后");
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        // 源轨 0.5（直连 master）+ 总线 0.5（来自发送）= 1.0。
        assert!(
            (peak(&out) - 1.0).abs() < 0.05,
            "发送应把推子后信号复制进总线（峰值 {}）",
            peak(&out)
        );
    }

    /// 增益自动化**覆盖**推子值。
    #[test]
    fn gain_automation_overrides_the_track_fader() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut t = tone_track(1, "T", 255); // 满幅
        t.automation = vec![AutomationLane {
            param: "gain_db".into(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: -60.0,
            }],
        }];
        p.tracks.push(t);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(
            peak(&out) < 0.01,
            "自动化 -60 dB 应把该轨压到几乎无声（峰值 {}）",
            peak(&out)
        );
    }

    /// CC 自动化：逐块把控制变化送给乐器；相同值不重复发，seek 后重发。
    #[test]
    fn cc_automation_lanes_emit_control_change_events() {
        struct CcRecorder {
            log: Arc<Mutex<Vec<MidiEvent>>>,
        }

        impl Plugin for CcRecorder {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.cc".into(),
                    name: "CC Recorder".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: Default::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _id: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _id: &ParamId, _value: f32) {}
            fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _ctx: &ProcessContext,
                _audio: &mut [&mut [f32]],
                events: &[TimedMidiEvent],
            ) {
                let mut log = self.log.lock().unwrap();
                for event in events {
                    if matches!(event.event, MidiEvent::ControlChange { .. }) {
                        log.push(event.event);
                    }
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
                Ok(())
            }
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let mut registry = PluginRegistry::new();
        registry.register("test.cc", move |_track, _slot| {
            Box::new(CcRecorder {
                log: Arc::clone(&sink),
            })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut track = tone_track(1, "T", 255);
        track.instrument = Some(PluginInstance {
            plugin_id: "test.cc".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        track.automation = vec![AutomationLane {
            param: "cc:64".into(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: 127.0,
            }],
        }];
        p.tracks.push(track);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        let mut out = vec![0.0f32; 512 * 2];

        player.process_block(&mut out, 512);
        assert!(log.lock().unwrap().is_empty(), "停止时不发 CC");

        player.apply_command(TransportCommand::Play);
        player.process_block(&mut out, 512);
        assert_eq!(
            log.lock().unwrap().as_slice(),
            &[MidiEvent::ControlChange {
                controller: 64,
                value: 127
            }]
        );

        // 值没变就不该每块重复送。
        player.process_block(&mut out, 512);
        assert_eq!(log.lock().unwrap().len(), 1);

        // seek 后插件被 reset，CC 状态要重发。
        player.apply_command(TransportCommand::Seek { frame: 0 });
        player.process_block(&mut out, 512);
        assert_eq!(log.lock().unwrap().len(), 2, "seek 后要重发当前 CC");
    }

    /// 实时推入 / 移除自动化曲线：无需重建播放器即生效。
    #[test]
    fn set_automation_applies_live_without_a_rebuild() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        p.tracks.push(tone_track(1, "T", 255));

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(
            peak(&out) > 0.9,
            "没有自动化时应满幅（峰值 {}）",
            peak(&out)
        );

        player.apply_command(TransportCommand::SetAutomation {
            track: TrackId(1),
            target: LaneTarget::GainDb,
            points: vec![AutomationPoint {
                beat: 0.0,
                value: -60.0,
            }],
        });
        for _ in 0..2 {
            player.process_block(&mut out, 512);
        }
        player.process_block(&mut out, 512);
        assert!(
            peak(&out) < 0.01,
            "推入 -60 dB 曲线后应几乎无声（峰值 {}）",
            peak(&out)
        );

        // 空曲线 = 删除该车道 → 回到推子值。
        player.apply_command(TransportCommand::SetAutomation {
            track: TrackId(1),
            target: LaneTarget::GainDb,
            points: vec![],
        });
        for _ in 0..2 {
            player.process_block(&mut out, 512);
        }
        player.process_block(&mut out, 512);
        assert!(
            peak(&out) > 0.9,
            "移除曲线后应恢复满幅（峰值 {}）",
            peak(&out)
        );
    }

    #[test]
    fn instrument_param_automation_overrides_the_static_value() {
        let mut registry = PluginRegistry::new();
        registry.register("test.param.instrument", |_track, _slot| {
            Box::new(ParamLevel {
                level: 0.0,
                kind: PluginKind::Instrument,
            })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        p.tracks.push(Track {
            meta: None,
            output: None,
            id: TrackId(1),
            name: "T".into(),
            instrument: Some(PluginInstance {
                plugin_id: "test.param.instrument".into(),
                // 静态值 0.2；曲线要求 0.8 → 输出应当是 0.8（自动化覆盖静态值）。
                params: [("level".to_string(), 0.2)].into_iter().collect(),
                state: vec![],
                enabled: true,
                sidechain: None,
            }),
            effects: vec![],
            clips: vec![],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![AutomationLane {
                param: "inst:level".into(),
                points: vec![AutomationPoint {
                    beat: 0.0,
                    value: 0.8,
                }],
            }],
        });

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        assert_eq!(schedule.tracks[0].lanes.len(), 1, "inst: 目标要入表");
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.8).abs() < 0.05,
            "乐器参数自动化应覆盖静态值（峰值 {}）",
            peak(&out)
        );
    }

    #[test]
    fn effect_param_automation_overrides_the_static_value() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });
        registry.register("test.param.effect", |_track, _slot| {
            Box::new(ParamLevel {
                level: 1.0,
                kind: PluginKind::Effect,
            })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut t = tone_track(1, "T", 255); // 乐器满幅 1.0
        t.effects = vec![PluginInstance {
            plugin_id: "test.param.effect".into(),
            // 静态 0.25；曲线要求 0.5 → 输出应当是 0.5。
            params: [("level".to_string(), 0.25)].into_iter().collect(),
            state: vec![],
            enabled: true,
            sidechain: None,
        }];
        t.automation = vec![AutomationLane {
            param: "fx0:level".into(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: 0.5,
            }],
        }];
        p.tracks.push(t);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        assert_eq!(schedule.tracks[0].lanes.len(), 1, "fx0: 目标要入表");
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.5).abs() < 0.05,
            "效果器参数自动化应覆盖静态值（峰值 {}）",
            peak(&out)
        );
    }

    /// 移除插件参数曲线必须把参数**写回静态值**（读取模式）：`gain_db` / `pan` 的自动化值只活在
    /// 混音计算的局部变量里，插件参数则是直接写进插件实例——不移除就把最后一次求值留在了插件上。
    #[test]
    fn removing_a_plugin_param_lane_restores_the_static_value() {
        let mut registry = PluginRegistry::new();
        registry.register("test.param.instrument", |_track, _slot| {
            Box::new(ParamLevel {
                level: 0.0,
                kind: PluginKind::Instrument,
            })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        p.tracks.push(Track {
            meta: None,
            output: None,
            id: TrackId(1),
            name: "T".into(),
            instrument: Some(PluginInstance {
                plugin_id: "test.param.instrument".into(),
                // 静态值 0.2；曲线要求 0.8。
                params: [("level".to_string(), 0.2)].into_iter().collect(),
                state: vec![],
                enabled: true,
                sidechain: None,
            }),
            effects: vec![],
            clips: vec![],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![],
        });

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];

        // 静态值 0.2：没有曲线时插件的电平就是它。
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.2).abs() < 0.05,
            "无曲线时应为静态值 0.2（峰值 {}）",
            peak(&out)
        );

        // 实时推入 inst:level = 0.8 → 覆盖静态值。
        let target = LaneTarget::from_key("inst:level").expect("键能解析");
        player.apply_command(TransportCommand::SetAutomation {
            track: TrackId(1),
            target: target.clone(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: 0.8,
            }],
        });
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.8).abs() < 0.05,
            "曲线 0.8 应覆盖静态值（峰值 {}）",
            peak(&out)
        );

        // 空 points = 删除该车道 → 必须写回静态值 0.2，而不是停在 0.8。
        player.apply_command(TransportCommand::SetAutomation {
            track: TrackId(1),
            target,
            points: vec![],
        });
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.2).abs() < 0.05,
            "移除插件参数曲线后应回到静态值 0.2，而不是留在 0.8（峰值 {}）",
            peak(&out)
        );
    }

    /// 效果器参数车道的移除同理：必须把参数写回静态值。
    #[test]
    fn removing_an_effect_param_lane_restores_the_static_value() {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });
        registry.register("test.param.effect", |_track, _slot| {
            Box::new(ParamLevel {
                level: 1.0,
                kind: PluginKind::Effect,
            })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut t = tone_track(1, "T", 255); // 乐器满幅 1.0
        t.effects = vec![PluginInstance {
            plugin_id: "test.param.effect".into(),
            // 静态 0.25；曲线要求 0.5。
            params: [("level".to_string(), 0.25)].into_iter().collect(),
            state: vec![],
            enabled: true,
            sidechain: None,
        }];
        p.tracks.push(t);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];

        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.25).abs() < 0.05,
            "无曲线时应为静态值 0.25（峰值 {}）",
            peak(&out)
        );

        let target = LaneTarget::from_key("fx0:level").expect("键能解析");
        player.apply_command(TransportCommand::SetAutomation {
            track: TrackId(1),
            target: target.clone(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: 0.5,
            }],
        });
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.5).abs() < 0.05,
            "曲线 0.5 应覆盖静态值（峰值 {}）",
            peak(&out)
        );

        player.apply_command(TransportCommand::SetAutomation {
            track: TrackId(1),
            target,
            points: vec![],
        });
        player.process_block(&mut out, 512);
        assert!(
            (peak(&out) - 0.25).abs() < 0.05,
            "移除效果器参数曲线后应回到静态值 0.25（峰值 {}）",
            peak(&out)
        );
    }

    /// 复音压力 → 通道压力：同通道取按住音符的最大值，音符松开后回落。
    #[test]
    fn poly_pressure_folds_to_the_max_channel_pressure() {
        let mut events = vec![
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::PolyPressure {
                    note: 60,
                    value: 40,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::NoteOn {
                    note: 64,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 0,
                event: MidiEvent::PolyPressure {
                    note: 64,
                    value: 90,
                },
            },
            ScheduledMidi {
                frame: 10,
                channel: 0,
                event: MidiEvent::NoteOff { note: 64 },
            },
            ScheduledMidi {
                frame: 20,
                channel: 0,
                event: MidiEvent::NoteOff { note: 60 },
            },
        ];
        fold_poly_pressure(&mut events);
        let values: Vec<u8> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiEvent::ChannelPressure { value } => Some(value),
                _ => None,
            })
            .collect();
        assert_eq!(values, vec![40, 90, 40, 0], "压力取最大，松开后回落");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.event, MidiEvent::PolyPressure { .. })),
            "折叠后不再转发 PolyPressure"
        );
    }

    /// 逐音弯音的折叠必须按通道分组：MPE 下两条通道互不抢弯音。
    #[test]
    fn pitch_folding_is_per_channel() {
        let expr = crate::model::PitchExpression {
            bend_to: 100,
            ..crate::model::PitchExpression::NONE
        };
        let spans = vec![
            PitchSpan {
                note: 60,
                channel: 1,
                start_frame: 0,
                end_frame: 20,
                start_beat: 0.0,
                expr: expr.clone(),
            },
            PitchSpan {
                note: 64,
                channel: 2,
                start_frame: 0,
                end_frame: 20,
                start_beat: 0.0,
                expr,
            },
        ];
        let mut events = vec![
            ScheduledMidi {
                frame: 0,
                channel: 1,
                event: MidiEvent::NoteOn {
                    note: 60,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 1,
                event: MidiEvent::NotePitch {
                    note: 60,
                    cents: 100,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 2,
                event: MidiEvent::NoteOn {
                    note: 64,
                    velocity: 100,
                },
            },
            ScheduledMidi {
                frame: 0,
                channel: 2,
                event: MidiEvent::NotePitch {
                    note: 64,
                    cents: 100,
                },
            },
            ScheduledMidi {
                frame: 20,
                channel: 1,
                event: MidiEvent::NoteOff { note: 60 },
            },
            ScheduledMidi {
                frame: 20,
                channel: 2,
                event: MidiEvent::NoteOff { note: 64 },
            },
        ];
        let transport = Project::new("p").transport;
        let map = TempoMap::from_transport(&transport);
        fold_note_pitch(&mut events, &spans, &map, 48_000.0);
        let bends: Vec<(u8, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiEvent::PitchBend { cents } => Some((e.channel, cents)),
                _ => None,
            })
            .collect();
        assert!(bends.contains(&(1, 100)), "通道 1 自己弯：{bends:?}");
        assert!(bends.contains(&(2, 100)), "通道 2 自己弯：{bends:?}");
        assert!(bends.contains(&(1, 0)), "通道 1 收音归零：{bends:?}");
        assert!(bends.contains(&(2, 0)), "通道 2 收音归零：{bends:?}");
    }

    /// `at:<通道>` 车道逐块发通道压力，值不变不重发，seek 后重发。
    #[test]
    fn channel_pressure_lanes_emit_pressure_events() {
        struct PressureRecorder {
            log: Arc<Mutex<Vec<(u8, u8)>>>,
        }

        impl Plugin for PressureRecorder {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.pressure".into(),
                    name: "Pressure Recorder".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: ai_daw_plugin_api::PluginCapabilities {
                        channel_pressure: true,
                        ..Default::default()
                    },
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _id: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _id: &ParamId, _value: f32) {}
            fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _ctx: &ProcessContext,
                _audio: &mut [&mut [f32]],
                events: &[TimedMidiEvent],
            ) {
                let mut log = self.log.lock().unwrap();
                for event in events {
                    if let MidiEvent::ChannelPressure { value } = event.event {
                        log.push((event.channel, value));
                    }
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _state: &[u8]) -> Result<(), PluginError> {
                Ok(())
            }
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let mut registry = PluginRegistry::new();
        registry.register("test.pressure", move |_track, _slot| {
            Box::new(PressureRecorder {
                log: Arc::clone(&sink),
            })
        });

        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut track = tone_track(1, "T", 255);
        track.instrument = Some(PluginInstance {
            plugin_id: "test.pressure".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        });
        track.automation = vec![AutomationLane {
            param: "at:2".into(),
            points: vec![AutomationPoint {
                beat: 0.0,
                value: 77.0,
            }],
        }];
        p.tracks.push(track);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        let mut out = vec![0.0f32; 512 * 2];

        player.process_block(&mut out, 512);
        assert!(log.lock().unwrap().is_empty(), "停止时不发压力");

        player.apply_command(TransportCommand::Play);
        player.process_block(&mut out, 512);
        assert_eq!(log.lock().unwrap().as_slice(), &[(2, 77)]);

        player.process_block(&mut out, 512);
        assert_eq!(log.lock().unwrap().len(), 1, "值没变不重发");

        player.apply_command(TransportCommand::Seek { frame: 0 });
        player.process_block(&mut out, 512);
        assert_eq!(log.lock().unwrap().len(), 2, "seek 后重发");
    }

    // ---- C4：旁通 / 主总线插入 / 计量 / 侧链 ----

    /// 把输入**减半**的效果器（用来验证「旁通真的跳过处理」与主总线插入）。
    struct Half;

    impl Plugin for Half {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "test.half".into(),
                name: "Half".into(),
                kind: PluginKind::Effect,
                io: IoLayout { inputs: 2, outputs: 2 },
                capabilities: Default::default(),
            }
        }
        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }
        fn get_param(&self, _id: &ParamId) -> Option<f32> {
            None
        }
        fn set_param(&mut self, _id: &ParamId, _value: f32) {}
        fn prepare(&mut self, _sample_rate: f64, _block_size: usize) {}
        fn reset(&mut self) {}
        fn process(
            &mut self,
            _ctx: &ProcessContext,
            audio: &mut [&mut [f32]],
            _events: &[TimedMidiEvent],
        ) {
            for ch in audio.iter_mut() {
                for s in ch.iter_mut() {
                    *s *= 0.5;
                }
            }
        }
        fn save_state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn load_state(&mut self, _state: &[u8]) -> Result<(), ai_daw_plugin_api::PluginError> {
            Ok(())
        }
    }

    fn registry_with_half() -> PluginRegistry {
        let mut registry = PluginRegistry::new();
        registry.register("test.stateful", |_track, _slot| {
            Box::new(StateTone { level: 0.0 })
        });
        registry.register("test.half", |_track, _slot| Box::new(Half));
        registry
    }

    /// 旁通：同一个播放器实例上切换，输出立刻变了——不重建、状態也不丢。
    #[test]
    fn bypassing_an_effect_changes_the_block_without_a_rebuild() {
        let registry = registry_with_half();
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut t = tone_track(1, "T", 255); // 1.0
        t.effects = vec![PluginInstance {
            plugin_id: "test.half".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        }];
        p.tracks.push(t);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!((peak(&out) - 0.5).abs() < 0.02, "启用时减半：{}", peak(&out));

        player.apply_command(TransportCommand::SetEffectEnabled {
            track: TrackId(1),
            effect: 0,
            enabled: false,
        });
        player.process_block(&mut out, 512);
        assert!((peak(&out) - 1.0).abs() < 0.02, "旁通后应是干声：{}", peak(&out));

        player.apply_command(TransportCommand::SetEffectEnabled {
            track: TrackId(1),
            effect: 0,
            enabled: true,
        });
        player.process_block(&mut out, 512);
        assert!((peak(&out) - 0.5).abs() < 0.02, "再启用应当恢复：{}", peak(&out));
    }

    /// 主总线插入在「总加之后、推子之前」：所有轨道都过它。
    #[test]
    fn master_inserts_process_the_sum_before_the_master_fader() {
        let registry = registry_with_half();
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        p.tracks.push(tone_track(1, "A", 255));
        p.master_effects = vec![PluginInstance {
            plugin_id: "test.half".into(),
            params: Default::default(),
            state: vec![],
            enabled: true,
            sidechain: None,
        }];
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        assert!((peak(&out) - 0.5).abs() < 0.02, "主总线插入应当生效：{}", peak(&out));

        // 推子仍然作用在插入之后（推子 -6 dB → 再减半）。
        player.apply_command(TransportCommand::SetMasterGain { gain_db: -6.0 });
        player.process_block(&mut out, 512);
        player.process_block(&mut out, 512);
        assert!(peak(&out) < 0.3, "推子在插入之后：{}", peak(&out));
    }

    /// 电平表：推子后峰值、主输出峰值都能读到，且「读一次就清零」。
    #[test]
    fn meters_report_post_fader_peaks_and_reset_on_read() {
        let registry = registry_with_half();
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut t = tone_track(1, "A", 255);
        t.mixer.gain_db = -6.0; // ≈ 0.5
        p.tracks.push(t);
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        let bank = std::sync::Arc::new(crate::meter::MeterBank::new());
        player.set_meter(std::sync::Arc::clone(&bank));
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);

        let track_meter = bank.read_track(0);
        assert!((track_meter.peak_l - 0.5).abs() < 0.02, "{track_meter:?}");
        let master_meter = bank.read_master();
        assert!((master_meter.peak_l - 0.5).abs() < 0.02, "{master_meter:?}");
        // 取走即清零（下一块还没跑）。
        assert_eq!(bank.read_track(0).peak_l, 0.0);
    }

    /// 独奏一条轨时，它送去的总线必须跟着响（否则 solo 听不到混响/并行压缩）。
    #[test]
    fn soloing_a_track_keeps_its_bus_audible() {
        let registry = registry_with_half();
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        let mut src = tone_track(1, "Src", 255);
        src.sends = vec![Send {
            target: TrackId(2),
            gain_db: 0.0,
            mode: Default::default(),
            mute: false,
        }];
        let mut bus = tone_track(2, "Bus", 0);
        bus.instrument = None;
        p.tracks.push(src);
        p.tracks.push(bus);
        p.tracks.push(tone_track(3, "Other", 255));

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        player.apply_command(TransportCommand::Play);
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: true,
        });
        let mut out = vec![0.0f32; 512 * 2];
        player.process_block(&mut out, 512);
        // 源轨 1.0 + 总线（发送来的 1.0）= 2.0；第三条被压掉。
        assert!(
            (peak(&out) - 2.0).abs() < 0.05,
            "独奏轨的总线必须跟着响（峰值 {}）",
            peak(&out)
        );
    }

    /// 侧链：压缩器在 B 上、键取 A。A 响 → B 被压；A 静 → B 不压。
    #[test]
    fn sidechain_compressor_ducks_the_target_track() {
        let mut registry = registry_with_half();
        registry.register(crate::registry::BUILTIN_COMPRESSOR, |_track, _slot| {
            Box::new(ai_daw_effects::Compressor::new())
        });
        let mut p = Project::new("p");
        p.transport.tempo = 120.0;
        // A 很响（0 dBFS），只做键；B 很轻（-40 dBFS），自己压不动自己。
        p.tracks.push(tone_track(1, "Key", 255));
        let mut target = tone_track(2, "Target", 3); // ≈ 0.012
        target.effects = vec![PluginInstance {
            plugin_id: crate::registry::BUILTIN_COMPRESSOR.into(),
            params: [
                ("threshold".to_string(), -20.0),
                ("ratio".to_string(), 20.0),
                ("knee".to_string(), 0.0),
                ("attack".to_string(), 0.1),
                ("release".to_string(), 50.0),
            ]
            .into_iter()
            .collect(),
            state: vec![],
            enabled: true,
            sidechain: Some(crate::model::SidechainSource { track: TrackId(1) }),
        }];
        p.tracks.push(target);

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        assert_eq!(schedule.tracks[1].effect_keys, vec![Some(0)], "键来源要解析成下标");
        let mut player = Player::new(schedule, &registry, 48_000.0, 512);
        let bank = std::sync::Arc::new(crate::meter::MeterBank::new());
        player.set_meter(std::sync::Arc::clone(&bank));
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512 * 2];
        // 多跑几块让包络稳定（键 0 dBFS、阈值 -20、20:1 → 约 19 dB 衰减）。
        for _ in 0..4 {
            player.process_block(&mut out, 512);
        }
        let gr = bank.read_track(1).gr_db;
        assert!(gr > 15.0, "侧链应当把 B 压下去（GR {gr}）");

        // 把键轨静音：键没了 → 不再压。
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: true,
            solo: false,
        });
        for _ in 0..40 {
            player.process_block(&mut out, 512);
            // 表是「上次读取以来的峰值」：每块读走一次，最后读到的才是当前值。
            let _ = bank.read_track(1);
        }
        let gr = bank.read_track(1).gr_db;
        assert!(gr < 1.0, "键静音后应当放开（GR {gr}）");
    }

    #[test]
    fn emits_frame_zero_mpe_mcm_and_rpn_pitch_bend_range_before_note_on() {
        use std::sync::{Arc, Mutex};

        struct Recorder(Arc<Mutex<Vec<TimedMidiEvent>>>);
        impl Plugin for Recorder {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.rec".into(),
                    name: "Recorder".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: ai_daw_plugin_api::PluginCapabilities {
                        midi_input: true,
                        ..ai_daw_plugin_api::PluginCapabilities::default()
                    },
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _: &ParamId, _: f32) {}
            fn prepare(&mut self, _: f64, _: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _: &ProcessContext,
                audio: &mut [&mut [f32]],
                events: &[TimedMidiEvent],
            ) {
                for ch in audio.iter_mut() {
                    ch.fill(0.0);
                }
                self.0.lock().unwrap().extend_from_slice(events);
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _: &[u8]) -> Result<(), ai_daw_plugin_api::PluginError> {
                Ok(())
            }
        }

        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let mut registry = PluginRegistry::new();
        registry.register("test.rec", move |_, _| Box::new(Recorder(Arc::clone(&sink))));

        let mut p = project();
        p.tracks[0].instrument = Some(PluginInstance::new("test.rec"));
        p.tracks[0].meta = Some(crate::model::TrackMeta {
            pitch_bend_range: Some(48.0),
            mpe: Some(crate::model::MpeConfig {
                channels: 2,
                zone: crate::model::MpeZone::Lower,
            }),
            ..Default::default()
        });
        p.tracks[0].clips[0].notes.push(crate::model::Note {
            id: 1,
            channel: None,
            pressure: None,
            pitch: 60,
            start: 0.0,
            duration: 1.0,
            velocity: 100,
            volume: 127,
            offset: 0.0,
            legato: false,
            expr: crate::model::PitchExpression::NONE,
            lyric: None,
        });

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        assert_eq!(schedule.tracks[0].pitch_bend_range, 48.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 256);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 512];
        player.process_block(&mut out, 256);

        let captured = log.lock().unwrap();
        let note_idx = captured
            .iter()
            .position(|e| matches!(e.event, MidiEvent::NoteOn { .. }))
            .expect("NoteOn must be emitted");
        // RPN 0,6 on master channel 0 with DataEntry MSB = 2
        assert!(captured[..note_idx].iter().any(|e| {
            e.frame == 0
                && e.channel == 0
                && matches!(
                    e.event,
                    MidiEvent::ControlChange {
                        controller: 100,
                        value: 6
                    }
                )
        }));
        assert!(captured[..note_idx].iter().any(|e| {
            e.frame == 0
                && e.channel == 0
                && matches!(
                    e.event,
                    MidiEvent::ControlChange {
                        controller: 6,
                        value: 2
                    }
                )
        }));
        // RPN 0,0 = 48 st on member channels 1 and 2 before NoteOn
        for member in [1u8, 2u8] {
            assert!(captured[..note_idx].iter().any(|e| {
                e.frame == 0
                    && e.channel == member
                    && matches!(
                        e.event,
                        MidiEvent::ControlChange {
                            controller: 6,
                            value: 48
                        }
                    )
            }));
        }
    }

    #[test]
    fn subgroup_output_minus_inf_silence_and_upstream_downstream_solo() {
        struct ConstTone(f32);
        impl Plugin for ConstTone {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.const".into(),
                    name: "Const".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: ai_daw_plugin_api::PluginCapabilities::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _: &ParamId, _: f32) {}
            fn prepare(&mut self, _: f64, _: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _: &ProcessContext,
                audio: &mut [&mut [f32]],
                _: &[TimedMidiEvent],
            ) {
                for ch in audio.iter_mut() {
                    ch.fill(self.0);
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _: &[u8]) -> Result<(), ai_daw_plugin_api::PluginError> {
                Ok(())
            }
        }

        let mut registry = PluginRegistry::new();
        registry.register("test.c1", |_, _| Box::new(ConstTone(0.25)));
        registry.register("test.c2", |_, _| Box::new(ConstTone(0.5)));

        let mut p = Project::new("bus");
        p.transport.tempo = 120.0;
        let mk_track = |id: u64, name: &str, inst: Option<&str>, output: Option<TrackId>| Track {
            meta: None,
            output,
            id: TrackId(id),
            name: name.into(),
            instrument: inst.map(PluginInstance::new),
            effects: vec![],
            clips: vec![],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![],
        };
        // Track 1 (0.25) & Track 2 (0.5) -> Track 3 (Bus at -6 dB approx? keep 0 dB then mute)
        p.tracks.push(mk_track(1, "C1", Some("test.c1"), Some(TrackId(3))));
        p.tracks.push(mk_track(2, "C2", Some("test.c2"), Some(TrackId(3))));
        p.tracks.push(mk_track(3, "Bus", None, None));

        // 1) Normal mix sums C1 + C2 through Bus -> 0.75
        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 64);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 128];
        player.process_block(&mut out, 64);
        assert!((out[0] - 0.75).abs() < 1e-5, "got {}", out[0]);

        // 2) Bus fader at MIN_GAIN_DB (-inf floor) => strict 0.0 after ~2ms smoother settles
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(3),
            gain_db: MixerChannel::MIN_GAIN_DB,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        for _ in 0..30 {
            player.process_block(&mut out, 64);
        }
        assert_eq!(out[0], 0.0, "MIN_GAIN_DB must be strict 0.0");

        // Restore bus fader and test Solo Child 1 => Bus stays alive, Child 2 muted => 0.25
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(3),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: true,
        });
        for _ in 0..30 {
            player.process_block(&mut out, 64);
        }
        assert!((out[0] - 0.25).abs() < 1e-5, "solo C1 got {}", out[0]);

        // Unsolo C1, Solo Bus 3 => upstream feeders C1 + C2 stay alive => 0.75
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(3),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: true,
        });
        for _ in 0..30 {
            player.process_block(&mut out, 64);
        }
        assert!((out[0] - 0.75).abs() < 1e-5, "solo Bus got {}", out[0]);
    }

    #[test]
    fn pdc_aligns_parallel_tracks_with_latent_effect() {
        struct Impulse;
        impl Plugin for Impulse {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.impulse".into(),
                    name: "Impulse".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: ai_daw_plugin_api::PluginCapabilities::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _: &ParamId, _: f32) {}
            fn prepare(&mut self, _: f64, _: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                ctx: &ProcessContext,
                audio: &mut [&mut [f32]],
                _: &[TimedMidiEvent],
            ) {
                for ch in audio.iter_mut() {
                    ch.fill(0.0);
                    if ctx.sample_position == 0 {
                        ch[0] = 0.5;
                    }
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _: &[u8]) -> Result<(), ai_daw_plugin_api::PluginError> {
                Ok(())
            }
        }

        struct LatentDelay(StereoDelayLine);
        impl Plugin for LatentDelay {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.latent".into(),
                    name: "Latent".into(),
                    kind: PluginKind::Effect,
                    io: IoLayout {
                        inputs: 2,
                        outputs: 2,
                    },
                    capabilities: ai_daw_plugin_api::PluginCapabilities::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _: &ParamId, _: f32) {}
            fn prepare(&mut self, _: f64, _: usize) {
                self.0 = StereoDelayLine::new(16);
            }
            fn reset(&mut self) {
                self.0.reset();
            }
            fn latency_samples(&self) -> usize {
                16
            }
            fn process(
                &mut self,
                _: &ProcessContext,
                audio: &mut [&mut [f32]],
                _: &[TimedMidiEvent],
            ) {
                let (l, r) = audio.split_at_mut(1);
                for (sl, sr) in l[0].iter_mut().zip(r[0].iter_mut()) {
                    let (dl, dr) = self.0.process_sample(*sl, *sr);
                    *sl = dl;
                    *sr = dr;
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _: &[u8]) -> Result<(), ai_daw_plugin_api::PluginError> {
                Ok(())
            }
        }

        let mut registry = PluginRegistry::new();
        registry.register("test.imp", |_, _| Box::new(Impulse));
        registry.register("test.latent", |_, _| Box::new(LatentDelay(StereoDelayLine::new(16))));

        let mut p = Project::new("pdc");
        p.transport.tempo = 120.0;
        let mk_track = |id: u64, effects: Vec<PluginInstance>| Track {
            meta: None,
            output: None,
            id: TrackId(id),
            name: format!("T{id}"),
            instrument: Some(PluginInstance::new("test.imp")),
            effects,
            clips: vec![],
            mixer: Default::default(),
            sends: vec![],
            automation: vec![],
        };
        p.tracks
            .push(mk_track(1, vec![PluginInstance::new("test.latent")]));
        p.tracks.push(mk_track(2, vec![]));

        let schedule = ScheduledEvents::from_project(&p, 48_000.0);
        let mut player = Player::new(schedule, &registry, 48_000.0, 64);
        player.apply_command(TransportCommand::Play);
        let mut out = vec![0.0f32; 128];
        player.process_block(&mut out, 64);

        // Both impulses must land on sample frame 16 (sum = 1.0), with zero before or after!
        assert!((out[16 * 2] - 1.0).abs() < 1e-5, "frame 16 got {}", out[16 * 2]);
        assert_eq!(out[0], 0.0, "frame 0 must be zero thanks to PDC");
    }

    #[test]
    fn pan_laws_and_per_sample_gain_smoothing_work() {
        use crate::model::PanLaw;

        assert_eq!(pan_gains(0.0, PanLaw::Linear), (1.0, 1.0));
        let (l3, r3) = pan_gains(0.0, PanLaw::EqualPower3db);
        assert!((l3 - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        assert!((r3 - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        let (l45, _) = pan_gains(0.0, PanLaw::EqualPower45db);
        assert!((l45 - (0.5 * std::f32::consts::FRAC_1_SQRT_2).sqrt()).abs() < 1e-5);
        let (l0, _) = pan_gains(0.0, PanLaw::EqualPower0db);
        assert!((l0 - 1.0).abs() < 1e-5);

        struct Unity;
        impl Plugin for Unity {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "test.unity".into(),
                    name: "Unity".into(),
                    kind: PluginKind::Instrument,
                    io: IoLayout {
                        inputs: 0,
                        outputs: 2,
                    },
                    capabilities: ai_daw_plugin_api::PluginCapabilities::default(),
                }
            }
            fn params(&self) -> Vec<ParamInfo> {
                Vec::new()
            }
            fn get_param(&self, _: &ParamId) -> Option<f32> {
                None
            }
            fn set_param(&mut self, _: &ParamId, _: f32) {}
            fn prepare(&mut self, _: f64, _: usize) {}
            fn reset(&mut self) {}
            fn process(
                &mut self,
                _: &ProcessContext,
                audio: &mut [&mut [f32]],
                _: &[TimedMidiEvent],
            ) {
                for ch in audio.iter_mut() {
                    ch.fill(1.0);
                }
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _: &[u8]) -> Result<(), ai_daw_plugin_api::PluginError> {
                Ok(())
            }
        }

        let mut registry = PluginRegistry::new();
        registry.register("test.unity", |_, _| Box::new(Unity));
        let mut p = Project::new("smooth");
        p.transport.tempo = 120.0;
        p.tracks.push(Track {
            meta: None,
            output: None,
            id: TrackId(1),
            name: "T".into(),
            instrument: Some(PluginInstance::new("test.unity")),
            effects: vec![],
            clips: vec![],
            mixer: MixerChannel {
                gain_db: MixerChannel::MIN_GAIN_DB,
                ..Default::default()
            },
            sends: vec![],
            automation: vec![],
        });
        let mut player = Player::new(ScheduledEvents::from_project(&p, 48_000.0), &registry, 48_000.0, 256);
        player.apply_command(TransportCommand::Play);
        // Jump from -inf (0.0) to 0 dB (1.0) mid-playback without seek: must ramp gradually, not jump to 1.0 on frame 0
        player.apply_command(TransportCommand::SetTrackMix {
            track: TrackId(1),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
        });
        let mut out = vec![0.0f32; 512];
        player.process_block(&mut out, 256);
        assert!(out[0] < 0.05 && out[0] > 0.0, "sample 0 should ramp smoothly, got {}", out[0]);
        assert!(out[255 * 2] > 0.9, "end of 256-sample (~5.3ms) block should be near unity, got {}", out[255 * 2]);
    }
}
