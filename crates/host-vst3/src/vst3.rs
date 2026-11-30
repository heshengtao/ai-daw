//! VST3 后端：用 `vst3-host` 托管 VST3 实例，适配成本项目的 [`Plugin`] trait。
//!
//! 为什么不用 truce-rack 的 VST3 后端：它把音频总线排列写死成「1 立体声输入 + 1 立体声输出」
//! 并丢弃 `setBusArrangements` 的失败，且没有实现 `IComponentHandler`——实测没有音频输入总线的
//! 音源（如 KR-106）会静音。`vst3-host` 能正确托管这类音源（实测峰值 1.21 vs 0）。

use std::sync::{Arc, Mutex};

use ai_daw_plugin_api::{
    cents_to_note_expression, cents_to_pitch_bend, IoLayout, MidiEvent as HostEvent,
    NoteExpressionKind, NoteExpressionSupport, ParamId, ParamInfo, Plugin, PluginCapabilities,
    PluginDescriptor, PluginError, PluginKind, ProcessContext, TimedMidiEvent,
};
use vst3_host::midi::{MidiChannel, MidiEvent as Vst3Midi, NoteExpressionType};
use vst3_host::plugin::PluginInfo;
use vst3_host::{AudioBuffers, NoteId};

/// 引擎侧恒为立体声（`Player` 每轨固定送左右两条平面缓冲）。
const ENGINE_CHANNELS: usize = 2;

/// 同时跟踪的逐音 NoteId 上界（复音数远低于此；满了就退回通道弯音）。
const MAX_PENDING_NOTE_IDS: usize = 128;

/// 编辑器句柄：与音频线程**共享同一个实例**。
///
/// 原生编辑器必须附着在正在发声的那个实例上，所以这里用 `Arc<Mutex<..>>` 把所有权拆开：
/// 音频线程按块加锁处理，界面线程按需加锁开窗/查询。
///
/// 外层这层壳不是为了包装，而是为了 **`Drop`**：最后一个引用被释放时，实例要回到
/// **创建它的那条插件线程**上销毁。Kontakt 8（Qt）在别的线程析构会 `QObject::~QObject:
/// Timers cannot be stopped from another thread` 然后整个进程崩掉——而宿主的播放器是在
/// 音频线程重建、顺手把旧实例 drop 在那里的。见 [`crate::plugin_thread::release_on`]。
#[derive(Clone)]
pub struct Vst3EditorHandle {
    inner: Arc<Mutex<vst3_host::Plugin>>,
    /// 创建这个实例的模块（据此把销毁派发回那条线程）；拿不到就是 `None`（就地释放）。
    module: Option<std::path::PathBuf>,
}

