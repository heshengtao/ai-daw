//! 专用音频线程与传输控制。
//!
//! `cpal::Stream` 在多数平台上是 `!Send`，因此实时宿主必须被创建并持有在一个专用
//! 线程里；界面与命令层只通过消息通道与共享原子量与它通信。
//!
//! 三条通道各司其职：
//! - **控制 → 音频**：`mpsc::Sender<AudioMessage>`（装载工程、传输命令、退出）。
//! - **音频 → 控制**：`SharedTransport`（播放位置与播放状态，原子量，无锁）。
//! - **错误/可用性**：`available` + `error`，供界面决定「实时播放」还是「离线回退」。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use ai_daw_engine::audio::DecodedAudio;
use ai_daw_engine::event::Event;
use ai_daw_engine::model::{Project, TrackId};
use ai_daw_engine::player::ReusableInstances;
use ai_daw_engine::realtime::{
    device_changed, device_name_changed, output_sample_rate, output_signature,
    stall_polls_required, stream_stalled, AudioHost, DeviceSignature, RealtimeOptions,
    SharedStatus, SharedTransport,
};
use ai_daw_engine::registry::PluginSlot;
use ai_daw_engine::schedule::ScheduledEvents;
use ai_daw_engine::scope::ScopeBuffer;
use ai_daw_engine::transport::TransportCommand;
use ai_daw_engine::SCOPE_CAPACITY;
use ai_daw_host_vst3::{CatalogPlugin, EditorHandle};
use ai_daw_plugin_api::MidiEvent;

use crate::assets::AssetCache;
use crate::plugins::build_registry;

/// 一个槽位的编辑器句柄，连同它对应的 **plugin id** 与**插件模块**。
///
/// 带上 plugin id 是为了在重建播放器前**按 id** 把插件内部状态写回正确的实例：结构性变更
/// （增删 / 移动效果器）会让链内下标整体前移，若按键里的下标写回就会串味。
///
/// 带上 module 是为了知道这扇界面归**哪条插件线程**管：VST3 的实例与界面只能在同一线程上
/// 创建 / 销毁 / 泵消息（见 `host_vst3::plugin_thread`）；CLAP / AU 的 `None` 表示主线程。
#[derive(Clone)]
pub struct EditorSlot {
    /// 与音频线程共享的插件实例句柄。
    pub handle: EditorHandle,
    /// 该实例对应的插件 id（= 工程里的 `plugin_id`）。
    pub plugin_id: String,
    /// VST3 的模块路径（这条槽位的「插件线程」按它查）；CLAP / AU 为 `None`。
    pub module: Option<std::path::PathBuf>,
}

/// 「(轨道, 槽位) → 插件编辑器句柄」表（插件工厂在创建实例时登记）。
///
/// 键含**槽位**（乐器 / 效果链下标）而不只是轨道：一轨只有一个乐器、却可以有多个效果器，
/// 只按轨道寻址会让它们互相顶掉，界面也就无法为指定效果器打开原生窗口。
pub type EditorHandles =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<(u64, PluginSlot), EditorSlot>>>;

/// 音频回调请求的最大帧数：同时也是请求设备的固定块大小。
const MAX_BLOCK: usize = 2048;
/// 控制侧 → 音频侧命令队列容量（传输 + 混音命令共用）。
const COMMAND_CAPACITY: usize = 256;

/// 控制侧 → 音频线程 的消息。
enum AudioMessage {
    /// 装载（或重新装载）工程：重建播放器，尽量保留同 id 的活实例与播放状态。
    Load(Box<Project>),
    /// 整体替换工程（打开工程 / 导入 / 新建 / 恢复历史）：丢弃全部旧实例，不复用。
    LoadFresh(Box<Project>),
    /// 装载工程并强制丢弃指定轨道的旧实例（应用音色记忆时需重新加载二进制状态）。
    LoadReplacingTrack(Box<Project>, TrackId),
    /// 一条传输/混音命令。
    Command(TransportCommand),
    /// 插件目录有更新（启动时后台扫描完成）：重建注册表并重新装载当前工程。
    SetCatalog(Vec<CatalogPlugin>),
    /// 立刻重新探测设备并重建宿主（界面上的「重试」，以及设备变化时的自动重建）。
    Retry,
    /// 切换输出设备：`None` = 跟随系统默认设备。选定后立即重建宿主。
    SetOutputDevice(Option<String>),
    /// 打开（或替换）输入设备；`None` = 用默认输入设备。
    /// 回复是否成功（`None` = 调用方不等待，见 `arm_input` 的 `wait` 参数）。
    ArmInput(Option<String>, Option<Sender<Result<(), String>>>),
    /// 关闭输入流。
    DisarmInput,
    /// 开始录制。回复是否成功。
    StartRecording(Sender<Result<(), String>>),
    /// 结束录制并把采集内容交回（`None` = 没录到东西）。
    StopRecording(Sender<Option<DecodedAudio>>),
    /// 退出前的有序停机：在**本线程**释放宿主（连同播放器里的插件实例），然后结束线程。
    ///
    /// 插件实例必须在创建它的线程上析构；宿主住在音频线程，所以「释放」这一步要在这里做，
    /// 控制侧收到回复时实例已经放干净了（见 [`AudioEngine::shutdown`]）。
    Shutdown(Sender<()>),
}

/// 虚拟时钟的采样率与声道数（与网页播放器的偏好一致）。
const VIRTUAL_RATE: u32 = 48_000;
const VIRTUAL_CHANNELS: usize = 2;

/// 传输状态快照：界面轮询与事件推送共用。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TransportSnapshot {
    /// 实时播放是否可用（音频设备打开成功）。
    pub available: bool,
    /// 是否正在播放。
    pub playing: bool,
    /// 当前播放位置（帧）。
    pub position_frames: u64,
    /// 设备采样率（Hz）；不可用时为 0。
    pub sample_rate: u32,
    /// 是否开启循环播放。
    #[serde(rename = "loop")]
    pub loop_: bool,
    /// 播放范围起点（帧）；与 `loop_end_frames` 一起构成循环区间。
    pub loop_start_frames: u64,
    /// 播放范围终点（帧）。`<= loop_start_frames` = 没设范围（循环时按整首处理）。
    pub loop_end_frames: u64,
    /// 不可用时的原因。
    pub error: Option<String>,
    /// 当前是不是「虚拟时钟」输出（机器没有声卡）。
    ///
    /// `available` 仍是 `true`：位置、电平表、循环都照常工作，声音走 `/audio` 送到浏览器。
    /// 界面据此说明「本机不出声、网页端能听」，而不是假装一切正常。
    pub virtual_output: bool,
}

