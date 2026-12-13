//! 常驻 foreign-toplevel 监视线程（wlroots 系合成器）。
//!
//! 维护实时窗口列表并推送到 UI；接收激活命令。UI 通过
//! `Receiver<Vec<WinEntry>>` 定期 `try_recv` 拉取快照（500ms 轮询）。
//!
//! 对 UI 暴露的窗口 id 是本线程分配的稳定 u64 槽位号，
//! ObjectId 不跨越线程边界（激活由本线程查表执行）。

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use wayland_client::event_created_child;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

#[derive(Clone, Debug)]
pub struct WinEntry {
    /// 稳定槽位 id（本线程分配）
    pub id: u64,
    /// KWin/Hyprland 的内部 uuid（KDE 激活辅助进程用；Hyprland 为空）
    pub uuid: String,
    /// 窗口的类名：Hyprland 的 app_id，KDE 的 resourceClass。Hyprland 下类名为空的
    /// 窗口（原生 Wayland 的 AppImage）由监视线程按进程路径补成 desktop 文件名
    pub app_id: String,
    /// KDE 的 resourceName（X11 应用的实例名：Firefox 是 firefox，而类名是 Navigator），
    /// 找图标时的第二个名字；Hyprland 为空
    pub app_name: String,
    pub title: String,
}

#[derive(Debug)]
pub enum Cmd {
    Activate(u64),
}

#[derive(Default, Clone)]
struct WinInfo {
    title: String,
    app_id: String,
}

struct App {
    wins: HashMap<u64, WinInfo>,
    handles: HashMap<u64, ZwlrForeignToplevelHandleV1>,
    order: Vec<u64>,
    seat: Option<WlSeat>,
    tx: Sender<Vec<WinEntry>>,
    dirty: bool,
}

impl App {
    fn snapshot(&self) -> Vec<WinEntry> {
        self.order
            .iter()
            .filter_map(|id| {
                self.wins.get(id).map(|w| WinEntry {
                    id: *id,
                    uuid: String::new(),
                    app_id: w.app_id.clone(),
                    app_name: String::new(),
                    title: w.title.clone(),
                })
            })
            .collect()
    }
}