impl std::ops::Deref for Vst3EditorHandle {
    type Target = Arc<Mutex<vst3_host::Plugin>>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Vst3EditorHandle {
    /// 接管一个刚加载好的实例。
    pub fn new(plugin: vst3_host::Plugin) -> Self {
        let module = Some(plugin.info().path.clone());
        Self {
            inner: Arc::new(Mutex::new(plugin)),
            module,
        }
    }

    /// 裸共享指针：`vst3_host::PluginWindow` 只认这个类型。
    pub fn shared(&self) -> Arc<Mutex<vst3_host::Plugin>> {
        Arc::clone(&self.inner)
    }
}

impl Drop for Vst3EditorHandle {
    fn drop(&mut self) {
        // 还有别人拿着：由最后一个负责派发，这里什么也不做。
        if Arc::strong_count(&self.inner) != 1 {
            return;
        }
        if let Some(module) = &self.module {
            // 投递成功时，最后一个引用会在这条模块线程上被 drop；失败就落回这里释放。
            if crate::plugin_thread::release_on(module, Arc::clone(&self.inner)) {
                return;
            }
        }
    }
}

struct ParamMeta {
    rack_id: u32,
    id: ParamId,
    name: String,
    /// 插件自报的**归一化**默认值。
    ///
    /// 必须传下去：界面上的「恢复默认参数」就是把它整组写回。早先这里被硬写成 0.0，
    /// 于是对 VST3 点一下「恢复默认」＝把**所有**参数清零，乐器当场哑掉
    /// （CLAP 那边一直报的是真实默认值，所以只有 VST3 出事）。
    default: f32,
    automatable: bool,
}

/// 一个被托管的 VST3 实例。
pub struct Vst3HostedPlugin {
    inner: Vst3EditorHandle,
    id: String,
    name: String,
    kind: PluginKind,
    io: IoLayout,
    capabilities: PluginCapabilities,
    params: Vec<ParamMeta>,
    sample_rate: f64,
    block_size: usize,
    started: bool,
    buffers: AudioBuffers,
    pending_param_changes: Vec<(ParamId, f32)>,
    /// 处理音频失败只记一次日志：隔离模式下插件崩了会**每块**都返回错误，不能刷屏。
    process_error_logged: bool,
    /// 正在发声的 NoteId（通道 + 音高 → 最近一次 NoteOn）。用于把逐音表达定位到具体声部。
    ///
    /// 容量在构造时预留；`process` 里绝不扩容（音频线程不分配）。
    note_ids: Vec<(u8, u8, NoteId)>,
    /// 通道弯音范围（半音）。
    pitch_bend_range: f32,
}

impl Vst3HostedPlugin {
    /// 从已加载的 `vst3-host` 插件构造适配器。
    pub fn from_loaded(id: String, plugin: vst3_host::Plugin) -> Self {
        let info = plugin.info().clone();
        // VST3 的类别字符串形如 `"Instrument|Synth"` / `"Fx"`。
        let kind = if info.category.contains("Instrument") {
            PluginKind::Instrument
        } else {
            PluginKind::Effect
        };
        let inputs = if kind == PluginKind::Effect {
            ENGINE_CHANNELS
        } else {
            0
        };
        let io = IoLayout {
            inputs: inputs as u16,
            outputs: ENGINE_CHANNELS as u16,
        };
        // 逐音表达维度由插件自己声明（INoteExpressionController）。
        let note_expression = plugin
            .note_expressions()
            .map(|list| note_expression_support(&list))
            .unwrap_or_default();
        let capabilities = PluginCapabilities {
            midi_input: kind == PluginKind::Instrument,
            has_editor: info.has_gui,
            channel_pitch_bend: kind == PluginKind::Instrument,
            // VST3 原生有 kPolyPressureEvent；通道触后走 kAfterTouch legacy CC，
            // 需要插件实现 IMidiMapping，送得到但不保证响应。
            channel_pressure: true,
            poly_pressure: true,
            program_change: true,
            // VST3 note id / note expression 让每颗音都能独立寻址。
            per_note_channel: true,
            note_expression,
        };

        let params = plugin
            .get_parameters()
            .unwrap_or_default()
            .into_iter()
            .map(|p| ParamMeta {
                rack_id: p.id,
                id: ParamId(p.id.to_string()),
                name: p.name,
                default: p.default as f32,
                automatable: p.can_automate,
            })
            .collect();

        // 实例是按 `vst3-host` 的默认配置（44100 Hz）加载的，**不是**我们想要的采样率。
        // 这里记下插件**真实**的配置：`prepare` 靠它判断要不要 `reconfigure`。
        // 写死 48000 会出事——设备/导出正好是 48000 时，`prepare` 会以为「没变」而跳过重配，
        // 插件就永远按 44100 走。
        let loaded_rate = plugin.sample_rate();
        let loaded_block = plugin.block_size();

        Vst3HostedPlugin {
            inner: Vst3EditorHandle::new(plugin),
            id,
            name: info.name,
            kind,
            io,
            capabilities,
            params,
            sample_rate: loaded_rate,
            block_size: loaded_block,
            started: false,
            buffers: AudioBuffers::new(inputs, ENGINE_CHANNELS, loaded_block, loaded_rate),
            pending_param_changes: Vec::new(),
            process_error_logged: false,
            note_ids: Vec::with_capacity(MAX_PENDING_NOTE_IDS),
            pitch_bend_range: 2.0,
        }
    }

    /// 给界面用的编辑器句柄（与音频线程共享同一实例）。
    pub fn editor_handle(&self) -> Vst3EditorHandle {
        self.inner.clone()
    }

    /// 是否自带原生编辑器。
    pub fn has_editor(&self) -> bool {
        self.inner.lock().map(|p| p.has_editor()).unwrap_or(false)
    }