/// 音频引擎的控制侧句柄。
pub struct AudioEngine {
    tx: Sender<AudioMessage>,
    shared: SharedTransport,
    sample_rate: Arc<AtomicU32>,
    available: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    /// 流的运行期状态：错误回调写为「已死」（设备被拔/切换）；控制侧在每次重建前
    /// `clear()`，`snapshot()` 据此把实时播放判为不可用。
    status: Arc<SharedStatus>,
    /// 实时波形缓冲（音频线程写、界面读）。播放器重建时沿用同一个，界面不必重新拿。
    scope: Arc<ScopeBuffer>,
    /// 输入电平表缓冲（音频线程写、界面读），与输出 `scope` 分开。
    input_scope: Arc<ScopeBuffer>,
    /// 通道电平表（每轨 + 主输出）；重建播放器时沿用同一张。
    meter: Arc<ai_daw_engine::meter::MeterBank>,
    /// 浏览器监听的 PCM 抽头（音频线程写、HTTP 侧读）。重建播放器时沿用同一个。
    web_tap: Arc<ai_daw_engine::tap::AudioTap>,
    /// 是否退到了虚拟时钟（没有声卡）。
    virtual_output: Arc<AtomicBool>,
}

impl AudioEngine {
    /// 启动音频线程并装载初始工程（带插件目录与音频素材缓存）。
    pub fn new(
        project: &Project,
        catalog: Vec<CatalogPlugin>,
        editor_handles: EditorHandles,
        assets: Arc<AssetCache>,
    ) -> Self {
        let engine = Self::idle(catalog, editor_handles, assets);
        engine.load(project);
        engine
    }

    /// 只起音频线程，先不装载工程。
    ///
    /// 启动时用它把「第一次装载」推迟到首屏之后：外部乐器（AU / CLAP）的实例化必须在
    /// 主线程上做，紧挨着建窗口会把首屏堵住好几秒。之后调 [`AudioEngine::load`] 即可。
    pub fn idle(
        catalog: Vec<CatalogPlugin>,
        editor_handles: EditorHandles,
        assets: Arc<AssetCache>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = SharedTransport::new();
        let sample_rate = Arc::new(AtomicU32::new(0));
        let available = Arc::new(AtomicBool::new(false));
        let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(SharedStatus::new());
        let scope = Arc::new(ScopeBuffer::new(SCOPE_CAPACITY));
        let input_scope = Arc::new(ScopeBuffer::new(SCOPE_CAPACITY));
        let meter = Arc::new(ai_daw_engine::meter::MeterBank::new());
        // 约 2 秒的抽头：浏览器那边慢一拍也够用，写满就覆盖最旧的。
        let web_tap = Arc::new(ai_daw_engine::tap::AudioTap::new(96_000, 48_000, 0));
        // 无声卡时退到虚拟时钟：位置/电平/抽头照常跑，声音走浏览器。
        let virtual_output = Arc::new(AtomicBool::new(false));

        let engine = AudioEngine {
            tx,
            shared: shared.clone(),
            sample_rate: Arc::clone(&sample_rate),
            available: Arc::clone(&available),
            error: Arc::clone(&error),
            status: Arc::clone(&status),
            scope: Arc::clone(&scope),
            input_scope: Arc::clone(&input_scope),
            meter: Arc::clone(&meter),
            web_tap: Arc::clone(&web_tap),
            virtual_output: Arc::clone(&virtual_output),
        };
        thread::Builder::new()
            .name("ai-daw-audio".into())
            .spawn(move || {
                run_audio_thread(
                    rx,
                    shared,
                    sample_rate,
                    available,
                    error,
                    status,
                    catalog,
                    editor_handles,
                    scope,
                    input_scope,
                    meter,
                    web_tap,
                    assets,
                    virtual_output,
                )
            })
            .expect("failed to spawn audio thread");

        engine
    }

    /// 安装（或更新）插件目录；音频线程会重建注册表并重新装载当前工程。
    pub fn set_catalog(&self, catalog: Vec<CatalogPlugin>) {
        let _ = self.tx.send(AudioMessage::SetCatalog(catalog));
    }

    /// 浏览器监听的 PCM 抽头。
    pub fn web_tap(&self) -> Arc<ai_daw_engine::tap::AudioTap> {
        Arc::clone(&self.web_tap)
    }

    /// 装载工程：重建播放器，保留当前位置与播放状态。
    pub fn load(&self, project: &Project) {
        let _ = self.tx.send(AudioMessage::Load(Box::new(project.clone())));
    }

    /// 整体替换工程：丢弃全部旧插件实例并重新装载。
    pub fn load_fresh(&self, project: &Project) {
        let _ = self
            .tx
            .send(AudioMessage::LoadFresh(Box::new(project.clone())));
    }

    /// 装载工程并强制丢弃 `track` 上的旧插件实例（让新状态从头加载）。
    pub fn load_dropping_track(&self, project: &Project, track: TrackId) {
        let _ = self.tx.send(AudioMessage::LoadReplacingTrack(
            Box::new(project.clone()),
            track,
        ));
    }

    /// 重新探测输出设备并重建宿主（界面上的「重试」按钮）。
    ///
    /// 由 `retry_audio` Tauri 命令调用：设备被拔掉后再插回，用户无需重启应用。
    pub fn retry_audio(&self) {
        let _ = self.tx.send(AudioMessage::Retry);
    }

    /// 退出前的有序停机：让音频线程**在自己这条线程上**释放宿主（连同播放器里的插件
    /// 实例），并等它确认（有界等待）。
    ///
    /// 为什么必须等：VST3 / Qt 插件（Kontakt 8 是典型）只能在自己的线程上析构，否则会先报
    /// `QObject::~QObject: Timers cannot be stopped from another thread`，随后整个进程
    /// 0xC0000005——用户看到的就是「正常关窗，退出时却崩了」。这条消息把「释放实例」变成
    /// 一次有回复的、有顺序的握手，进程退出时 Qt 手里就没有活着的插件对象了。
    ///
    /// 返回 `true` = 已确认释放；`false` = 线程已经退出或超时（调用方照常继续退出）。
    pub fn shutdown(&self, timeout: std::time::Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(AudioMessage::Shutdown(tx)).is_err() {
            return false;
        }
        matches!(rx.recv_timeout(timeout), Ok(()))
    }

