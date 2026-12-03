//! 给 Windows 产物嵌入应用清单（Common Controls v6）。
//!
//! 背景：`tauri` / `windows` 依赖链会直接导入 `comctl32.dll!TaskDialogIndirect`，
//! 而该导出只在 Common Controls **v6** 里存在——只有进程清单声明了 v6 依赖时系统
//! 才会激活它。Rust 默认不给二进制嵌清单，于是单元测试二进制一启动就
//! `0xc0000139 STATUS_ENTRYPOINT_NOT_FOUND`（`cargo test -p ai-daw-daemon --lib`
//! 长期如此：它把 daemon 全量代码链了进来；`aidawd` 因为死代码消除没链到
//! TaskDialog，反而一直正常）。
//!
//! 做法：直接用链接器的清单参数，不引入 build-dependency，也不需要外部
//! `mt.exe` 读文件（`/MANIFESTINPUT:<路径>` 会被 link.exe 加上 `\\?\` 前缀再喂给
//! mt.exe，mt 解析失败）：
//! - `/MANIFEST:EMBED`：把链接器生成的清单嵌进 PE；
//! - `/MANIFESTDEPENDENCY:...`：往清单里加一条 Common Controls v6 依赖。
//!
//! 只对 Windows 目标生效；其它平台这个脚本什么也不做。

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // `cargo:rustc-link-arg` 覆盖本包所有可链接产物：单元测试二进制、`aidawd`、
    // 示例与基准（库本身不受影响）。
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' \
         name='Microsoft.Windows.Common-Controls' version='6.0.0.0' \
         processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
    );
}
