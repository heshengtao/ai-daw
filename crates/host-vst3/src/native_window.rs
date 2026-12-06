//! 插件原生窗口的「抬到最前 / 摆到用户眼前 / 改标题」。
//!
//! # 为什么需要
//!
//! VST3 的编辑器窗口是 `vst3-host` 用 `CreateWindowExW` + `ShowWindow(SW_SHOW)` 开的：
//! 它**不会**激活窗口，也不会调整 Z 序。在 Windows 上，一个非前台线程新开的窗口就这样
//! 老老实实待在已经最大化的主窗口后面——用户点「打开界面」看不到任何东西，还以为插件坏了。
//! CLAP 的浮动窗口同理，那扇窗完全归插件自己管，宿主只能事后把它抬起来。
//!
//! 这里做三件事，全部是「尽力而为」，失败也不影响插件本身：
//! 1. 开窗前后各拍一张「本进程顶层窗口」的快照，差集里认出插件刚开的那扇；
//! 2. 把它摆到主窗口所在显示器的中央（否则 `CW_USEDEFAULT` 会把它叠在左上角、被大窗口盖住）；
//! 3. 抬到最前并抢前台（含 `AttachThreadInput` 兜底——后台线程直接 `SetForegroundWindow`
//!    通常会被前台锁拦下）。
//!
//! 只有 Windows 有实现；其他平台是空操作（macOS 的编辑器由 AppKit 自己 `makeKeyAndOrderFront`）。

/// 一个原生窗口句柄（`HWND` 的 `isize` 形式，便于跨线程传递）。
pub type NativeWindow = isize;

/// 拍一张「本进程当前所有顶层窗口」的快照，用于开窗后做差集。
#[cfg(target_os = "windows")]
pub fn snapshot() -> Vec<NativeWindow> {
    use winapi::shared::minwindef::{BOOL, LPARAM, TRUE};
    use winapi::shared::windef::HWND;
    use winapi::um::processthreadsapi::GetCurrentProcessId;
    use winapi::um::winuser::{EnumWindows, GetWindowThreadProcessId};

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let windows = &mut *(lparam as *mut Vec<NativeWindow>);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == GetCurrentProcessId() {
            windows.push(hwnd as NativeWindow);
        }
        TRUE
    }

    let mut windows: Vec<NativeWindow> = Vec::new();
    // SAFETY: 回调只往 `windows` 里 push，生命周期覆盖本次 `EnumWindows`。
    unsafe {
        EnumWindows(
            Some(collect),
            &mut windows as *mut Vec<NativeWindow> as LPARAM,
        );
    }
    windows
}

#[cfg(not(target_os = "windows"))]
pub fn snapshot() -> Vec<NativeWindow> {
    Vec::new()
}

/// 在快照差集里认出插件刚开的那扇窗。
///
/// 优先认 `vst3-host` 的窗口类（`VST3PluginWindow`）；CLAP 浮动窗口的类名由插件决定，
/// 这时退回「可见、尺寸像一扇界面」的最大一扇。输入法、隐藏的消息窗一律排除。
#[cfg(target_os = "windows")]
pub fn find_opened(before: &[NativeWindow]) -> Option<NativeWindow> {
    use winapi::shared::windef::RECT;
    use winapi::um::winuser::{GetClassNameW, GetWindowRect, IsWindowVisible};

    let mut best: Option<(NativeWindow, i64, bool)> = None;
    for window in snapshot() {
        if before.contains(&window) {
            continue;
        }
        // SAFETY: 句柄来自刚拍的快照；只读查询，不会改变窗口状态。
        unsafe {
            if IsWindowVisible(window as _) == 0 {
                continue;
            }
            let mut class = [0u16; 256];
            let len = GetClassNameW(window as _, class.as_mut_ptr(), class.len() as i32);
            let class = String::from_utf16_lossy(&class[..len.max(0) as usize]);
            if is_helper_window(&class) {
                continue;
            }
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(window as _, &mut rect) == 0 {
                continue;
            }
            let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
            if width < 100 || height < 80 {
                continue; // 隐藏消息窗 / 工具条之类
            }
            let preferred = class == "VST3PluginWindow";
            let area = i64::from(width) * i64::from(height);
            if best.map_or(true, |(_, best_area, best_preferred)| {
                (preferred && !best_preferred) || (preferred == best_preferred && area > best_area)
            }) {
                best = Some((window, area, preferred));
            }
        }
    }
    best.map(|(window, _, _)| window)
}

