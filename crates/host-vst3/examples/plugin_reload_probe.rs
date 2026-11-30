//! 反复「加载 → 卸载」同一个 VST3，专门复现「切走再切回来就闪退」。
//!
//! 用途：Kontakt 8 在宿主里被换成别的乐器、再换回来时会 `__fastfail`
//! （`exit code: 0xc0000409`，插件自己的日志里是 `bmemory.cpp DoVMUnLock: VirtualUnlock
//! failed with errno = 158`）。这个例子把「同一进程里第二次加载同一个模块」单独跑一遍，
//! 判断问题出在插件的实例生死，还是宿主的线程 / 界面时序。
//!
//! ```text
//! cargo run -p ai-daw-host-vst3 --example plugin_reload_probe -- "C:\Program Files\Common Files\VST3" Kontakt 3
//! ```
//!
//! 参数：扫描目录、名字关键字、轮数（默认 3）。每轮都会真的开一次界面再关掉。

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
    let dir = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files\VST3"));
    let needle = args.next().unwrap_or_else(|| "Kontakt".to_string());
    let rounds: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(3);

    say(format!("扫描 {}（找 “{needle}”）", dir.display()));
    let catalog = ai_daw_host_vst3::scan_catalog_with(&[dir], &[], &[]);
    let Some(entry) = catalog.iter().find(|e| e.name.contains(&needle)) else {
        say("没找到目标插件");
        return;
    };
    let entry = entry.clone();
    say(format!("目标：{}，共 {rounds} 轮", entry.name));

    let handle = std::thread::Builder::new()
        .name("plugin-reload".into())
        .spawn(move || {
            for round in 1..=rounds {
                let load_at = Instant::now();
                let (_plugin, editor) = match ai_daw_host_vst3::load_catalog_plugin_with_editor(&entry) {
                    Ok((plugin, Some(handle))) => (plugin, handle),
                    Ok((_, None)) => {
                        say(format!("[{round}] 加载成功，但没有界面"));
                        return;
                    }
                    Err(error) => {
                        say(format!("[{round}] 加载失败：{error}"));
                        return;
                    }
                };
                say(format!("[{round}] 加载完成，耗时 {:?}", load_at.elapsed()));

                let open_at = Instant::now();
                match editor.open("reload probe", None, None) {
                    Ok(window) => {
                        say(format!("[{round}] 开界面 Ok，耗时 {:?}", open_at.elapsed()));
                        std::thread::sleep(Duration::from_millis(800));
                        window.close();
                        say(format!("[{round}] 界面已关"));
                    }
                    Err(error) => say(format!("[{round}] 开界面失败：{error}")),
                }

                // 和宿主一样：先放手界面句柄，再释放实例。
                drop(editor);
                drop(_plugin);
                say(format!("[{round}] 实例已释放"));
                std::thread::sleep(Duration::from_millis(500));
            }
            say("全部轮次结束");
        })
        .expect("起探测线程");

    let _ = handle.join();
    say("done");
}
