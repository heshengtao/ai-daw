//! VST3 后端：用 `vst3-host` 托管 VST3 实例，适配成本项目的 [`Plugin`] trait。
//!
//! 为什么不用 truce-rack 的 VST3 后端：它把音频总线排列写死成「1 立体声输入 + 1 立体声输出」
//! 并丢弃 `setBusArrangements` 的失败，且没有实现 `IComponentHandler`——实测没有音频输入总线的
//! 音源（如 KR-106）会静音。`vst3-host` 能正确托管这类音源（实测峰值 1.21 vs 0）。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ai_daw_plugin_api::{
    cents_to_pitch_bend, cents_to_vst3_tuning, FactoryPreset, IoLayout, MidiEvent as HostEvent,
    NoteExpressionKind, NoteExpressionSupport, ParamId, ParamInfo, Plugin, PluginCapabilities,
    PluginDescriptor, PluginError, PluginKind, ProcessContext, TimedMidiEvent,
};
use vst3_host::audio::{BusAudioBuffers, BusDirection, MediaType};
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
    params: Arc<Vec<ParamMeta>>,
    presets: Arc<Vec<(FactoryPreset, Vst3PresetTarget)>>,
}

#[derive(Clone, Copy)]
struct Vst3PresetTarget {
    unit_id: i32,
    program_index: i32,
}

impl std::ops::Deref for Vst3EditorHandle {
    type Target = Arc<Mutex<vst3_host::Plugin>>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Vst3EditorHandle {
    /// 接管一个刚加载好的实例（按插件路径作为模块线程键）。
    pub fn new(plugin: vst3_host::Plugin) -> Self {
        let module = Some(plugin.info().path.clone());
        Self::new_with_module(plugin, module)
    }

    /// 接管一个刚加载好的实例，并显式指定它所属的模块线程（隔离模式传 `None`）。
    pub fn new_with_module(
        plugin: vst3_host::Plugin,
        module: Option<std::path::PathBuf>,
    ) -> Self {
        Self::with_meta(plugin, Arc::new(Vec::new()), Arc::new(Vec::new()), module)
    }

    /// 接管一个刚加载好的实例，连同宿主侧缓存的参数表 / 出厂预设表。
    fn with_meta(
        plugin: vst3_host::Plugin,
        params: Arc<Vec<ParamMeta>>,
        presets: Arc<Vec<(FactoryPreset, Vst3PresetTarget)>>,
        module: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(plugin)),
            module,
            params,
            presets,
        }
    }

    /// 裸共享指针：`vst3_host::PluginWindow` 只认这个类型。
    pub fn shared(&self) -> Arc<Mutex<vst3_host::Plugin>> {
        Arc::clone(&self.inner)
    }

    /// 创建这个实例的模块路径（隔离模式为 `None`）。
    pub fn module(&self) -> Option<&std::path::Path> {
        self.module.as_deref()
    }

    /// 格式化参数显示值（委托插件控制器）。
    pub fn format_param(&self, id: &ParamId, value: f32) -> Option<String> {
        let meta = self.params.iter().find(|p| &p.id == id)?;
        let plugin = crate::editor::lock_vst3(self, std::time::Duration::from_millis(200))?;
        plugin.format_parameter(meta.rack_id, f64::from(value)).ok()
    }

    /// 枚举插件自报的出厂预设。
    pub fn factory_presets(&self) -> Vec<FactoryPreset> {
        self.presets.iter().map(|(p, _)| p.clone()).collect()
    }

    /// 加载出厂预设（通过 IUnitInfo Program Change）。
    pub fn load_factory_preset(&self, index: usize) -> Result<(), crate::error::HostError> {
        let (_, target) = self.presets.get(index).ok_or_else(|| {
            crate::error::HostError::Editor(format!("预设序号 {index} 超出范围"))
        })?;
        let mut plugin = crate::editor::lock_vst3(self, std::time::Duration::from_millis(800))
            .ok_or_else(|| crate::error::HostError::Editor("VST3 实例正忙，无法加载预设".into()))?;
        plugin
            .select_program(target.unit_id, target.program_index)
            .map_err(|e| crate::error::HostError::Editor(e.to_string()))
    }

    /// 恢复插件二进制状态（在模块专用线程上调用 `load_state`）。
    pub fn load_state(&self, state: &[u8]) -> Result<(), crate::error::HostError> {
        let shared = Arc::clone(&self.inner);
        let bytes = state.to_vec();
        let work = move || -> Result<(), crate::error::HostError> {
            let mut plugin = shared
                .lock()
                .map_err(|_| crate::error::HostError::Editor("VST3 实例锁中毒".into()))?;
            plugin
                .load_state(&bytes)
                .map_err(|e| crate::error::HostError::Editor(e.to_string()))
        };
        match self.module.as_deref() {
            Some(module) => {
                crate::plugin_thread::run_on(module, crate::plugin_thread::LOAD_TIMEOUT, work)
                    .map_err(|e| crate::error::HostError::Editor(e.to_string()))?
            }
            None => work(),
        }
    }

    /// 读取所有参数当前值。
    pub fn read_params(&self) -> BTreeMap<String, f32> {
        let Some(plugin) = crate::editor::lock_vst3(self, std::time::Duration::from_millis(500))
        else {
            return BTreeMap::new();
        };
        let mut out = BTreeMap::new();
        for meta in self.params.iter() {
            if let Ok(v) = plugin.get_parameter(meta.rack_id) {
                out.insert(meta.id.0.clone(), v as f32);
            }
        }
        out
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
    unit: Option<String>,
    step_count: Option<u32>,
    is_bypass: bool,
}

