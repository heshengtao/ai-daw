//! 插件原生界面（独立窗口）。
//!
//! 原生视图（macOS 的 NSView、Windows 的 HWND）没法嵌进网页视图里的某个 DOM 标签页，所以这里
//! 给插件开它**自己的顶层窗口**。窗口附着在**正在发声的那个实例**上，因此界面里的改动会实时
//! 作用到声音。
//!
//! 两种格式走不同路径：
//! - **VST3**：`vst3-host` 的 `PluginWindow` 负责建原生窗口并把插件视图挂进去。
//! - **CLAP**：插件的 GUI 扩展支持「浮动窗口」——窗口完全由插件自己创建与管理，宿主只需
//!   `create` + `show`，然后定期泵它的主线程回调。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ai_daw_plugin_api::{FactoryPreset, ParamId};

use crate::clap::{ClapEditorHandle, ClapGuiWindow};
use crate::error::HostError;
use crate::vst3::Vst3EditorHandle;

/// 与音频线程共享的插件实例句柄（供界面打开原生窗口）。
#[derive(Clone)]
pub enum EditorHandle {
    Vst3(Vst3EditorHandle),
    Clap(ClapEditorHandle),
    /// AU（仅 macOS）。
    #[cfg(target_os = "macos")]
    Au(crate::au::AuEditorHandle),
}

impl EditorHandle {
    /// 这个界面需要**宿主提供原生窗口**吗？需要的话给出插件建议的尺寸。
    ///
    /// - VST3：`vst3-host` 的 `PluginWindow` 自带建窗，宿主不用管 → `None`；
    /// - CLAP：只有「嵌入模式」的插件（比如 KR-106 的 CLAP）才需要 → `Some(size)`；
    /// - AU：宿主自建 `NSWindow` 承载插件自带视图 → `None`。
    ///
    /// 会去问插件实例，**必须在主 / UI 线程调用**。
    pub fn host_window_size(&self) -> Option<(u32, u32)> {
        match self {
            EditorHandle::Vst3(_) => None,
            EditorHandle::Clap(handle) => handle.host_view_size(),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(_) => None,
        }
    }

    /// 装上「插件要求改窗口大小」的回调（只有嵌入模式的插件会用到）。
    pub fn set_resize_handler(&self, handler: crate::clap::ResizeFn) {
        if let EditorHandle::Clap(handle) = self {
            handle.set_resize_handler(handler);
        }
    }

    /// 读插件的完整状态（供宿主在**重建播放器前**抢救、重建后 `load_state` 还原）。
    ///
    /// 在控制侧线程调用即可：CLAP 会自行派发到主线程，VST3 直接在当前线程取。
    /// 插件不支持状态存取（或读取失败）时返回空——空状态在恢复时会被忽略。
    ///
    /// VST3 的实例锁由音频线程按块持有，正常情况下几十微秒就能拿到。但插件线程可能正卡在
    /// 插件自己的调用里、一直不放锁——所以这里**最多等 [`STATE_LOCK_TIMEOUT`]**：宁可这一次
    /// 抢救不到状态，也不能让整个界面命令跟着卡死。
    pub fn save_state(&self) -> Vec<u8> {
        match self {
            EditorHandle::Vst3(handle) => {
                let work_handle = handle.clone();
                let work = move || {
                    match lock_vst3(&work_handle, STATE_LOCK_TIMEOUT) {
                        Some(plugin) => plugin.save_state().unwrap_or_default(),
                        None => Vec::new(),
                    }
                };
                match handle.module() {
                    Some(module) => crate::plugin_thread::run_on(
                        module,
                        crate::plugin_thread::STATE_TIMEOUT,
                        work,
                    )
                    .unwrap_or_default(),
                    None => work(),
                }
            }
            EditorHandle::Clap(handle) => handle.save_state(),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => handle.save_state(),
        }
    }

    /// 格式化参数显示值（委托对应格式后端）。
    pub fn format_param(&self, id: &ParamId, value: f32) -> Option<String> {
        match self {
            EditorHandle::Vst3(handle) => handle.format_param(id, value),
            EditorHandle::Clap(handle) => handle.format_param(id, value),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => handle.format_param(id, value),
        }
    }

    /// 枚举插件自报的出厂预设。
    pub fn factory_presets(&self) -> Vec<FactoryPreset> {
        match self {
            EditorHandle::Vst3(handle) => handle.factory_presets(),
            EditorHandle::Clap(handle) => handle.factory_presets(),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => handle.factory_presets(),
        }
    }

    /// 加载指定索引的出厂预设。
    pub fn load_factory_preset(&self, index: usize) -> Result<(), HostError> {
        match self {
            EditorHandle::Vst3(handle) => handle.load_factory_preset(index),
            EditorHandle::Clap(handle) => handle.load_factory_preset(index),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => handle.load_factory_preset(index),
        }
    }

    /// 把预设/记忆的二进制状态写入活着的插件实例。
    pub fn load_state(&self, state: &[u8]) -> Result<(), HostError> {
        match self {
            EditorHandle::Vst3(handle) => handle.load_state(state),
            EditorHandle::Clap(handle) => handle.load_state(state),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => handle.load_state(state),
        }
    }

    /// 读取所有参数的当前值。
    pub fn read_params(&self) -> BTreeMap<String, f32> {
        match self {
            EditorHandle::Vst3(handle) => handle.read_params(),
            EditorHandle::Clap(handle) => handle.read_params(),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => handle.read_params(),
        }
    }

