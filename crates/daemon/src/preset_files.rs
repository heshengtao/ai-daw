//! 外部插件预设文件与音色库索引（Phase 1）：
//!
//! 1. 解析 Steinberg `.vstpreset` 与 Native Instruments NKS `.nksf`（提取内部二进制状态块）；
//! 2. 扫描系统预设目录以及本机 Native Instruments 内容库（`.nksf` / `.nki` / `.nkm` / `.nkl`），
//!    让 AI 先「看得见」电脑里装了哪些音色文件，再决定走直读还是窗口采集。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct PresetFileEntry {
    pub path: String,
    pub name: String,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// `"load_preset_file"`（`.vstpreset` / `.nksf` 可无界面直读）或 `"gui_or_memory"`（`.nki` 等需通过插件窗口加载并保存为音色记忆）。
    pub loadable_via: String,
}

#[derive(Debug, Clone)]
pub struct ParsedPresetState {
    pub format: String,
    pub class_id: Option<String>,
    pub component_state: Vec<u8>,
    pub controller_state: Option<Vec<u8>>,
}

/// 解析 Steinberg `.vstpreset`（头 48 字节：`VST3` + version(u32) + 32 字节 ASCII ClassID + chunk_list_offset(i64)）。
pub fn parse_vstpreset(bytes: &[u8]) -> Result<ParsedPresetState, String> {
    if bytes.len() < 48 {
        return Err("无效 .vstpreset：文件过短（不足 48 字节）".into());
    }
    if &bytes[0..4] != b"VST3" {
        return Err("无效 .vstpreset：缺少 VST3 文件头".into());
    }
    let raw_class = std::str::from_utf8(&bytes[8..40])
        .unwrap_or("")
        .trim_end_matches('\0')
        .trim()
        .to_string();
    let class_id = (!raw_class.is_empty()).then_some(raw_class);

    let list_off_raw = i64::from_le_bytes(bytes[40..48].try_into().unwrap());
    if list_off_raw < 48 || (list_off_raw as usize) + 8 > bytes.len() {
        return Err("无效 .vstpreset：chunk list 偏移越界".into());
    }
    let list_off = list_off_raw as usize;
    if &bytes[list_off..list_off + 4] != b"List" {
        return Err("无效 .vstpreset：缺少 List 表头".into());
    }
    let count = i32::from_le_bytes(bytes[list_off + 4..list_off + 8].try_into().unwrap());
    if count < 0 || count > 4096 {
        return Err(format!("无效 .vstpreset：chunk 数量异常 ({count})"));
    }

    let mut component_state: Option<Vec<u8>> = None;
    let mut controller_state: Option<Vec<u8>> = None;
    let entries_start = list_off + 8;
    for i in 0..(count as usize) {
        let off = entries_start + i * 20;
        if off + 20 > bytes.len() {
            return Err("无效 .vstpreset：chunk 表项被截断".into());
        }
        let id = &bytes[off..off + 4];
        let chunk_off = i64::from_le_bytes(bytes[off + 4..off + 12].try_into().unwrap());
        let chunk_size = i64::from_le_bytes(bytes[off + 12..off + 20].try_into().unwrap());
        if chunk_off < 0 || chunk_size < 0 {
            continue;
        }
        let start = chunk_off as usize;
        let end = start.saturating_add(chunk_size as usize);
        if end > bytes.len() {
            return Err("无效 .vstpreset：chunk 数据超出文件末尾".into());
        }
        if id == b"Comp" {
            component_state = Some(bytes[start..end].to_vec());
        } else if id == b"Cont" {
            controller_state = Some(bytes[start..end].to_vec());
        }
    }

    let component_state = component_state
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "无效 .vstpreset：缺少 Comp 组件状态块".to_string())?;

    Ok(ParsedPresetState {
        format: "vstpreset".into(),
        class_id,
        component_state,
        controller_state,
    })
}

