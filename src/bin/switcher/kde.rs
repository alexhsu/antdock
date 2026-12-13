//! 切换器的 KDE 后端：后台线程周期性地收集窗口 + 焦点，激活走 KWin 脚本。
//!
//! 焦点探测（Alt+Tab 的初始指向要用）：每轮跑一次一次性 KWin 脚本，把
//! `workspace.activeWindow` 的 internalId 通过 callDBus 推回本进程的
//! `org.antdock.switcher` 服务。和 Dock 的 KDE 后端（src/kwin.rs）同一套已验证的
//! 办法：zbus 一体裁入 → start → 等一拍让 callDBus 落地 → 卸载，固定插件名。

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::proxy;

use antdock::kwinscript;

use super::{Snapshot, SnapshotMsg, SwitchWin};

#[proxy(interface = "org.kde.krunner1", default_service = "org.kde.KWin", default_path = "/WindowsRunner")]
trait KRunner {
    /// 返回 a(sssida{sv})：id、文本、图标名、类别、相关度、属性。
    /// 类别是 i32：声明成别的整数类型，zbus 会拒收回包，列表就成了空的
    #[zbus(name = "Match")]
    fn match_all(
        &self,
        query: &str,
    ) -> zbus::Result<Vec<(String, String, String, i32, f64, HashMap<String, zbus::OwnedVariant>)>>;
}

#[proxy(interface = "org.kde.KWin", default_service = "org.kde.KWin", default_path = "/KWin")]
trait KWin {
    /// 窗口详情 a{sv}：resourceClass、resourceName、caption、desktopFile、pid…
    #[zbus(name = "getWindowInfo")]
    fn get_window_info(
        &self,
        uuid: &str,
    ) -> zbus::Result<HashMap<String, zbus::OwnedVariant>>;
}

#[proxy(
    interface = "org.kde.kwin.Scripting",
    default_service = "org.kde.KWin",
    default_path = "/Scripting"
)]
trait Scripting {
    #[zbus(name = "loadScript")]
    fn load_script(&self, path: &str, plugin_name: &str) -> zbus::Result<i32>;
    #[zbus(name = "start")]
    fn start(&self) -> zbus::Result<bool>;
    #[zbus(name = "unloadScript")]
    fn unload_script(&self, plugin_name: &str) -> zbus::Result<bool>;
}

/// 面板开着时多久重新收集一次窗口
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 探测脚本 start 之后等 callDBus 落地的时间（照抄 kwin.rs 的 300ms 经验值）
const PROBE_GRACE: Duration = Duration::from_millis(300);
/// 探测脚本在 KWin 里的插件名（每轮卸掉重装，名字固定）
const PROBE_PLUGIN: &str = "antdock-active-probe";

/// 焦点探测脚本（一次性，每轮跑）：把当前焦点窗口的 internalId 推给本进程的
/// org.antdock.switcher 服务。internalId 自带大括号，拼上 "0_" 就是列表里的 key
const ACTIVE_JS: &str = r#"
var w = workspace.activeWindow;
callDBus("org.antdock.switcher", "/org/antdock/switcher", "org.antdock.switcher", "SetActive",
    w ? w.internalId.toString() : "");
"#;

/// 焦点探测的回报入口：KWin 脚本 callDBus 到这里。空串 = 此刻没有焦点窗口
struct ActiveProbe {
    active: Arc<Mutex<Option<String>>>,
}

#[zbus::interface(name = "org.antdock.switcher")]
impl ActiveProbe {
    async fn set_active(&self, key: String) {
        if let Ok(mut slot) = self.active.lock() {
            *slot = (!key.is_empty()).then_some(key);
        }
    }
}

/// krunner id（"0_{uuid}"）里的 uuid，供 KWin 脚本按 internalId 找窗口；形状不对返回 None
pub(super) fn runner_uuid(runner_id: &str) -> Option<&str> {
    runner_id.strip_prefix("0_{").and_then(|rest| rest.strip_suffix('}'))
}

/// 跑一轮焦点探测脚本：loadScript → start → 等 callDBus 落地 → 卸载。
/// 报告落在 `active` 槽位里；脚本失败不影响列表，只是初始指向退回第一条
async fn run_probe(scripting: &ScriptingProxy<'_>, path: &str, active: &Arc<Mutex<Option<String>>>) {
    match scripting.load_script(path, PROBE_PLUGIN).await {
        Ok(_) => {
            let _ = scripting.start().await;
            tokio::time::sleep(PROBE_GRACE).await;
            let _ = scripting.unload_script(PROBE_PLUGIN).await;
        }
        Err(e) => {
            tracing::warn!("switcher: 焦点探测脚本加载失败（初始指向退回第一条）：{e}");
            if let Ok(mut slot) = active.lock() {
                *slot = None;
            }
        }
    }
}

