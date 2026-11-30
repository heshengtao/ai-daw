//! 手工验证「某个 VST3 的界面能不能开出来」——不启动整个应用。
//!
//! 用途：像 Kontakt 8 这种在 `IPlugView::getSize` 上不合规（attached 之前不报尺寸）的插件，
//! 在宿主里点「打开界面」只会看到一句错误。用这个例子单独跑一遍，能在几秒内确认是
//! 「库不兼容」还是「插件自己弹了模态框」。
//!
//! ```text
//! cargo run -p ai-daw-host-vst3 --example editor_open_probe -- "C:\Program Files\Common Files\VST3" Kontakt
//! ```
//!
//! 第一个参数是**扫描目录**（默认 Windows 标准 VST3 目录），第二个是名字关键字（默认 Kontakt）。

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn say(message: impl AsRef<str>) {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "{}", message.as_ref());
    let _ = err.flush();
}

fn main() {
    ai_daw_host_vst3::mark_main_thread();

    let mut args = std::env::args().skip(1);
    let dir = args.next().map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(r"C:\Program Files\Common Files\VST3")
    });
    let needle = args.next().unwrap_or_else(|| "Kontakt".to_string());

    say(format!("扫描目录：{}（找名字含 “{needle}” 的那个）", dir.display()));
    let scan_at = Instant::now();
    let catalog = ai_daw_host_vst3::scan_catalog_with(&[dir], &[], &[]);
    say(format!("扫描完成：{} 个条目，耗时 {:?}", catalog.len(), scan_at.elapsed()));

    let Some(entry) = catalog.iter().find(|e| e.name.contains(&needle)) else {
        say("没有找到目标插件");
        return;
    };
    say(format!("目标：{}（{}）", entry.name, entry.path.display()));

    let handle = std::thread::Builder::new()
        .name("plugin-probe".into())
        .spawn({
            let entry = entry.clone();
            move || {
                let load_at = Instant::now();
                let (_plugin, editor) = match ai_daw_host_vst3::load_catalog_plugin_with_editor(&entry) {
                    Ok((plugin, Some(handle))) => (plugin, handle),
                    Ok((_, None)) => {
                        say("加载成功，但这个插件没有界面");
                        return;
                    }
                    Err(error) => {
                        say(format!("加载失败：{error}"));
                        return;
                    }
                };
                say(format!("加载完成，耗时 {:?}", load_at.elapsed()));

                // 界面要在插件自己的线程上开（和宿主里的做法一致），并跑一小段消息循环，
                // 让窗口真正建起来而不是「投递了但没人处理」。
                let open_at = Instant::now();
                match editor.open("AI DAW editor probe", None, None) {
                    Ok(window) => {
                        say(format!("open() → Ok，耗时 {:?}", open_at.elapsed()));
                        say("窗口应该已经出现在桌面上，2 秒后自动关闭…");
                        std::thread::sleep(Duration::from_secs(2));
                        window.close();
                        say("已关闭界面");
                    }
                    Err(error) => say(format!("open() → Err：{error}")),
                }
            }
        })
        .expect("起探测线程");

    let _ = handle.join();
    say("done");
}
