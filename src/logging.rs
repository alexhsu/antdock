//! 日志。每个常驻进程（dock、launcher、switcher）启动时调一次 [`init`]：
//! tracing 事件在没有订阅者时会被静默丢弃，不 init 等于全没打。
//!
//! 默认级别 info——用户动作、进程/面板生命周期、快捷键这些值得看；高频细节
//! （kwin 轮询、指针进出、动画步进）降到 debug/trace，排查时用 `RUST_LOG`
//! 打开（`RUST_LOG=trace` 全开，`RUST_LOG=antdock=debug` 只看本项目），
//! 不用改代码。图形栈（wgpu / usvg）每次建表面都刷一屏适配器枚举和 SVG
//! 解析抱怨，日常没人看，默认一起关掉。

use tracing_subscriber::EnvFilter;

/// 不看图形栈的日常刷屏；要查渲染问题时 `RUST_LOG=wgpu=debug` 单独打开。
/// cosmic_text 的「读不到系统 locale」每次建字体系统都来一行，CJK 渲染实测无碍
const QUIET: &str =
    "info,usvg=off,wgpu=off,wgpu_hal=off,iced_wgpu=off,naga=off,cosmic_text=off";

/// 装全局订阅者。重复调用无害（第二次被忽略）。
pub fn init() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(QUIET));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        // 日志落在 antdock.log 里、要用 grep 翻：默认的 ANSI 颜色码会让 grep 把它当二进制
        .with_ansi(false)
        .try_init();
}
