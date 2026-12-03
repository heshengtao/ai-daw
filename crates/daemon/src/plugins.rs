//! 插件目录 → 注册表的装配。
//!
//! 扫描很慢，所以目录在启动时后台扫描一次、并缓存到磁盘；音频线程按 id 懒加载插件。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ai_daw_engine::model::Project;
use ai_daw_engine::registry::{missing_plugin, PluginRegistry, PluginSlot};
use ai_daw_host_vst3::{CatalogPlugin, HostError};

use crate::audio::EditorSlot;

/// 离线渲染期间收集到的问题（目前只有外部插件加载失败）。
///
/// 渲染不能因为一个坏插件就整首失败：工厂退回静音占位，把原因记在这里，调用方（MCP /
/// 导出 / 预览）再决定怎么呈现。
pub type LoadWarnings = Arc<Mutex<Vec<String>>>;

/// 「这个插件长什么样」的静态信息：参数表 + 能力描述符。
///
/// 只为了**不再为了看一眼参数去建第二个实例**。ACE Bridge 这类「同一时刻只允许一个实例」的
/// 插件，第二次实例化会弹「Bridge Exist」甚至卡在构造里——而参数表在第一件实例加载时就拿到了。
#[derive(Clone)]
pub struct LoadedPlugin {
    pub params: Vec<ai_daw_plugin_api::ParamInfo>,
    pub descriptor: ai_daw_plugin_api::PluginDescriptor,
    pub factory_presets: Vec<ai_daw_plugin_api::FactoryPreset>,
}

/// 已成功加载过的插件（plugin id → 静态信息）。
fn loaded() -> &'static Mutex<HashMap<String, Arc<LoadedPlugin>>> {
    static LOADED: std::sync::OnceLock<Mutex<HashMap<String, Arc<LoadedPlugin>>>> =
        std::sync::OnceLock::new();
    LOADED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 记下某个插件实例的参数表与描述符（同一个 id 只记第一次）。
fn remember_loaded(plugin_id: &str, plugin: &dyn ai_daw_plugin_api::Plugin) {
    let info = Arc::new(LoadedPlugin {
        params: plugin.params(),
        descriptor: plugin.descriptor(),
        factory_presets: plugin.factory_presets(),
    });
    loaded()
        .lock()
        .unwrap()
        .entry(plugin_id.to_string())
        .or_insert(info);
}

/// 取已加载插件的静态信息（没加载过时返回 `None`，调用方才去建临时实例）。
pub fn loaded_info(plugin_id: &str) -> Option<Arc<LoadedPlugin>> {
    loaded().lock().unwrap().get(plugin_id).map(Arc::clone)
}

/// 记下某个已加载插件的参数表与描述符（供 `plugin_params_with` 等只读路径复用）。
pub(crate) fn remember_loaded_plugin(plugin_id: &str, plugin: &dyn ai_daw_plugin_api::Plugin) {
    remember_loaded(plugin_id, plugin);
}

type LoadingSignal = Arc<(Mutex<bool>, Condvar)>;

fn loading_plugins() -> &'static Mutex<HashMap<String, LoadingSignal>> {
    static LOADING: OnceLock<Mutex<HashMap<String, LoadingSignal>>> = OnceLock::new();
    LOADING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 正在加载某件插件的守卫：退出作用域时自动唤醒所有等待该 `plugin_id` 的调用方。
///
/// 用来把「音频线程刚在加载 Kontakt 8」与「前端 `ensureParams` 并发来查参数表」合并成
/// 一次实例化——否则同一条模块线程上会排队建两三次 5–8 秒的 Kontakt 8 实例。
pub(crate) struct LoadGuard {
    plugin_id: String,
    signal: LoadingSignal,
}

impl Drop for LoadGuard {
    fn drop(&mut self) {
        if let Ok(mut done) = self.signal.0.lock() {
            *done = true;
            self.signal.1.notify_all();
        }
        if let Ok(mut map) = loading_plugins().lock() {
            if map
                .get(&self.plugin_id)
                .is_some_and(|existing| Arc::ptr_eq(existing, &self.signal))
            {
                map.remove(&self.plugin_id);
            }
        }
    }
}

