//! Phase 2：插件原生窗口 GUI Agent MCP 原语。
//!
//! 让 MCP 客户端可以：
//! 1. 打开/关闭轨道乐器或效果器的原生插件窗口；
//! 2. 截图（JPEG）观察插件真实界面（库浏览器、旋钮、音色名称）；
//! 3. 向窗口发送局部坐标点击/双击/右键/滚轮、键盘文本/快捷键与文件拖放；
//! 4. 轮询等待插件内部状态稳定并同步回工程，然后配合 `save_sound_memory` 永久缓存。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Value};

use ai_daw_engine::model::TrackId;
use ai_daw_engine::registry::PluginSlot;
use ai_daw_host_vst3::native_window::{self, MouseAction, NativeWindow};

use crate::commands;
use crate::state::AppState;
use crate::tauri_api::{AppHandle, Manager};

fn resolve_slot(
    state: &AppState,
    track: u64,
    effect_index: Option<usize>,
) -> Result<(PluginSlot, String, String), String> {
    let engine = state.engine.lock().unwrap();
    let project = engine.project();
    let t = project
        .track(TrackId(track))
        .ok_or_else(|| format!("轨道 {track} 不存在"))?;
    let tname = t.name.clone();
    match effect_index {
        None => {
            let inst = t
                .instrument
                .as_ref()
                .ok_or_else(|| format!("轨道 {track} 没有挂载乐器"))?;
            Ok((PluginSlot::Instrument, inst.plugin_id.clone(), tname))
        }
        Some(idx) => {
            let fx = t
                .effects
                .get(idx)
                .ok_or_else(|| format!("轨道 {track} 效果链序号 {idx} 越界"))?;
            Ok((PluginSlot::Effect(idx), fx.plugin_id.clone(), tname))
        }
    }
}

fn slot_label(slot: PluginSlot) -> String {
    match slot {
        PluginSlot::Instrument => "instrument".into(),
        PluginSlot::Effect(idx) => format!("effect-{idx}"),
    }
}

fn editor_state_bytes(state: &AppState, track: u64, slot: PluginSlot, plugin_id: &str) -> Vec<u8> {
    let handle = state
        .editor_handles
        .lock()
        .unwrap()
        .get(&(track, slot))
        .filter(|e| e.plugin_id == plugin_id)
        .map(|e| e.handle.clone());
    handle.map(|h| h.save_state()).unwrap_or_default()
}

fn native_hwnd(state: &AppState, track: u64, slot: PluginSlot) -> Result<NativeWindow, String> {
    state
        .editor_windows
        .lock()
        .unwrap()
        .get(&(track, slot))
        .copied()
        .ok_or_else(|| {
            format!(
                "轨道 {track} 的 {} 尚未打开原生窗口（或该插件不支持独立原生句柄）；请先调用 open_plugin_window",
                slot_label(slot)
            )
        })
}

pub fn open_plugin_window(
    app: &AppHandle,
    track: u64,
    effect_index: Option<usize>,
) -> Result<Value, String> {
    let state = app.state::<Arc<AppState>>();
    let (slot, plugin_id, track_name) = resolve_slot(&state, track, effect_index)?;
    let title = format!("{track_name} ({plugin_id})");

    match slot {
        PluginSlot::Instrument => {
            commands::open_plugin_window(app.clone(), state.clone(), track, title)?;
        }
        PluginSlot::Effect(_) => {
            commands::open_effect_plugin_window(
                app.clone(),
                state.clone(),
                track,
                plugin_id.clone(),
                title,
            )?;
        }
    }

    let hwnd = state.editor_windows.lock().unwrap().get(&(track, slot)).copied();
    let rect = hwnd.and_then(native_window::window_rect).map(|(l, t, w, h)| {
        json!({ "left": l, "top": t, "width": w, "height": h })
    });
    let state_bytes = editor_state_bytes(&state, track, slot, &plugin_id).len();

    Ok(json!({
        "track": track,
        "slot": slot_label(slot),
        "plugin_id": plugin_id,
        "open": true,
        "rect": rect,
        "state_bytes": state_bytes,
    }))
}