/// 一个被托管的 VST3 实例。
pub struct Vst3HostedPlugin {
    inner: Vst3EditorHandle,
    id: String,
    name: String,
    kind: PluginKind,
    io: IoLayout,
    capabilities: PluginCapabilities,
    params: Arc<Vec<ParamMeta>>,
    presets: Arc<Vec<(FactoryPreset, Vst3PresetTarget)>>,
    sample_rate: f64,
    block_size: usize,
    started: bool,
    buffers: AudioBuffers,
    /// 支持第二音频输入总线（侧链）时的多总线缓冲与通道数（0 = 无侧链）。
    bus_buffers: Option<BusAudioBuffers>,
    sidechain_ch: u8,
    pending_param_changes: Vec<(ParamId, f32)>,
    /// 处理音频失败只记一次日志：隔离模式下插件崩了会**每块**都返回错误，不能刷屏。
    process_error_logged: bool,
    /// 正在发声的 NoteId（通道 + 音高 → 最近一次 NoteOn）。用于把逐音表达定位到具体声部。
    ///
    /// 容量在构造时预留；`process` 里绝不扩容（音频线程不分配）。
    note_ids: Vec<(u8, u8, NoteId)>,
    /// 通道弯音范围（半音）。
    pitch_bend_range: f32,
    /// 插件处理延迟（采样数，来自 `IPlugin::latency_samples`，在构造/重配时更新）。
    latency: usize,
    /// 传输状态缓存：避免进程隔离下每块重复 IPC。
    last_tempo: Option<f64>,
    last_time_sig: Option<(u8, u8)>,
    last_playing: Option<bool>,
    expected_next_sample: Option<i64>,
}

impl Vst3HostedPlugin {
    /// 从已加载的 `vst3-host` 插件构造适配器。
    pub fn from_loaded(id: String, plugin: vst3_host::Plugin) -> Self {
        let module = Some(plugin.info().path.clone());
        Self::from_loaded_with_module(id, plugin, module)
    }