/// 解析 Native Instruments NKS `.nksf`（RIFF `NIKS` 容器，提取 `PCHK` 二进制状态块并跳过 4 字节版本头）。
pub fn parse_nksf(bytes: &[u8]) -> Result<ParsedPresetState, String> {
    if bytes.len() < 12 {
        return Err("无效 .nksf：文件过短".into());
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"NIKS" {
        return Err("无效 .nksf：缺少 RIFF/NIKS 容器标识".into());
    }

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(size);
        if data_end > bytes.len() {
            return Err("无效 .nksf：chunk 长度超出文件末尾".into());
        }
        if fourcc == b"PCHK" {
            if size <= 4 {
                return Err("无效 .nksf：PCHK 状态块为空".into());
            }
            return Ok(ParsedPresetState {
                format: "nksf".into(),
                class_id: None,
                component_state: bytes[data_start + 4..data_end].to_vec(),
                controller_state: None,
            });
        }
        // RIFF chunk 偶数字节对齐。
        pos = data_end + (size % 2);
    }

    Err("无效 .nksf：未找到 PCHK 状态块".into())
}

pub fn parse_preset_file(path: &Path) -> Result<ParsedPresetState, String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "vstpreset" => {
            let bytes = fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
            parse_vstpreset(&bytes)
        }
        "nksf" => {
            let bytes = fs::read(path).map_err(|e| format!("读取 {} 失败：{e}", path.display()))?;
            parse_nksf(&bytes)
        }
        "nki" | "nkm" | "nkl" => Err(format!(
            "「{}」是 Kontakt 私有采样音色文件（.{ext}），不能通过纯状态块直接解析；\
             请先挂上 Kontakt 8 后调用 open_plugin_window + capture_plugin_window + interact_plugin_window \
             在原生界面里加载它，再调用 sync_plugin_state 与 save_sound_memory 缓存为永久音色记忆。",
            path.display()
        )),
        other => Err(format!("不支持的预设文件格式「.{other}」（支持 .vstpreset / .nksf）")),
    }
}

/// 仅读 `.vstpreset` 前 40 字节获取 ClassID，扫描时无需整文件读入。
fn peek_vstpreset_class_id(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let mut buf = [0u8; 40];
    if f.read_exact(&mut buf).is_err() || &buf[0..4] != b"VST3" {
        return None;
    }
    let id = std::str::from_utf8(&buf[8..40])
        .ok()?
        .trim_end_matches('\0')
        .trim()
        .to_string();
    (!id.is_empty()).then_some(id)
}

#[derive(Clone)]
struct ScanRoot {
    dir: PathBuf,
    plugin_hint: Option<String>,
    include_kontakt_files: bool,
}

