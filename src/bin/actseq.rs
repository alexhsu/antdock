//! antdock 激活辅助进程（无任何表面）：找到目标窗口并执行
//! minimize → roundtrip → unminimize → roundtrip → activate → roundtrip。
//!
//! 为什么独立进程：切换器面板（Overlay + 键盘独占）存活期间，合成器不会
//! 因 activate 请求切换工作区；面板先退出再激活则与裸客户端行为一致。
//!
//! 用法：`actseq <app_id> <title>`（title 精确匹配优先，回退 app_id 匹配）。

use std::collections::HashMap;

use wayland_client::event_created_child;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

#[derive(Default, Clone)]
struct WinInfo {
    app_id: String,
    title: String,
}

struct Collect {
    wins: HashMap<u64, WinInfo>,
    handles: HashMap<u64, ZwlrForeignToplevelHandleV1>,
    order: Vec<u64>,
    seat: Option<WlSeat>,
}

fn next_slot() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Dispatch<WlRegistry, ()> for Collect {
    fn event(s: &mut Self, r: &WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = e {
            match interface.as_str() {
                "zwlr_foreign_toplevel_manager_v1" => {
                    r.bind::<ZwlrForeignToplevelManagerV1, (), Self>(name, version.min(3), qh, ());
                }
                "wl_seat" => {
                    s.seat = Some(r.bind::<WlSeat, (), Self>(name, version.min(8), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for Collect {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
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
        let Some(slot) = s.handles.iter().find(|(_, h)| h.id() == p.id()).map(|(slot, _)| *slot) else { return };
        let Some(w) = s.wins.get_mut(&slot) else { return };
        match e {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => w.title = title,
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => w.app_id = app_id,
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                s.wins.remove(&slot);
                s.handles.remove(&slot);
                s.order.retain(|v| *v != slot);
            }
            _ => {}
        }
    }

    event_created_child!(Collect, ZwlrForeignToplevelManagerV1, [
        0 => (ZwlrForeignToplevelHandleV1, ())
    ]);
}

fn ws_now() -> String {
    // 从 hyprpaper 进程找 HYPRLAND_INSTANCE_SIGNATURE，用 hyprctl 读当前工作区
    let mut sig = String::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for e in entries.flatten() {
            let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            if comm.trim() != "hyprpaper" {
                continue;
            }
            if let Ok(env) = std::fs::read_to_string(e.path().join("environ")) {
                for kv in env.split('\0') {
                    if let Some(v) = kv.strip_prefix("HYPRLAND_INSTANCE_SIGNATURE=") {
                        sig = v.to_string();
                        break;
                    }
                }
            }
            if !sig.is_empty() {
                break;
            }
        }
    }
    std::process::Command::new("hyprctl")
        .env("HYPRLAND_INSTANCE_SIGNATURE", &sig)
        .args(["activeworkspace"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|o| o.lines().next().map(|l| l.trim().to_string()))
        .unwrap_or_else(|| "?".into())
}

fn main() {
    // 等待切换器面板在合成器侧完全销毁：面板（Overlay+独占键盘）存活期间，
    // activate 只会标记 urgent，不会切换工作区
    std::thread::sleep(std::time::Duration::from_millis(250));
    let t0 = std::time::Instant::now();
    let stamp = |what: &str| println!("actseq[{:>5}ms] {what} ws={}", t0.elapsed().as_millis(), ws_now());
    let mut args = std::env::args().skip(1);
    let app_id = args.next().unwrap_or_default();
    let title = args.next().unwrap_or_default();
    if app_id.is_empty() && title.is_empty() {
        eprintln!("actseq: 需要 app_id 和 title 参数");
        return;
    }

    let Ok(conn) = Connection::connect_to_env() else {
        eprintln!("actseq: 无法连接 Wayland");
        return;
    };
    let mut q = conn.new_event_queue();
    let qh = q.handle();
    conn.display().get_registry(&qh, ());
    let mut app = Collect {
        wins: HashMap::new(),
        handles: HashMap::new(),
        order: Vec::new(),
        seat: None,
    };
    stamp("connected+collected");
    let _ = q.roundtrip(&mut app);
    let _ = q.roundtrip(&mut app);
    let _ = q.roundtrip(&mut app);
    stamp("3 roundtrips done");

    // 匹配：title 精确 → app_id 匹配
    let slot = app
        .order
        .iter()
        .copied()
        .find(|slot| app.wins.get(slot).map(|w| w.title == title && !title.is_empty()).unwrap_or(false))
        .or_else(|| {
            app.order.iter().copied().find(|slot| {
                app.wins.get(slot).map(|w| !app_id.is_empty() && w.app_id == app_id).unwrap_or(false)
            })
        });
    let Some(slot) = slot else {
        eprintln!("actseq: 未找到目标窗口 (app_id={app_id:?}, title={title:?})");
        return;
    };

    let Some(handle) = app.handles.get(&slot).cloned() else { return };
    let Some(seat) = app.seat.clone() else {
        eprintln!("actseq: 无 seat");
        return;
    };

    stamp("before sequence");
    handle.set_minimized();
    let _ = conn.flush();
    let _ = q.roundtrip(&mut app);
    stamp("minimized+rt");
    handle.unset_minimized();
    let _ = conn.flush();
    let _ = q.roundtrip(&mut app);
    stamp("unminimized+rt");
    handle.activate(&seat);
    let _ = conn.flush();
    let _ = q.roundtrip(&mut app);
    stamp("activated+rt");
    std::thread::sleep(std::time::Duration::from_millis(300));
    stamp("after 300ms settle");
}
