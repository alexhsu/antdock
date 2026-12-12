//! PoC-6: portal GlobalShortcuts 端到端。
//!
//! 验证项：通过 org.freedesktop.portal.GlobalShortcuts 注册快捷键并收到 Activated 信号。
//! KDE（≥5.27）和 Hyprland（portal-hyprland）通用的标准路径。
//!
//! 身份：xdg-desktop-portal ≥1.22 要求调用方有可解析的 app-id。纯 D-Bus 客户端无法满足，
//! 因此本程序同时作为一个 Wayland 客户端，创建一个 8×8 的 xdg 窗口并声明
//! app_id = "antdock-poc"（~/.local/share/applications/antdock-poc.desktop 与之对应）。
//!
//! 流程：CreateSession → BindShortcuts（可能弹确认对话框）→ 等待 Activated 信号。
//! Hyprland 上还需在 hyprland.lua 里把 global dispatcher 绑到 antdock-poc:poc 上。
//!
//! 运行：`poc_shortcut [触发串]`，默认请求 "CTRL+ALT+D"。

use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use zbus::proxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};

const APP_ID: &str = "antdock-poc";

#[proxy(
    interface = "org.freedesktop.portal.GlobalShortcuts",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
trait GlobalShortcuts {
    // options 为 a{sv}
    fn create_session(&self, options: HashMap<&str, Value<'_>>) -> zbus::Result<OwnedObjectPath>;
    // shortcuts 序列化为 a(sa{sv})：每个 shortcut 是 (id, 属性字典)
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
    // ":1.42" -> "1_42"，拼出 /org/freedesktop/portal/request/<sender>/<token>
    let escaped = sender_unique.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{escaped}/{token}")
}

// ---------------- Wayland 身份窗口线程 ----------------

mod identity {
    use std::os::fd::{AsRawFd, BorrowedFd};
    use std::time::Duration;

    use wayland_client::protocol::wl_buffer::WlBuffer;
    use wayland_client::protocol::wl_compositor::WlCompositor;
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_shm::{self, WlShm};
    use wayland_client::protocol::wl_shm_pool::WlShmPool;
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols::xdg::shell::client::{xdg_surface::{self, XdgSurface}, xdg_toplevel::{self, XdgToplevel}, xdg_wm_base::{self, XdgWmBase}};

    use super::APP_ID;

    pub struct App {
        pub compositor: Option<WlCompositor>,
        pub shm: Option<WlShm>,
        pub wm_base: Option<XdgWmBase>,
        pub xdg_surface: Option<XdgSurface>,
        pub configured: bool,
    }