fn collect_scan_roots(extra_dir: Option<&str>) -> Vec<ScanRoot> {
    let mut roots = Vec::new();

    if let Some(dir) = extra_dir.map(str::trim).filter(|s| !s.is_empty()) {
        roots.push(ScanRoot {
            dir: PathBuf::from(dir),
            plugin_hint: None,
            include_kontakt_files: true,
        });
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let docs = PathBuf::from(&profile).join("Documents");
            roots.push(ScanRoot {
                dir: docs.join("VST3 Presets"),
                plugin_hint: None,
                include_kontakt_files: false,
            });
            roots.push(ScanRoot {
                dir: docs.join("Native Instruments").join("User Content"),
                plugin_hint: Some("Native Instruments".into()),
                include_kontakt_files: true,
            });
        }
        roots.push(ScanRoot {
            dir: PathBuf::from(r"C:\ProgramData\VST3 Presets"),
            plugin_hint: None,
            include_kontakt_files: false,
        });
        roots.push(ScanRoot {
            dir: PathBuf::from(r"C:\Users\Public\Documents\Native Instruments\User Content"),
            plugin_hint: Some("Native Instruments".into()),
            include_kontakt_files: true,
        });

        // 从注册表 HKLM\SOFTWARE\Native Instruments\* 读取已安装 NI 库的 ContentDir。
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        if let Ok(ni) = hklm.open_subkey(r"SOFTWARE\Native Instruments") {
            for name in ni.enum_keys().flatten() {
                if let Ok(sub) = ni.open_subkey(&name) {
                    if let Ok(content_dir) = sub.get_value::<String, _>("ContentDir") {
                        let p = PathBuf::from(content_dir.trim());
                        if p.is_dir() {
                            roots.push(ScanRoot {
                                dir: p,
                                plugin_hint: Some(name),
                                include_kontakt_files: true,
                            });
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let home = PathBuf::from(home);
            roots.push(ScanRoot {
                dir: home.join("Library/Audio/Presets"),
                plugin_hint: None,
                include_kontakt_files: true,
            });
            roots.push(ScanRoot {
                dir: home.join("Documents/Native Instruments/User Content"),
                plugin_hint: Some("Native Instruments".into()),
                include_kontakt_files: true,
            });
        }
        roots.push(ScanRoot {
            dir: PathBuf::from("/Library/Audio/Presets"),
            plugin_hint: None,
            include_kontakt_files: true,
        });
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let home = PathBuf::from(home);
            roots.push(ScanRoot {
                dir: home.join(".vst3/presets"),
                plugin_hint: None,
                include_kontakt_files: false,
            });
        }
    }

    roots
}

fn walk_dir_presets(
    dir: &Path,
    depth: usize,
    root: &ScanRoot,
    seen_paths: &mut HashSet<PathBuf>,
    out: &mut Vec<PresetFileEntry>,
    cap: usize,
) {
    if depth > 6 || out.len() >= cap {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= cap {
            break;
        }
        let path = entry.path();
        if path.is_dir() {
            walk_dir_presets(&path, depth + 1, root, seen_paths, out, cap);
            continue;
        }
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        let ext_low = ext.to_ascii_lowercase();
        let is_direct = ext_low == "vstpreset" || ext_low == "nksf";
        let is_kontakt = root.include_kontakt_files && matches!(ext_low.as_str(), "nki" | "nkm" | "nkl");
        if !is_direct && !is_kontakt {
            continue;
        }
        if !seen_paths.insert(path.clone()) {
            continue;
        }

        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let category = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(|s| s.to_string());
        let class_id = if ext_low == "vstpreset" {
            peek_vstpreset_class_id(&path)
        } else {
            None
        };
        let plugin_hint = root.plugin_hint.clone().or_else(|| {
            if is_kontakt {
                Some("Kontakt 8".into())
            } else {
                // VST3 Presets/<Vendor>/<PluginName>/<preset>.vstpreset
                path.parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_string())
            }
        });
        let loadable_via = if is_direct {
            "load_preset_file"
        } else {
            "gui_or_memory"
        };

        out.push(PresetFileEntry {
            path: path.to_string_lossy().into_owned(),
            name,
            format: ext_low,
            plugin_hint,
            class_id,
            category,
            loadable_via: loadable_via.into(),
        });
    }
}

/// 扫描预设文件，支持按 `plugin_id`（如 `vst3:<CLASSID>` 或插件名关键词）和 `query` 过滤。
pub fn scan_preset_files(
    query: Option<&str>,
    plugin_id: Option<&str>,
    extra_dir: Option<&str>,
    limit: usize,
) -> Vec<PresetFileEntry> {
    let limit = limit.clamp(1, 200);
    let roots = collect_scan_roots(extra_dir);
    let mut seen_dirs = HashSet::new();
    let mut seen_paths = HashSet::new();
    let mut all = Vec::new();

    // 扫描上限放大一些以便过滤后仍能返回足够结果。
    let scan_cap = 2500;
    for root in &roots {
        if !root.dir.is_dir() || !seen_dirs.insert(root.dir.clone()) {
            continue;
        }
        walk_dir_presets(&root.dir, 0, root, &mut seen_paths, &mut all, scan_cap);
        if all.len() >= scan_cap {
            break;
        }
    }

    let pid_filter = plugin_id.map(str::trim).filter(|s| !s.is_empty());
    let pid_class = pid_filter.and_then(|p| p.strip_prefix("vst3:"));
    let pid_low = pid_filter.map(|p| p.to_ascii_lowercase());

    let query_terms: Vec<String> = query
        .unwrap_or("")
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut scored: Vec<(i32, PresetFileEntry)> = all
        .into_iter()
        .filter(|entry| {
            if let Some(target_cls) = pid_class {
                if let Some(entry_cls) = &entry.class_id {
                    if !entry_cls.eq_ignore_ascii_case(target_cls) {
                        return false;
                    }
                } else if target_cls.eq_ignore_ascii_case("5653544E694B386B6F6E74616B742038") {
                    // Kontakt 8 的 VST3 ID：只保留 Kontakt / NKS 文件。
                    if !matches!(entry.format.as_str(), "nki" | "nkm" | "nkl" | "nksf") {
                        return false;
                    }
                } else {
                    return false;
                }
            } else if let Some(ref plow) = pid_low {
                let hay = format!(
                    "{} {} {}",
                    entry.plugin_hint.as_deref().unwrap_or(""),
                    entry.path,
                    entry.format
                )
                .to_ascii_lowercase();
                if !hay.contains(plow.as_str()) {
                    return false;
                }
            }
            true
        })
        .filter_map(|entry| {
            if query_terms.is_empty() {
                let base = if entry.loadable_via == "load_preset_file" { 10 } else { 5 };
                return Some((base, entry));
            }
            let name_low = entry.name.to_ascii_lowercase();
            let cat_low = entry.category.as_deref().unwrap_or("").to_ascii_lowercase();
            let hint_low = entry.plugin_hint.as_deref().unwrap_or("").to_ascii_lowercase();
            let path_low = entry.path.to_ascii_lowercase();

            let mut score = 0i32;
            for term in &query_terms {
                if name_low == *term {
                    score += 50;
                } else if name_low.contains(term.as_str()) {
                    score += 30;
                } else if cat_low.contains(term.as_str()) || hint_low.contains(term.as_str()) {
                    score += 18;
                } else if path_low.contains(term.as_str()) {
                    score += 10;
                } else {
                    return None;
                }
            }
            if entry.loadable_via == "load_preset_file" {
                score += 5;
            }
            Some((score, entry))
        })
        .collect();

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().take(limit).map(|(_, e)| e).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_vstpreset() {
        let comp = b"COMP_STATE_123";
        let cont = b"CONT_STATE_45";
        let mut buf = Vec::new();
        buf.extend_from_slice(b"VST3");
        buf.extend_from_slice(&1i32.to_le_bytes());
        buf.extend_from_slice(b"5653544E694B386B6F6E74616B742038");
        let list_off_pos = buf.len();
        buf.extend_from_slice(&0i64.to_le_bytes()); // placeholder

        let comp_off = buf.len() as i64;
        buf.extend_from_slice(comp);
        let cont_off = buf.len() as i64;
        buf.extend_from_slice(cont);

        let list_off = buf.len() as i64;
        buf[list_off_pos..list_off_pos + 8].copy_from_slice(&list_off.to_le_bytes());
        buf.extend_from_slice(b"List");
        buf.extend_from_slice(&2i32.to_le_bytes());
        buf.extend_from_slice(b"Comp");
        buf.extend_from_slice(&comp_off.to_le_bytes());
        buf.extend_from_slice(&(comp.len() as i64).to_le_bytes());
        buf.extend_from_slice(b"Cont");
        buf.extend_from_slice(&cont_off.to_le_bytes());
        buf.extend_from_slice(&(cont.len() as i64).to_le_bytes());

        let parsed = parse_vstpreset(&buf).unwrap();
        assert_eq!(parsed.format, "vstpreset");
        assert_eq!(
            parsed.class_id.as_deref(),
            Some("5653544E694B386B6F6E74616B742038")
        );
        assert_eq!(parsed.component_state, comp);
        assert_eq!(parsed.controller_state.as_deref(), Some(&cont[..]));
    }

    #[test]
    fn rejects_invalid_vstpreset() {
        assert!(parse_vstpreset(b"NOT_VST3_HEADER").is_err());
    }

    #[test]
    fn parses_valid_nksf() {
        let pchk_body = b"\x01\x00\x00\x00MY_PLUGIN_BLOB";
        let mut inner = Vec::new();
        inner.extend_from_slice(b"NIKS");
        // Dummy odd-sized chunk to test 2-byte RIFF padding
        inner.extend_from_slice(b"NISI");
        inner.extend_from_slice(&3u32.to_le_bytes());
        inner.extend_from_slice(b"abc\x00");
        // PCHK chunk
        inner.extend_from_slice(b"PCHK");
        inner.extend_from_slice(&(pchk_body.len() as u32).to_le_bytes());
        inner.extend_from_slice(pchk_body);

        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(inner.len() as u32).to_le_bytes());
        riff.extend_from_slice(&inner);

        let parsed = parse_nksf(&riff).unwrap();
        assert_eq!(parsed.format, "nksf");
        assert_eq!(parsed.component_state, b"MY_PLUGIN_BLOB");
    }

    #[test]
    fn rejects_nksf_without_pchk() {
        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&4u32.to_le_bytes());
        riff.extend_from_slice(b"NIKS");
        assert!(parse_nksf(&riff).is_err());
    }
}