    /// 从已加载的 `vst3-host` 插件构造适配器，并指定所属模块线程（隔离模式传 `None`）。
    pub fn from_loaded_with_module(
        id: String,
        plugin: vst3_host::Plugin,
        module: Option<std::path::PathBuf>,
    ) -> Self {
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

        let params: Arc<Vec<ParamMeta>> = Arc::new(
            plugin
                .get_parameters()
                .unwrap_or_default()
                .into_iter()
                .map(|p| ParamMeta {
                    rack_id: p.id,
                    id: ParamId(p.id.to_string()),
                    name: p.name,
                    default: p.default as f32,
                    automatable: p.can_automate,
                    unit: (!p.unit.is_empty()).then_some(p.unit),
                    step_count: (p.step_count > 0).then_some(p.step_count as u32),
                    is_bypass: p.is_bypass,
                })
                .collect(),
        );
        let mut preset_entries = Vec::new();
        for unit in plugin.get_units().unwrap_or_default() {
            for (prog_idx, prog_name) in unit.programs.into_iter().enumerate() {
                let index = preset_entries.len();
                preset_entries.push((
                    FactoryPreset {
                        index,
                        unit_id: unit.id,
                        name: prog_name,
                        location: None,
                        load_key: None,
                    },
                    Vst3PresetTarget {
                        unit_id: unit.id,
                        program_index: prog_idx as i32,
                    },
                ));
            }
        }
        let presets = Arc::new(preset_entries);

        // 实例是按 `vst3-host` 的默认配置（44100 Hz）加载的，**不是**我们想要的采样率。
        // 这里记下插件**真实**的配置：`prepare` 靠它判断要不要 `reconfigure`。
        // 写死 48000 会出事——设备/导出正好是 48000 时，`prepare` 会以为「没变」而跳过重配，
        // 插件就永远按 44100 走。
        let loaded_rate = plugin.sample_rate();
        let loaded_block = plugin.block_size();
        let latency = plugin.latency_samples() as usize;
        let sidechain_ch = if kind == PluginKind::Effect {
            plugin
                .bus_arrangements()
                .ok()
                .and_then(|arr| arr.inputs.get(1).map(|sp| sp.channel_count().min(2) as u8))
                .unwrap_or(0)
        } else {
            0
        };

        Vst3HostedPlugin {
            inner: Vst3EditorHandle::with_meta(
                plugin,
                Arc::clone(&params),
                Arc::clone(&presets),
                module,
            ),
            id,
            name: info.name,
            kind,
            io,
            capabilities,
            params,
            presets,
            sample_rate: loaded_rate,
            block_size: loaded_block,
            started: false,
            buffers: AudioBuffers::new(inputs, ENGINE_CHANNELS, loaded_block, loaded_rate),
            bus_buffers: None,
            sidechain_ch,
            pending_param_changes: Vec::new(),
            process_error_logged: false,
            note_ids: Vec::with_capacity(MAX_PENDING_NOTE_IDS),
            pitch_bend_range: 2.0,
            latency,
            last_tempo: None,
            last_time_sig: None,
            last_playing: None,
            expected_next_sample: None,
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
                unit: p.unit.clone(),
                step_count: p.step_count,
                is_bypass: p.is_bypass,
                ..ParamInfo::basic(
                    p.id.clone(),
                    p.name.clone(),
                    0.0,
                    1.0,
                    p.default,
                    p.automatable,
                )
            })
            .collect()
    }

    fn format_param(&self, id: &ParamId, value: f32) -> Option<String> {
        let meta = self.params.iter().find(|p| &p.id == id)?;
        let plugin = self.inner.lock().ok()?;
        plugin.format_parameter(meta.rack_id, f64::from(value)).ok()
    }

    fn factory_presets(&self) -> Vec<FactoryPreset> {
        self.presets.iter().map(|(p, _)| p.clone()).collect()
    }

    fn load_factory_preset(&mut self, index: usize) -> Result<(), PluginError> {
        let (_, target) = self.presets.get(index).ok_or_else(|| {
            PluginError::OperationFailed(format!("预设序号 {index} 超出范围"))
        })?;
        let mut plugin = self
            .inner
            .lock()
            .map_err(|_| PluginError::InvalidState("插件实例锁中毒".into()))?;
        plugin
            .select_program(target.unit_id, target.program_index)
            .map_err(|e| PluginError::OperationFailed(e.to_string()))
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
        // 实例可能是**复用**来的（重建 Player 时从旧播放器搬过来）：配置没变且已在处理时
        // 直接返回，避免在重建播放器时对每个活实例锁互斥锁或跨线程派发。
        let block_size = block_size.max(1);
        let reconfigure = self.sample_rate != sample_rate || self.block_size != block_size;
        if !reconfigure && self.started {
            return;
        }
        let was_started = self.started;
        self.sample_rate = sample_rate;
        self.block_size = block_size;
        let inputs = self.io.inputs as usize;
        self.buffers = AudioBuffers::new(inputs, ENGINE_CHANNELS, block_size, sample_rate);
        if reconfigure {
            // 重配会让插件丢弃声部，旧的 NoteId 不再有效。
            self.note_ids.clear();
        }
        let id = self.id.clone();
        let sidechain_ch = self.sidechain_ch;
        let shared = self.inner.shared();
        // 先在主线程上把模块路径拿下来：`run_on` 要它，而闭包不能捕获 `self`。
        let module = self.inner.module().map(|p| p.to_path_buf());
        if reconfigure {
            // 重配会让插件丢弃声部，旧的 NoteId 不再有效。
            self.note_ids.clear();
        }
        let work = move || -> (bool, usize, Option<BusAudioBuffers>) {
            let Ok(mut plugin) = shared.lock() else {
                return (false, 0, None);
            };
            if reconfigure {
                if was_started {
                    let _ = plugin.stop_processing();
                }
                // **必须**把真实采样率交给插件。实例是加载时按 `vst3-host` 的默认 44100
                // 配置的，不 `reconfigure` 就等于告诉插件「你在 44100 上跑」：它内部所有
                // 采样率相关的计算（振荡器相位、包络/LFO 时间、延迟线）都按 44100 走，
                // 而宿主按设备采样率消费它的样本——音高与速度整体被拉伸
                // 设备采样率/44100 倍。48000 的设备上正好 **+146.6 音分（≈一个半音，
                // 听上去像「高了一个大二度」）且快 8.8%**，且只影响 VST3：
                // CLAP 与 AU 后端都在激活时把采样率告诉了插件。
                if let Err(err) = plugin.reconfigure(sample_rate, block_size) {
                    eprintln!("VST3 重配采样率失败（{id}）：{err}");
                }
            }
            let mut bus_buffers: Option<BusAudioBuffers> = None;
            if sidechain_ch > 0 {
                if was_started && !reconfigure {
                    let _ = plugin.stop_processing();
                }
                if plugin
                    .set_bus_active(MediaType::Audio, BusDirection::Input, 1, true)
                    .is_ok()
                {
                    bus_buffers = plugin.create_bus_audio_buffers(block_size).ok();
                }
            }
            let latency = plugin.latency_samples() as usize;
            (plugin.start_processing().is_ok(), latency, bus_buffers)
        };
        let (started, latency, bus_buffers) = match module {
            Some(module) => {
                crate::plugin_thread::run_on(
                    module.as_path(),
                    crate::plugin_thread::LOAD_TIMEOUT,
                    work,
                )
                .unwrap_or((false, 0, None))
            }
            None => work(),
        };
        self.started = started;
        self.latency = latency;
        if bus_buffers.is_some() {
            self.bus_buffers = bus_buffers;
        }
    }

    fn set_pitch_bend_range(&mut self, semitones: f32) {
        self.pitch_bend_range = if semitones.is_finite() && semitones > 0.0 {
            semitones.clamp(0.01, 48.0)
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

    fn sidechain_channels(&self) -> u8 {
        self.sidechain_ch
    }

    fn process(
        &mut self,
        ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        events: &[TimedMidiEvent],
    ) {
        self.process_internal(ctx, audio, events, None);
    }

    fn process_with_sidechain(
        &mut self,
        ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        events: &[TimedMidiEvent],
        key: Option<&[&[f32]]>,
    ) {
        self.process_internal(ctx, audio, events, key);
    }

    fn save_state(&self) -> Vec<u8> {
        let shared = self.inner.shared();
        let work = move || match shared.lock() {
            Ok(plugin) => plugin.save_state().unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        match self.inner.module() {
            Some(module) => {
                crate::plugin_thread::run_on(module, crate::plugin_thread::STATE_TIMEOUT, work)
                    .unwrap_or_default()
            }
            None => work(),
        }
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), PluginError> {
        let shared = self.inner.shared();
        let bytes = state.to_vec();
        let work = move || {
            let mut plugin = shared
                .lock()
                .map_err(|_| PluginError::InvalidState("插件实例锁中毒".into()))?;
            plugin
                .load_state(&bytes)
                .map_err(|e| PluginError::InvalidState(e.to_string()))
        };
        match self.inner.module() {
            Some(module) => {
                crate::plugin_thread::run_on(module, crate::plugin_thread::LOAD_TIMEOUT, work)
                    .map_err(|e| PluginError::InvalidState(e.to_string()))?
            }
            None => work(),
        }
    }

    fn take_param_changes(&mut self) -> Vec<(ParamId, f32)> {
        std::mem::take(&mut self.pending_param_changes)
    }

    fn latency_samples(&self) -> usize {
        self.latency
    }
}

impl Vst3HostedPlugin {
    fn process_internal(
        &mut self,
        ctx: &ProcessContext,
        audio: &mut [&mut [f32]],
        events: &[TimedMidiEvent],
        key: Option<&[&[f32]]>,
    ) {
        let frames = audio.first().map_or(0, |c| c.len());
        if !self.started || frames == 0 || audio.len() < ENGINE_CHANNELS {
            return;
        }

        // 界面线程可能正持有实例（开原生窗口、查询尺寸）：这一块先静音，下一块继续。
        let Ok(mut plugin) = self.inner.try_lock() else {
            return;
        };

        // 同步宿主传输与速度（仅在变化或位置跳变时下发，避免隔离模式每块同步 IPC 开销）。
        if self.last_tempo.is_none_or(|t| (t - ctx.tempo).abs() > 1e-6) {
            let _ = plugin.set_tempo(ctx.tempo);
            self.last_tempo = Some(ctx.tempo);
        }
        let sig = (ctx.time_sig_num.max(1), ctx.time_sig_den.max(1));
        if self.last_time_sig != Some(sig) {
            let _ = plugin.set_time_signature(i32::from(sig.0), i32::from(sig.1));
            self.last_time_sig = Some(sig);
        }
        if self.last_playing != Some(ctx.playing) {
            let _ = plugin.set_playing(ctx.playing);
            self.last_playing = Some(ctx.playing);
        }
        let need_pos = self.expected_next_sample != Some(ctx.sample_position);
        if need_pos {
            let _ = plugin.set_transport_position(vst3_host::TransportPosition {
                samples: ctx.sample_position,
                quarter_notes: ctx.ppq_position,
            });
        }
        self.expected_next_sample = if ctx.playing {
            Some(ctx.sample_position.saturating_add(frames as i64))
        } else {
            Some(ctx.sample_position)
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
                            let value = cents_to_vst3_tuning(cents);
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

        // 效果器：走带侧链多总线路径（若有第 2 音频输入总线），否则走单总线路径。
        let inputs = self.io.inputs as usize;
        if let Some(bus_bufs) = self.bus_buffers.as_mut().filter(|b| !b.inputs.is_empty() && !b.outputs.is_empty()) {
            bus_bufs.block_size = frames;
            for bus in bus_bufs.inputs.iter_mut().chain(&mut bus_bufs.outputs) {
                for ch in bus.channels.iter_mut() {
                    if ch.len() != frames {
                        ch.resize(frames, 0.0);
                    }
                    ch.fill(0.0);
                }
            }
            // Bus 0 = 主输入
            let main_in = &mut bus_bufs.inputs[0].channels;
            for i in 0..inputs.min(main_in.len()) {
                main_in[i][..frames].copy_from_slice(&audio[i][..frames]);
            }
            // Bus 1 = 侧链输入
            if let Some(sc_bus) = bus_bufs.inputs.get_mut(1) {
                if let Some(key) = key {
                    let key_ch = key.len();
                    for (ci, ch) in sc_bus.channels.iter_mut().enumerate() {
                        if let Some(src) = key.get(ci).or_else(|| (key_ch == 1).then(|| &key[0])) {
                            let n = frames.min(src.len());
                            ch[..n].copy_from_slice(&src[..n]);
                        }
                    }
                }
            }
            if let Err(err) = plugin.process_bus_audio(bus_bufs) {
                if !self.process_error_logged {
                    self.process_error_logged = true;
                    eprintln!(
                        "VST3 插件「{}」多总线处理失败，该轨道后续输出静音：{err}",
                        self.id
                    );
                }
                for ch in audio.iter_mut() {
                    ch[..frames].fill(0.0);
                }
                return;
            }
            let main_out = &bus_bufs.outputs[0].channels;
            for i in 0..ENGINE_CHANNELS {
                if let Some(src) = main_out.get(i) {
                    let n = frames.min(src.len());
                    audio[i][..n].copy_from_slice(&src[..n]);
                }
            }
        } else {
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
