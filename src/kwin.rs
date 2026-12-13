//! KWin 后端：KWin 脚本快照 + KWin 脚本激活（全部走 scripting API，原生跟随工作区）。
//!
//! 1. 快照：每 500ms 跑一次性脚本枚举 workspace.windowList()，
//!    callDBus 推 JSON 到本进程的 org.antdock Snapshot 服务；
//! 2. 激活：按目标 internalId 生成激活脚本（见 `kwinscript`），
//!    `workspace.activeWindow = w` 原生聚焦并跟随工作区切换
//!    （WindowsRunner 的 Run 在 KWin 6.8 上无法跨工作区，已弃用）。

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use zbus::proxy;

use antdock::kwinscript;
use crate::toplevel::{Cmd, WinEntry};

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

const SERVICE: &str = "org.antdock";
const PATH: &str = "/org/antdock/kwin";
const IFACE: &str = "org.antdock.kwin";
const PLUGIN_SNAPSHOT: &str = "antdock-snap";

/// 每个周期都会执行的快照脚本（callDBus 推 JSON 到 Dock 的服务）
const SNAPSHOT_JS: &str = r#"
function g(fn, d) { try { var v = fn(); return v === undefined ? d : v; } catch (e) { return d; } }
var wins = workspace.windowList().map(function (w) {
    return {
        id: g(function () { return w.internalId.toString(); }, ""),
        cap: g(function () { return w.caption; }, ""),
        cls: g(function () { return w.resourceClass; }, ""),
        name: g(function () { return w.resourceName; }, ""),
        norm: g(function () { return w.normalWindow; }, false)
    };
});
callDBus("org.antdock", "/org/antdock/kwin", "org.antdock.kwin", "Snapshot",
    JSON.stringify({ wins: wins }));
"#;

/// D-Bus 服务对象：接收 KWin 脚本推送的快照 JSON
struct KwinBridge {
    latest: Arc<Mutex<Option<String>>>,
}

#[zbus::interface(name = "org.antdock.kwin")]
impl KwinBridge {
    fn snapshot(&self, payload: String) {
        tracing::trace!("kwin-bridge: 收到快照 {} 字节", payload.len());
        if let Ok(mut slot) = self.latest.lock() {
            *slot = Some(payload);
        }
    }
}

/// 启动 KWin 后端线程。
pub fn spawn() -> (Receiver<Vec<WinEntry>>, Sender<Cmd>) {
    let (tx, rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    std::thread::Builder::new()
        .name("kwin-backend".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            if let Err(e) = rt.block_on(run_kde(tx, cmd_rx)) {
                tracing::error!("kwin-backend: {e}");
            }
        })
        .expect("启动 KWin 后端线程失败");
    (rx, cmd_tx)
}

async fn run_kde(tx: Sender<Vec<WinEntry>>, cmd_rx: Receiver<Cmd>) -> Result<(), Box<dyn std::error::Error>> {
    let snapshot_path = kwinscript::cache_dir().join("kwin-snapshot.js");
    std::fs::write(&snapshot_path, SNAPSHOT_JS)?;

    let conn = zbus::connection::Builder::session().build().await?;

    // 注册 Snapshot 服务（必须先于脚本加载）
    let latest = Arc::new(Mutex::new(None::<String>));
    let bridge = KwinBridge { latest: latest.clone() };
    conn.object_server().at(PATH, bridge).await?;
    conn.request_name(SERVICE).await?;
    tracing::info!("kwin-backend: Snapshot 服务就绪");

    let scripting = ScriptingProxy::new(&conn).await?;

    // uuid(去括号) → 稳定槽位
    let mut slots: HashMap<String, u64> = HashMap::new();
    let mut next_slot: u64 = 1;
    let mut last_json = String::new();

    loop {
        // UI 命令（激活）：生成针对性激活脚本
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let Cmd::Activate(slot) = cmd {
                tracing::info!("kwin-backend: [激活] 收到命令 slot={slot}");
                let Some(uuid) = slots.iter().find(|(_, s)| **s == slot).map(|(uuid, _)| uuid.clone())
                else {
                    tracing::warn!("kwin-backend: [激活] 槽位 {slot} 无 uuid");
                    continue;
                };
                tracing::info!("kwin-backend: [激活] uuid={uuid}，执行激活脚本");
                kwinscript::spawn(&kwinscript::activate_script(&uuid), "activate");
            }
        }

        // 快照：加载 → 启动（脚本 callDBus 推送）→ 卸载
        tracing::trace!("kwin-backend: 循环一轮");
        let id = match scripting
            .load_script(snapshot_path.to_str().unwrap_or(""), PLUGIN_SNAPSHOT)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("kwin-backend: loadScript 失败 {e}；1s 后重试");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        let _ = scripting.start().await;
        // KWin 脚本执行是异步的；过早卸载会中断 callDBus
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let _ = scripting.unload_script(PLUGIN_SNAPSHOT).await;

        // 解析推送的快照
        let json = latest.lock().ok().and_then(|mut g| g.take()).unwrap_or_default();
        tracing::trace!("kwin-backend: 本轮 json {} 字节", json.len());
        if !json.is_empty() && json != last_json {
            last_json = json.clone();
            match serde_json::from_str::<serde_json::Value>(&json) {
                Ok(v) => {
                    let mut wins: Vec<WinEntry> = Vec::new();
                    if let Some(arr) = v.get("wins").and_then(|w| w.as_array()) {
                        for w in arr {
                            let braced = w.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let norm = w.get("norm").and_then(|x| x.as_bool()).unwrap_or(false);
                            let cls = w.get("cls").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let name = w.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let cap = w.get("cap").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            // 只要普通窗口，且过滤无标题的条目。KWin 的 windowList() 把 layer 表面也列成
                            // normalWindow（实测 6.8.2：dock 自己、启动器/切换器/设置面板，
                            // 连 kwin_wayland 自己的内部表面也在内），它们都没有标题；
                            // 真实的用户窗口都有标题
                            if !norm || braced.is_empty() || cap.is_empty() {
                                continue;
                            }
                            let uuid = braced.trim_matches(|c| c == '{' || c == '}').to_string();
                            let slot = *slots.entry(uuid.clone()).or_insert_with(|| {
                                let s = next_slot;
                                next_slot += 1;
                                s
                            });
                            wins.push(WinEntry {
                                id: slot,
                                uuid: uuid.clone(),
                                app_id: cls,
                                app_name: name,
                                title: cap,
                            });
                        }
                    }
                    tracing::trace!("kwin-backend: 解析出 {} 窗口，已推送", wins.len());
                    let _ = tx.send(wins);
                }
                Err(e) => tracing::warn!("kwin-backend: JSON 解析失败 {e}"),
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(420)).await;
    }
}
