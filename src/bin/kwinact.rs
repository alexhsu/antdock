//! antdock KWin 激活辅助进程：按 internalId 激活窗口（先切桌面再聚焦）。
//! 由 Dock 在 KDE 后端点击窗口按钮时 spawn，用完即退。
//!
//! 独立成进程是为了不阻塞 Dock 的事件循环：执行一段 KWin 脚本要阻塞约半秒
//! （见 antdock::kwinscript）。

fn main() {
    let Some(uuid) = std::env::args().nth(1) else {
        eprintln!("kwinact: 需要 internalId 参数（去大括号）");
        std::process::exit(2);
    };
    if let Err(e) = antdock::kwinscript::run(&antdock::kwinscript::activate_script(&uuid), "click") {
        eprintln!("kwinact: 激活 {uuid} 失败：{e}");
        std::process::exit(1);
    }
}
