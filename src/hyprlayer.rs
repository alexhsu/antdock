//! 问 Hyprland 合成器某块 layer 表面此刻在哪（`hyprctl -j layers` / `-j monitors`）。
//!
//! 显示 / 收起全靠改 layer 的 margin、anchor。dock 自己记着「此刻该在哪」，但那只是
//! 它发过的指令；合成器实际把表面放在哪，只有问它才知道。两者会对不上——2026-12-12
//! 在 mjr 上查实的一例：动作作为并发任务发出、到达乱序，动画末值不是最后落地的，dock
//! 停在半截或屏幕外（见 `ordered` 模块，那类已经在发送端修掉）。
//!
//! 这里是兜底：显示 / 收起之后（和平时的例行核对）用这里查一次真实位置，和 dock 以为的
//! 对不上就重发，一直对不上就把表面重建。

use std::process::Command;

/// 一块 layer 表面的位置尺寸，和它所在显示器的范围（屏幕逻辑坐标）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// 表面的 (x, y, w, h)
    pub rect: [f32; 4],
    /// 所在显示器的 (x, y, w, h)
    pub mon: [f32; 4],
}

impl Placement {
    /// 表面露在显示器里的面积；一点没露是 0
    pub fn visible_area(&self) -> f32 {
        let [x, y, w, h] = self.rect;
        let [mx, my, mw, mh] = self.mon;
        let iw = (x + w).min(mx + mw) - x.max(mx);
        let ih = (y + h).min(my + mh) - y.max(my);
        if iw > 0.0 && ih > 0.0 {
            iw * ih
        } else {
            0.0
        }
    }
}

/// 从 `hyprctl -j layers` 和 `hyprctl -j monitors` 的输出里找 `namespace` 那块表面，
/// 和它所在显示器的范围。找不到返回 None
pub fn parse(layers: &serde_json::Value, monitors: &serde_json::Value, namespace: &str) -> Option<Placement> {
    let f = |v: Option<&serde_json::Value>| v?.as_f64().map(|x| x as f32);
    for (monitor, levels) in layers.as_object()? {
        for level in levels.get("levels")?.as_object()?.values() {
            for ls in level.as_array()? {
                if ls.get("namespace")?.as_str()? != namespace {
                    continue;
                }
                let m = monitors
                    .as_array()?
                    .iter()
                    .find(|m| m.get("name").and_then(|n| n.as_str()) == Some(monitor.as_str()))?;
                let rect = [f(ls.get("x"))?, f(ls.get("y"))?, f(ls.get("w"))?, f(ls.get("h"))?];
                let mon = [f(m.get("x"))?, f(m.get("y"))?, f(m.get("width"))?, f(m.get("height"))?];
                return Some(Placement { rect, mon });
            }
        }
    }
    None
}

/// 问一次合成器 `namespace` 那块表面此刻在哪。两次 `hyprctl`，任一步失败返回 None。
/// 阻塞的子进程，放在 `Task::future` 里跑（执行器线程，不挡界面）
pub fn query(namespace: &str) -> Option<Placement> {
    let get = |args: [&str; 2]| -> Option<serde_json::Value> {
        let out = Command::new("hyprctl").args(args).output().ok()?;
        serde_json::from_slice(&out.stdout).ok()
    };
    parse(&get(["-j", "layers"])?, &get(["-j", "monitors"])?, namespace)
}

/// `namespace` 那块表面此刻是不是真的在屏幕上（露出的面积不小于 `min_area`）。
/// 查不到返回 None
pub fn is_showing(namespace: &str, min_area: f32) -> Option<bool> {
    query(namespace).map(|p| p.visible_area() >= min_area)
}

#[cfg(test)]
mod tests {
    use super::{parse, Placement};

    const LAYERS: &str = r#"{"eDP-1": {"levels": {
        "1": [{"namespace": "ashell-main-layer", "x": 0, "y": 0, "w": 1600, "h": 34}],
        "2": [{"namespace": "antdock", "x": -268, "y": 253, "w": 268, "h": 429},
              {"namespace": "antdock-hotspot", "x": 0, "y": 34, "w": 6, "h": 866}],
        "3": [{"namespace": "antdock-switcher", "x": -4096, "y": 231, "w": 832, "h": 472}]}}}"#;
    const MONITORS: &str = r#"[{"name": "eDP-1", "x": 0, "y": 0, "width": 1600, "height": 900}]"#;

    /// `hyprctl -j layers` 按显示器分组、每组里再按层级分组；找到表面后，显示器范围
    /// 要到 `-j monitors` 里按名字去查
    #[test]
    fn parse_finds_the_surface_and_its_monitor() {
        let (layers, monitors) = (serde_json::from_str(LAYERS).unwrap(), serde_json::from_str(MONITORS).unwrap());
        assert_eq!(
            parse(&layers, &monitors, "antdock"),
            Some(Placement { rect: [-268.0, 253.0, 268.0, 429.0], mon: [0.0, 0.0, 1600.0, 900.0] })
        );
        // 没有这块表面（还没建好）/ 显示器查不到：None
        assert_eq!(parse(&serde_json::json!({}), &monitors, "antdock"), None);
        assert_eq!(parse(&layers, &serde_json::json!([]), "antdock"), None);
    }

    /// 收在屏幕外（整块负 margin）= 露出 0；只推出一截的算露出的那一块
    #[test]
    fn visible_area_counts_only_the_part_inside_the_monitor() {
        let (layers, monitors) = (serde_json::from_str(LAYERS).unwrap(), serde_json::from_str(MONITORS).unwrap());
        let area = |ns: &str| parse(&layers, &monitors, ns).map(|p| p.visible_area());
        assert_eq!(area("antdock"), Some(0.0));
        assert_eq!(area("antdock-switcher"), Some(0.0));
        assert_eq!(area("antdock-hotspot"), Some(6.0 * 866.0));
        let half = Placement { rect: [-36.0, 253.0, 268.0, 429.0], mon: [0.0, 0.0, 1600.0, 900.0] };
        assert_eq!(half.visible_area(), 232.0 * 429.0);
    }
}