impl Dispatch<WlRegistry, ()> for App {
    fn event(
        state: &mut Self,
        r: &WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            match interface.as_str() {
                "zwlr_foreign_toplevel_manager_v1" => {
                    r.bind::<ZwlrForeignToplevelManagerV1, (), Self>(name, version.min(3), qh, ());
                }
                "wl_seat" => {
                    state.seat = Some(r.bind::<WlSeat, (), Self>(name, version.min(8), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for App {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        e: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = e {
            let id = next_slot();
            state.wins.insert(id, WinInfo::default());
            state.handles.insert(id, toplevel);
            state.order.push(id);
            state.tx.send(state.snapshot()).ok();
        }
    }

    event_created_child!(App, ZwlrForeignToplevelManagerV1, [
        0 => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for App {
    fn event(
        s: &mut Self,
        p: &ZwlrForeignToplevelHandleV1,
        e: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // 通过 id 反查槽位号（Closed 等事件也要能映射）
        let slot = match s.handles.iter().find(|(_, h)| h.id() == p.id()) {
            Some((slot, _)) => *slot,
            None => return,
        };
        let Some(w) = s.wins.get_mut(&slot) else { return };
        match e {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                w.title = title;
                s.tx.send(s.snapshot()).ok();
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                w.app_id = app_id;
                s.tx.send(s.snapshot()).ok();
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                s.wins.remove(&slot);
                s.handles.remove(&slot);
                s.order.retain(|id| *id != slot);
                s.tx.send(s.snapshot()).ok();
            }
            _ => {}
        }
    }

    event_created_child!(App, ZwlrForeignToplevelManagerV1, [
        0 => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

fn next_slot() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 有窗口不报类名时（Hyprland 下原生 Wayland 的 AppImage 常这样），隔 2s 找 hyprctl
/// 要一次 pid，从窗口进程的可执行路径对回 desktop 文件（见 `hyprwin`），认出来就补上——
/// 补的是 desktop 文件名，Dock 那边拿它查图标、归固定应用，和 KDE 的类名一个用法
fn fill_missing_app_ids(icons: &antdock::apps::WinIcons, app: &mut App, enrich_at: &mut Instant) {
    if !app.wins.values().any(|w| w.app_id.is_empty()) || enrich_at.elapsed() < Duration::from_secs(2)
    {
        return;
    }
    *enrich_at = Instant::now();
    let mut changed = false;
    for c in antdock::hyprwin::clients().into_iter().filter(|c| c.class.is_empty()) {
        let Some(exe) = antdock::hyprwin::cmdline(c.pid) else { continue };
        let Some(id) = icons.app_by_exec(&exe) else { continue };
        let id = id.to_string();
        for w in app
            .wins
            .values_mut()
            .filter(|w| w.app_id.is_empty() && w.title == c.title)
        {
            tracing::info!("toplevel: 窗口「{}」不报类名，按进程（{exe}）认成 {id}", w.title);
            w.app_id = id.clone();
            changed = true;
        }
    }
    if changed {
        let _ = app.tx.send(app.snapshot());
    }
}

/// 合成器后端
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// wlroots 系（Hyprland/Sway 等）：wlr-foreign-toplevel 协议
    Hyprland,
    /// KDE Plasma：KWin 脚本 + WindowsRunner D-Bus
    Kde,
}

impl Backend {
    pub fn detect() -> Self {
        let kde = std::env::var("KDE_FULL_SESSION").map(|v| !v.is_empty()).unwrap_or(false)
            || std::env::var("XDG_CURRENT_DESKTOP")
                .map(|v| v.to_uppercase().contains("KDE"))
                .unwrap_or(false);
        if kde {
            Backend::Kde
        } else {
            Backend::Hyprland
        }
    }
}

/// 启动监视线程。返回（快照接收端，命令发送端）。
pub fn spawn(backend: Backend) -> (Receiver<Vec<WinEntry>>, Sender<Cmd>) {
    let (tx, rx) = channel();
    let (cmd_tx, cmd_rx) = channel();
    match backend {
        Backend::Kde => {
            let (t, c) = crate::kwin::spawn();
            return (t, c);
        }
        Backend::Hyprland => {}
    }
    std::thread::Builder::new()
        .name("toplevel-monitor".into())
        .spawn(move || run(tx, cmd_rx))
        .expect("启动 toplevel 监视线程失败");
    (rx, cmd_tx)
}

fn run(tx: Sender<Vec<WinEntry>>, cmd_rx: Receiver<Cmd>) {
    let Ok(conn) = Connection::connect_to_env() else {
        tracing::warn!("toplevel: 无法连接 Wayland（在无合成器的环境跳过）");
        return;
    };
    let mut q = conn.new_event_queue();
    let qh = q.handle();
    conn.display().get_registry(&qh, ());
    let mut app = App {
        wins: HashMap::new(),
        handles: HashMap::new(),
        order: Vec::new(),
        seat: None,
        tx,
        dirty: false,
    };
    let _ = q.roundtrip(&mut app);
    let _ = q.roundtrip(&mut app);
    let _ = app.tx.send(app.snapshot());
    // 类名为空的窗口靠进程路径认应用（见 hyprwin），热身也要一份 desktop 索引
    let icons = antdock::apps::WinIcons::scan();
    let mut enrich_at = Instant::now();

    loop {
        // 处理 UI 命令
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                Cmd::Activate(slot) => {
                    if let (Some(handle), Some(seat)) =
                        (app.handles.get(&slot), app.seat.clone())
                    {
                        handle.activate(&seat);
                        let _ = conn.flush();
                    }
                }
            }
        }
        fill_missing_app_ids(&icons, &mut app, &mut enrich_at);
        // 非阻塞事件处理 + 短暂休眠（M1 轮询；M2 改阻塞分发 + 唤醒通道）
        let _ = q.dispatch_pending(&mut app);
        let _ = conn.flush();
        match conn.prepare_read() {
            Some(guard) => {
                let fd: i32 = guard.connection_fd().as_raw_fd();
                let mut pfd = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }];
                let n = unsafe { libc::poll(pfd.as_mut_ptr(), 1, 120) };
                if n > 0 {
                    // 可读：放弃预备读，改用 roundtrip 读取并处理（本地往返极快）
                    drop(guard);
                    if let Err(e) = q.roundtrip(&mut app) {
                        tracing::error!("toplevel: 分发错误 {e}；退出监视");
                        return;
                    }
                }
                // 不可读则自然落回循环顶部处理命令
            }
            None => std::thread::sleep(std::time::Duration::from_millis(120)),
        }
    }
}
