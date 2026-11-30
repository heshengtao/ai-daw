//! 验证「实例在 A 线程创建、在 B 线程释放」会不会把插件弄崩。
//!
//! 背景：宿主的播放器在**音频线程**重建，旧实例就是在那条线程上被 drop 的；而 VST3 实例
//! 是在**插件自己的模块线程**上创建的。Kontakt 8 自带内存池（`bmemory.cpp`），对「谁释放
//! 我」很敏感：跨线程释放之后再加载同一个模块，就会 `__fastfail`（0xC0000409）。
//!
//! ```text
//! cargo run -p ai-daw-host-vst3 --example plugin_thread_affinity_probe -- "C:\Program Files\Common Files\VST3" Kontakt 2
//! ```

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

fn say(message: impl AsRef<str>) {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "{}", message.as_ref());
    let _ = err.flush();
}

fn main() {
    ai_daw_host_vst3::mark_main_thread();

    let mut args = std::env::args().skip(1);
    let dir = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files\VST3"));
    let needle = args.next().unwrap_or_else(|| "Kontakt".to_string());
    let rounds: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(2);

    say(format!("扫描 {}（找 “{needle}”）", dir.display()));
    let catalog = ai_daw_host_vst3::scan_catalog_with(&[dir], &[], &[]);
    let Some(entry) = catalog.iter().find(|e| e.name.contains(&needle)) else {
        say("没找到目标插件");
        return;
    };
    let entry = entry.clone();
    say(format!("目标：{}（跨线程释放实验，{rounds} 轮）", entry.name));

    for round in 1..=rounds {
        // A 线程：和宿主一样，在「模块线程」上加载并开一次界面。
        let creator = std::thread::Builder::new()
            .name(format!("creator-{round}"))
            .spawn({
                let entry = entry.clone();
                move || {
                    let loaded = ai_daw_host_vst3::load_catalog_plugin_with_editor(&entry);
                    match loaded {
                        Ok((plugin, Some(handle))) => {
                            // 和宿主一样：**在模块线程上**开界面（界面里的 QObject 归那条线程）。
                            let module = entry.path.clone();
                            let for_open = handle.clone();
                            let _ = ai_daw_host_vst3::run_on(
                                &module,
                                ai_daw_host_vst3::EDITOR_TIMEOUT,
                                move || {
                                    let _ = for_open.open("affinity probe", None, None);
                                },
                            );
                            std::thread::sleep(Duration::from_millis(400));
                            say(format!("[{round}] A 线程：加载 + 开界面完成"));
                            Ok((plugin, handle))
                        }
                        Ok((_, None)) => Err("这个插件没有界面".to_string()),
                        Err(error) => Err(format!("加载失败：{error}")),
                    }
                }
            })
            .expect("起创建线程");
        let Ok(loaded) = creator.join().unwrap_or_else(|_| Err("创建线程崩了".into())) else {
            say(format!("[{round}] 创建失败，停止"));
            return;
        };
        let (plugin, handle) = loaded;

        // B 线程：模拟音频线程的重建——在另一条线程上把实例释放掉。
        std::thread::Builder::new()
            .name(format!("dropper-{round}"))
            .spawn(move || {
                say(format!("[{round}] B 线程：开始释放实例"));
                drop(handle);
                drop(plugin);
                say(format!("[{round}] B 线程：实例已释放"));
            })
            .expect("起释放线程")
            .join()
            .ok();

        std::thread::sleep(Duration::from_millis(600));
    }
    say("全部轮次结束（没崩就说明跨线程释放不是元凶）");
}