    /// 选择输出设备（`None` = 跟随系统默认设备）；音频线程会立刻重建宿主。
    ///
    /// 不需要等音频线程确认：设备打不开时由 `snapshot()` 的 `available` / `error` 推回
    /// 界面，轮询随后每秒自动重试；离线时这条命令同样有效——它正是用户换到可用设备的途径。
    pub fn set_output_device(&self, device: Option<String>) -> Result<(), String> {
        self.tx
            .send(AudioMessage::SetOutputDevice(device))
            .map_err(|_| "音频线程已退出".to_string())
    }

    /// 打开（或替换）输入设备；`None` = 用默认输入设备。选定后输入电平表即可工作。
    ///
    /// `wait = false` 时**只排队不等待**：界面启动时自动选默认设备就走这条——那时音频线程
    /// 正在建宿主 / 装载工程（工程里有音频片段时还要解码），等它只会白等出一句
    /// 「等待音频线程超时」；请求排队后照样会被执行。录音前的挂载用 `wait = true`，
    /// 这样设备打不开能立刻报给用户。
    pub fn arm_input(&self, device: Option<String>, wait: bool) -> Result<(), String> {
        if self.unavailable() {
            return Err(self.unavailable_reason());
        }
        if !wait {
            return self
                .tx
                .send(AudioMessage::ArmInput(device, None))
                .map_err(|_| "音频线程已退出".to_string());
        }
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioMessage::ArmInput(device, Some(tx)))
            .map_err(|_| "音频线程已退出".to_string())?;
        rx.recv_timeout(std::time::Duration::from_secs(3))
            .map_err(|_| "等待音频线程超时".to_string())?
    }

    /// 关闭输入流。
    pub fn disarm_input(&self) {
        let _ = self.tx.send(AudioMessage::DisarmInput);
    }

    /// 开始录制。
    pub fn start_recording(&self) -> Result<(), String> {
        if self.unavailable() {
            return Err(self.unavailable_reason());
        }
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(AudioMessage::StartRecording(tx))
            .map_err(|_| "音频线程已退出".to_string())?;
        rx.recv_timeout(std::time::Duration::from_secs(3))
            .map_err(|_| "等待音频线程超时".to_string())?
    }

    /// 结束录制并取回采集内容（`None` = 没录到东西）。
    pub fn stop_recording(&self) -> Result<Option<DecodedAudio>, String> {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(AudioMessage::StopRecording(tx)).is_err() {
            return Ok(None);
        }
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(captured) => Ok(captured),
            Err(_) => Ok(None),
        }
    }

    /// 输入电平表：最近 `points` 个采样（供界面画条）。
    pub fn input_scope_snapshot(&self, points: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; points.clamp(16, SCOPE_CAPACITY)];
        self.input_scope.read_last(&mut out);
        out
    }

    /// 实时播放当前是否不可用：设备未打开，**或**运行期的流已死（设备被拔/切换）。
    ///
    /// 流死亡后不再是「可控」状态：此时入队的传输命令没有流来消费，只会堆积，
    /// 因此与「打开失败」一视同仁，交由轮询路径自动重建。
    fn unavailable(&self) -> bool {
        !self.available.load(Ordering::Relaxed) || self.status.dead()
    }

    /// 发送一条传输/混音命令；实时播放不可用时返回原因（界面据此回退到离线试听）。
    pub fn send(&self, command: TransportCommand) -> Result<(), String> {
        if self.unavailable() {
            return Err(self.unavailable_reason());
        }
        self.tx
            .send(AudioMessage::Command(command))
            .map_err(|_| "音频线程已退出".to_string())
    }

    /// 只影响实时监听的混音预览：不写入工程、不进入撤销历史。
    ///
    /// 拖动推子时以每秒数十次的频率调用；松手时界面才发出一条真正的 `SetGain` 命令。
    pub fn monitor_track_mix(
        &self,
        track: TrackId,
        gain_db: f32,
        pan: f32,
        mute: bool,
        solo: bool,
    ) {
        if self.unavailable() {
            return;
        }
        let _ = self
            .tx
            .send(AudioMessage::Command(TransportCommand::SetTrackMix {
                track,
                gain_db,
                pan,
                mute,
                solo,
            }));
    }

    /// 取最近 `points` 个采样，供界面画实时波形。
    pub fn scope_snapshot(&self, points: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; points.clamp(16, SCOPE_CAPACITY)];
        self.scope.read_last(&mut out);
        out
    }

    /// 通道电平表（每轨 + 主输出）。与 `scope` 一样跨重建沿用同一张。
    pub fn meter(&self) -> Arc<ai_daw_engine::meter::MeterBank> {
        Arc::clone(&self.meter)
    }

    /// 试听一个音（合成器界面里的键盘）：不写工程、不进撤销历史、不等传输。
    pub fn audition_note(&self, track: TrackId, note: u8, velocity: u8, on: bool) {
        if self.unavailable() {
            return;
        }
        let _ = self
            .tx
            .send(AudioMessage::Command(TransportCommand::Audition {
                track,
                note,
                velocity,
                on,
            }));
    }

    /// 试听一组 MIDI 事件（奏法切换序列）：不写工程、不进撤销历史、不等传输。
    pub fn audition_events(&self, track: TrackId, events: Vec<MidiEvent>) {
        if self.unavailable() {
            return;
        }
        let _ = self
            .tx
            .send(AudioMessage::Command(TransportCommand::AuditionEvents {
                track,
                events,
            }));
    }

    /// 当前传输状态快照。
    pub fn snapshot(&self) -> TransportSnapshot {
        // 除「打开失败」外，运行期流错误（设备被拔/切换）也要算不可用：否则界面会一直显示
        // 「Realtime」而实际已经没声音。流死亡时 `available=false` 且带上死亡原因。
        let dead = self.status.dead();
        let available = self.available.load(Ordering::Relaxed) && !dead;
        TransportSnapshot {
            available,
            playing: available && self.shared.is_playing(),
            position_frames: if available {
                self.shared.position_frames()
            } else {
                0
            },
            sample_rate: self.sample_rate.load(Ordering::Relaxed),
            loop_: available && self.shared.is_looping(),
            // 范围与可用性无关：设备没起来时界面仍要能记住用户划的段（下次重建继续用）。
            loop_start_frames: self.shared.loop_start_frames(),
            loop_end_frames: self.shared.loop_end_frames(),
            error: if dead {
                self.status.message()
            } else {
                self.error.lock().unwrap().clone()
            },
            virtual_output: available && self.virtual_output.load(Ordering::Relaxed),
        }
    }

    /// 按事件把工程变更同步到音频线程。
    ///
    /// 混音类事件（增益/声像/静音/独奏/总输出）只推参数，不重建播放器——这是拖动推子
    /// 不会打断音频的原因；其余事件会改变定帧事件表，必须重建。
    pub fn sync_events(&self, project: &Project, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        let mut reload = false;
        for event in events {
            match event {
                Event::GainChanged { track, .. }
                | Event::PanChanged { track, .. }
                | Event::MuteChanged { track, .. }
                | Event::SoloChanged { track, .. } => {
                    if let Some(t) = project.track(*track) {
                        self.queue_if_available(TransportCommand::SetTrackMix {
                            track: *track,
                            gain_db: t.mixer.gain_db,
                            pan: t.mixer.pan,
                            mute: t.mixer.mute,
                            solo: t.mixer.solo,
                        });
                    }
                }
                Event::MasterGainChanged { .. } => {
                    self.queue_if_available(TransportCommand::SetMasterGain {
                        gain_db: project.master.gain_db,
                    });
                }
                // 参数变化走实时通道：插件界面上的旋钮会高频产生它们，重建播放器会不断
                // 重置插件状态并造成音频中断。
                Event::ParamChanged {
                    track,
                    param,
                    value,
                    ..
                } => {
                    self.queue_if_available(TransportCommand::SetParam {
                        track: *track,
                        effect: None,
                        param: param.clone(),
                        value: *value,
                    });
                }
                Event::EffectParamChanged {
                    track,
                    index,
                    param,
                    value,
                    ..
                } => {
                    self.queue_if_available(TransportCommand::SetParam {
                        track: *track,
                        effect: Some(*index),
                        param: param.clone(),
                        value: *value,
                    });
                }
                // 自动化是「仅混音」变更：把新曲线直接推给音频线程，逐块求值——不必重建。
                // 键在这里（控制侧）解析成目标：音频线程拿到的是已经建好的 `ParamId`，只做移动。
                Event::AutomationChanged {
                    track,
                    param,
                    points,
                    ..
                } => {
                    if let Some(target) = ai_daw_engine::schedule::LaneTarget::from_key(param) {
                        self.queue_if_available(TransportCommand::SetAutomation {
                            track: *track,
                            target,
                            points: points.clone(),
                        });
                    }
                }
                // 旁通是「仅混音」变更：只把开关推给音频线程，不重建——否则点一下开关就断音。
                Event::EffectEnabledChanged {
                    track,
                    index,
                    enabled,
                    ..
                } => {
                    self.queue_if_available(TransportCommand::SetEffectEnabled {
                        track: *track,
                        effect: *index,
                        enabled: *enabled,
                    });
                }
                // 主总线插入链的参数 / 旁通同理：就地改活实例。
                Event::MasterEffectParamChanged {
                    index,
                    param,
                    value,
                    ..
                } => {
                    self.queue_if_available(TransportCommand::SetMasterEffectParam {
                        effect: *index,
                        param: param.clone(),
                        value: *value,
                    });
                }
                Event::MasterEffectEnabledChanged { index, enabled, .. } => {
                    self.queue_if_available(TransportCommand::SetMasterEffectEnabled {
                        effect: *index,
                        enabled: *enabled,
                    });
                }
                other => {
                    // 兜底：任何新增事件默认都走重建，宁可多重建也不要漏掉结构变更。
                    debug_assert!(!other.is_mix_only(), "mix-only event must be handled above");
                    reload = true;
                }
            }
        }
        if reload {
            // 结构性变更**不**受可用性门控：`load` 只是让音频线程记住最新工程（`current`），
            // 建流失败也无妨；设备恢复后重建时才会用到它。若在这里跳过，恢复后会播到旧内容。
            self.load(project);
        }
    }

    /// 与 `send`/`monitor_track_mix`/`audition_note` 一致地把命令入队，但**离线时直接丢弃**。
    ///
    /// `sync_events` 的混音/参数推送此前绕过可用性门控、直接写 `self.tx`；离线时没有流来
    /// 消费这些命令，只会占满队列。这里统一走 `unavailable()` 判定，与其余入口保持对称。
    fn queue_if_available(&self, command: TransportCommand) {
        if self.unavailable() {
            return;
        }
        let _ = self.tx.send(AudioMessage::Command(command));
    }

    fn unavailable_reason(&self) -> String {
        // 流死亡时原因在 `status` 里（与 `snapshot()` 一致），否则用打开失败的原因。
        if self.status.dead() {
            if let Some(reason) = self.status.message() {
                return reason;
            }
        }
        self.error
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "音频输出不可用".to_string())
    }
}