/// 登记「`plugin_id` 正在加载」并返回作用域守卫。
pub(crate) fn begin_loading(plugin_id: &str) -> LoadGuard {
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    if let Ok(mut map) = loading_plugins().lock() {
        map.insert(plugin_id.to_string(), Arc::clone(&signal));
    }
    LoadGuard {
        plugin_id: plugin_id.to_string(),
        signal,
    }
}

/// 若另一条线程正在加载 `plugin_id`，等待它完成（最多 `timeout`）。
pub fn wait_if_loading(plugin_id: &str, timeout: Duration) {
    let Some(signal) = loading_plugins()
        .lock()
        .ok()
        .and_then(|map| map.get(plugin_id).cloned())
    else {
        return;
    };
    let Ok(mut done) = signal.0.lock() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while !*done {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let Ok((guard, _)) = signal.1.wait_timeout(done, remaining) else {
            break;
        };
        done = guard;
    }
}

fn load_errors() -> &'static Mutex<HashMap<(u64, PluginSlot, String), String>> {
    static ERRORS: OnceLock<Mutex<HashMap<(u64, PluginSlot, String), String>>> = OnceLock::new();
    ERRORS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn clear_load_error(track: u64, slot: PluginSlot, plugin_id: &str) {
    if let Ok(mut map) = load_errors().lock() {
        map.remove(&(track, slot, plugin_id.to_string()));
    }
}

fn record_load_error(track: u64, slot: PluginSlot, plugin_id: &str, reason: String) {
    if let Ok(mut map) = load_errors().lock() {
        map.insert((track, slot, plugin_id.to_string()), reason);
    }
}

/// 读取某条轨道槽位最近一次加载指定插件失败的原因（如有）。
pub fn load_error(track: u64, slot: PluginSlot, plugin_id: &str) -> Option<String> {
    load_errors()
        .lock()
        .ok()?
        .get(&(track, slot, plugin_id.to_string()))
        .cloned()
}

/// 依据扫描目录构建注册表：内置合成器 + 外部插件工厂 + 缺失占位。
///
/// 外部插件工厂在加载失败时退回静音占位，绝不让一条坏轨拖垮整首曲子；
/// 创建实例时顺带把「(轨道, 槽位) → 编辑器句柄」登记进 `editor_handles`，供界面打开原生窗口。
///
/// 实时路径用这个版本：VST3 在进程内加载，处理器不承担跨进程 IPC。
pub fn build_registry(
    catalog: &[CatalogPlugin],
    project: &Project,
    editor_handles: Arc<Mutex<HashMap<(u64, PluginSlot), EditorSlot>>>,
) -> PluginRegistry {
    build_registry_with(catalog, project, editor_handles, false, None)
}

/// 离线渲染用的注册表：VST3 走 helper 子进程加载，崩溃只杀掉 helper。
///
/// 为什么只对离线路径开启：隔离路径每个音频块都要一次 JSON + base64 的管道往返，实时回调
/// 付不起这个开销。离线渲染（预览 / 导出 / 分析）没有硬实时预算，换来的是「插件崩了应用
/// 还在」。
pub fn build_registry_for_offline_render(
    catalog: &[CatalogPlugin],
    project: &Project,
    editor_handles: Arc<Mutex<HashMap<(u64, PluginSlot), EditorSlot>>>,
    warnings: LoadWarnings,
) -> PluginRegistry {
    build_registry_with(catalog, project, editor_handles, true, Some(warnings))
}