    /// 原生编辑器尺寸（尚无视图时返回 `None`）。
    pub fn editor_size(&mut self) -> Option<(u32, u32)> {
        let plugin = self.inner.lock().ok()?;
        plugin
            .get_editor_size()
            .ok()
            .filter(|(w, h)| *w > 0 && *h > 0)
            .map(|(w, h)| (w as u32, h as u32))
    }
}

impl Plugin for Vst3HostedPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            io: self.io,
            capabilities: self.capabilities,
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        // vst3-host 的参数一律是归一化值（0..=1）。
        self.params
            .iter()
            .map(|p| ParamInfo {
                id: p.id.clone(),
                name: p.name.clone(),
                min: 0.0,
                max: 1.0,
                default: p.default,
                automatable: p.automatable,
            })
            .collect()
    }

    fn get_param(&self, id: &ParamId) -> Option<f32> {
        let meta = self.params.iter().find(|p| &p.id == id)?;
        let plugin = self.inner.lock().ok()?;
        plugin.get_parameter(meta.rack_id).ok().map(|v| v as f32)
    }

    fn set_param(&mut self, id: &ParamId, value: f32) {
        if let Some(meta) = self.params.iter().find(|p| &p.id == id) {
            if let Ok(mut plugin) = self.inner.lock() {
                let _ = plugin.set_parameter(meta.rack_id, value as f64);
            }
        }
    }

    fn prepare(&mut self, sample_rate: f64, block_size: usize) {
        // 实例可能是**复用**来的（重建 Player 时从旧播放器搬过来）：它可能已在处理。
        // 配置没变时 `start_processing` 是幂等的，不必重来；变了才先停、重配、再起。
        let block_size = block_size.max(1);
        let reconfigure = self.sample_rate != sample_rate || self.block_size != block_size;
        let was_started = self.started;
        self.sample_rate = sample_rate;
        self.block_size = block_size;
        let inputs = self.io.inputs as usize;
        self.buffers = AudioBuffers::new(inputs, ENGINE_CHANNELS, block_size, sample_rate);
        self.started = match self.inner.lock() {
            Ok(mut plugin) => {
                if reconfigure {
                    if was_started {
                        let _ = plugin.stop_processing();
                    }
                    // 重配会让插件丢弃声部，旧的 NoteId 不再有效。
                    self.note_ids.clear();
                    // **必须**把真实采样率交给插件。实例是加载时按 `vst3-host` 的默认 44100
                    // 配置的，不 `reconfigure` 就等于告诉插件「你在 44100 上跑」：它内部所有
                    // 采样率相关的计算（振荡器相位、包络/LFO 时间、延迟线）都按 44100 走，
                    // 而宿主按设备采样率消费它的样本——音高与速度整体被拉伸
                    // 设备采样率/44100 倍。48000 的设备上正好 **+146.6 音分（≈一个半音，
                    // 听上去像「高了一个大二度」）且快 8.8%**，且只影响 VST3：
                    // CLAP 与 AU 后端都在激活时把采样率告诉了插件。
                    if let Err(err) = plugin.reconfigure(sample_rate, block_size) {
                        eprintln!("VST3 重配采样率失败（{}）：{err}", self.id);
                    }
                }
                plugin.start_processing().is_ok()
            }
            Err(_) => false,
        };
    }

    fn set_pitch_bend_range(&mut self, semitones: f32) {
        self.pitch_bend_range = if semitones.is_finite() && semitones > 0.0 {
            semitones.clamp(0.01, 24.0)
        } else {
            2.0
        };
    }

    fn reset(&mut self) {
        // 只做「丢弃悬挂声部」这一件事：`midi_panic()` 就是全音符关（all-notes-off）。
        //
        // **绝不能在这里 stop/start_processing**，两个原因都是实测踩过的：
        // - `start_processing()` 一旦失败，`started` 就永久为 false，这个乐器此后**再不出声**
        //   （错误还被 `let _` 吞掉）。表现出来正是「按一下播放有声音、停了再按就没声音了」。
        // - 它要拿实例锁，而**开插件界面时主线程会长时间持锁**；实时线程在这儿干等会卡住。
        //   隔壁 CLAP 后端早先就是这套写法而中招，`clap.rs::reset` 里留着那段记录。
        //
        // 所以用 `try_lock`：拿不到就这一块先不清（下一块再来），绝不阻塞实时线程。
        let Ok(mut plugin) = self.inner.try_lock() else {
            return;
        };
        self.note_ids.clear();
        let _ = plugin.midi_panic();
    }

    fn process(
        &mut self,
        _ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        events: &[TimedMidiEvent],
    ) {
        let frames = audio.first().map_or(0, |c| c.len());
        if !self.started || frames == 0 || audio.len() < ENGINE_CHANNELS {
            return;
        }

        // 界面线程可能正持有实例（开原生窗口、查询尺寸）：这一块先静音，下一块继续。
        let Ok(mut plugin) = self.inner.try_lock() else {
            return;
        };

        // 先把本块事件排进队列（`send_midi_event_at` 作用于「下一个处理块」）。
        let last = frames.saturating_sub(1);
        let per_note_pitch = self.capabilities.per_note_pitch();
        let per_note_volume = self.capabilities.per_note_volume();
        // 只要插件支持任意 note-expression 维度，就需要 NoteId 来定位声部
        //（Volume 表达同样依赖它，不只是 Tuning）。
        let note_expressions = self.capabilities.note_expression;
        let use_note_ids = note_expressions.volume
            || note_expressions.pan
            || note_expressions.tuning
            || note_expressions.vibrato
            || note_expressions.expression
            || note_expressions.brightness;
        for e in events {
            let offset = (e.frame as usize).min(last) as i32;
            let ch = e.channel & 0x0F;
            let channel = MidiChannel::from_index(ch).unwrap_or(MidiChannel::Ch1);
            match e.event {
                HostEvent::NoteOn { note, velocity } => {
                    if use_note_ids && self.note_ids.len() < MAX_PENDING_NOTE_IDS {
                        match plugin.note_on_at(channel, note, velocity, offset) {
                            Ok(id) => self.note_ids.push((ch, note, id)),
                            // 插件拒绝：退回普通 NoteOn，至少不丢音。
                            Err(_) => {
                                let _ = plugin.send_midi_event_at(
                                    Vst3Midi::NoteOn {
                                        channel,
                                        note,
                                        velocity,
                                    },
                                    offset,
                                );
                            }
                        }
                    } else {
                        let _ = plugin.send_midi_event_at(
                            Vst3Midi::NoteOn {
                                channel,
                                note,
                                velocity,
                            },
                            offset,
                        );
                    }
                }
                HostEvent::NoteOff { note } => {
                    if use_note_ids {
                        if let Some(index) = self
                            .note_ids
                            .iter()
                            .rposition(|(c, n, _)| *c == ch && *n == note)
                        {
                            let (_, _, id) = self.note_ids.swap_remove(index);
                            let _ = plugin.note_off_at(id, offset);
                            continue;
                        }
                    }
                    let _ = plugin.send_midi_event_at(
                        Vst3Midi::NoteOff {
                            channel,
                            note,
                            velocity: 0,
                        },
                        offset,
                    );
                }
                HostEvent::PitchBend { cents } => {
                    let value = cents_to_pitch_bend(cents, self.pitch_bend_range);
                    let _ =
                        plugin.send_midi_event_at(Vst3Midi::PitchBend { channel, value }, offset);
                }
                HostEvent::NotePitch { note, cents } => {
                    if per_note_pitch {
                        if let Some((_, _, id)) = self
                            .note_ids
                            .iter()
                            .rev()
                            .find(|(c, n, _)| *c == ch && *n == note)
                        {
                            let value = cents_to_note_expression(cents, self.pitch_bend_range);
                            let _ = plugin.send_note_expression_at(
                                *id,
                                NoteExpressionType::Tuning,
                                value,
                                offset,
                            );
                            continue;
                        }
                    }
                    // 插件不支持逐音 / 音符已经结束：退化成通道弯音。
                    let value = cents_to_pitch_bend(cents, self.pitch_bend_range);
                    let _ =
                        plugin.send_midi_event_at(Vst3Midi::PitchBend { channel, value }, offset);
                }
                HostEvent::ControlChange { controller, value } => {
                    let _ = plugin.send_midi_event_at(
                        Vst3Midi::ControlChange {
                            channel,
                            controller,
                            value,
                        },
                        offset,
                    );
                }
                HostEvent::ChannelPressure { value } => {
                    let _ = plugin.send_midi_event_at(
                        Vst3Midi::ChannelAftertouch {
                            channel,
                            pressure: value.min(127),
                        },
                        offset,
                    );
                }
                HostEvent::PolyPressure { note, value } => {
                    let _ = plugin.send_midi_event_at(
                        Vst3Midi::PolyAftertouch {
                            channel,
                            note,
                            pressure: value.min(127),
                        },
                        offset,
                    );
                }
                HostEvent::ProgramChange { program } => {
                    let _ = plugin.send_midi_event_at(
                        Vst3Midi::ProgramChange {
                            channel,
                            program: program.min(127),
                        },
                        offset,
                    );
                }
                HostEvent::NoteExpression { note, kind, value } => {
                    let Some((_, _, id)) = self
                        .note_ids
                        .iter()
                        .rev()
                        .find(|(c, n, _)| *c == ch && *n == note)
                    else {
                        continue;
                    };
                    let id = *id;
                    let value = f64::from(value.clamp(0.0, 1.0));
                    let _ = plugin.send_note_expression_at(
                        id,
                        note_expression_type(kind),
                        value,
                        offset,
                    );
                }
                // 插件支持逐音音量时走 Volume note expression；否则 Player 已把它折进力度。
                HostEvent::NoteVolume { note, value } => {
                    if !per_note_volume {
                        continue;
                    }
                    let Some((_, _, id)) = self
                        .note_ids
                        .iter()
                        .rev()
                        .find(|(c, n, _)| *c == ch && *n == note)
                    else {
                        continue;
                    };
                    let _ = plugin.send_note_expression_at(
                        *id,
                        NoteExpressionType::Volume,
                        f64::from(value.min(127)) / 127.0,
                        offset,
                    );
                }
            }
        }

        // 效果器：把上游信号拷进输入平面。
        let inputs = self.io.inputs as usize;
        for i in 0..inputs.min(self.buffers.inputs.len()) {
            let n = frames.min(self.buffers.inputs[i].len());
            self.buffers.inputs[i][..n].copy_from_slice(&audio[i][..n]);
        }

        // 块大小可能小于 prepare 时的上界——按本块帧数直接处理。
        if self.buffers.block_size != frames || self.buffers.outputs[0].len() != frames {
            self.buffers.block_size = frames;
            for ch in self.buffers.inputs.iter_mut() {
                ch.resize(frames, 0.0);
            }
            for ch in self.buffers.outputs.iter_mut() {
                ch.resize(frames, 0.0);
            }
        }
        for ch in self.buffers.outputs.iter_mut() {
            ch.fill(0.0);
        }

        if let Err(err) = plugin.process_audio(&mut self.buffers) {
            // 隔离模式下这是插件子进程崩溃后的固定结果；记一次就够，别每个块刷一行。
            if !self.process_error_logged {
                self.process_error_logged = true;
                eprintln!(
                    "VST3 插件「{}」处理音频失败，该轨道后续输出静音：{err}",
                    self.id
                );
            }
            for ch in audio.iter_mut() {
                ch[..frames].fill(0.0);
            }
            return;
        }

        for i in 0..ENGINE_CHANNELS {
            let n = frames.min(self.buffers.outputs[i].len());
            audio[i][..n].copy_from_slice(&self.buffers.outputs[i][..n]);
        }

        // 收集插件界面产生的参数变化。
        self.pending_param_changes.clear();
        for (raw_id, value) in plugin.get_parameter_changes() {
            if let Some(meta) = self.params.iter().find(|p| p.rack_id == raw_id) {
                self.pending_param_changes
                    .push((meta.id.clone(), value as f32));
            }
        }
    }

    fn save_state(&self) -> Vec<u8> {
        match self.inner.lock() {
            Ok(plugin) => plugin.save_state().unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), PluginError> {
        let mut plugin = self
            .inner
            .lock()
            .map_err(|_| PluginError::InvalidState("插件实例锁中毒".into()))?;
        plugin
            .load_state(state)
            .map_err(|e| PluginError::InvalidState(e.to_string()))
    }

    fn take_param_changes(&mut self) -> Vec<(ParamId, f32)> {
        std::mem::take(&mut self.pending_param_changes)
    }
}