    impl Dispatch<WlRegistry, ()> for App {
        fn event(s: &mut Self, r: &WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, version } = e {
                match interface.as_str() {
                    "wl_compositor" => s.compositor = Some(r.bind(name, version.min(5), qh, ())),
                    "wl_shm" => s.shm = Some(r.bind(name, version.min(1), qh, ())),
                    "xdg_wm_base" => s.wm_base = Some(r.bind(name, version.min(1), qh, ())),
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<XdgWmBase, ()> for App {
        fn event(_: &mut Self, p: &XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let xdg_wm_base::Event::Ping { serial } = e {
                p.pong(serial);
            }
        }
    }

    impl Dispatch<XdgSurface, ()> for App {
        fn event(s: &mut Self, p: &XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let xdg_surface::Event::Configure { serial } = e {
                p.ack_configure(serial);
                s.configured = true;
            }
        }
    }

    impl Dispatch<XdgToplevel, ()> for App {
        fn event(_: &mut Self, _: &XdgToplevel, _: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlBuffer, ()> for App {
        fn event(_: &mut Self, _: &WlBuffer, _: wayland_client::protocol::wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlCompositor, ()> for App {
        fn event(_: &mut Self, _: &WlCompositor, _: wayland_client::protocol::wl_compositor::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlShm, ()> for App {
        fn event(_: &mut Self, _: &WlShm, _: wl_shm::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlShmPool, ()> for App {
        fn event(_: &mut Self, _: &WlShmPool, _: wayland_client::protocol::wl_shm_pool::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlSurface, ()> for App {
        fn event(_: &mut Self, _: &WlSurface, _: wayland_client::protocol::wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    pub fn run() {
        loop {
            if let Err(e) = try_run() {
                eprintln!("identity window: {e}; 3 秒后重试");
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }

    fn try_run() -> Result<(), Box<dyn std::error::Error>> {
        let conn = Connection::connect_to_env()?;
        let mut q = conn.new_event_queue();
        let qh = q.handle();
        conn.display().get_registry(&qh, ());
        let mut app = App { compositor: None, shm: None, wm_base: None, xdg_surface: None, configured: false };
        q.roundtrip(&mut app)?;
        let compositor = app.compositor.clone().ok_or("no wl_compositor")?;
        let shm = app.shm.clone().ok_or("no wl_shm")?;
        let wm_base = app.wm_base.clone().ok_or("no xdg_wm_base")?;

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(APP_ID.to_string());
        toplevel.set_title("antdock poc 身份窗口".to_string());
        surface.commit();

        // 8x8 ARGB 缓冲（memfd 纯内存，避免临时文件 mmap 的环境差异）
        let c_name = std::ffi::CString::new("antdock-poc-id")?;
        let memfd = unsafe { libc::memfd_create(c_name.as_ptr(), 0) };
        if memfd < 0 {
            return Err("memfd_create 失败".into());
        }
        let mut file: std::fs::File = unsafe { std::os::unix::io::FromRawFd::from_raw_fd(memfd) };
        file.set_len(8 * 8 * 4)?;
        use std::io::Write as _;
        file.write_all(&[0x30u8; 8 * 8 * 4])?;
        let pool = shm.create_pool(unsafe { BorrowedFd::borrow_raw(file.as_raw_fd()) }, 8 * 8 * 4, &qh, ());
        let buffer = pool.create_buffer(0, 8, 8, 8 * 4, wl_shm::Format::Argb8888, &qh, ());

        loop {
            q.roundtrip(&mut app)?;
            if app.configured {
                surface.attach(Some(&buffer), 0, 0);
                surface.damage_buffer(0, 0, 8, 8);
                surface.commit();
                app.configured = false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

// ---------------- 主流程 ----------------

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let trigger = std::env::args().nth(1).unwrap_or_else(|| "CTRL+ALT+D".into());
    std::thread::spawn(identity::run);
    // 给身份窗口留出连接+map 的时间，portal 在 CreateSession 时就要查身份
    std::thread::sleep(Duration::from_millis(1500));

    let conn = zbus::connection::Builder::session().build().await?;
    let portal = GlobalShortcutsProxy::new(&conn).await?;
    let sender = conn
        .unique_name()
        .expect("session bus 连接必有 unique name")
        .to_string();
    let create_path = request_path(&sender, "antdockreq");
    let bind_path = request_path(&sender, "antdockbind");

    // 先订阅两个 Response 流，再发起调用（防竞态）
    let create_proxy = RequestProxy::builder(&conn).path(create_path.as_str()).build().await?;
    let mut create_stream = create_proxy.receive_response().await?;
    let bind_proxy = RequestProxy::builder(&conn).path(bind_path.as_str()).build().await?;
    let mut bind_stream = bind_proxy.receive_response().await?;

    // 1. CreateSession —— 注意前端读取的是 "session_handle_token"，缺了它会 core dump
    let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
    opts.insert("handle_token", Value::from("antdockreq"));
    opts.insert("session_handle_token", Value::from("antdocksession"));
    portal.create_session(opts.clone()).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let msg = tokio::time::timeout_at(deadline, create_stream.next())
        .await
        .map_err(|_| "CreateSession: 等待 Response 超时（60 秒）")?
        .ok_or("CreateSession: portal 连接中断")?;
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
            // 前端把 session_handle 作为普通 string 放进 results，而非 object path
            if let Ok(s) = v.downcast_ref::<String>() {
                return Some(s);
            }
            v.downcast_ref::<ObjectPath<'_>>().ok().map(|p| p.to_string())
        })
        .ok_or("CreateSession 响应里没有可解析的 session_handle")?;
    println!("session: {session}");

    // 2. BindShortcuts（KDE/Hyprland 可能弹确认对话框）
    let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
    bind_opts.insert("handle_token", Value::from("antdockbind"));
    let mut props: HashMap<String, Value<'_>> = HashMap::new();
    props.insert("description".to_string(), Value::from("antdock PoC 快捷键"));
    props.insert("preferred_trigger".to_string(), Value::from(trigger.clone()));
    portal
        .bind_shortcuts(
            ObjectPath::from_string_unchecked(session.clone()),
            vec![("poc".to_string(), props)],
            "",
            bind_opts,
        )
        .await?;
    println!("已请求绑定 {trigger}，若弹出确认对话框请点击允许…");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let msg = tokio::time::timeout_at(deadline, bind_stream.next())
        .await
        .map_err(|_| "BindShortcuts: 等待 Response 超时（60 秒）")?
        .ok_or("BindShortcuts: portal 连接中断")?;
    let args = msg.args()?;
    if args.response_code != 0 {
        return Err(format!("BindShortcuts 被拒绝（code={}）", args.response_code).into());
    }
    println!("绑定成功");

    // 3. 等待 Activated
    let mut stream = portal.receive_activated().await?;
    println!(">>> 现在按下快捷键（{trigger}），收到信号后本程序自动退出；90 秒无输入自动结束");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        let args = tokio::time::timeout_at(deadline, stream.next())
            .await
            .map_err(|_| "90 秒内未收到 Activated 信号")?
            .ok_or("portal 连接中断")?;
        let args = args.args()?;
        if args.session_handle.as_str() != session { continue; }
        println!("SHORTCUT ACTIVATED id={} ✔", args.shortcut_id);
        return Ok(());
    }
}