fn build_registry_with(
    catalog: &[CatalogPlugin],
    project: &Project,
    editor_handles: Arc<Mutex<HashMap<(u64, PluginSlot), EditorSlot>>>,
    isolate_vst3: bool,
    warnings: Option<LoadWarnings>,
) -> PluginRegistry {
    let mut registry = PluginRegistry::with_builtins();

    for entry in catalog {
        let id = entry.id.clone();
        let fallback_id = id.clone();
        let display_name = entry.name.clone();
        let entry = entry.clone();
        let plugin_id = id.clone();
        let handles = Arc::clone(&editor_handles);
        let warnings = warnings.clone();
        registry.register(&id, move |track, slot| {
            // VST3 的实例必须在**它自己的插件线程**上创建：之后它的界面也只能在那条线程上开
            // （见 `host_vst3::plugin_thread`）。CLAP / AU 仍旧在主线程上初始化。
            //
            // 离线渲染（`isolate_vst3`）的实例只喂音频、不开界面，而且跑在 helper 子进程里，
            // 留在渲染线程上加载即可，免得把渲染和界面串起来。
            let on_plugin_thread = !isolate_vst3 && entry.format == "vst3";
            crate::logging::info(format!(
                "加载插件「{display_name}」（{}，轨 {} 槽 {slot:?}，线程={}）",
                entry.format,
                track.0,
                if on_plugin_thread { "插件" } else { "主" }
            ));

            // 上次把加载线程卡死过的插件：这一轮直接静音占位，**绝不再陪它卡一次**。
            // 用户点「重新扫描插件」会清空隔离名单，修好之后立刻重试。
            if !isolate_vst3 {
                clear_load_error(track.0, slot, &plugin_id);
                if let Some(blocked) = crate::quarantine::get(&entry.path) {
                    record_load_error(track.0, slot, &plugin_id, blocked.reason.clone());
                    crate::logging::info(format!(
                        "插件「{display_name}」已隔离，跳过加载：{}（重新扫描插件可重试）",
                        blocked.reason
                    ));
                    if let Some(warnings) = &warnings {
                        warnings.lock().unwrap().push(format!(
                            "插件「{display_name}」（{fallback_id}）上次加载未响应，已隔离并按静音处理：{}",
                            blocked.reason
                        ));
                    }
                    return missing_plugin(&fallback_id);
                }
            }

            let _load_guard = (!isolate_vst3).then(|| begin_loading(&plugin_id));
            let loaded = if isolate_vst3 {
                ai_daw_host_vst3::load_catalog_plugin_with_editor_mode(&entry, true)
            } else {
                ai_daw_host_vst3::load_catalog_plugin_on_host(&entry)
            };
            match loaded {
                Ok((plugin, handle)) => {
                    // 加载成功：这条插件要是以前被隔离过，现在可以解除。
                    crate::quarantine::forget(&entry.path);
                    remember_loaded(&plugin_id, plugin.as_ref());
                    if let Some(handle) = handle {
                        crate::logging::info(format!("插件「{display_name}」就绪（含界面）"));
                        handles.lock().unwrap().insert(
                            (track.0, slot),
                            EditorSlot {
                                handle,
                                plugin_id: plugin_id.clone(),
                                // 只有进程内的 VST3 才有「模块线程」；离线隔离与 CLAP / AU 没有。
                                module: on_plugin_thread.then(|| entry.path.clone()),
                            },
                        );
                    } else {
                        crate::logging::info(format!("插件「{display_name}」就绪（无界面）"));
                    }
                    plugin
                }
                Err(err) => {
                    if !isolate_vst3 {
                        record_load_error(track.0, slot, &plugin_id, err.to_string());
                    }
                    // 超时 = 插件卡死：记进隔离名单，下次启动不再为它等待。
                    if matches!(err, HostError::Timeout(_)) && !isolate_vst3 {
                        crate::quarantine::note(
                            &entry.path,
                            &display_name,
                            &err.to_string(),
                        );
                    }
                    crate::logging::info(format!("插件「{display_name}」加载失败：{err}"));
                    // 一个坏插件只让**这条轨道**静音；把原因留给调用方（MCP 会写进分析结果）。
                    if let Some(warnings) = &warnings {
                        warnings.lock().unwrap().push(format!(
                            "插件「{display_name}」（{fallback_id}）加载失败，已按静音处理：{err}"
                        ));
                    }
                    missing_plugin(&fallback_id)
                }
            }
        });
    }

    // 用户导入的 SoundFont：每个预设都是一条独立插件。
    //
    // 内置的 18 件采样乐器是编译期固定的；用户库是运行期加进来的，所以放在这里而不是
    // `with_builtins`。字体在工厂里加载（工程装载线程，不是音频回调），导入时已经解析过
    // 一次并进了进程内缓存，所以这里通常是命中缓存。
    for reg in crate::soundfonts::registrations() {
        let key = reg.id.clone();
        let plugin_id = reg.id;
        let display_name = reg.name;
        let file = reg.file;
        let (bank, program) = (reg.bank, reg.program);
        let missing_id = plugin_id.clone();
        registry.register(&key, move |_track, _slot| {
            match ai_daw_instruments::user::load_font(&file) {
                Ok(font) => Box::new(ai_daw_instruments::SoundFontPlugin::user(
                    plugin_id.clone(),
                    display_name.clone(),
                    font,
                    bank,
                    program,
                )),
                Err(err) => {
                    // 库文件被删/损坏：这条轨道静音，工程照常打开。
                    crate::logging::info(format!("SoundFont「{display_name}」加载失败：{err}"));
                    missing_plugin(&missing_id)
                }
            }
        });
    }

    // 工程引用了、但本机目录里没有的插件 → 静音占位（否则该轨会被静默跳过）。
    let known: HashSet<String> = registry.ids().into_iter().collect();
    for id in referenced_plugin_ids(project) {
        if !known.contains(&id) {
            registry.register_missing(&id);
        }
    }

    registry
}