/// 收集一次全部窗口（跳过虚拟桌面条目和无标题的 layer 表面）+ 当前焦点。
///
/// `classes` 缓存每个窗口的类名（krunner id → resourceClass / resourceName）：
/// 面板开着期间会反复收集，同一个窗口不必每次都去问 getWindowInfo。
/// `active` 是焦点探测脚本回报的 internalId（"0_" 拼上就是列表 key）
async fn collect(
    runner: &KRunnerProxy<'_>,
    kwin: Option<&KWinProxy<'_>>,
    classes: &mut HashMap<String, (String, String)>,
    active: &Arc<Mutex<Option<String>>>,
) -> SnapshotMsg {
    let all = runner
        .match_all("")
        .await
        .map_err(|e| format!("WindowsRunner Match 失败：{e}"))?;
    let mut out: Vec<SwitchWin> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (id, text, _icon, _category, _relevance, _props) in all {
        // 虚拟桌面条目的 id 带 "8_" 前缀；无标题的不是用户窗口而是 layer 表面（dock 自己、
        // KWin 的内部表面等），WindowsRunner 同样会把它们列进来
        if id.starts_with("8_") || text.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        // Match 只给标题，图标名是通用的 "wayland"（没法用）；窗口的类名要问 getWindowInfo。
        // 问不到不影响列窗口，只是没有图标，下次收集会再试
        if !classes.contains_key(&id) {
            if let (Some(kwin), Some(uuid)) = (kwin, id.strip_prefix("0_")) {
                if let Ok(info) = kwin.get_window_info(uuid).await {
                    let field = |key: &str| {
                        info.get(key)
                            .and_then(|v| String::try_from(v.clone()).ok())
                            .unwrap_or_default()
                    };
                    classes.insert(id.clone(), (field("resourceClass"), field("resourceName")));
                }
            }
        }
        let (app_id, app_name) = classes.get(&id).cloned().unwrap_or_default();
        out.push(SwitchWin { key: id, app_id, app_name, title: text });
    }
    // 关掉的窗口不用再留着类名
    let live: HashSet<&str> = out.iter().map(|w| w.key.as_str()).collect();
    classes.retain(|id, _| live.contains(id.as_str()));
    // 焦点窗口不在列表里（layer 表面 / 刚关掉）就当没有焦点，初始指向退回第一条
    let active_key = active
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .and_then(|id| out.iter().find(|w| w.key == format!("0_{id}")).map(|w| w.key.clone()));
    Ok(Snapshot { wins: out, active_key })
}

