//! 全局快捷键线程：portal GlobalShortcuts 注册 + Activated 信号监听。
//!
//! 从已验证的 PoC-6 移植。要点（详见记忆 antdock-poc-complete）：
//! - 身份：desktop 文件（antdock.desktop）+ 启动单元名 app-antdock-<数字>.scope。portal 前端从
//!   发起进程的单元名解析 app id，后端只认传进来的这个参数，都不看窗口，所以这里
//!   不需要任何窗口（PoC 时期的 8×8 身份窗口已去掉：Hyprland 会把它当普通窗口，
//!   抢它的键盘焦点，窗口列表里也会多出一行）；
//! - CreateSession 必须带 session_handle_token（缺了前端会 core dump）；
//! - BindShortcuts 的 shortcuts 是 a(sa{sv})；
//! - Response 信号有竞态，先订阅后调用。
//!
//! 快捷键：app 'antdock'，id 'launcher' / 'switcher' / 'switcher-alt'（hyprland.lua 的 global bind 写作 antdock:launcher / antdock:switcher / antdock:switcher-alt）。

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use futures_util::StreamExt;

use zbus::proxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};

#[proxy(
    interface = "org.freedesktop.portal.GlobalShortcuts",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
trait GlobalShortcuts {
    fn create_session(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<OwnedObjectPath>;
    fn bind_shortcuts(
        &self,
        session_handle: ObjectPath<'_>,
        shortcuts: Vec<(String, HashMap<String, Value<'_>>)>,
        parent_window: &str,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;
    #[zbus(signal)]
    fn activated(
        &self,
        session_handle: ObjectPath<'_>,
        shortcut_id: String,
        timestamp: u64,
        options: HashMap<String, Value<'_>>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    fn deactivated(
        &self,
        session_handle: ObjectPath<'_>,
        shortcut_id: String,
        timestamp: u64,
        options: HashMap<String, Value<'_>>,
    ) -> zbus::Result<()>;
}

/// 快捷键事件：按下 / 松开。松开（Deactivated）是 Alt+Tab「按住循环、松开切换」的
/// 关键——两个后端都会发：Hyprland 走 global-shortcut 协议的 pressed/released，
/// KDE 走 kglobalaccel 的 globalShortcutReleased
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ev {
    Press,
    Release,
}

#[proxy(
    interface = "org.freedesktop.portal.Request",
    default_service = "org.freedesktop.portal.Desktop"
)]
trait Request {
    #[zbus(signal)]
    fn response(
        &self,
        response_code: u32,
        results: HashMap<String, Value<'_>>,
    ) -> zbus::Result<()>;
}

fn request_path(sender_unique: &str, token: &str) -> String {
    let escaped = sender_unique.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{escaped}/{token}")
}

// ---------------- portal 客户端 ----------------

/// 启动快捷键线程。Activated / Deactivated 每次触发都把 (快捷键 id, 事件) 推到接收端。
/// 两个桌面环境上注册的是同一组快捷键。
pub fn spawn() -> Receiver<(String, Ev)> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("shortcut-portal".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            if let Err(e) = rt.block_on(run_portal(tx)) {
                tracing::error!("shortcut: {e}");
            }
        })
        .expect("启动快捷键线程失败");
    rx
}