/// 让当前宿主把活着的插件实例交出来（宿主为空时返回空表）。
///
/// 必须在**丢弃旧宿主之前**调用：实例（连同插件内部状态与已打开的界面窗口）只存在于
/// 播放器里，重建后靠它们复用。
fn take_instances(host: &mut Option<AudioHost>, available: &AtomicBool) -> ReusableInstances {
    // 离线（没打开流 / 流已死）时回调根本不在跑，别白等：直接返回空表，重建走旧路径。
    if !available.load(Ordering::Relaxed) {
        return ReusableInstances::default();
    }
    match host.as_mut() {
        Some(host) => host.take_instances(),
        None => ReusableInstances::default(),
    }
}

/// 与 [`take_instances`] 相同，但流已经报错时直接跳过。
///
/// `take_instances` 在回调不跑时会**等满 500 ms**。看门狗每秒重建一次的场景里，这
/// 500 ms 叠在控制路径上，播放/暂停命令全排在它后面——用户感觉就是「点了没反应」。
/// 流已死时本来也交不出实例，跳过它并不损失什么。
fn take_usable_instances(
    host: &mut Option<AudioHost>,
    available: &AtomicBool,
    status: &SharedStatus,
) -> ReusableInstances {
    if status.dead() {
        return ReusableInstances::default();
    }
    take_instances(host, available)
}