/// VST3 元数据 → 本项目的分类。
pub fn kind_of(info: &PluginInfo) -> PluginKind {
    if info.category.contains("Instrument") {
        PluginKind::Instrument
    } else {
        PluginKind::Effect
    }
}

/// 把插件自述的逐音表达维度折成能力位。
fn note_expression_support(list: &[vst3_host::midi::NoteExpressionInfo]) -> NoteExpressionSupport {
    let mut support = NoteExpressionSupport::default();
    for item in list {
        match item.kind {
            NoteExpressionType::Volume => support.volume = true,
            NoteExpressionType::Pan => support.pan = true,
            NoteExpressionType::Tuning => support.tuning = true,
            NoteExpressionType::Vibrato => support.vibrato = true,
            NoteExpressionType::Expression => support.expression = true,
            NoteExpressionType::Brightness => support.brightness = true,
            // 自定义维度没有通用语义，能力位不猜。
            NoteExpressionType::Custom(_) => {}
            // 枚举是 `#[non_exhaustive]`：未来新增维度按「不支持」处理。
            _ => {}
        }
    }
    support
}

/// 本项目的表达维度 → VST3 维度。
fn note_expression_type(kind: NoteExpressionKind) -> NoteExpressionType {
    match kind {
        NoteExpressionKind::Pan => NoteExpressionType::Pan,
        NoteExpressionKind::Tuning => NoteExpressionType::Tuning,
        NoteExpressionKind::Vibrato => NoteExpressionType::Vibrato,
        NoteExpressionKind::Expression => NoteExpressionType::Expression,
        NoteExpressionKind::Brightness => NoteExpressionType::Brightness,
        NoteExpressionKind::Custom(id) => NoteExpressionType::Custom(id),
    }
}