    /// 服务插件发起的宿主回调请求（CLAP 的 `request_callback` → `on_main_thread`）。
    ///
    /// 由编辑器 ticker 定期调用，**与窗口是否打开无关**：插件可能在还没开界面时就请求
    /// 回调，不服务它就会让插件那边的线程一直等下去。**必须在主 / UI 线程调用。**
    pub fn service_requests(&self) {
        if let EditorHandle::Clap(handle) = self {
            handle.service_requests();
        }
    }

    /// 打开界面。
    ///
    /// `host_view` 是宿主原生视图的句柄（macOS 的 NSView / Windows 的 HWND），
    /// 只有需要嵌入的插件用得上——见 [`Self::host_window_size`]。
    ///
    /// `anchor` 是宿主主窗口的原生句柄：插件自己开的那扇原生窗口会被摆到它所在显示器的中央，
    /// 并**抬到最前**。不这么做，窗口只会落在左上角、被最大化的主窗口整扇盖住。
    ///
    /// **必须在主 / UI 线程调用。**
    pub fn open(
        &self,
        title: &str,
        host_view: Option<usize>,
        anchor: Option<isize>,
    ) -> Result<PluginEditorWindow, HostError> {
        // 开窗前后各拍一张快照：差集里那扇就是插件刚建的原生窗口。
        // VST3 由 `vst3-host` 建窗，CLAP 浮动窗口由插件自己建——两条路都靠这一手认出来。
        let before = crate::native_window::snapshot();
        let kind = match self {
            EditorHandle::Vst3(handle) => {
                if let Some(plugin) = lock_vst3(handle, Duration::from_millis(500)) {
                    if !plugin.has_editor() {
                        return Err(HostError::NoEditor);
                    }
                }
                let mut window = vst3_host::PluginWindow::new(handle.shared());
                window
                    .open()
                    .map_err(|e| HostError::Editor(e.to_string()))?;
                WindowKind::Vst3(window)
            }
            EditorHandle::Clap(handle) => WindowKind::Clap(handle.open_window(title, host_view)?),
            #[cfg(target_os = "macos")]
            EditorHandle::Au(handle) => WindowKind::Au(handle.open(title)?),
        };
        let window = PluginEditorWindow {
            kind,
            native: crate::native_window::find_opened(&before),
        };
        // 摆到用户眼前：标题用宿主给的「轨道名 - 插件名」，位置居中，Z 序抬到最前。
        if let Some(native) = window.native {
            crate::native_window::present(native, title, anchor);
        }
        Ok(window)
    }
}

/// 拿 VST3 实例锁，最多等 `timeout`。拿不到返回 `None`，**绝不无限等**。
///
/// 音频线程每块都会短暂持锁；插件线程可能正卡在插件自己的调用里一直不放锁。调用方（界面命令、
/// 状态抢救）都不能因此挂住——等不到就跳过这一次，下一拍再来。
pub(crate) fn lock_vst3<'a>(
    handle: &'a Vst3EditorHandle,
    timeout: Duration,
) -> Option<std::sync::MutexGuard<'a, vst3_host::Plugin>> {
    let deadline = Instant::now() + timeout;
    loop {
        match handle.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poison)) => return Some(poison.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

/// VST3 实例锁的最长等待（见 [`EditorHandle::save_state`]）。
const STATE_LOCK_TIMEOUT: Duration = Duration::from_millis(800);

/// 打开的窗口内部是哪种。
enum WindowKind {
    Vst3(vst3_host::PluginWindow),
    Clap(ClapGuiWindow),
    #[cfg(target_os = "macos")]
    Au(crate::au::AuEditorWindow),
}

/// 一个已打开的插件窗口。
pub struct PluginEditorWindow {
    kind: WindowKind,
    /// 插件自己开的那扇原生窗口句柄（嵌入宿主窗口的插件没有）。
    native: Option<crate::native_window::NativeWindow>,
}

impl PluginEditorWindow {
    /// 这扇窗口的原生句柄（供宿主把它抬到最前 / 查询状态）。
    pub fn native_handle(&self) -> Option<crate::native_window::NativeWindow> {
        self.native
    }

    /// 把窗口抬到最前（已打开时用户再点「打开界面」走这里）。
    pub fn focus(&self) {
        if let Some(native) = self.native {
            crate::native_window::raise(native);
        }
    }

    /// 每帧调用：把插件发起的窗口级事件（缩放、DPI、主线程回调）送进插件。
    ///
    /// 非阻塞：插件正被音频线程加锁处理时它会直接返回，下一帧再补。
    pub fn service(&self) {
        match &self.kind {
            WindowKind::Vst3(window) => {
                let _ = window.service_platform_events();
            }
            WindowKind::Clap(window) => window.service(),
            // AU 的窗口事件由应用自己的 NSApplication 事件循环处理，无需每帧泵。
            #[cfg(target_os = "macos")]
            WindowKind::Au(_) => {}
        }
    }

    /// 窗口是否还开着。
    pub fn is_open(&self) -> bool {
        match &self.kind {
            WindowKind::Vst3(window) => window.is_open(),
            WindowKind::Clap(window) => window.is_open(),
            #[cfg(target_os = "macos")]
            WindowKind::Au(window) => window.is_open(),
        }
    }

    /// 用户自己把窗口关了（宿主不会被通知，需要每帧轮询）。
    pub fn closed_by_user(&self) -> bool {
        !self.is_open()
    }

    /// 关闭窗口（`Drop` 也会做）。
    pub fn close(self) {
        match self.kind {
            WindowKind::Vst3(mut window) => window.close(),
            WindowKind::Clap(window) => window.close(),
            #[cfg(target_os = "macos")]
            WindowKind::Au(window) => window.close(),
        }
    }
}