/// 用当前插件目录构建并启动一次宿主。
///
/// `carried` 是上一个宿主交出来的插件实例：新播放器会复用 plugin id 仍匹配的那些，
/// 插件状态与已打开的界面窗口因此跨重建保留。失败时记录原因并置 `available = false`，
/// 返回 `None`。`output_device` 是用户显式选择的输出设备（`None` = 跟随系统默认）。
#[allow(clippy::too_many_arguments)]
fn start_host(
    project: &Project,
    catalog: &[CatalogPlugin],
    editor_handles: &EditorHandles,
    assets: &Arc<AssetCache>,
    output_device: Option<&str>,
    shared: &SharedTransport,
    sample_rate: &AtomicU32,
    available: &AtomicBool,
    error: &Mutex<Option<String>>,
    status: &Arc<SharedStatus>,
    scope: &Arc<ScopeBuffer>,
    meter: &Arc<ai_daw_engine::meter::MeterBank>,
    web_tap: &Arc<ai_daw_engine::tap::AudioTap>,
    carried: ReusableInstances,
    virtual_output: &Arc<AtomicBool>,
) -> Option<AudioHost> {
    let started = std::time::Instant::now();
    // 没有输出设备（容器 / 无头服务器）时退到**虚拟时钟**：渲染照常按实时节奏跑，
    // 位置 / 电平 / 抽取到的 PCM 都正常，声音由 `/audio` 送到浏览器。
    // 「本机不出声」这件事由快照里的 `virtual_output` 说清楚，不靠假装。
    // `AIDAW_AUDIO=virtual`：即使有设备也强制走虚拟时钟。
    // 两种用途：无声卡的机器上手工验证；以及用户明确希望「只用网页听声音」时关掉本机输出。
    let force_virtual = std::env::var("AIDAW_AUDIO")
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            value == "virtual" || value == "none" || value == "off"
        })
        .unwrap_or(false);
    let (rate, virtual_clock) = match resolve_sample_rate(sample_rate, output_device) {
        Ok(_) if force_virtual => {
            sample_rate.store(VIRTUAL_RATE, Ordering::Relaxed);
            (VIRTUAL_RATE, true)
        }
        Ok(rate) => (rate, false),
        Err(_) if force_virtual => {
            sample_rate.store(VIRTUAL_RATE, Ordering::Relaxed);
            (VIRTUAL_RATE, true)
        }
        Err(_) if output_device.is_none() => {
            // 采样率缓存是为了避免每次装载都重新探测设备；虚拟模式直接钉 48 kHz。
            sample_rate.store(VIRTUAL_RATE, Ordering::Relaxed);
            (VIRTUAL_RATE, true)
        }
        Err(reason) => {
            available.store(false, Ordering::Relaxed);
            virtual_output.store(false, Ordering::Relaxed);
            *error.lock().unwrap() = Some(reason);
            return None;
        }
    };
    let rate_ms = started.elapsed().as_millis();

    let at = std::time::Instant::now();
    let registry = build_registry(catalog, project, Arc::clone(editor_handles));
    let registry_ms = at.elapsed().as_millis();
    // 素材必须在这里（**音频回调之外**）就加载好：回调里绝不解码、不分配。
    // 缺失的素材会被跳过 → 该片段静音（与「缺失插件用静音占位」同一策略）。
    let at = std::time::Instant::now();
    let samples = assets.snapshot_for(&project.audio_paths());
    let assets_ms = at.elapsed().as_millis();
    let schedule = ScheduledEvents::from_project_with_assets(project, rate as f64, &samples);
    let options = RealtimeOptions {
        max_block: MAX_BLOCK,
        command_capacity: COMMAND_CAPACITY,
        scope: Arc::clone(scope),
        status: Arc::clone(status),
        meter: Some(Arc::clone(meter)),
        tap: Some(Arc::clone(&web_tap)),
    };
    let at = std::time::Instant::now();
    let built = if virtual_clock {
        AudioHost::start_virtual(
            schedule,
            &registry,
            options,
            shared.clone(),
            carried,
            VIRTUAL_RATE,
            VIRTUAL_CHANNELS,
            MAX_BLOCK,
        )
    } else {
        AudioHost::start_on(
            output_device,
            schedule,
            &registry,
            options,
            shared.clone(),
            carried,
        )
    };
    let host_ms = at.elapsed().as_millis();
    // 启动期的「界面已经出来、却要等好几秒才有声音 / 才能动插件」多半就花在这里。
    crate::logging::info(format!(
        "[startup] 音频宿主：设备 {} ms / 注册表 {} ms / 素材 {} ms / 建流+插件 {} ms（共 {} ms，进程入口 +{} ms）",
        rate_ms,
        registry_ms,
        assets_ms,
        host_ms,
        started.elapsed().as_millis(),
        crate::boot_ms()
    ));
    match built {
        Ok(host) => {
            available.store(true, Ordering::Relaxed);
            virtual_output.store(virtual_clock, Ordering::Relaxed);
            if virtual_clock {
                // 同一原因只记一次：音频线程每秒都会重试，刷屏没有价值。
                crate::logging::info(format!(
                    "[audio] 未找到音频输出设备：已切换到虚拟时钟（{VIRTUAL_RATE} Hz），声音通过 /audio 送到浏览器"
                ));
            }
            let recovered = error.lock().unwrap().take().is_some();
            if recovered {
                crate::logging::info(format!(
                    "[audio] 实时输出已恢复（{rate} Hz）：接下来播放不再走离线渲染"
                ));
            }
            Some(host)
        }
        Err(e) => {
            let reason = e.to_string();
            // 清空缓存的采样率：设备可能已切换，下次装载重新探测。
            sample_rate.store(0, Ordering::Relaxed);
            available.store(false, Ordering::Relaxed);
            virtual_output.store(false, Ordering::Relaxed);
            let previous = error.lock().unwrap().replace(reason.clone());
            // 失败会每秒重试一次，只在原因变化时记一行，别把日志刷爆。
            if previous.as_deref() != Some(reason.as_str()) {
                crate::logging::info(format!(
                    "[audio] 实时输出不可用（{rate} Hz）：{reason}；界面将回退到离线试听"
                ));
            }
            None
        }
    }
}

/// 用当前工程与插件目录重建宿主；`reset_rate` 为真时先清采样率缓存（设备可能换了）。
///
/// **重建前必须 `status.clear()`**：否则上一根流留下的「已死」标记会一直粘滞，
/// 连健康的新流也会被 `snapshot()` 判为离线（Task 3 review 的强制协调项）。
/// `current` 为空（尚未装载工程）时不建流，直接返回 `None`。
#[allow(clippy::too_many_arguments)]
fn rebuild(
    current: &Option<Project>,
    catalog: &[CatalogPlugin],
    editor_handles: &EditorHandles,
    assets: &Arc<AssetCache>,
    output_device: Option<&str>,
    shared: &SharedTransport,
    status: &Arc<SharedStatus>,
    sample_rate: &AtomicU32,
    available: &AtomicBool,
    error: &Mutex<Option<String>>,
    scope: &Arc<ScopeBuffer>,
    meter: &Arc<ai_daw_engine::meter::MeterBank>,
    web_tap: &Arc<ai_daw_engine::tap::AudioTap>,
    reset_rate: bool,
    carried: ReusableInstances,
    virtual_output: &Arc<AtomicBool>,
) -> Option<AudioHost> {
    let project = current.clone()?;
    if reset_rate {
        sample_rate.store(0, Ordering::Relaxed);
    }
    // 关键：清掉上一根流的失效标记，让重建后的健康流重新可被判定为可用。
    status.clear();
    start_host(
        &project,
        catalog,
        editor_handles,
        assets,
        output_device,
        shared,
        sample_rate,
        available,
        error,
        status,
        scope,
        meter,
        web_tap,
        carried,
        virtual_output,
    )
}

