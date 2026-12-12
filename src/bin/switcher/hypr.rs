//! 切换器的 Hyprland 后端：wlr-foreign-toplevel 收集线程，窗口一有变化就推一份完整列表。
//!
//! 激活不在这里做：面板还在显示时 activate 不生效，所以由主程序把激活交给
//! `actseq` 辅助进程（见 switcher.rs）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use wayland_client::event_created_child;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, State, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use super::{SnapshotMsg, SwitchWin};

static NEXT_SLOT: AtomicU64 = AtomicU64::new(1);

fn next_slot() -> u64 {
    NEXT_SLOT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default, Clone)]
struct WinInfo {
    app_id: String,
    title: String,
}

struct Collect {
    wins: HashMap<u64, WinInfo>,
    handles: HashMap<u64, ZwlrForeignToplevelHandleV1>,
    order: Vec<u64>,
    /// 当前焦点的窗口（槽位号）。面板自己的表面（layer shell）不算 toplevel，
    /// 它抢焦点时这里会是 None——正好，呼出时读到的都是真实窗口的焦点
    active: Option<u64>,
    /// 合成器有没有 wlr-foreign-toplevel 协议
    supported: bool,
    tx: Sender<SnapshotMsg>,
}

impl Collect {
    /// 把当前的完整窗口列表推给面板
    fn publish(&self) {
        let wins = self
            .order
            .iter()
            .filter_map(|slot| {
                self.wins.get(slot).map(|w| SwitchWin {
                    key: slot.to_string(),
                    app_id: w.app_id.clone(),
                    app_name: String::new(),
                    title: w.title.clone(),
                })
            })
            .collect();
        let active_key = self.active.and_then(|slot| {
            self.wins.contains_key(&slot).then(|| slot.to_string())
        });
        let _ = self.tx.send(Ok(super::Snapshot { wins, active_key }));
    }
}

impl Dispatch<WlRegistry, ()> for Collect {
    fn event(
        s: &mut Self,
        r: &WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            if interface == "zwlr_foreign_toplevel_manager_v1" {
                s.supported = true;
                r.bind::<ZwlrForeignToplevelManagerV1, (), Self>(name, version.min(3), qh, ());
            }
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for Collect {
    fn event(
        s: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        e: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = e {
            let slot = next_slot();
            s.wins.insert(slot, WinInfo::default());
            s.handles.insert(slot, toplevel);
            s.order.push(slot);
            s.publish();
        }
    }

    event_created_child!(Collect, ZwlrForeignToplevelManagerV1, [
        0 => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for Collect {
    fn event(
        s: &mut Self,
        p: &ZwlrForeignToplevelHandleV1,
        e: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(slot) = s.handles.iter().find(|(_, h)| h.id() == p.id()).map(|(slot, _)| *slot) else {
            return;
        };
        match e {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                let Some(w) = s.wins.get_mut(&slot) else { return };
                w.title = title;
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                let Some(w) = s.wins.get_mut(&slot) else { return };
                w.app_id = app_id;
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state } => {
                // State 的载荷是 u32 数组的原始字节（Wayland 的 array of enum），每 4 字节
                // 一个状态值；焦点状态 = State::Activated。面板表面抢焦点时不发这个事件
                // 给任何 toplevel，这里的焦点永远是真实窗口的
                let activated = state.chunks_exact(4).any(|c| {
                    u32::from_le_bytes(c.try_into().unwrap_or([0; 4])) == u32::from(State::Activated)
                });
                let next = if activated { Some(slot) } else { None };
                if s.active == next {
                    return;
                }
                s.active = next;
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                s.wins.remove(&slot);
                s.handles.remove(&slot);
                s.order.retain(|v| *v != slot);
                if s.active == Some(slot) {
                    s.active = None;
                }
            }
            _ => return,
        }
        s.publish();
    }
}

/// 收集线程：窗口有增删、标题变化、焦点变化就推一份快照。连不上合成器或者合成器
/// 没有这个协议时，推一份带原因的失败快照，面板照实显示
pub fn spawn_collector() -> Receiver<SnapshotMsg> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("switcher-collect".into())
        .spawn(move || {
            let conn = match Connection::connect_to_env() {
                Ok(conn) => conn,
                Err(e) => {
                    let _ = tx.send(Err(format!("无法连接 Wayland 合成器：{e}")));
                    return;
                }
            };
            let mut q = conn.new_event_queue();
            let qh = q.handle();
            conn.display().get_registry(&qh, ());
            let mut app = Collect {
                wins: HashMap::new(),
                handles: HashMap::new(),
                order: Vec::new(),
                active: None,
                supported: false,
                tx,
            };
            // 初始的 toplevel / title / app_id 事件在头几个往返里到齐
            if let Err(e) = q.roundtrip(&mut app) {
                let _ = app.tx.send(Err(format!("Wayland 连接失败：{e}")));
                return;
            }
            let _ = q.roundtrip(&mut app);
            let _ = q.roundtrip(&mut app);
            if !app.supported {
                let _ = app.tx.send(Err("合成器不支持 wlr-foreign-toplevel 协议".into()));
                return;
            }
            app.publish();
            // 类名为空的窗口靠进程路径认应用（见 hyprwin；和 Dock 的 toplevel 监视同一个办法）
            let icons = antdock::apps::WinIcons::scan();
            let mut enrich_at = Instant::now();

            loop {
                let _ = q.dispatch_pending(&mut app);
                let _ = conn.flush();
                if app.wins.values().any(|w| w.app_id.is_empty())
                    && enrich_at.elapsed() >= Duration::from_secs(2)
                {
                    enrich_at = Instant::now();
                    let mut changed = false;
                    for c in
                        antdock::hyprwin::clients().into_iter().filter(|c| c.class.is_empty())
                    {
                        let Some(exe) = antdock::hyprwin::cmdline(c.pid) else { continue };
                        let Some(id) = icons.app_by_exec(&exe) else { continue };
                        let id = id.to_string();
                        for w in app
                            .wins
                            .values_mut()
                            .filter(|w| w.app_id.is_empty() && w.title == c.title)
                        {
                            w.app_id = id.clone();
                            changed = true;
                        }
                    }
                    if changed {
                        app.publish();
                    }
                }
                match conn.prepare_read() {
                    Some(guard) => {
                        use std::os::fd::AsRawFd;
                        let fd = guard.connection_fd().as_raw_fd();
                        let mut pfd = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }];
                        let n = unsafe { libc::poll(pfd.as_mut_ptr(), 1, 200) };
                        if n > 0 {
                            drop(guard);
                            if q.roundtrip(&mut app).is_err() {
                                let _ = app.tx.send(Err("Wayland 连接中断".into()));
                                return;
                            }
                            app.publish();
                        }
                    }
                    None => std::thread::sleep(Duration::from_millis(150)),
                }
            }
        })
        .expect("切换器收集线程启动失败");
    rx
}