/// 后台线程：连上 session bus，每轮先跑焦点探测脚本再收集窗口，把快照推给面板。
/// 连不上的时候推一份带原因的失败快照，面板照实显示
pub(super) fn spawn_collector() -> Receiver<SnapshotMsg> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("switcher-kde-collect".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let conn = match zbus::connection::Builder::session().build().await {
                    Ok(conn) => conn,
                    Err(e) => {
                        let _ = tx.send(Err(format!("连接 session bus 失败：{e}")));
                        return;
                    }
                };
                // 焦点探测服务**必须先于脚本**就绪（脚本 callDBus 找这个名字）。
                // 服务名和 Dock 的 org.antdock 错开，两个进程不抢
                let active = Arc::new(Mutex::new(None));
                let probe = ActiveProbe { active: active.clone() };
                if let Err(e) = conn.object_server().at("/org/antdock/switcher", probe).await {
                    tracing::warn!("switcher: 焦点探测服务起不来（初始指向退回第一条）：{e}");
                } else if let Err(e) = conn.request_name("org.antdock.switcher").await {
                    tracing::warn!("switcher: 焦点探测服务名没注册上：{e}");
                }
                // 探测脚本文件（固定一份内容，每轮重装）
                let probe_path = kwinscript::cache_dir().join("switcher-active.js");
                if let Err(e) = std::fs::write(&probe_path, ACTIVE_JS) {
                    tracing::warn!("switcher: 焦点探测脚本写不进去（初始指向退回第一条）：{e}");
                }
                let scripting = match ScriptingProxy::new(&conn).await {
                    Ok(s) => Some(s),
                    Err(e) => {
                        tracing::warn!("switcher: 连接 KWin Scripting 失败（初始指向退回第一条）：{e}");
                        None
                    }
                };
                let runner = match KRunnerProxy::new(&conn).await {
                    Ok(runner) => runner,
                    Err(e) => {
                        let _ = tx.send(Err(format!("连接 WindowsRunner 失败：{e}")));
                        return;
                    }
                };
                // 窗口详情只用来给行配图标，拿不到时照常列窗口
                let kwin = match KWinProxy::new(&conn).await {
                    Ok(kwin) => Some(kwin),
                    Err(e) => {
                        tracing::warn!("switcher: 连接 KWin 失败 {e}，窗口将不带图标");
                        None
                    }
                };
                let mut classes = HashMap::new();
                loop {
                    // 先探测焦点再收列表：快照里的 active_key 用的是刚刚回报的这份
                    if let Some(scripting) = &scripting {
                        run_probe(scripting, probe_path.to_str().unwrap_or(""), &active).await;
                    }
                    let snapshot = collect(&runner, kwin.as_ref(), &mut classes, &active).await;
                    // 面板退出后发送会失败，线程到此为止
                    if tx.send(snapshot).is_err() {
                        return;
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            });
        })
        .expect("切换器收集线程启动失败");
    rx
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::{ActiveProbe, KRunnerProxy, KWinProxy, collect, runner_uuid};

    /// 测试窗口关闭自己用的守卫：测试中途断言失败也不会把窗口留在桌面上
    struct Probe(Option<std::process::Child>);

    impl Drop for Probe {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[test]
    fn runner_id_yields_the_uuid_for_the_kwin_script() {
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(runner_uuid(&format!("0_{{{uuid}}}")), Some(uuid));
        // 虚拟桌面条目、形状不对的 id 都不算
        assert_eq!(runner_uuid("8_2"), None);
        assert_eq!(runner_uuid("0_plain"), None);
        assert_eq!(runner_uuid(""), None);
    }

    /// 需要正在运行的 KDE 会话和 XWayland：`cargo test --bin switcher -- --ignored`。
    /// 在两份快照之间开一个测试窗口：它要出现在后一份里，关掉后要从再后一份里消失，
    /// 并且带着类名。这是面板「列表实时更新」在 KDE 上的数据来源
    #[test]
    #[ignore = "needs a running KDE session"]
    fn a_window_opened_between_snapshots_shows_up_in_the_next_one() {
        const TITLE: &str = "antdock live probe";
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let conn = zbus::connection::Builder::session().build().await.expect("session bus");
            let runner = KRunnerProxy::new(&conn).await.expect("WindowsRunner");
            let kwin = KWinProxy::new(&conn).await.expect("KWin");
            // 焦点探测服务（不加载脚本，槽位恒空 = 没有焦点，测试不关心它）
            let active = Arc::new(Mutex::new(None));
            conn.object_server()
                .at("/org/antdock/switcher", ActiveProbe { active: active.clone() })
                .await
                .expect("probe service");
            let mut classes = HashMap::new();

            let before = collect(&runner, Some(&kwin), &mut classes, &active)
                .await
                .expect("first snapshot");
            assert!(!before.wins.iter().any(|w| w.title.contains(TITLE)));

            let probe = Probe(Some(
                Command::new("xmessage")
                    .args(["-name", "antdock-live-probe", "-title", TITLE, "-buttons", "", "-center", TITLE])
                    .spawn()
                    .expect("xmessage"),
            ));
            tokio::time::sleep(Duration::from_secs(1)).await;
            let during = collect(&runner, Some(&kwin), &mut classes, &active)
                .await
                .expect("second snapshot");
            let opened = during.wins.iter().find(|w| w.title.contains(TITLE)).expect("probe window is listed");
            assert!(!opened.app_id.is_empty(), "probe window should carry its class name");

            drop(probe);
            tokio::time::sleep(Duration::from_secs(1)).await;
            let after = collect(&runner, Some(&kwin), &mut classes, &active)
                .await
                .expect("third snapshot");
            assert!(!after.wins.iter().any(|w| w.title.contains(TITLE)));
            eprintln!(
                "windows before/during/after: {} {} {}",
                before.wins.len(),
                during.wins.len(),
                after.wins.len()
            );
        });
    }
}
