//! Hyprland 的补充窗口信息（hyprctl IPC）：wlr-foreign-toplevel 只报窗口的类名，而原生
//! Wayland 的 AppImage（Electron 系居多）不报名字，类名是空字符串——Dock 的窗口列表
//! 因此认不出应用、画不出图标。这里用 `hyprctl clients -j` 拿窗口的 pid，再从
//! /proc/<pid>/cmdline 读出可执行路径（AppImage 的窗口就是 .AppImage 文件本身），
//! 正好对得上 desktop 文件 `Exec=` 里的路径（见 `apps::WinIcons::app_by_exec`）。
//!
//! 只在 Hyprland 会话里可用：hyprctl 不存在、会话环境变量缺失或连不上时返回空，
//! 调用方保持「认不出来」的现状（画首字母）。

use serde_json::Value;

/// `hyprctl clients -j` 里的一个窗口
pub struct HyprClient {
    pub title: String,
    /// 窗口类名（Hyprland 的 class。XWayland 窗口都有；原生 Wayland 的常是空）
    pub class: String,
    pub pid: u32,
}

/// 当前所有窗口。hyprctl 不可用时返回空列表（阻塞片刻：起一个子进程）
pub fn clients() -> Vec<HyprClient> {
    let Ok(out) = std::process::Command::new("hyprctl").args(["clients", "-j"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else { return Vec::new() };
    v.as_array()
        .map(|wins| {
            wins.iter()
                .map(|w| HyprClient {
                    title: w.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
                    class: w.get("class").and_then(Value::as_str).unwrap_or_default().to_string(),
                    pid: w.get("pid").and_then(Value::as_u64).unwrap_or_default() as u32,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 进程的完整可执行路径（/proc/<pid>/cmdline 的第一段）。进程已退出 → None
pub fn cmdline(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let first = raw.split(|b| *b == 0).find(|s| !s.is_empty())?;
    String::from_utf8(first.to_vec()).ok()
}