pub fn close_plugin_window(
    app: &AppHandle,
    track: u64,
    effect_index: Option<usize>,
) -> Result<Value, String> {
    let state = app.state::<Arc<AppState>>();
    let (slot, plugin_id, _) = resolve_slot(&state, track, effect_index)?;

    // 关闭前先把插件内部改动抢救进工程。
    commands::capture_plugin_states(&state);
    let state_bytes = {
        let engine = state.engine.lock().unwrap();
        engine
            .project()
            .track(TrackId(track))
            .map(|t| match slot {
                PluginSlot::Instrument => t.instrument.as_ref().map_or(0, |i| i.state.len()),
                PluginSlot::Effect(idx) => t.effects.get(idx).map_or(0, |f| f.state.len()),
            })
            .unwrap_or(0)
    };

    match slot {
        PluginSlot::Instrument => {
            commands::close_plugin_window(app.clone(), track)?;
        }
        PluginSlot::Effect(_) => {
            commands::close_effect_plugin_window(app.clone(), state.clone(), track, plugin_id.clone())?;
        }
    }

    Ok(json!({
        "track": track,
        "slot": slot_label(slot),
        "plugin_id": plugin_id,
        "closed": true,
        "state_bytes": state_bytes,
    }))
}

pub fn capture_plugin_window(
    app: &AppHandle,
    track: u64,
    effect_index: Option<usize>,
    save_path: Option<&str>,
    quality: Option<u8>,
    include_base64: bool,
) -> Result<Value, String> {
    let state = app.state::<Arc<AppState>>();
    let (slot, plugin_id, _) = resolve_slot(&state, track, effect_index)?;
    let hwnd = native_hwnd(&state, track, slot)?;
    let (width, height, rgb) = native_window::capture_window_rgb(hwnd)?;

    let q = quality.unwrap_or(82).clamp(30, 98);
    let mut jpeg = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut jpeg, q);
    encoder
        .encode(&rgb, width as u16, height as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("JPEG 编码失败：{e}"))?;

    let out_path = match save_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => state
            .host()
            .data_dir()
            .join("plugin-captures")
            .join(format!("track-{track}-{}.jpg", slot_label(slot))),
    };
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建截图目录 {} 失败：{e}", parent.display()))?;
    }
    std::fs::write(&out_path, &jpeg)
        .map_err(|e| format!("写入截图 {} 失败：{e}", out_path.display()))?;

    let state_bytes = editor_state_bytes(&state, track, slot, &plugin_id).len();
    let mut result = json!({
        "track": track,
        "slot": slot_label(slot),
        "plugin_id": plugin_id,
        "path": out_path.to_string_lossy(),
        "width": width,
        "height": height,
        "jpeg_bytes": jpeg.len(),
        "state_bytes": state_bytes,
    });
    if include_base64 {
        result["base64"] = Value::String(BASE64.encode(&jpeg));
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn interact_plugin_window(
    app: &AppHandle,
    track: u64,
    effect_index: Option<usize>,
    action: &str,
    x: Option<i32>,
    y: Option<i32>,
    delta: Option<i32>,
    text: Option<&str>,
    key: Option<&str>,
    file_path: Option<&str>,
    wait_ms: Option<u64>,
) -> Result<Value, String> {
    let state = app.state::<Arc<AppState>>();
    let (slot, plugin_id, _) = resolve_slot(&state, track, effect_index)?;
    let hwnd = native_hwnd(&state, track, slot)?;
    let before_len = editor_state_bytes(&state, track, slot, &plugin_id).len();

    let act = action.trim().to_ascii_lowercase();
    match act.as_str() {
        "click" => {
            let x = x.ok_or_else(|| "click 需要 x 坐标".to_string())?;
            let y = y.ok_or_else(|| "click 需要 y 坐标".to_string())?;
            native_window::send_mouse(hwnd, x, y, MouseAction::ClickLeft)?;
        }
        "double_click" => {
            let x = x.ok_or_else(|| "double_click 需要 x 坐标".to_string())?;
            let y = y.ok_or_else(|| "double_click 需要 y 坐标".to_string())?;
            native_window::send_mouse(hwnd, x, y, MouseAction::DoubleClickLeft)?;
        }
        "right_click" => {
            let x = x.ok_or_else(|| "right_click 需要 x 坐标".to_string())?;
            let y = y.ok_or_else(|| "right_click 需要 y 坐标".to_string())?;
            native_window::send_mouse(hwnd, x, y, MouseAction::ClickRight)?;
        }
        "move" => {
            let x = x.ok_or_else(|| "move 需要 x 坐标".to_string())?;
            let y = y.ok_or_else(|| "move 需要 y 坐标".to_string())?;
            native_window::send_mouse(hwnd, x, y, MouseAction::Move)?;
        }
        "wheel" => {
            let x = x.unwrap_or(200);
            let y = y.unwrap_or(200);
            let delta = delta.unwrap_or(-120);
            native_window::send_mouse(hwnd, x, y, MouseAction::Wheel(delta))?;
        }
        "text" => {
            let text = text.ok_or_else(|| "text 需要 text 参数".to_string())?;
            native_window::send_text(hwnd, text)?;
        }
        "key" => {
            let key = key.ok_or_else(|| "key 需要 key 参数".to_string())?;
            native_window::send_key(hwnd, key)?;
        }
        "drop_file" => {
            let file_path = file_path.ok_or_else(|| "drop_file 需要 file_path 参数".to_string())?;
            native_window::drop_file(hwnd, file_path, x, y)?;
        }
        other => {
            return Err(format!(
                "不支持的 action「{other}」（可选：click / double_click / right_click / move / wheel / text / key / drop_file）"
            ));
        }
    }

    let sleep_ms = wait_ms.unwrap_or(250).min(10_000);
    if sleep_ms > 0 {
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }

    let after_len = editor_state_bytes(&state, track, slot, &plugin_id).len();
    Ok(json!({
        "track": track,
        "slot": slot_label(slot),
        "plugin_id": plugin_id,
        "action": act,
        "state_bytes_before": before_len,
        "state_bytes_after": after_len,
        "state_changed": after_len != before_len,
    }))
}

fn wait_for_stable_state(
    prev_state: &[u8],
    wait_ms: u64,
    poll_interval: Duration,
    mut sample: impl FnMut() -> Vec<u8>,
) -> Vec<u8> {
    let initial = sample();
    let mut latest = initial.clone();
    if wait_ms == 0 {
        return latest;
    }

    let already_changed = !prev_state.is_empty() && !latest.is_empty() && latest != prev_state;
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut saw_change = false;
    let mut stable_hits: usize = 0;

    while Instant::now() < deadline {
        std::thread::sleep(poll_interval);
        let next = sample();
        if next.is_empty() {
            continue;
        }
        if next != initial {
            saw_change = true;
        }
        if next == latest {
            stable_hits += 1;
            // 仅在「采样期间观测到状态跃迁并连续稳定 2 拍（~500ms）」，
            // 或「调用前状态已相对工程快照变化且连续 4 拍（~1s）未再变动」时提前结束，
            // 避免异步加载中的采样器（如 Kontakt 8）前几百毫秒仍吐旧快照时误判已稳定。
            if (saw_change && stable_hits >= 2) || (already_changed && stable_hits >= 4) {
                break;
            }
        } else {
            latest = next;
            stable_hits = 0;
        }
    }
    latest
}

pub fn sync_plugin_state(
    app: &AppHandle,
    track: u64,
    effect_index: Option<usize>,
    wait_stable_ms: Option<u64>,
) -> Result<Value, String> {
    let state = app.state::<Arc<AppState>>();
    let (slot, plugin_id, _) = resolve_slot(&state, track, effect_index)?;
    let handle = state
        .editor_handles
        .lock()
        .unwrap()
        .get(&(track, slot))
        .filter(|e| e.plugin_id == plugin_id)
        .map(|e| e.handle.clone())
        .ok_or_else(|| format!("轨道 {track} 的 {} 当前没有活跃插件句柄", slot_label(slot)))?;

    let prev_snapshot = {
        let engine = state.engine.lock().unwrap();
        engine
            .project()
            .track(TrackId(track))
            .map(|t| match slot {
                PluginSlot::Instrument => t.instrument.as_ref().map(|i| i.state.clone()).unwrap_or_default(),
                PluginSlot::Effect(idx) => t.effects.get(idx).map(|f| f.state.clone()).unwrap_or_default(),
            })
            .unwrap_or_default()
    };

    let wait_ms = wait_stable_ms.unwrap_or(0).min(15_000);
    let latest = wait_for_stable_state(&prev_snapshot, wait_ms, Duration::from_millis(250), || {
        handle.save_state()
    });

    if latest.is_empty() {
        return Err("未读取到插件二进制状态（插件可能仍在加载或不支持状态保存）".into());
    }

    let (prev_len, changed) = {
        let mut engine = state.engine.lock().unwrap();
        let prev = engine
            .project()
            .track(TrackId(track))
            .map(|t| match slot {
                PluginSlot::Instrument => t.instrument.as_ref().map(|i| i.state.clone()).unwrap_or_default(),
                PluginSlot::Effect(idx) => t.effects.get(idx).map(|f| f.state.clone()).unwrap_or_default(),
            })
            .unwrap_or_default();
        let prev_len = prev.len();
        let changed = prev != latest;
        match slot {
            PluginSlot::Instrument => {
                engine.set_instrument_state(TrackId(track), &plugin_id, latest.clone());
                if changed {
                    engine.clear_plugin_params(Some(TrackId(track)), None, false);
                }
            }
            PluginSlot::Effect(idx) => {
                engine.set_effect_state(TrackId(track), idx, latest.clone());
                if changed {
                    engine.clear_plugin_params(Some(TrackId(track)), Some(idx), false);
                }
            }
        }
        (prev_len, changed)
    };

    Ok(json!({
        "track": track,
        "slot": slot_label(slot),
        "plugin_id": plugin_id,
        "prev_state_bytes": prev_len,
        "state_bytes": latest.len(),
        "changed": changed,
    }))
}

#[cfg(test)]
mod tests {
    use super::wait_for_stable_state;
    use std::time::Duration;

    #[test]
    fn waits_for_async_patch_jump_instead_of_stopping_on_initial_matches() {
        let seq = [
            vec![1, 2, 3],
            vec![1, 2, 3],
            vec![1, 2, 3],
            vec![9, 9, 9, 9],
            vec![9, 9, 9, 9],
            vec![9, 9, 9, 9],
        ];
        let mut idx = 0usize;
        let result = wait_for_stable_state(&[1, 2, 3], 500, Duration::from_millis(5), || {
            let v = seq.get(idx).unwrap_or_else(|| seq.last().unwrap()).clone();
            idx += 1;
            v
        });
        assert_eq!(result, vec![9, 9, 9, 9]);
        assert!(idx >= 6);
    }

    #[test]
    fn exits_after_stability_when_state_already_changed_before_poll() {
        let mut calls = 0usize;
        let result = wait_for_stable_state(&[1, 2, 3], 500, Duration::from_millis(5), || {
            calls += 1;
            vec![7, 8, 9, 10]
        });
        assert_eq!(result, vec![7, 8, 9, 10]);
        assert_eq!(calls, 5);
    }
}
