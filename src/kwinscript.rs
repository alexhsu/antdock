//! KWin 一次性脚本的执行：写文件 → gdbus 加载 → 启动 → 等它跑完 → 卸载。
//!
//! Dock 的 KDE 后端（kwin.rs）、点击激活辅助进程（kwinact）和窗口切换器（switcher）共用这一份。
//!
//! - 走 `gdbus` 子进程而不用 zbus：实测在同一进程里用 zbus 调 loadScript + start，脚本不执行；
//!   换成 gdbus 子进程必定执行（原因未明）。
//! - `loadScript` 只登记脚本，不会运行它；`start()` 之后脚本异步执行，
//!   马上卸载会把它中断，所以要等一会儿再卸。
//! - 每次执行用一个独一份的脚本名，卸载时按这个名字精确卸掉这一个脚本。
//!   名字对不上的话 unloadScript 什么都不卸，脚本就一直留在 KWin 里。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// `loadScript` 之后、`start()` 之前的等待
const LOAD_DELAY: Duration = Duration::from_millis(100);
/// `start()` 之后、卸载之前的等待，给脚本时间跑完
const RUN_DELAY: Duration = Duration::from_millis(400);

/// 本进程内脚本名用的序号，保证连续两次执行的名字不会相同
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// 放脚本文件的目录（`~/.cache/antdock`），不存在就创建
pub fn cache_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let dir = PathBuf::from(home).join(".cache/antdock");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 激活脚本：先切到目标窗口所在的桌面，再把它设为活动窗口（KWin 原生跟随工作区）。
/// `uuid` 是窗口的 internalId，不带大括号
pub fn activate_script(uuid: &str) -> String {
    format!(
        r#"
var target = "{{{uuid}}}";
var wins = workspace.windowList();
for (var i = 0; i < wins.length; i++) {{
    if (wins[i].internalId.toString() === target) {{
        // 顺序很重要：先切到目标窗口所在的桌面，再设为活动窗口
        if (wins[i].desktops && wins[i].desktops.length > 0) {{
            workspace.currentDesktop = wins[i].desktops[0];
        }}
        workspace.activeWindow = wins[i];
        print("antdock: activate " + target);
        break;
    }}
}}
"#
    )
}

/// 在 KWin 里执行一段脚本，阻塞到脚本卸载为止（约半秒）。
/// `kind` 用在脚本名里（如 "click"），在 KWin 日志里分辨是哪一处发起的
pub fn run(js: &str, kind: &str) -> io::Result<()> {
    let path = cache_dir().join(script_name(kind));
    std::fs::write(&path, js)?;
    // 等卸载完再删文件
    let result = execute(&path);
    let _ = std::fs::remove_file(&path);
    result
}

/// 同 `run`，但放到独立线程里执行并立即返回：给不能被阻塞半秒的事件循环用
pub fn spawn(js: &str, kind: &str) {
    let (js, kind) = (js.to_string(), kind.to_string());
    std::thread::Builder::new()
        .name("kwin-script".into())
        .spawn(move || {
            if let Err(e) = run(&js, &kind) {
                tracing::error!("kwin-script: 执行 {kind} 脚本失败：{e}");
            }
        })
        .expect("启动 kwin-script 线程失败");
}

fn script_name(kind: &str) -> String {
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("antdock-{kind}-{}-{sequence}.js", std::process::id())
}

fn execute(path: &Path) -> io::Result<()> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Err(io::Error::other("脚本文件名不是合法的 UTF-8"));
    };
    let Some(path) = path.to_str() else {
        return Err(io::Error::other("脚本文件路径不是合法的 UTF-8"));
    };
    // 插件名就是文件名：loadScript 把脚本登记在这个名字下，卸载时要按同一个名字找
    let loaded = call("loadScript", &[path, name])?;
    if loaded.contains("-1") {
        return Err(io::Error::other("KWin 没能加载脚本（loadScript 返回 -1）"));
    }
    std::thread::sleep(LOAD_DELAY);
    call("start", &[])?;
    std::thread::sleep(RUN_DELAY);
    let unloaded = call("unloadScript", &[name])?;
    if !unloaded.contains("true") {
        return Err(io::Error::other(format!("KWin 里没有名为 {name} 的脚本，没有可卸载的")));
    }
    Ok(())
}

/// 调 KWin 的 Scripting 接口，返回 gdbus 打印出来的返回值
fn call(method: &str, args: &[&str]) -> io::Result<String> {
    let output = std::process::Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.kde.KWin",
            "--object-path",
            "/Scripting",
            "--method",
            &format!("org.kde.kwin.Scripting.{method}"),
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() { format!("gdbus 退出状态 {}", output.status) } else { stderr };
        return Err(io::Error::other(format!("{method} 失败：{detail}")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::{activate_script, cache_dir, run, script_name};

    #[test]
    fn activation_script_targets_the_window_by_braced_internal_id() {
        let js = activate_script("550e8400-e29b-41d4-a716-446655440000");
        assert!(js.contains(r#"var target = "{550e8400-e29b-41d4-a716-446655440000}";"#));
        // 先切桌面再聚焦：两步都要有，顺序不能反
        let switch_desktop = js.find("workspace.currentDesktop").unwrap();
        let focus = js.find("workspace.activeWindow").unwrap();
        assert!(switch_desktop < focus);
    }

    #[test]
    fn each_run_gets_its_own_script_name() {
        let first = script_name("click");
        let second = script_name("click");
        assert_ne!(first, second);
        assert!(first.starts_with("antdock-click-") && first.ends_with(".js"));
    }

    /// 需要正在运行的 KDE 会话：`cargo test --lib -- --ignored`。
    /// 脚本只打印一行，不碰任何窗口；断言脚本确实被加载并卸载、文件没有残留
    #[test]
    #[ignore = "needs a running KDE session"]
    fn runs_a_script_in_kwin_and_unloads_it() {
        let result = run("print(\"antdock kwinscript test\");", "test");
        assert!(result.is_ok(), "{result:?}");
        let leftovers: Vec<_> = std::fs::read_dir(cache_dir())
            .expect("cache dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("antdock-test-"))
            .collect();
        assert!(leftovers.is_empty(), "脚本文件没有清理：{leftovers:?}");
    }
}
