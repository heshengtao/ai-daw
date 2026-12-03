//! 退出前的有序收尾：把插件实例与它们的界面都送回**各自的线程**再退出。
//!
//! 为什么必须做：VST3 插件（Kontakt 8 是 Qt 程序）只能在自己的线程上销毁，否则 Qt 会报
//! `QObject::~QObject: Timers cannot be stopped from another thread`，随后整个进程
//! 0xC0000005——用户看到的就是「正常关窗，退出时反而崩了」。进程直接退时，Qt 的
//! 静态/线程局部对象会在错误的线程上被清理，同样会走到这条路上。
//!
//! 顺序不能反（见 [`shutdown_plugins`]）：
//! 1. 停音频并**等**音频线程把宿主（连同播放器里的插件实例）释放掉；
//! 2. 在**开窗的那条线程**上关掉还开着的插件界面；
//! 3. 清空编辑器句柄表：最后一个实例引用在这里释放，`Vst3EditorHandle::drop` 会把它
//!    派发回模块线程销毁；
//! 4. 给每个模块排一个「栅栏」任务并等它跑完，确保第 3 步派发的销毁真的执行了。
//!
//! 每一步都有超时：插件卡死时宁可退回旧行为（退出时崩一下），也不能让「关窗」卡住。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use ai_daw_engine::registry::PluginSlot;

use crate::state::{with_editor_windows, AppState};

/// 音频线程释放宿主的最长等待。
///
/// 正常情况几十毫秒就够（就是 drop 一条流）；等太久会让「关窗」显得卡。
const AUDIO_TIMEOUT: Duration = Duration::from_millis(1500);

/// 单个插件线程（模块）的最长等待。卡死的插件不能拖住退出。
const MODULE_TIMEOUT: Duration = Duration::from_millis(500);

/// 退出前的有序收尾。见模块文档。
pub fn shutdown_plugins(state: &AppState) {
    // 1) 停音频：宿主在音频线程上释放 → 播放器里的插件实例在它们各自的创建线程上析构。
    let audio_released = state.audio.shutdown(AUDIO_TIMEOUT);

    // 2) 还开着的界面：在**开它的那条线程**上关掉。
    //    优先读 `editor_modules`（窗口开在哪条线程就记在哪），拿不到再回退 `editor_handles`。
    let keys: Vec<(u64, PluginSlot)> = state
        .open_editors
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect();
    let window_modules = {
        let mut map = state.editor_modules.lock().unwrap();
        std::mem::take(&mut *map)
    };
    let mut by_module: HashMap<Option<PathBuf>, Vec<(u64, PluginSlot)>> = HashMap::new();
    let mut barrier_modules: Vec<PathBuf> = window_modules
        .values()
        .filter_map(|m| m.clone())
        .collect();
    for key in keys {
        let module = window_modules
            .get(&key)
            .cloned()
            .unwrap_or_else(|| state.editor_slot(key.0, key.1).and_then(|slot| slot.module));
        by_module.entry(module).or_default().push(key);
    }
    for (module, keys) in by_module {
        match module {
            Some(module) => {
                let _ = ai_daw_host_vst3::run_on(&module, MODULE_TIMEOUT, move || {
                    close_windows(keys)
                });
            }
            // CLAP / AU 的窗口就住在主线程上，而收尾本来就发生在主线程。
            None => close_windows(keys),
        }
    }

    // 3) 清空编辑器句柄表：实例的最后一个引用在这里释放。
    //    VST3 的 `Vst3EditorHandle::drop` 会把它派发回模块线程（见 `host_vst3::plugin_thread`），
    //    所以这里只是「递出去」，真正的析构发生在第 4 步的栅栏之前。
    {
        let mut handles = state.editor_handles.lock().unwrap();
        barrier_modules.extend(handles.values().filter_map(|slot| slot.module.clone()));
        handles.clear();
    }
    barrier_modules.sort();
    barrier_modules.dedup();

    // 4) 栅栏：第 3 步派发的销毁是排队的，等各自的线程把它们跑完再让进程退出。
    //    这样退出时 Qt 手里已经没有活着的插件对象，不会在错误的线程上析构。
    for module in barrier_modules {
        let _ = ai_daw_host_vst3::run_on(&module, MODULE_TIMEOUT, || {});
    }

    if !audio_released {
        crate::logging::info("[exit] 音频线程未在超时内释放宿主（照常退出）");
    }
}

/// 关掉这些窗口——必须在**开窗的那条线程**上调用。
fn close_windows(keys: Vec<(u64, PluginSlot)>) {
    for key in keys {
        if let Some(window) = with_editor_windows(|windows| windows.remove(&key)) {
            window.close();
        }
    }
}
