//! PoC-5: wlr-foreign-toplevel 客户端（Hyprland / Sway / river 等 wlroots 系合成器）。
//!
//! 列出当前所有窗口（app_id / 标题 / 状态）；`--activate N` 对第 N 个窗口发送激活请求。
//! 激活按协议需要 (wl_seat, serial)；无输入表面的客户端拿不到真实 serial，
//! 传 0 是否被合成器接受正是本 PoC 要验证的问题。
//!
//! 列出功能已在 mjr（Hyprland 0.57.2）上验证过；激活路径为本次新增。

use std::collections::HashMap;

use wayland_client::backend::ObjectId;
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
    title: String,
    app_id: String,
    states: Vec<u8>,
}

struct App {
    wins: HashMap<ObjectId, WinInfo>,
    // 按合成器通告顺序收集的句柄，供 --activate 使用
    handles: Vec<ZwlrForeignToplevelHandleV1>,
    seat: Option<WlSeat>,
    // 无输入表面的客户端收不到带 serial 的事件，实际值恒为 0 —— 即本次要验证的问题
    last_serial: u32,
}

fn state_name(v: u32) -> &'static str {
    match v {
        0 => "active",
        1 => "maximized",
        2 => "minimized",
        3 => "fullscreen",
        _ => "other",
    }
}

fn pretty_states(bytes: &[u8]) -> Vec<&'static str> {
    bytes
        .chunks_exact(4)
        .map(|c| state_name(u32::from_le_bytes(c.try_into().unwrap())))
        .collect()
}

impl App {
    fn print_list(&self) {
        for (i, h) in self.handles.iter().enumerate() {
            let Some(w) = self.wins.get(&h.id()) else { continue };
            println!(
                "[{i}]\tapp_id={:?}\tstates={:?}\ttitle={:?}",
                w.app_id,
                pretty_states(&w.states),
                w.title
            );
        }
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
                    let v = version.min(3);
                    r.bind::<ZwlrForeignToplevelManagerV1, (), Self>(name, v, qh, ());
                    println!("bound zwlr_foreign_toplevel_manager v{v}");
                }
                "wl_seat" => {
                    let v = version.min(8);
                    let seat = r.bind::<WlSeat, (), Self>(name, v, qh, ());
                    state.seat = Some(seat);
                    println!("bound wl_seat v{v}");
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        e: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // wl_seat 自身只有 capabilities/name 事件，拿不到输入 serial
        let _ = e;
    }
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
        match e {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                state.wins.entry(toplevel.id()).or_default();
                state.handles.push(toplevel);
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => println!("manager finished"),
            _ => {}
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
        let w = s.wins.entry(p.id()).or_default();
        match e {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => w.title = title,
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => w.app_id = app_id,
            zwlr_foreign_toplevel_handle_v1::Event::State { state } => w.states = state,
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                println!(
                    "WIN\tapp_id={:?}\tstates={:?}\ttitle={:?}",
                    w.app_id,
                    pretty_states(&w.states),
                    w.title
                );
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                s.wins.remove(&p.id());
            }
            _ => {}
        }
    }
}

fn main() {
    let mut activate_index: Option<usize> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--activate" {
            activate_index = args.next().and_then(|v| v.parse::<usize>().ok());
        }
    }

    let conn = Connection::connect_to_env().expect("connect to wayland");
    let mut q = conn.new_event_queue();
    let qh = q.handle();
    conn.display().get_registry(&qh, ());
    let mut app = App {
        wins: HashMap::new(),
        handles: Vec::new(),
        seat: None,
        last_serial: 0,
    };
    q.roundtrip(&mut app).expect("roundtrip 1");
    q.roundtrip(&mut app).expect("roundtrip 2");

    app.print_list();
    println!("END windows_seen={}", app.wins.len());

    if let Some(n) = activate_index {
        let Some(seat) = app.seat.clone() else {
            println!("ACTIVATE failed: no wl_seat");
            return;
        };
        let Some(handle) = app.handles.get(n).cloned() else {
            println!("ACTIVATE failed: index {n} out of range");
            return;
        };
        println!("ACTIVATE request -> window #{n}（此绑定版本的 activate 不带 serial 参数）");
        handle.activate(&seat);
        q.flush().expect("flush");
        q.roundtrip(&mut app).expect("post-activate roundtrip");
        println!("ACTIVATE sent");
    }
}