async fn run_portal(tx: Sender<(String, Ev)>) -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::connection::Builder::session().build().await?;
    let portal = GlobalShortcutsProxy::new(&conn).await?;
    let sender = conn.unique_name().expect("unique name").to_string();
    let create_path = request_path(&sender, "antdockreq");
    let bind_path = request_path(&sender, "antdockbind");

    // 先订阅 Response（防信号竞态）
    let create_proxy = RequestProxy::builder(&conn).path(create_path.as_str()).build().await?;
    let mut create_stream = create_proxy.receive_response().await?;
    let bind_proxy = RequestProxy::builder(&conn).path(bind_path.as_str()).build().await?;
    let mut bind_stream = bind_proxy.receive_response().await?;

    // CreateSession
    let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
    opts.insert("handle_token", Value::from("antdockreq"));
    opts.insert("session_handle_token", Value::from("antdocksession"));
    portal.create_session(opts.clone()).await?;
    let msg = tokio::time::timeout(Duration::from_secs(60), create_stream.next())
        .await
        .map_err(|_| "CreateSession: Response 超时")?
        .ok_or("CreateSession: 连接中断")?;
    let args = msg.args()?;
    if args.response_code != 0 {
        return Err(format!("CreateSession 被拒绝（code={}）", args.response_code).into());
    }
    let results = args
        .results
        .iter()
        .map(|(k, v)| v.try_to_owned().map(|ov| (k.clone(), ov)))
        .collect::<Result<HashMap<String, zbus::zvariant::OwnedValue>, zbus::zvariant::Error>>()?;
    let session: String = results
        .get("session_handle")
        .and_then(|v| {
            if let Ok(s) = v.downcast_ref::<String>() {
                return Some(s);
            }
            v.downcast_ref::<ObjectPath<'_>>().ok().map(|p| p.to_string())
        })
        .ok_or("CreateSession 无 session_handle")?;
    tracing::info!("shortcut: session {session}");

    // BindShortcuts
    let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
    bind_opts.insert("handle_token", Value::from("antdockbind"));
    let mk = |id: &str, desc: &str, trigger: &str| -> (String, HashMap<String, Value<'static>>) {
        (
            id.to_string(),
            {
                let mut p: HashMap<String, Value<'static>> = HashMap::new();
                p.insert("description".to_string(), Value::from(desc.to_string()));
                p.insert("preferred_trigger".to_string(), Value::from(trigger.to_string()));
                p
            },
        )
    };
    // 新的快捷键 id 会让桌面弹出确认框（KDE 上由 portal 实现），所以这一组只在增加时变长。
    // switcher-alt 是 Alt+Tab 的「按住循环，松开切换」入口（hyprland.lua 的 global bind
    // 写作 antdock:switcher-alt；KDE 上首次绑定要人确认，Alt+Tab 要从 KWin 的「走窗口」
    // 手里接管）。
    // switcher-commit 只在 Hyprland 上注册：hyprland.lua 用一个 `input.keyboard.key`
    // 钩子在左/右 Alt 的 key-up 上派发它——Alt 松开的那一刻就是「松开才切换」的权威
    // 信号。不能用 release 绑定：Hyprland 0.57.2 的按键引擎里，按住 Alt 期间只要
    // 按过别的键（Tab），Alt 的 release 绑定就会被 shadow 掉不再触发（读源码 +
    // 探针实测，2026-12-11）。面板自己的键盘事件也靠不住（修饰键状态整批迟到），
    // 这条信号线彻底绕开键盘。KDE 的 kglobalaccel 做不了 release 触发，注册了也
    // 绑不上，还平白弹确认框，故不注册
    let mut shortcuts = vec![
        mk("launcher", "呼出 antdock 启动器", "ALT+SPACE"),
        mk("switcher", "antdock 窗口切换器", "SUPER+TAB"),
        mk("switcher-alt", "antdock 窗口切换器（按住循环，松开切换）", "ALT+TAB"),
    ];
    let on_hyprland = !std::env::var("KDE_FULL_SESSION")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
        && !std::env::var("XDG_CURRENT_DESKTOP")
            .map(|v| v.to_uppercase().contains("KDE"))
            .unwrap_or(false);
    if on_hyprland {
        shortcuts.push(mk("switcher-commit", "Alt 松开时提交窗口切换", ""));
    }
    let bound: Vec<String> = shortcuts.iter().map(|(id, _)| id.clone()).collect();
    portal
        .bind_shortcuts(
            ObjectPath::from_string_unchecked(session.clone()),
            shortcuts,
            "",
            bind_opts,
        )
        .await?;
    // 没有新快捷键时回复立刻就到；有新快捷键时桌面会先弹确认框，要给用户看完并点确认的时间
    let msg = tokio::time::timeout(Duration::from_secs(300), bind_stream.next())
        .await
        .map_err(|_| "BindShortcuts: Response 超时")?
        .ok_or("BindShortcuts: 连接中断")?;
    let args = msg.args()?;
    if args.response_code != 0 {
        return Err(format!("BindShortcuts 被拒绝（code={}）", args.response_code).into());
    }
    tracing::info!("shortcut: 绑定成功（{}）", bound.join("、"));

    // 循环监听 Activated / Deactivated（两条信号流交错收；两条流的消息类型不同，
    // 各自拆出要用的字段再合流）
    let mut act = portal.receive_activated().await?;
    let mut deact = portal.receive_deactivated().await?;
    loop {
        // args() 借用消息本身，只能在闭包里就地转成全权值再带出来
        let next = tokio::select! {
            msg = act.next() => msg.and_then(|m| {
                let a = m.args().ok()?;
                Some((Ev::Press, a.session_handle.to_string(), a.shortcut_id))
            }),
            msg = deact.next() => msg.and_then(|m| {
                let a = m.args().ok()?;
                Some((Ev::Release, a.session_handle.to_string(), a.shortcut_id))
            }),
        };
        let Some((ev, handle, id)) = next else { continue };
        if handle != session {
            continue;
        }
        tracing::info!("shortcut: {ev:?} id={id}");
        tx.send((id, ev)).ok();
    }
}