#[cfg(not(target_os = "windows"))]
pub fn find_opened(_before: &[NativeWindow]) -> Option<NativeWindow> {
    None
}

/// 这些类名不是「插件界面」，认窗时要跳过。
///
/// **不要**按 `JUCE_*` 过滤：JUCE 插件的浮动界面本身就是 `JUCE_<hash>` 类名的顶层窗口
/// （ACE 那些 136x39 的隐藏消息窗也是这个类，但它们 `IsWindowVisible == 0`，靠可见性就能筛掉）。
#[cfg(target_os = "windows")]
fn is_helper_window(class: &str) -> bool {
    class == "IME"
        || class == "MSCTFIME UI"
        || class.starts_with("Sogou")
        || class.starts_with("SoPY")
        || class == "VST3EmbeddedEditor"
}

/// 改窗口标题（`vst3-host` 只会写「插件名 - VST3」，宿主换成「轨道名 - 插件名」）。
#[cfg(target_os = "windows")]
pub fn set_title(window: NativeWindow, title: &str) {
    use winapi::um::winuser::SetWindowTextW;

    let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` 以 NUL 结尾，生命周期覆盖本次调用。
    unsafe {
        SetWindowTextW(window as _, wide.as_ptr());
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_title(_window: NativeWindow, _title: &str) {}

/// 摆位置 + 改标题 + 抬到最前（开窗成功后的统一收尾）。
pub fn present(window: NativeWindow, title: &str, anchor: Option<NativeWindow>) {
    set_title(window, title);
    place(window, anchor);
    raise(window);
}

/// 把窗口摆到 `anchor` 所在显示器的中央。
///
/// 不摆的话，`CW_USEDEFAULT` 会把它放在左上角（约 (150,150)）——主窗口一最大化就整扇被盖住，
/// 这正是「点了打开界面却什么也没出现」的直接原因。
#[cfg(target_os = "windows")]
pub fn place(window: NativeWindow, anchor: Option<NativeWindow>) {
    use winapi::shared::windef::{HWND, RECT};
    use winapi::um::winuser::{
        GetMonitorInfoW, GetWindowRect, MonitorFromWindow, SetWindowPos, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };

    // SAFETY: 句柄都来自本进程；只读查询 + 一次移动窗口。
    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(window as _, &mut rect) == 0 {
            return;
        }
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return;
        }

        let reference: HWND = anchor
            .map(|handle| handle as HWND)
            .unwrap_or(std::ptr::null_mut());
        let monitor = MonitorFromWindow(reference, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return;
        }
        let work = info.rcWork;
        let (work_width, work_height) = (work.right - work.left, work.bottom - work.top);

        // 比工作区还大的界面贴左上角，别让标题栏跑到屏幕外。
        let x = work.left + ((work_width - width) / 2).max(0);
        let y = work.top + ((work_height - height) / 2).max(0);

        // 已经在目标位置就别动：用户把窗口拖走后再开同一插件，不该被强行拉回来。
        if (rect.left - x).abs() > 4 || (rect.top - y).abs() > 4 {
            SetWindowPos(
                window as _,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn place(_window: NativeWindow, _anchor: Option<NativeWindow>) {}

/// 把窗口抬到最前并尽量抢到前台。
///
/// `SetForegroundWindow` 在前台锁生效时会被忽略（调用方不是前台进程）；此时把当前线程临时
/// 接到前台线程的输入队列上再试一次——这是宿主替插件窗口抢焦点时的标准做法。
#[cfg(target_os = "windows")]
pub fn raise(window: NativeWindow) {
    use winapi::um::processthreadsapi::{GetCurrentProcessId, GetCurrentThreadId};
    use winapi::um::winuser::{
        AttachThreadInput, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
        IsIconic, IsWindow, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOP, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE,
    };

    // 句柄可能已经失效（插件被换掉 / 模块卸载后窗口跟着没了）。这时**绝不能**再对句柄动手：
    // `SetForegroundWindow` 遇到「属于别人、且线程不响应」的窗口会把调用方也拖住，界面看起来
    // 就像卡死。先确认它还是本进程里这扇窗，再操作。
    unsafe {
        if IsWindow(window as _) == 0 {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window as _, &mut pid);
        if pid != GetCurrentProcessId() {
            return;
        }
    }

    // SAFETY: 句柄来自本进程；全是窗口管理调用，没有内存所有权转移。
    unsafe {
        if IsIconic(window as _) != 0 {
            ShowWindow(window as _, SW_RESTORE);
        }
        SetWindowPos(
            window as _,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        BringWindowToTop(window as _);
        if SetForegroundWindow(window as _) != 0 {
            return;
        }

        let foreground = GetForegroundWindow();
        if foreground.is_null() {
            return;
        }
        let foreground_thread = GetWindowThreadProcessId(foreground, std::ptr::null_mut());
        let this_thread = GetCurrentThreadId();
        if foreground_thread == 0 || foreground_thread == this_thread {
            return;
        }
        if AttachThreadInput(foreground_thread, this_thread, 1) != 0 {
            SetForegroundWindow(window as _);
            SetWindowPos(
                window as _,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            AttachThreadInput(foreground_thread, this_thread, 0);
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn raise(_window: NativeWindow) {}

/// 鼠标动作类型（供 GUI Agent 对插件原生窗口发送坐标输入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    ClickLeft,
    DoubleClickLeft,
    ClickRight,
    Move,
    Wheel(i32),
}

/// 查询原生窗口当前屏幕矩形 `(left, top, width, height)`。
#[cfg(target_os = "windows")]
pub fn window_rect(window: NativeWindow) -> Option<(i32, i32, i32, i32)> {
    use winapi::shared::windef::RECT;
    use winapi::um::winuser::{GetWindowRect, IsWindow};

    unsafe {
        if IsWindow(window as _) == 0 {
            return None;
        }
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(window as _, &mut rect) == 0 {
            return None;
        }
        Some((
            rect.left,
            rect.top,
            (rect.right - rect.left).max(0),
            (rect.bottom - rect.top).max(0),
        ))
    }
}

#[cfg(not(target_os = "windows"))]
pub fn window_rect(_window: NativeWindow) -> Option<(i32, i32, i32, i32)> {
    None
}

/// 截取原生插件窗口为紧密排列的 24-bit RGB 缓冲 `(width, height, rgb_bytes)`。
///
/// 优先使用 `PrintWindow(..., PW_RENDERFULLCONTENT)`（支持 Direct2D/OpenGL/硬件加速插件界面），
/// 若返回失败或全黑帧，则自动回退到桌面 `BitBlt`。
#[cfg(target_os = "windows")]
pub fn capture_window_rgb(window: NativeWindow) -> Result<(u32, u32, Vec<u8>), String> {
    use std::ptr::null_mut;
    use winapi::shared::windef::RECT;
    use winapi::um::wingdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
    };
    use winapi::um::winuser::{GetDC, GetWindowRect, IsWindow, PrintWindow, ReleaseDC};

    const PW_RENDERFULLCONTENT: u32 = 2;

    unsafe {
        if IsWindow(window as _) == 0 {
            return Err("插件窗口句柄已失效或已关闭".into());
        }
    }
    raise(window);
    std::thread::sleep(std::time::Duration::from_millis(60));

    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(window as _, &mut rect) == 0 {
            return Err("获取插件窗口尺寸失败".into());
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return Err(format!("插件窗口尺寸异常 ({width}x{height})"));
        }

        let screen_dc = GetDC(null_mut());
        if screen_dc.is_null() {
            return Err("获取屏幕 DC 失败".into());
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(null_mut(), screen_dc);
            return Err("创建内存 DC 失败".into());
        }

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = width;
        // 负高度表示 top-down DIB，第一行就是屏幕最顶部，无需再上下翻转。
        bmi.bmiHeader.biHeight = -height;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits_ptr: *mut winapi::ctypes::c_void = null_mut();
        let bitmap = CreateDIBSection(
            mem_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            null_mut(),
            0,
        );
        if bitmap.is_null() || bits_ptr.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);
            return Err("创建 DIB 截图缓冲失败".into());
        }

        let old_obj = SelectObject(mem_dc, bitmap as _);
        let pixel_count = (width as usize) * (height as usize);
        let bgra_len = pixel_count * 4;
        std::ptr::write_bytes(bits_ptr as *mut u8, 0, bgra_len);

        let pw_ok = PrintWindow(window as _, mem_dc, PW_RENDERFULLCONTENT) != 0;
        let bgra_slice = std::slice::from_raw_parts(bits_ptr as *const u8, bgra_len);
        let non_blank = pw_ok && bgra_slice.chunks_exact(4).any(|px| (px[0] | px[1] | px[2]) != 0);

        if !non_blank {
            let _ = BitBlt(
                mem_dc,
                0,
                0,
                width,
                height,
                screen_dc,
                rect.left,
                rect.top,
                SRCCOPY,
            );
        }

        let bgra_slice = std::slice::from_raw_parts(bits_ptr as *const u8, bgra_len);
        let mut rgb = Vec::with_capacity(pixel_count * 3);
        for px in bgra_slice.chunks_exact(4) {
            rgb.push(px[2]); // R
            rgb.push(px[1]); // G
            rgb.push(px[0]); // B
        }

        SelectObject(mem_dc, old_obj);
        DeleteObject(bitmap as _);
        DeleteDC(mem_dc);
        ReleaseDC(null_mut(), screen_dc);

        Ok((width as u32, height as u32, rgb))
    }
}

#[cfg(not(target_os = "windows"))]
pub fn capture_window_rgb(_window: NativeWindow) -> Result<(u32, u32, Vec<u8>), String> {
    Err("当前平台暂不支持原生窗口直接截图".into())
}

/// 向插件窗口发送鼠标操作（`x`/`y` 为相对窗口左上角的像素坐标）。
///
/// 优先走桌面 `SendInput`；若当前会话没有可抢焦点的交互桌面（例如锁屏/后台会话），
/// 自动退回直接向最深层子窗口投递 `WM_MOUSEMOVE` / `WM_LBUTTONDOWN` / `WM_LBUTTONUP` 等窗口消息。
#[cfg(target_os = "windows")]
pub fn send_mouse(
    window: NativeWindow,
    x: i32,
    y: i32,
    action: MouseAction,
) -> Result<(), String> {
    use winapi::shared::minwindef::{LPARAM, WPARAM};
    use winapi::shared::windef::{HWND, POINT};
    use winapi::um::winuser::{
        ChildWindowFromPointEx, GetCursorPos, GetForegroundWindow, PostMessageW, ScreenToClient,
        SendInput, SetCursorPos, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, INPUT, INPUT_MOUSE,
        MK_LBUTTON, MK_RBUTTON, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };

    let (left, top, width, height) =
        window_rect(window).ok_or_else(|| "插件窗口句柄已失效或已关闭".to_string())?;
    if width <= 0 || height <= 0 {
        return Err("插件窗口尺寸异常".into());
    }
    raise(window);
    std::thread::sleep(std::time::Duration::from_millis(30));

    let sx = left + x.clamp(0, width - 1);
    let sy = top + y.clamp(0, height - 1);

    unsafe {
        let mut cursor_ok = false;
        if GetForegroundWindow() == (window as HWND) && SetCursorPos(sx, sy) != 0 {
            let mut actual = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut actual) != 0
                && (actual.x - sx).abs() <= 4
                && (actual.y - sy).abs() <= 4
            {
                cursor_ok = true;
            }
        }

        if cursor_ok {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let make_mouse = |flags: u32, mouse_data: u32| -> INPUT {
                let mut input: INPUT = std::mem::zeroed();
                input.type_ = INPUT_MOUSE;
                *input.u.mi_mut() = MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                };
                input
            };
            let send = |inputs: &mut [INPUT]| {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_mut_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                );
            };
            match action {
                MouseAction::Move => {}
                MouseAction::ClickLeft => {
                    let mut arr = [
                        make_mouse(MOUSEEVENTF_LEFTDOWN, 0),
                        make_mouse(MOUSEEVENTF_LEFTUP, 0),
                    ];
                    send(&mut arr);
                }
                MouseAction::DoubleClickLeft => {
                    let mut arr1 = [
                        make_mouse(MOUSEEVENTF_LEFTDOWN, 0),
                        make_mouse(MOUSEEVENTF_LEFTUP, 0),
                    ];
                    send(&mut arr1);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    let mut arr2 = [
                        make_mouse(MOUSEEVENTF_LEFTDOWN, 0),
                        make_mouse(MOUSEEVENTF_LEFTUP, 0),
                    ];
                    send(&mut arr2);
                }
                MouseAction::ClickRight => {
                    let mut arr = [
                        make_mouse(MOUSEEVENTF_RIGHTDOWN, 0),
                        make_mouse(MOUSEEVENTF_RIGHTUP, 0),
                    ];
                    send(&mut arr);
                }
                MouseAction::Wheel(delta) => {
                    let mut arr = [make_mouse(MOUSEEVENTF_WHEEL, delta as u32)];
                    send(&mut arr);
                }
            }
            return Ok(());
        }

        // 回退：直接给最深层子窗口发 Win32 鼠标消息（支持后台 / 锁屏 / 非交互桌面）。
        let screen_pt = POINT { x: sx, y: sy };
        let mut target: HWND = window as _;
        for _ in 0..16 {
            let mut pt = screen_pt;
            ScreenToClient(target, &mut pt);
            let next = ChildWindowFromPointEx(target, pt, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED);
            if next.is_null() || next == target {
                break;
            }
            target = next;
        }
        remember_child(window, target as NativeWindow);

        let mut client_pt = screen_pt;
        ScreenToClient(target, &mut client_pt);
        let lparam_client =
            (((client_pt.y as i16 as u16 as usize) << 16) | (client_pt.x as i16 as u16 as usize))
                as LPARAM;
        let lparam_screen =
            (((screen_pt.y as i16 as u16 as usize) << 16) | (screen_pt.x as i16 as u16 as usize))
                as LPARAM;

        PostMessageW(target, WM_MOUSEMOVE, 0, lparam_client);
        std::thread::sleep(std::time::Duration::from_millis(15));
        match action {
            MouseAction::Move => {}
            MouseAction::ClickLeft => {
                PostMessageW(target, WM_LBUTTONDOWN, MK_LBUTTON as WPARAM, lparam_client);
                std::thread::sleep(std::time::Duration::from_millis(25));
                PostMessageW(target, WM_LBUTTONUP, 0, lparam_client);
            }
            MouseAction::DoubleClickLeft => {
                PostMessageW(target, WM_LBUTTONDOWN, MK_LBUTTON as WPARAM, lparam_client);
                std::thread::sleep(std::time::Duration::from_millis(20));
                PostMessageW(target, WM_LBUTTONUP, 0, lparam_client);
                std::thread::sleep(std::time::Duration::from_millis(25));
                PostMessageW(target, WM_LBUTTONDBLCLK, MK_LBUTTON as WPARAM, lparam_client);
                std::thread::sleep(std::time::Duration::from_millis(20));
                PostMessageW(target, WM_LBUTTONUP, 0, lparam_client);
            }
            MouseAction::ClickRight => {
                PostMessageW(target, WM_RBUTTONDOWN, MK_RBUTTON as WPARAM, lparam_client);
                std::thread::sleep(std::time::Duration::from_millis(25));
                PostMessageW(target, WM_RBUTTONUP, 0, lparam_client);
            }
            MouseAction::Wheel(delta) => {
                let wparam = ((delta as i16 as u16 as usize) << 16) as WPARAM;
                PostMessageW(target, WM_MOUSEWHEEL, wparam, lparam_screen);
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn child_map() -> &'static std::sync::Mutex<std::collections::HashMap<NativeWindow, NativeWindow>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<NativeWindow, NativeWindow>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "windows")]
fn remember_child(window: NativeWindow, child: NativeWindow) {
    if let Ok(mut guard) = child_map().lock() {
        guard.insert(window, child);
    }
}

#[cfg(target_os = "windows")]
fn last_child_or_focus(window: NativeWindow) -> NativeWindow {
    use winapi::shared::windef::POINT;
    use winapi::um::winuser::{
        ChildWindowFromPointEx, GetGUIThreadInfo, GetWindowThreadProcessId, IsWindow,
        ScreenToClient, CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, GUITHREADINFO,
    };

    unsafe {
        let tid = GetWindowThreadProcessId(window as _, std::ptr::null_mut());
        if tid != 0 {
            let mut info: GUITHREADINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
            if GetGUIThreadInfo(tid, &mut info) != 0 && !info.hwndFocus.is_null() {
                return info.hwndFocus as NativeWindow;
            }
        }
    }

    if let Ok(guard) = child_map().lock() {
        if let Some(&ch) = guard.get(&window) {
            unsafe {
                if IsWindow(ch as _) != 0 {
                    return ch;
                }
            }
        }
    }

    if let Some((l, t, w, h)) = window_rect(window) {
        let screen_pt = POINT {
            x: l + w / 2,
            y: t + h / 2,
        };
        unsafe {
            let mut target = window as winapi::shared::windef::HWND;
            for _ in 0..16 {
                let mut pt = screen_pt;
                ScreenToClient(target, &mut pt);
                let next =
                    ChildWindowFromPointEx(target, pt, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED);
                if next.is_null() || next == target {
                    break;
                }
                target = next;
            }
            if IsWindow(target) != 0 {
                return target as NativeWindow;
            }
        }
    }
    window
}

#[cfg(not(target_os = "windows"))]
pub fn send_mouse(
    _window: NativeWindow,
    _x: i32,
    _y: i32,
    _action: MouseAction,
) -> Result<(), String> {
    Err("当前平台暂不支持原生窗口鼠标注入".into())
}

/// 向插件窗口发送 Unicode 文本输入。
#[cfg(target_os = "windows")]
pub fn send_text(window: NativeWindow, text: &str) -> Result<(), String> {
    use winapi::shared::minwindef::WPARAM;
    use winapi::shared::windef::HWND;
    use winapi::um::winuser::{
        GetForegroundWindow, IsWindow, PostMessageW, SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, WM_CHAR,
    };

    unsafe {
        if IsWindow(window as _) == 0 {
            return Err("插件窗口句柄已失效或已关闭".into());
        }
    }
    raise(window);
    std::thread::sleep(std::time::Duration::from_millis(30));

    unsafe {
        if GetForegroundWindow() == (window as HWND) {
            let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
            for unit in text.encode_utf16() {
                let mut down: INPUT = std::mem::zeroed();
                down.type_ = INPUT_KEYBOARD;
                *down.u.ki_mut() = KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                };
                let mut up: INPUT = std::mem::zeroed();
                up.type_ = INPUT_KEYBOARD;
                *up.u.ki_mut() = KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                };
                inputs.push(down);
                inputs.push(up);
            }
            if !inputs.is_empty() {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_mut_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                );
            }
        } else {
            let target = last_child_or_focus(window) as HWND;
            for unit in text.encode_utf16() {
                PostMessageW(target, WM_CHAR, unit as WPARAM, 1);
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn send_text(_window: NativeWindow, _text: &str) -> Result<(), String> {
    Err("当前平台暂不支持原生窗口文本输入".into())
}

/// 向插件窗口发送按键或组合键（如 `"enter"`, `"escape"`, `"down"`, `"ctrl+a"`, `"ctrl+f"`）。
#[cfg(target_os = "windows")]
pub fn send_key(window: NativeWindow, key: &str) -> Result<(), String> {
    use winapi::shared::minwindef::{LPARAM, WPARAM};
    use winapi::shared::windef::HWND;
    use winapi::um::winuser::{
        GetForegroundWindow, IsWindow, PostMessageW, SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1,
        VK_F10, VK_F11, VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME,
        VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
        WM_KEYDOWN, WM_KEYUP,
    };

    unsafe {
        if IsWindow(window as _) == 0 {
            return Err("插件窗口句柄已失效或已关闭".into());
        }
    }
    raise(window);
    std::thread::sleep(std::time::Duration::from_millis(30));

    let parts: Vec<String> = key
        .split('+')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("key 不能为空".into());
    }

    let mut modifiers: Vec<u16> = Vec::new();
    let main_part = parts.last().unwrap().as_str();
    for mod_part in &parts[..parts.len() - 1] {
        match mod_part.as_str() {
            "ctrl" | "control" => modifiers.push(VK_CONTROL as u16),
            "shift" => modifiers.push(VK_SHIFT as u16),
            other => return Err(format!("不支持的修饰键：{other}")),
        }
    }

    let vk: u16 = match main_part {
        "enter" | "return" => VK_RETURN as u16,
        "esc" | "escape" => VK_ESCAPE as u16,
        "tab" => VK_TAB as u16,
        "backspace" | "back" => VK_BACK as u16,
        "delete" | "del" => VK_DELETE as u16,
        "space" => VK_SPACE as u16,
        "up" | "arrowup" => VK_UP as u16,
        "down" | "arrowdown" => VK_DOWN as u16,
        "left" | "arrowleft" => VK_LEFT as u16,
        "right" | "arrowright" => VK_RIGHT as u16,
        "home" => VK_HOME as u16,
        "end" => VK_END as u16,
        "pageup" => VK_PRIOR as u16,
        "pagedown" => VK_NEXT as u16,
        "f1" => VK_F1 as u16,
        "f2" => VK_F2 as u16,
        "f3" => VK_F3 as u16,
        "f4" => VK_F4 as u16,
        "f5" => VK_F5 as u16,
        "f6" => VK_F6 as u16,
        "f7" => VK_F7 as u16,
        "f8" => VK_F8 as u16,
        "f9" => VK_F9 as u16,
        "f10" => VK_F10 as u16,
        "f11" => VK_F11 as u16,
        "f12" => VK_F12 as u16,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                b.to_ascii_uppercase() as u16
            } else {
                return Err(format!("不支持的按键：{key}"));
            }
        }
        _ => return Err(format!("不支持的按键：{key}")),
    };

    let make_vk = |code: u16, flags: u32| -> INPUT {
        unsafe {
            let mut input: INPUT = std::mem::zeroed();
            input.type_ = INPUT_KEYBOARD;
            *input.u.ki_mut() = KEYBDINPUT {
                wVk: code,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            };
            input
        }
    };

    unsafe {
        if GetForegroundWindow() == (window as HWND) {
            let mut inputs = Vec::new();
            for &m in &modifiers {
                inputs.push(make_vk(m, 0));
            }
            inputs.push(make_vk(vk, 0));
            inputs.push(make_vk(vk, KEYEVENTF_KEYUP));
            for &m in modifiers.iter().rev() {
                inputs.push(make_vk(m, KEYEVENTF_KEYUP));
            }
            SendInput(
                inputs.len() as u32,
                inputs.as_mut_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        } else {
            let target = last_child_or_focus(window) as HWND;
            for &m in &modifiers {
                PostMessageW(target, WM_KEYDOWN, m as WPARAM, 1);
            }
            PostMessageW(target, WM_KEYDOWN, vk as WPARAM, 1);
            std::thread::sleep(std::time::Duration::from_millis(20));
            PostMessageW(target, WM_KEYUP, vk as WPARAM, 0xC000_0001u32 as LPARAM);
            for &m in modifiers.iter().rev() {
                PostMessageW(target, WM_KEYUP, m as WPARAM, 0xC000_0001u32 as LPARAM);
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn send_key(_window: NativeWindow, _key: &str) -> Result<(), String> {
    Err("当前平台暂不支持原生窗口按键发送".into())
}

/// 尝试通过 `WM_DROPFILES` 把文件投递给插件窗口（或其指定坐标下的子窗口）。
#[cfg(target_os = "windows")]
pub fn drop_file(
    window: NativeWindow,
    file_path: &str,
    x: Option<i32>,
    y: Option<i32>,
) -> Result<(), String> {
    use winapi::shared::minwindef::WPARAM;
    use winapi::shared::windef::{HWND, POINT};
    use winapi::um::winbase::{GlobalAlloc, GlobalFree, GlobalLock, GlobalUnlock, GHND};
    use winapi::um::winuser::{
        ChildWindowFromPointEx, IsWindow, PostMessageW, ScreenToClient, CWP_SKIPDISABLED,
        CWP_SKIPINVISIBLE, WM_DROPFILES,
    };

    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt: POINT,
        f_nc: i32,
        f_wide: i32,
    }

    if !std::path::Path::new(file_path).exists() {
        return Err(format!("文件不存在：{file_path}"));
    }
    let (left, top, width, height) =
        window_rect(window).ok_or_else(|| "插件窗口句柄已失效或已关闭".to_string())?;
    raise(window);
    std::thread::sleep(std::time::Duration::from_millis(30));

    let rx = x.unwrap_or(width / 2).clamp(0, width.saturating_sub(1));
    let ry = y.unwrap_or(height / 2).clamp(0, height.saturating_sub(1));
    let mut pt = POINT {
        x: left + rx,
        y: top + ry,
    };

    unsafe {
        if IsWindow(window as _) == 0 {
            return Err("插件窗口句柄已失效".into());
        }
        let mut client_pt = pt;
        ScreenToClient(window as _, &mut client_pt);
        let child = ChildWindowFromPointEx(
            window as _,
            client_pt,
            CWP_SKIPINVISIBLE | CWP_SKIPDISABLED,
        );
        let target: HWND = if !child.is_null() { child } else { window as _ };
        ScreenToClient(target, &mut pt);

        let wide: Vec<u16> = file_path.encode_utf16().chain([0u16, 0u16]).collect();
        let header_size = std::mem::size_of::<DropFiles>();
        let total_bytes = header_size + wide.len() * 2;
        let hglobal = GlobalAlloc(GHND, total_bytes);
        if hglobal.is_null() {
            return Err("分配 DROPFILES 内存失败".into());
        }
        let ptr = GlobalLock(hglobal) as *mut u8;
        if ptr.is_null() {
            GlobalFree(hglobal);
            return Err("锁定 DROPFILES 内存失败".into());
        }
        let header = DropFiles {
            p_files: header_size as u32,
            pt,
            f_nc: 0,
            f_wide: 1,
        };
        std::ptr::copy_nonoverlapping(&header as *const DropFiles as *const u8, ptr, header_size);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            ptr.add(header_size),
            wide.len() * 2,
        );
        GlobalUnlock(hglobal);

        if PostMessageW(target, WM_DROPFILES, hglobal as WPARAM, 0) == 0 {
            GlobalFree(hglobal);
            return Err("投递 WM_DROPFILES 消息失败".into());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn drop_file(
    _window: NativeWindow,
    _file_path: &str,
    _x: Option<i32>,
    _y: Option<i32>,
) -> Result<(), String> {
    Err("当前平台暂不支持原生窗口文件拖放".into())
}