/// 重建后恢复位置与播放状态。
///
/// 这两条命令会在第一个回调块开始前入队并被应用，因此界面不会观察到位置瞬间归零——
/// 但这**依赖两个前提**：其一，`Player` 的数据回调在每个块的最开头先 `drain_commands`
/// 收取命令（见 `crates/engine/src/realtime.rs` 的 `on_data`）；其二，重建宿主时
/// `shared.position` 从不被重置，`snapshot()` 读到的仍是旧流最后写入的帧。若将来回调改成
/// 「先出音频再收命令」，或重建时清零共享位置，这里的位置连续性就不再成立（界面会看到位置
/// 短暂归零）。
fn restore_transport(host: &mut Option<AudioHost>, frame: u64, was_playing: bool) {
    if let Some(h) = host.as_mut() {
        h.seek(frame);
        if was_playing {
            h.play();
        }
    }
}

/// 音频线程主体：独占宿主，按消息重建播放器或转发传输命令，并每秒轮询一次设备。
fn run_audio_thread(
    rx: Receiver<AudioMessage>,
    shared: SharedTransport,
    sample_rate: Arc<AtomicU32>,
    available: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    status: Arc<SharedStatus>,
    mut catalog: Vec<CatalogPlugin>,
    editor_handles: EditorHandles,
    scope: Arc<ScopeBuffer>,
    input_scope: Arc<ScopeBuffer>,
    meter: Arc<ai_daw_engine::meter::MeterBank>,
    web_tap: Arc<ai_daw_engine::tap::AudioTap>,
    assets: Arc<AssetCache>,
    // 是否退到了虚拟时钟（没有声卡）：由 `start_host` 置位，快照读它。
    virtual_output: Arc<AtomicBool>,
) {
    /// 设备轮询间隔：够快能跟上插拔耳机，又不至于每秒多次查询 CoreAudio 太过分。
    const POLL: std::time::Duration = std::time::Duration::from_millis(1000);

    let mut host: Option<AudioHost> = None;
    let mut current: Option<Project> = None;
    // 用户显式选择的输出设备（`None` = 跟随系统默认设备）。切换时立即重建，轮询也按它判断。
    let mut output_device: Option<String> = None;
    // 已知的输出设备身份：用来判断设备是否换了。每次重建后同步刷新。
    let mut signature = output_signature(output_device.as_deref());
    // 上一次看到的回调心跳与「连续停摆的轮询次数」：用来发现「流还活着但已经不出声」。
    let mut last_beats = status.heartbeats();
    let mut stalled_polls = 0u32;
    // 「重建完、还没来得及跑一块就又停摆」的连续次数，用来给看门狗做指数退避。
    //
    // 没有它的话，一条**建起来就再也不回调**的流会每 2 秒被推倒重建一次，永远循环：
    // 每次都丢掉旧 AudioUnit、再建新的，CPU 白烧、日志刷屏，而用户还是没声音。
    // 有它之后判定阈值按 2 → 4 → 8 → 16 → 32 个轮询周期翻倍（上限约半分钟一次），
    // 既不会放过真正恢复的机会，也不会把机器拖进抖动。
    let mut stall_backoff = 0u32;
    // 设备身份的「候选变化」：连续两轮探到同一个新身份才真的重建（见轮询分支）。
    let mut pending_signature: Option<DeviceSignature> = None;
    // 队列满只在第一次丢命令时提示一次（停摆期间会连续发生，不能刷屏）。
    let mut drop_warned = false;
    // 上一次记录的重建原因：设备一直不存在时每秒都会重建，同一原因只记一行。
    let mut last_rebuild_why: Option<&'static str> = None;

    // 所有发送端都析构后 `recv_timeout` 返回 `Disconnected`，线程随之退出（并释放宿主）。
    loop {
        match rx.recv_timeout(POLL) {
            Ok(AudioMessage::Command(command)) => {
                match host.as_mut() {
                    Some(h) => {
                        if h.send(command) {
                            drop_warned = false;
                        } else if !drop_warned {
                            // 队列满 = 回调没在消费。这正是「界面在播、却没声音」的样子，
                            // 留一条日志便于定位（看门狗随后会重建流）。
                            drop_warned = true;
                            eprintln!("[audio] 命令队列已满（音频回调可能已停摆），命令被丢弃");
                        }
                    }
                    // 没有宿主：命令无处可去，直接丢弃（界面侧已按 `available` 门控）。
                    None => {}
                }
            }
            // 目录更新（启动时扫描完成）：重建注册表，重新装载当前工程。
            Ok(AudioMessage::SetCatalog(new_catalog)) => {
                crate::logging::info(format!(
                    "[startup] 音频线程收到目录更新（{} 条），开始重建宿主（进程入口 +{} ms）",
                    new_catalog.len(),
                    crate::boot_ms()
                ));
                catalog = new_catalog;
                // 重建前后尽量保持听感连续：记住位置与播放状态。
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                // 先把活着的插件实例取出来（重建后复用——插件状态与已打开的界面窗口因此
                // 跨重建保留），再释放旧宿主。
                let carried = take_usable_instances(&mut host, &available, &status);
                drop(host.take());
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    false,
                    carried,
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                signature = output_signature(output_device.as_deref());
                pending_signature = None;
                last_beats = status.heartbeats();
                stalled_polls = 0;
                // 用户/工程触发的重建是全新开始，退避清零。
                stall_backoff = 0;
            }
            Ok(AudioMessage::Load(project)) => {
                // 只在启动窗口内记一行；之后每次编辑都会装载工程，不能刷日志。
                if crate::boot_ms() < 20_000 {
                    crate::logging::info(format!(
                        "[startup] 音频线程收到工程装载，开始重建宿主（进程入口 +{} ms）",
                        crate::boot_ms()
                    ));
                }
                current = Some((*project).clone());
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                // 先把活着的插件实例取出来，让重建后的播放器复用——插件状态与已打开的
                // 界面窗口因此跨重建保留（改效果链 / 移动片段不再重置乐器、不再关窗）。
                let carried = take_usable_instances(&mut host, &available, &status);
                drop(host.take());
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    // 工程变化不改采样率（采样率取决于设备），沿用缓存即可。
                    false,
                    carried,
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                // 重建后记录当前设备身份，避免下一次轮询把同一设备误判为「变化」。
                signature = output_signature(output_device.as_deref());
                pending_signature = None;
                // 新流的基线：刚重建过，别把「还没跑第一块」当成停摆。
                last_beats = status.heartbeats();
                stalled_polls = 0;
                // 用户/工程触发的重建是全新开始，退避清零。
                stall_backoff = 0;
            }
            Ok(AudioMessage::LoadFresh(project)) => {
                current = Some((*project).clone());
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                drop(host.take());
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    false,
                    ReusableInstances::default(),
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                signature = output_signature(output_device.as_deref());
                pending_signature = None;
                last_beats = status.heartbeats();
                stalled_polls = 0;
                stall_backoff = 0;
            }
            Ok(AudioMessage::LoadReplacingTrack(project, target_track)) => {
                current = Some((*project).clone());
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                let mut carried = take_usable_instances(&mut host, &available, &status);
                carried.instruments.remove(&target_track);
                carried.effects.remove(&target_track);
                drop(host.take());
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    false,
                    carried,
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                signature = output_signature(output_device.as_deref());
                pending_signature = None;
                last_beats = status.heartbeats();
                stalled_polls = 0;
                stall_backoff = 0;
            }
            Ok(AudioMessage::Retry) => {
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                // 先把活着的插件实例取出来，让重建后的播放器复用。
                let carried = take_usable_instances(&mut host, &available, &status);
                drop(host.take());
                // 设备可能换了：清采样率缓存后重新探测。
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    true,
                    carried,
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                signature = output_signature(output_device.as_deref());
                pending_signature = None;
                last_beats = status.heartbeats();
                stalled_polls = 0;
                // 用户/工程触发的重建是全新开始，退避清零。
                stall_backoff = 0;
            }
            Ok(AudioMessage::SetOutputDevice(device)) => {
                // 没变就不打断当前流：重复点击同名设备不该丢一声。
                if output_device == device {
                    continue;
                }
                output_device = device;
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                let carried = take_usable_instances(&mut host, &available, &status);
                drop(host.take());
                // 换了设备：采样率缓存必须失效，按新设备重新解析。
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    true,
                    carried,
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                signature = output_signature(output_device.as_deref());
                pending_signature = None;
                last_beats = status.heartbeats();
                stalled_polls = 0;
                stall_backoff = 0;
            }
            Ok(AudioMessage::ArmInput(device, reply)) => {
                let result = match host.as_mut() {
                    Some(h) => h
                        .arm_input(device.clone(), Arc::clone(&input_scope))
                        .map_err(|e| e.to_string()),
                    None => Err("音频输出不可用，无法打开输入设备".to_string()),
                };
                match reply {
                    Some(reply) => {
                        let _ = reply.send(result);
                    }
                    // 没人等在对面（界面启动时的自动选设备）：失败了只记一条日志。
                    None => {
                        if let Err(e) = result {
                            eprintln!("[audio] 打开输入设备失败：{e}");
                        }
                    }
                }
            }
            Ok(AudioMessage::DisarmInput) => {
                if let Some(h) = host.as_mut() {
                    h.disarm_input();
                }
            }
            Ok(AudioMessage::StartRecording(reply)) => {
                let result = match host.as_mut() {
                    Some(h) => h.start_recording().map_err(|e| e.to_string()),
                    None => Err("音频输出不可用，无法录音".to_string()),
                };
                let _ = reply.send(result);
            }
            Ok(AudioMessage::StopRecording(reply)) => {
                let captured = host.as_mut().and_then(|h| h.stop_recording());
                let _ = reply.send(captured);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // 设备换了，或上次建流失败/流已死：重建一次（保留位置与播放状态）。
                // `host.is_none()` 让建流失败后每秒自动重试；`status.dead()` 让「设备名
                // 没变但流死了」也能救。
                let now = output_signature(output_device.as_deref());
                // 「流还活着、但回调不再跑」是错误回调抓不到的失效：此时所有命令都排进
                // 队列没人消费，界面看着在播却一点声音都没有，**只有重启应用才能恢复**。
                // 靠回调心跳把它揪出来并重建——这正是「开独立面板后没声、重启也没声」的
                // 兜底（旧流可能已经停摆，新进程里又因为同样的竞争再停摆一次）。
                let beats = status.heartbeats();
                let stalled = stream_stalled(host.is_some() && !status.dead(), last_beats, beats);
                stalled_polls = if stalled { stalled_polls + 1 } else { 0 };
                last_beats = beats;
                // 回调跑过任何一块就算这条流是健康的：把退避清零，下次停摆仍按最灵敏的
                // 阈值抓（用户不该为「上次修过」多等半分钟）。
                if !stalled {
                    stall_backoff = 0;
                }
                // 阈值随「连续空手而归的重建次数」翻倍，见 `stall_polls_required`。
                let required = stall_polls_required(stall_backoff);
                let stalled_dead = stalled_polls >= required;
                if stalled_dead {
                    eprintln!(
                        "[audio] 输出流已连续 {} 次轮询没有回调（流还活着但不出声），重建（第 {} 次连续停摆）",
                        stalled_polls,
                        stall_backoff + 1
                    );
                }
                // 设备查询失败（`None`）本身**不**触发重建：查询可能只是瞬时的，而真的没
                // 设备时错误回调会把流标成 dead（上面那条分支会重建）。否则一次查询抖动就会
                // 白扔掉一条健康的流，还多两次「建流 → 丢弃」的抖动。
                //
                // 身份**变了**也要求连续两轮都探到同一个新值才动手：有些设备（蓝牙、聚合
                // 设备、刚被别的客户端改了格式的内建设备）会在两个采样率之间来回跳，
                // 一次抖动就重建一次的话，流会被反复推倒重来——而每次重建都要丢掉旧
                // AudioUnit 再建新的，正是最容易被卡成「有流、没回调」的时机。
                let changed = if now.is_none() {
                    pending_signature = None;
                    false
                } else if device_changed(signature.as_ref(), now.as_ref()) {
                    let confirmed = pending_signature.as_ref() == now.as_ref();
                    pending_signature = now.clone();
                    confirmed
                } else {
                    pending_signature = None;
                    false
                };
                // **只有设备名真的换了才重建**：蓝牙耳机在同一端点的 44.1/48 kHz 之间
                // 来回跳时，现有流通常仍然健康；每次跳档都重建会让播放/暂停一直排在
                // 重建后面（用户感觉「点什么都很卡」）。采样率变化要是真把流弄停了，
                // 下面的心跳看门狗会接住。
                let renamed = device_name_changed(signature.as_ref(), now.as_ref());
                let needs = host.is_none() || status.dead() || stalled_dead || (changed && renamed);
                if !needs {
                    // 只是采样率变了、流还活着：更新记录，别让 `changed` 每轮都成立。
                    if changed {
                        signature = now;
                        pending_signature = None;
                    }
                    continue;
                }
                let why = if host.is_none() {
                    "没有宿主"
                } else if status.dead() {
                    "输出流报错"
                } else if stalled_dead {
                    "回调停摆"
                } else {
                    "输出设备切换"
                };
                if last_rebuild_why != Some(why) {
                    last_rebuild_why = Some(why);
                    crate::logging::info(format!(
                        "[audio] 重建宿主：{why}（连续停摆轮次 {stalled_polls}，退避 {stall_backoff}）"
                    ));
                }
                let was_playing = shared.is_playing();
                let frame = shared.position_frames();
                // 先把活着的插件实例取出来，让重建后的播放器复用——插件状态与已打开的
                // 界面窗口因此跨重建保留（改效果链 / 移动片段不再重置乐器、不再关窗）。
                // 停摆的流交不出实例，别为此白等 500 ms（控制命令还排在后面）。
                let carried = if stalled_dead {
                    ReusableInstances::default()
                } else {
                    take_usable_instances(&mut host, &available, &status)
                };
                drop(host.take());
                host = rebuild(
                    &current,
                    &catalog,
                    &editor_handles,
                    &assets,
                    output_device.as_deref(),
                    &shared,
                    &status,
                    &sample_rate,
                    &available,
                    &error,
                    &scope,
                    &meter,
                    &web_tap,
                    true,
                    carried,
                    &virtual_output,
                );
                restore_transport(&mut host, frame, was_playing);
                // 记录本次探测到（并已据此重建）的设备身份，稳住下一轮判定。
                signature = now;
                pending_signature = None;
                // 新流的基线：重建后从当前心跳重新开始数，避免把上一代的计数算进来。
                last_beats = status.heartbeats();
                stalled_polls = 0;
                // 只有「因为停摆而重建」才累加退避；设备换了 / 流真的死了不算——那是
                // 一次性事件，下一次仍然该按最灵敏的阈值抓。
                if stalled_dead {
                    stall_backoff += 1;
                }
            }
            // 退出前的有序停机：宿主在本线程释放（播放器里的插件实例随之析构），
            // 释放完再回复，控制侧据此确认「可以退出了」。
            Ok(AudioMessage::Shutdown(reply)) => {
                drop(host.take());
                let _ = reply.send(());
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // 退出前显式释放宿主，让设备立刻静音。
    drop(host);
}

/// 解析（并缓存）设备采样率；未知时探测一次。
fn resolve_sample_rate(cache: &AtomicU32, device: Option<&str>) -> Result<u32, String> {
    let cached = cache.load(Ordering::Relaxed);
    if cached != 0 {
        return Ok(cached);
    }
    match output_sample_rate(device) {
        Some(rate) => {
            cache.store(rate, Ordering::Relaxed);
            Ok(rate)
        }
        None => Err(match device {
            Some(name) => format!("音频输出设备「{name}」不可用"),
            None => "未找到可用的音频输出设备".to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    //! 真机冒烟：**这条链路**（AudioEngine → 音频线程 → cpal 设备）必须真的出声。
    //!
    //! 引擎侧的单测只能证明「渲染出来的 buffer 有波形」；这里证明的是「波形走到了设备」。
    //! 「内置合成器没有声音」这类问题正好落在两者之间，只有真开一条流才抓得到。

    use super::*;

    /// 一条内置合成器轨道 + 一个长音（用 JSON 造，免得模型加字段就得改测试）。
    fn synth_project() -> Project {
        serde_json::from_str(
            r#"{
                "name": "smoke",
                "transport": { "tempo": 120.0, "time_sig_num": 4, "time_sig_den": 4, "keyframes": [] },
                "tracks": [{
                    "id": 1,
                    "name": "Lead",
                    "instrument": { "plugin_id": "builtin.synth", "params": {}, "state": [] },
                    "clips": [{
                        "id": 1, "start": 0.0, "length": 4.0,
                        "notes": [{ "id": 1, "pitch": 69, "start": 0.0, "duration": 2.0, "velocity": 100, "volume": 100 }]
                    }],
                    "mixer": { "gain_db": 0.0, "pan": 0.0, "mute": false, "solo": false }
                }],
                "master": { "gain_db": 0.0, "pan": 0.0, "mute": false, "solo": false }
            }"#,
        )
        .expect("工程 JSON 应能解析")
    }

    /// 开一台真引擎；设备起不来（无头 CI）返回 `None`，测试据此跳过而不是失败。
    fn live_engine(project: &Project) -> Option<AudioEngine> {
        let handles: EditorHandles = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let engine = AudioEngine::new(project, Vec::new(), handles, Arc::new(AssetCache::new()));
        for _ in 0..60 {
            if engine.snapshot().available {
                return Some(engine);
            }
            thread::sleep(std::time::Duration::from_millis(50));
        }
        None
    }

    /// 最近一段输出的峰值（`scope` 是音频线程每块写进去的）。
    fn peak(engine: &AudioEngine) -> f32 {
        engine
            .scope_snapshot(512)
            .iter()
            .fold(0.0f32, |m, v| m.max(v.abs()))
    }

    /// 播放时内置合成器必须出声。
    #[test]
    fn builtin_synth_track_is_audible_while_playing() {
        let Some(engine) = live_engine(&synth_project()) else {
            return;
        };
        engine
            .send(TransportCommand::Play)
            .expect("实时可用时应能发命令");
        thread::sleep(std::time::Duration::from_millis(300));
        let playing = peak(&engine);
        let _ = engine.send(TransportCommand::Stop);
        assert!(playing > 1e-4, "内置合成器轨道必须出声（peak={playing}）");
    }

    /// 停止状态下按试听键也必须出声——合成器界面上的键盘走的就是这条路径。
    #[test]
    fn audition_note_is_audible_while_stopped() {
        let Some(engine) = live_engine(&synth_project()) else {
            return;
        };
        engine.audition_note(TrackId(1), 69, 100, true);
        thread::sleep(std::time::Duration::from_millis(200));
        let sounding = peak(&engine);
        engine.audition_note(TrackId(1), 69, 0, false);
        assert!(sounding > 1e-4, "试听音必须出声（peak={sounding}）");
    }
}