/// 就地创建「不需要插件目录」的实例：内置插件与用户导入的 SoundFont。
///
/// 参数表 / 描述符查询走这里——用户音色不在 [`PluginRegistry::with_builtins`] 里，也不在
/// 扫描目录里，直接用注册表或目录查都会得到「未知插件」。
pub fn builtin_instance(plugin_id: &str) -> Option<Box<dyn ai_daw_plugin_api::Plugin>> {
    if let Some(plugin) =
        PluginRegistry::with_builtins().create(plugin_id, ai_daw_engine::model::TrackId(0), PluginSlot::Instrument)
    {
        return Some(plugin);
    }
    let reg = crate::soundfonts::registrations()
        .into_iter()
        .find(|reg| reg.id == plugin_id)?;
    let font = ai_daw_instruments::user::load_font(&reg.file).ok()?;
    Some(Box::new(ai_daw_instruments::SoundFontPlugin::user(
        reg.id, reg.name, font, reg.bank, reg.program,
    )))
}

/// 工程里被引用到的插件 id（乐器 + 效果链），去重升序。
pub fn referenced_plugin_ids(project: &Project) -> Vec<String> {
    let mut out = Vec::new();
    for track in &project.tracks {
        if let Some(instrument) = &track.instrument {
            out.push(instrument.plugin_id.clone());
        }
        for effect in &track.effects {
            out.push(effect.plugin_id.clone());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 工程引用的插件里，有没有**外部插件**（目录里的 VST3 / CLAP / AU）。
///
/// 用来决定离线渲染前要不要「等一会儿」（见 `commands::EXTERNAL_PLUGIN_SETTLE_SECONDS`）：
/// 外部插件（尤其是采样流式音源）在 `prepare` 之后还要异步装载素材，这期间只出静音，而离线
/// 渲染快得多，会把这段静音原样录成「开头几个小节没声音」。
///
/// 内置插件是纯 DSP、没有可装载的东西，所以内置插件工程**不等**——预览与 AI 侧的
/// `analyze_project` 会被反复调用，这个等待不能白付。
pub fn uses_external_plugins(project: &Project, catalog: &[CatalogPlugin]) -> bool {
    if catalog.is_empty() {
        return false;
    }
    let external: HashSet<&str> = catalog.iter().map(|entry| entry.id.as_str()).collect();
    referenced_plugin_ids(project)
        .iter()
        .any(|id| external.contains(id.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use ai_daw_engine::bus::Engine;
    use ai_daw_engine::command::Command;
    use ai_daw_engine::event::{Actor, Event};
    use ai_daw_engine::model::Note;
    use ai_daw_engine::render::{render, RenderOptions};
    use ai_daw_host_vst3::MainThreadDispatch;

    /// 假主线程上执行过的任务数（证明 CLAP 的初始化确实被派到主线程了）。
    static MAIN_THREAD_TASKS: AtomicUsize = AtomicUsize::new(0);

    /// 假主线程：CLAP 的 `init` / 参数枚举 / `activate` 都必须落在它上面。
    struct FakeMainThread {
        tx: mpsc::Sender<Box<dyn FnOnce() + Send + 'static>>,
    }

    impl MainThreadDispatch for FakeMainThread {
        fn dispatch(&self, task: Box<dyn FnOnce() + Send + 'static>) -> bool {
            let (done_tx, done_rx) = mpsc::channel();
            let wrapped = Box::new(move || {
                task();
                MAIN_THREAD_TASKS.fetch_add(1, Ordering::SeqCst);
                let _ = done_tx.send(());
            });
            if self.tx.send(wrapped).is_err() {
                return false;
            }
            done_rx.recv().is_ok()
        }
    }

    fn install_fake_main_thread() {
        static INSTALLED: std::sync::Once = std::sync::Once::new();
        INSTALLED.call_once(|| {
            let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send + 'static>>();
            let (ready_tx, ready_rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("fake-main-thread".into())
                .spawn(move || {
                    ai_daw_host_vst3::mark_main_thread();
                    let _ = ready_tx.send(());
                    while let Ok(task) = rx.recv() {
                        task();
                    }
                })
                .expect("起假主线程");
            ready_rx.recv().expect("假主线程必须完成登记");
            ai_daw_host_vst3::set_main_thread_dispatch(Arc::new(FakeMainThread { tx }));
        });
    }

    /// 端到端：把 KR-106 的 **CLAP** 版挂到一条轨道上，离线渲染整首曲子。
    ///
    /// 走的就是应用里真实那条路径（注册表 → 加载插件 → 激活 → 逐块处理），只是没有 GUI。
    /// 它同时验证两件事：线程规则改过之后引擎整链路仍然出声；CLAP 的初始化确实被派发到了
    /// 主线程（否则应用里就会是那个「越线程 + 卡死」的老样子）。
    #[test]
    fn renders_a_track_hosting_the_clap_kr106() {
        // 先装派发器再扫描：扫描阶段也会实例化插件问它有没有界面。
        install_fake_main_thread();
        let catalog = ai_daw_host_vst3::scan_catalog();
        let Some(kr106) = catalog
            .iter()
            .find(|p| p.format == "clap" && p.name.contains("KR-106"))
        else {
            eprintln!("本机未安装 KR-106 的 clap 版本，跳过。");
            return;
        };

        let mut engine = Engine::new("clap-e2e");
        let events = engine.execute(Command::AddTrack { name: "KR".into() }, Actor::Human);
        let track = match events[0] {
            Event::TrackAdded { id, .. } => id,
            _ => unreachable!("AddTrack 应当产出 TrackAdded"),
        };
        engine.execute(
            Command::SetTrackInstrument {
                track,
                plugin_id: kr106.id.clone(),
            },
            Actor::Human,
        );
        let events = engine.execute(
            Command::AddClip {
                track,
                start: 0.0,
                length: 2.0,
            },
            Actor::Human,
        );
        let clip = match events[0] {
            Event::ClipAdded { clip, .. } => clip,
            _ => unreachable!("AddClip 应当产出 ClipAdded"),
        };
        engine.execute(
            Command::AddNote {
                track,
                clip,
                note: Note {
                    id: 0,
                    channel: None,
                    pressure: None,
                    pitch: 60,
                    start: 0.0,
                    duration: 1.0,
                    velocity: 100,
                    volume: 127,
                    offset: 0.0,
                    legato: false,
                    expr: ai_daw_engine::model::PitchExpression::NONE,
                    lyric: None,
                },
            },
            Actor::Human,
        );
        let project = engine.project().clone();

        let handles = Arc::new(Mutex::new(HashMap::new()));
        let registry = build_registry(&catalog, &project, Arc::clone(&handles));
        let options = RenderOptions {
            sample_rate: 44_100.0,
            tail_seconds: 0.5,
            settle_seconds: 0.0,
        };
        let buffer = render(&project, &registry, &options);

        assert!(
            MAIN_THREAD_TASKS.load(Ordering::SeqCst) > 0,
            "CLAP 的加载与激活必须派发到主线程执行"
        );
        assert!(
            buffer.peak() > 0.01,
            "挂 CLAP 插件的轨道必须出声（峰值 {}）",
            buffer.peak()
        );
    }

    /// 「离线渲染前要不要等一会儿」的判定：工程引用了**目录里的**外部插件才等。
    ///
    /// 这是「导出开头几个小节没声音」那个 bug 的修复开关（见 `commands::EXTERNAL_PLUGIN_SETTLE_SECONDS`），
    /// 判定一旦失效就会静默复发，所以钉住它：内置插件不等（预览 / `analyze_project` 会被反复调用，
    /// 不能白等）、缺失插件也不等（占位是透传的，没有东西在装载）。
    #[test]
    fn external_plugins_trigger_the_settle_wait() {
        use ai_daw_engine::model::{PluginInstance, Track, TrackId};
        use ai_daw_host_vst3::CatalogPlugin;
        use ai_daw_plugin_api::PluginKind;

        let catalog = vec![CatalogPlugin {
            id: "vst3:cool-synth".into(),
            name: "Cool Synth".into(),
            vendor: "ACME".into(),
            kind: PluginKind::Instrument,
            format: "vst3".into(),
            accepts_midi: true,
            has_editor: true,
            description: None,
            path: std::path::PathBuf::from("/tmp/CoolSynth.vst3"),
        }];

        let with_instrument = |plugin_id: &str| {
            let mut project = Project::new("p");
            project.tracks.push(Track {
                meta: None,
                output: None,
                id: TrackId(1),
                name: "T".into(),
                instrument: Some(PluginInstance {
                    plugin_id: plugin_id.into(),
                    params: Default::default(),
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
            project
        };

        assert!(
            uses_external_plugins(&with_instrument("vst3:cool-synth"), &catalog),
            "引用了目录里的外部插件 → 必须等（采样流式音源要时间装载）"
        );
        assert!(
            !uses_external_plugins(&with_instrument("builtin.synth.lead"), &catalog),
            "内置插件是纯 DSP → 不等"
        );
        assert!(
            !uses_external_plugins(&with_instrument("vst3:not-installed"), &catalog),
            "本机没有的插件只是占位 → 不等"
        );
        assert!(
            !uses_external_plugins(&with_instrument("vst3:cool-synth"), &[]),
            "目录还没扫出来（空目录）→ 不等：这一轮它只会是占位"
        );
    }

    /// 端到端：把 Apple 自带的 AU（DLSMusicDevice）挂到一条轨道上，离线渲染。
    ///
    /// 对应「在乐器/效果器里选 AU 插件直接闪退」那个问题：走的就是应用里真实那条路径
    /// （注册表 → 工厂 → `from_loaded` → `prepare` → `process`），并且 `process` 跑在**非主线程**上。
    #[test]
    fn renders_a_track_hosting_an_au() {
        install_fake_main_thread();
        let catalog = ai_daw_host_vst3::scan_catalog();
        let Some(entry) = catalog.iter().find(|p| p.id == "au:aumu:dls:appl") else {
            eprintln!("本机未安装 DLSMusicDevice，跳过。");
            return;
        };

        let mut engine = Engine::new("au-e2e");
        let events = engine.execute(Command::AddTrack { name: "AU".into() }, Actor::Human);
        let track = match events[0] {
            Event::TrackAdded { id, .. } => id,
            _ => unreachable!("AddTrack 应当产出 TrackAdded"),
        };
        engine.execute(
            Command::SetTrackInstrument {
                track,
                plugin_id: entry.id.clone(),
            },
            Actor::Human,
        );
        let events = engine.execute(
            Command::AddClip {
                track,
                start: 0.0,
                length: 2.0,
            },
            Actor::Human,
        );
        let clip = match events[0] {
            Event::ClipAdded { clip, .. } => clip,
            _ => unreachable!("AddClip 应当产出 ClipAdded"),
        };
        engine.execute(
            Command::AddNote {
                track,
                clip,
                note: Note {
                    id: 0,
                    channel: None,
                    pressure: None,
                    pitch: 60,
                    start: 0.0,
                    duration: 1.0,
                    velocity: 100,
                    volume: 127,
                    offset: 0.0,
                    legato: false,
                    expr: ai_daw_engine::model::PitchExpression::NONE,
                    lyric: None,
                },
            },
            Actor::Human,
        );
        let project = engine.project().clone();

        let handles = Arc::new(Mutex::new(HashMap::new()));
        let registry = build_registry(&catalog, &project, Arc::clone(&handles));
        let options = RenderOptions {
            sample_rate: 44_100.0,
            tail_seconds: 0.5,
            settle_seconds: 0.0,
        };
        let buffer = render(&project, &registry, &options);

        assert!(
            buffer.peak() > 0.001,
            "挂 AU 插件的轨道必须出声（峰值 {}）",
            buffer.peak()
        );
    }

    /// 离线渲染注册表：VST3 走隔离加载，坏插件退回静音占位并把原因记录下来。
    ///
    /// 2026-10-20 的闪退就是 RdPiano 在 `dlopen` 后的构造函数里 `SIGBUS`。隔离之后同样的
    /// 崩溃只会杀掉 helper，工厂拿到错误、返回占位；这条测试钉住「错误不会向上冒成整个
    /// 渲染失败，也不会被静默吞掉」。
    #[test]
    fn offline_registry_reports_a_broken_vst3_and_falls_back_to_silence() {
        let id = "vst3:DEADBEEFDEADBEEFDEADBEEFDEADBEEF".to_string();
        let catalog = vec![CatalogPlugin {
            id: id.clone(),
            name: "Broken".into(),
            vendor: "test".into(),
            kind: ai_daw_plugin_api::PluginKind::Instrument,
            format: "vst3".into(),
            accepts_midi: true,
            has_editor: false,
            description: None,
            path: std::path::PathBuf::from("/nonexistent/Broken.vst3"),
        }];

        let mut engine = Engine::new("offline-isolation");
        let events = engine.execute(
            Command::AddTrack {
                name: "Broken".into(),
            },
            Actor::Human,
        );
        let track = match events[0] {
            Event::TrackAdded { id, .. } => id,
            _ => unreachable!("AddTrack 应当产出 TrackAdded"),
        };
        engine.execute(
            Command::SetTrackInstrument {
                track,
                plugin_id: id.clone(),
            },
            Actor::Human,
        );
        let project = engine.project().clone();

        let warnings: LoadWarnings = Arc::new(Mutex::new(Vec::new()));
        let handles = Arc::new(Mutex::new(HashMap::new()));
        let registry =
            build_registry_for_offline_render(&catalog, &project, handles, Arc::clone(&warnings));

        let plugin = registry
            .create(&id, track, PluginSlot::Instrument)
            .expect("目录里的插件应当有工厂");
        assert!(plugin.is_placeholder(), "加载失败必须退回静音占位");

        let warnings = warnings.lock().unwrap();
        assert!(
            warnings.iter().any(|w| w.contains(&id)),
            "必须记录加载失败（不是静默静音）：{warnings:?}"
        );
    }

    /// 手动端到端：用**本机会话里的真实工程**跑一次隔离离线渲染。
    ///
    /// 走的正是 2026-10-20 闪退那条路径（`analyze_project` → `render_offline` →
    /// `build_registry` → 加载 RdPiano）。默认 `#[ignore]`：它依赖本机的 session 与插件，
    /// CI 上没有意义。本机专门跑：
    ///
    /// ```text
    /// cd src-tauri
    /// cargo test --lib manual_offline_render_of_local_session -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机会话与已安装插件"]
    fn manual_offline_render_of_local_session() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let app_dir =
            std::path::PathBuf::from(home).join("Library/Application Support/com.aidaw.app");
        let Some(session) = crate::session::read_session(&app_dir.join("session.json")) else {
            eprintln!("没有本机会话，跳过。");
            return;
        };

        // 测试进程旁边没有 Tauri 放好的 sidecar，显式指向构建脚本的产物。
        let binaries = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries");
        if let Ok(entries) = std::fs::read_dir(&binaries) {
            if let Some(helper) = entries.flatten().map(|e| e.path()).find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("vst3-host-helper-"))
            }) {
                std::env::set_var("VST3_HOST_HELPER_PATH", helper);
            }
        }

        let catalog = ai_daw_host_vst3::scan_catalog_with(
            &[app_dir.join("plugins/vst3")],
            &[app_dir.join("plugins/clap")],
            &[],
        );
        let warnings: LoadWarnings = Arc::new(Mutex::new(Vec::new()));
        let inputs = crate::commands::RenderInputs {
            project: session.project,
            catalog,
            editor_handles: Arc::new(Mutex::new(HashMap::new())),
            samples: HashMap::new(),
            warnings: Arc::clone(&warnings),
        };

        let buffer = crate::commands::render_offline(inputs, 48_000, 0.0);
        eprintln!(
            "隔离渲染完成：{} 帧，峰值 {:.6}",
            buffer.frames(),
            buffer.peak()
        );
        eprintln!("warnings: {:?}", warnings.lock().unwrap());
    }
}
