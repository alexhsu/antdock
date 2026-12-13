//! antdock：常驻 Dock 条 + 全局快捷键呼出的启动器/切换器（常驻独立进程，
//! 见 src/bin/launcher.rs、src/bin/switcher/）。
//!
//! Dock 进程持有全局快捷键会话（portal，app 'antdock'，id 'launcher' / 'switcher' /
//! 'switcher-alt'：ALT+SPACE / SUPER+TAB / ALT+TAB）。launcher / switcher 随 Dock 拉起后
//! 常驻，触发时只对它们发控制信号（见 antdock::toggle：SIGUSR1 开关，实时信号一对走
//! Alt+Tab 的按住循环/松开切换），由面板自己解释——弹出不再重新拉起进程。
//!
//! 位置/大小取自配置文件（见 antdock::config）：轮询到变化时用 layer-shell 的
//! LayoutChange / ExclusiveZoneChange 动作即时重排，不重启进程（重启会重建 portal
//! 快捷键会话）。横/竖排布和两栏的长度跟着表面的实际尺寸走（见 `Dock::view`），
//! 视图始终与当前的表面几何一致。
//! 右端的三颗图标按钮：搜索呼出/关闭启动器，齿轮呼出设置面板（antdock-config，
//! 独立进程，再点一次关闭），电源退出。
//!
//! 靠边的一栏是固定的应用，另一栏是打开的窗口。在图标上点右键弹菜单：固定着的取消固定，
//! 没固定的（正在运行的窗口）固定到 Dock（见 `menu` 模块）。按住固定栏里的图标拖动可以
//! 排序（见 `drag` 模块）。名单记在配置文件的 `[dock] pinned`；没配置时自动选系统默认的
//! 文件管理器 / 终端 / 浏览器 / 邮件客户端。
//!
//! 自动隐藏（`[dock] auto_hide`）：dock 是**不占独占区的浮层**（窗口不因它重排）；鼠标
//! 不在它上面满 [`HIDE_DELAY`]（Tick 里的看门狗，不依赖 leave 事件准时到达）整条滑出
//! 屏幕（margin 动画），另一条 [`HOTSPOT`] 细的隐形热区表面贴在屏幕边值班，指针碰到
//! 就滑回来。layer 动作全部经 `antdock::ordered` 那条唯一的长存流发出——按发的先后
//! 到达（动画的末值一定是最后落地的那一个）。
//!
//! 滑出 / 收起 / 给面板发指令之前，先让合成器连着刷新几屏（`Dock::kick`）：Hyprland
//! 的提交队列会在表面停在屏幕外时卡住它的位置更新（原因写在 `kick` 上）。合成器实际
//! 把 dock 放在哪，每次滑完和每隔两秒对照一次（`Message::GeomCheck`），对不上就再刷，
//! 一直对不上就重建表面。
//!
//! 界面是多窗口的（iced_exwlshell 的 `daemon`）：dock 自己的 layer 表面，外加每开一个右键
//! 菜单就多一个弹出面。`Dock::view` 按窗口 id 分发。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::advanced::widget::operation::scrollable::{scroll_to, AbsoluteOffset};
use iced::advanced::widget::operation::{Operation, Outcome, Scrollable};
use iced::advanced::widget::operate;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::{button, canvas, column, container, row, scrollable, text, tooltip, Responsive, Space, Stack};
use iced::{gradient, Background, Border, Color, Element, Length, Padding, Point, Rectangle, Size, Subscription, Task, Vector, window};
use iced_exwlshell::daemon;
use iced_exwlshell::reexport::{Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::actions::RegionActionCB;
use iced_exwlshell::shell::{ShellInfo, ShellType};
use iced_exwlshell::to_exwlshell_message;

mod drag;
mod kwin;
mod menu;
mod toplevel;
mod shortcut;

use antdock::apps::{self, DesktopApp, WinIcons};
use antdock::widgets::WidgetCanvas;
use antdock::config::{self, Align, Config, DockConfig, Edge, Pins};
use antdock::hyprlayer::{self, Placement};
use antdock::ordered::ActionTx;
use antdock::style::{
    app_button_style, app_icon, dock_radii, glyph, icon, tooltip_style, window_tile_style, BTN, BG_DOCK, Glyph,
    LINE_STRONG, SIZE_CAPTION, TEXT_SECONDARY,
};
use drag::{order, preview, Drag, Press};
use menu::{Icons, IconTarget, Menu, MenuAction, Query};
use toplevel::{Cmd, WinEntry};

/// 设置面板进程名。须不超过 15 个字符：Linux 进程名（comm）按 15 字符截断，
/// start-dock.sh 里的 `pkill -x` 靠它清理
const SETTINGS_BIN: &str = "antdock-config";
/// 列表里图标按钮之间的间距（逻辑像素）
const GAP: f32 = 4.0;
/// 图标格子里图案的边长（逻辑像素）。格子是 BTN，图案居中，四周各留 (BTN - ICON) / 2。
///
/// 图标平时画在按钮里，能占的地方是格子扣掉按钮的内边距——所以格子 48、内边距 4 时图案
/// 就是 40，给图标部件写多大的边长都会被挤成这个数。拖动排序时的图标不在按钮里，要画得
/// 和平时一样大，就得按同一份尺寸来（见 `icon_cell`）
const ICON: f32 = 40.0;
const ICON_PAD: f32 = (BTN - ICON) / 2.0;
/// 右端三颗图标按钮的边长和里面字形的边长（逻辑像素）
const CTRL: f32 = 40.0;
const CTRL_GLYPH: f32 = 20.0;
/// 右端控制按钮占的长度（3 × CTRL + 2 × GAP；config.rs 的几何计算用的同一个数）
const CONTROLS_LEN: f32 = 3.0 * CTRL + 2.0 * GAP;
/// 栏与栏之间的间距（行/列的 spacing；config.rs 的几何计算用的同一个数）
const ITEM_SPACING: f32 = 8.0;
/// Dock 沿边缘方向的长度里，固定应用 / 窗口两栏之外的固定开销的估值（内边距、分隔线、
/// 右端的三颗图标按钮）。按略偏大的值估——留给两栏的空间宁可少算，也别把末尾的按钮挤出去
const CHROME_HORIZONTAL: f32 = 190.0;
const CHROME_VERTICAL: f32 = 170.0;

/// 自动隐藏的触发热区厚度（逻辑像素）：Dock 收起后贴在屏幕边的隐形细带，鼠标碰到就滑出来
const HOTSPOT: u32 = 6;
/// dock 条的内边距（见 `body` 里 bar 的 padding）：内容区高度 = 厚度 - 24，
/// 小部件画布拿到的是内容区高度（`antdock.height`）
const BAR_PADDING: f32 = 12.0;

/// 鼠标离开 dock 多久后收起（收起的时机，见 `Dock::arm_hide`）
const HIDE_DELAY: Duration = Duration::from_millis(350);
/// 收起/滑出动画每步走的比例（16ms 一步，从一头走到另一头约 200ms）
const SLIDE_STEP: f32 = 1.0 / 12.0;

/// 周期 tick 流（150ms）：拉取 toplevel 快照、辅助进程状态与配置变化
fn tick_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(150)).await;
            let _ = output.try_send(Message::Tick);
        }
    })
}

/// iced 订阅要的小部件信号灯包装：灯变了（新画面等）就发一条 `WidgetsDirty`
fn widget_stream(notify: antdock::plugin::Notify) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(8, async move |mut output| {
        let mut seen = 0;
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(25)).await;
            notify.notice(&mut seen, || output.try_send(Message::WidgetsDirty).is_ok());
        }
    })
}

/// iced 订阅要的快捷键接收端包装：按 Arc 的指针地址判等（同 toggle::ToggleRx）
#[derive(Clone)]
struct ShortcutRx(Arc<Mutex<std::sync::mpsc::Receiver<(String, shortcut::Ev)>>>);

impl PartialEq for ShortcutRx {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ShortcutRx {}
impl std::hash::Hash for ShortcutRx {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

/// 快捷键事件流（25ms 轮询 portal 线程的接收端）：Alt+Tab 按住循环的每一步都要跟手，
/// 不能跟着 150ms 的主节拍走。事件逐条转发，一拍里的多次连按一条不丢
fn shortcut_stream(rx: Arc<Mutex<std::sync::mpsc::Receiver<(String, shortcut::Ev)>>>) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(64, async move |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(25)).await;
            let Ok(rx) = rx.lock() else { continue };
            while let Ok((id, ev)) = rx.try_recv() {
                let _ = output.try_send(Message::Shortcut(id, ev));
            }
        }
    })
}

/// 收起/滑出动画的节拍（16ms）：一步挪一点 margin，走到头自停
fn slide_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(16)).await;
            let _ = output.try_send(Message::SlideTick);
        }
    })
}

fn main() -> Result<(), iced_exwlshell::Error> {
    antdock::logging::init();
    let backend = toplevel::Backend::detect();
    let cfg = Config::load();
    tracing::info!("antdock: 后端 = {backend:?}，dock = {:?}", cfg.dock);
    // 居中显示时表面长度跟内容走：启动时先按固定数量给一个（窗口还没数出来）
    let pins_count = cfg.dock.pins.ids(&apps::scan()).len();
    // 小部件这时还没加载出来（Dock::new 在后面），长度先按 0 给，加载完了
    // sync_centered_length 会补一次重排
    let (anchor, size, exclusive_zone) = config::dock_layer(&cfg.dock, pins_count, 0, 0.0);
    let (top_rx, top_tx) = toplevel::spawn(backend);
    let top_rx = Arc::new(Mutex::new(top_rx));
    let shortcut_rx = ShortcutRx(Arc::new(Mutex::new(shortcut::spawn())));
    // 启动闭包要能反复调用：每建一个 Dock 用一份配置的副本
    let boot_cfg = cfg.dock.clone();
    // 开机就是自动隐藏配置：直接按收起的位置给（独占区也不占），第一个到热区的指针把它唤出来
    let margin = if boot_cfg.auto_hide { hidden_margin(&boot_cfg) } else { dock_margin(&boot_cfg) };
    let exclusive_zone = if boot_cfg.auto_hide { 0 } else { exclusive_zone };
    daemon(
        move || {
            Dock::new(
                top_rx.clone(),
                top_tx.clone(),
                shortcut_rx.clone(),
                backend,
                boot_cfg.clone(),
            )
        },
        Dock::namespace,
        Dock::update,
        Dock::view,
    )
    .style(Dock::style)
    .subscription(Dock::subscription)
    // 运行时每建一个表面都会调一次：借此记下 dock 自己那个表面的窗口 id
    .on_new_shell(|info: ShellInfo| {
        (info.shell == ShellType::LayerShell).then_some(Message::MainSurface(info.window))
    })
    .wl_settings(ExWlSettings {
        layer_settings: LayerShellSettings {
            size,
            exclusive_zone,
            anchor,
            layer: Layer::Top,
            start_mode: StartMode::Active,
            // 居中显示时整条离屏幕边 4px 浮起来（自动隐藏时贴边，见 float_gap）；
            // 贴边占满不留缝
            margin,
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
}

/// 显示位的浮缝：居中显示才有（浮起来的卡片感，独占区把它也算上，见
/// `config::dock_layer`），贴边占满不留。**开着自动隐藏时也没有**——dock 要贴着
/// 屏幕边滑出：触发的指针就停在屏幕最边上，留了缝的话 dock 滑出后指针落在缝里，
/// 不在 dock 上，看门狗立刻又把它收回去（2026-12-08 用户实测踩中）
fn float_gap(d: &DockConfig) -> i32 {
    if d.align == Align::Center && !d.auto_hide {
        antdock::config::DOCK_FLOAT_GAP
    } else {
        0
    }
}

/// Dock 表面离贴靠边的距离：居中显示留浮缝，自动隐藏时贴边（见 `float_gap`）
fn dock_margin(d: &DockConfig) -> Margin {
    side_margin(d, float_gap(d))
}

/// 自动隐藏收起时的 margin：整条表面（条 + 气泡带）推离屏幕，
/// 屏幕上不留任何东西，独占区也归零（见 `Dock::hide_dock`）
fn hidden_margin(d: &DockConfig) -> Margin {
    side_margin(d, -(d.thickness as i32 + antdock::config::TOOLTIP_WIDTH as i32 + float_gap(d)))
}

/// 收起/滑出动画某一步的 margin：`progress` 0 = 完全显示（`dock_margin`），
/// 1 = 完全收起（`hidden_margin`），中间线性过渡
fn slide_margin(d: &DockConfig, progress: f32) -> Margin {
    let span = d.thickness as i32 + antdock::config::TOOLTIP_WIDTH as i32;
    let gap = float_gap(d);
    side_margin(d, gap - ((span + 2 * gap) as f32 * progress.clamp(0.0, 1.0)).round() as i32)
}

/// 贴边一侧偏移 `push` 的 margin：正数朝屏幕内侧让位（浮起的缝），负数把表面推出屏幕
fn side_margin(d: &DockConfig, push: i32) -> Margin {
    let zero = Margin::default();
    match d.edge {
        Edge::Top => Margin { top: push, ..zero },
        Edge::Bottom => Margin { bottom: push, ..zero },
        Edge::Left => Margin { left: push, ..zero },
        Edge::Right => Margin { right: push, ..zero },
    }
}

/// 自动隐藏的触发热区几何：贴在 Dock 那条边、横贯整条边的一条 [`HOTSPOT`] 细带
fn hotspot_layout(d: &DockConfig) -> (Anchor, LayerSize) {
    let edge = match d.edge {
        Edge::Top => Anchor::Top,
        Edge::Bottom => Anchor::Bottom,
        Edge::Left => Anchor::Left,
        Edge::Right => Anchor::Right,
    };
    // 沿边占满要给那一对锚（和 config::dock_layer 的占满一样）；厚度方向只贴 dock 的边，
    // 对面的锚给了会把细带拉满整条边
    if d.edge.is_horizontal() {
        (edge | Anchor::Left | Anchor::Right, LayerSize::fill_width(HOTSPOT))
    } else {
        (edge | Anchor::Top | Anchor::Bottom, LayerSize::fill_height(HOTSPOT))
    }
}

/// dock 表面在 layer-shell 里的名字（`hyprctl layers` 里按它找）
const DOCK_NAMESPACE: &str = "antdock";
/// 判断光标在不在 dock 上时，条四周各放宽的量（逻辑像素）：条的四角是圆的，
/// 输入区域的边界上也差得起一两像素
const STRIP_SLACK: f32 = 4.0;
/// 几何核对发现对不上之后，最多再处理这么多轮（每轮：让合成器刷新几屏，隔一会儿再查）；
/// 还对不上就不再刷，改成把表面重建
const RESEND_ROUNDS: u8 = 4;
/// 常驻面板拉起之后这么久之内退了，不立刻重拉（防崩溃循环，见 `Dock::keep_panels_alive`）
const PANEL_RESPAWN_COOLDOWN: Duration = Duration::from_secs(5);
/// 让合成器刷新屏幕的节拍（见 `Dock::kick`）：间隔要大于一个显示刷新周期——每刷一屏
/// 只放行一帧；时长要盖过切换器呼出后的位置核对（250ms）
const KICK_EVERY: Duration = Duration::from_millis(30);
const KICK_WINDOW: Duration = Duration::from_millis(330);

/// 合成器眼里 dock 的条（不含气泡带）此刻的状态
#[derive(Debug, Clone, Copy, PartialEq)]
enum Strip {
    /// 一点没露（收起位）
    Hidden,
    /// 露了一截：滑动途中，或者提交卡在半路
    Partial,
    /// 整条都在屏幕上（显示位）
    Shown,
}

/// dock 的**条**（不含气泡带）此刻露在屏幕上的那一块，(x0, y0, x1, y1)。条在表面里
/// 贴着锚的那条边；裁到显示器范围之内，一点没露返回 None
fn strip_on_screen(geom: Placement, edge: Edge, thickness: f32) -> Option<[f32; 4]> {
    let [x, y, w, h] = geom.rect;
    let [mx, my, mw, mh] = geom.mon;
    let (sx0, sx1, sy0, sy1) = match edge {
        Edge::Left => (x, x + thickness, y, y + h),
        Edge::Right => (x + w - thickness, x + w, y, y + h),
        Edge::Top => (x, x + w, y, y + thickness),
        Edge::Bottom => (x, x + w, y + h - thickness, y + h),
    };
    let (x0, y0, x1, y1) = (sx0.max(mx), sy0.max(my), sx1.min(mx + mw), sy1.min(my + mh));
    (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
}

/// 条露在屏幕上的 (深度, 长度)：深度沿贴边方向量（整条都在 = `thickness`，完全收起
/// 不超过 0），长度沿边的方向量（dock 只占边的一段）
fn strip_exposed(geom: Placement, edge: Edge, thickness: f32) -> (f32, f32) {
    let [x, y, w, h] = geom.rect;
    let [mx, my, mw, mh] = geom.mon;
    let clip = |a0: f32, a1: f32, m0: f32, m1: f32| a1.min(m1) - a0.max(m0);
    match edge {
        Edge::Left => (clip(x, x + thickness, mx, mx + mw), clip(y, y + h, my, my + mh)),
        Edge::Right => (clip(x + w - thickness, x + w, mx, mx + mw), clip(y, y + h, my, my + mh)),
        Edge::Top => (clip(y, y + thickness, my, my + mh), clip(x, x + w, mx, mx + mw)),
        Edge::Bottom => (clip(y + h - thickness, y + h, my, my + mh), clip(x, x + w, mx, mx + mw)),
    }
}

/// 合成器眼里 dock 的条此刻是什么状态（见 [`Strip`]）
fn strip_state(geom: Placement, edge: Edge, thickness: f32) -> Strip {
    let (depth, length) = strip_exposed(geom, edge, thickness);
    if depth <= 0.5 || length <= 0.5 {
        Strip::Hidden
    } else if depth >= thickness - 0.5 {
        Strip::Shown
    } else {
        Strip::Partial
    }
}

/// 屏幕逻辑坐标 `(cx, cy)` 处的光标在不在露出来的条上（四周放宽 [`STRIP_SLACK`]）
fn cursor_on_strip(geom: Placement, edge: Edge, thickness: f32, cx: f32, cy: f32) -> bool {
    strip_on_screen(geom, edge, thickness).is_some_and(|[x0, y0, x1, y1]| {
        cx >= x0 - STRIP_SLACK && cx <= x1 + STRIP_SLACK && cy >= y0 - STRIP_SLACK && cy <= y1 + STRIP_SLACK
    })
}

/// 问一次真实光标位置（屏幕逻辑坐标，`hyprctl -j cursorpos`）。失败返回 None
fn query_cursor() -> Option<(f32, f32)> {
    let out = std::process::Command::new("hyprctl").args(["-j", "cursorpos"]).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some((v.get("x")?.as_f64()? as f32, v.get("y")?.as_f64()? as f32))
}

/// 热区**常驻值班**：开着自动隐藏就一直贴在屏幕边（margin 恒 0），不随 Dock 显示/
/// 收起挪动。会挪走的旧做法被 2026-12-08 的实测否了——dock 滑到停在屏幕最边上的
/// 指针底下时，合成器未必给 dock 补 enter（指针的落点在热区上而不是 dock 条上），
/// 看门狗拿不到「指针在 dock 一侧」的信号，弹出来立刻又缩回去。现在指针在热区上
/// 就算「在 dock 一侧」（见 `Tick` 的看门狗），信号源稳定；代价是显示时 dock 最外
/// [`HOTSPOT`] 像素的点击进了热区——那一条是条的圆角/内边距，没有图标，无碍。

struct Dock {
    apps: Vec<DesktopApp>,
    /// 固定在 Dock 上的应用，按配置的顺序（从 `apps` 里挑出来的，见 `pick_pinned`）
    pinned: Vec<DesktopApp>,
    /// 窗口类名 → 应用图标（随 apps 一起重扫）
    win_icons: WinIcons,
    wins: Vec<WinEntry>,
    backend: toplevel::Backend,
    tick_count: u32,
    /// 当前生效的 Dock 几何配置
    dock: DockConfig,
    /// 配置文件监视
    cfg_watch: config::Watch,
    /// dock 自己那个表面的窗口 id（运行时建好表面后告知）：弹出菜单挂在它上面，
    /// 重排之类的 layer-shell 动作也要指名给它
    surface: Option<window::Id>,
    /// 光标在 dock 表面里的位置（逻辑坐标）：右键弹菜单时要知道压着了哪个图标
    cursor: Option<Point>,
    /// 左键按下了，还没分清是点一下还是拖动排序
    press: Option<Press>,
    /// 进行中的拖动排序
    drag: Option<Drag>,
    /// 开着的右键菜单
    menu: Option<Menu>,
    top_rx: Arc<Mutex<std::sync::mpsc::Receiver<Vec<WinEntry>>>>,
    top_tx: std::sync::mpsc::Sender<Cmd>,
    shortcut_rx: ShortcutRx,
    launcher: Option<std::process::Child>,
    switcher: Option<std::process::Child>,
    settings: Option<std::process::Child>,
    /// 常驻面板（launcher / switcher）上一回拉起的时刻：退了之后由 Tick 重拉，刚拉起没多久
    /// 又退的按 [`PANEL_RESPAWN_COOLDOWN`] 节流
    panel_born: std::collections::HashMap<&'static str, Instant>,
    /// 光标悬停的图标：标签、它在表面里的矩形、从何时开始悬停（气泡延迟一小会儿再出现）
    hover: Option<HoverTip>,
    /// 指针此刻在不在 dock 表面上（enter/leave 维护）：自动隐藏的收起看门狗靠它判断
    /// 「显示着但指针不在」，不依赖 leave 事件准时到达（快速划过时 dock 滑入比指针
    /// 移走的速度慢，dock 根本没收到过 enter，自然也没有 leave）
    pointer_on_dock: bool,
    /// 进程启动时刻：诊断日志的时间戳基准
    born: std::time::Instant,
    /// 收起前的真实位置核查（仅 Hyprland）：指针事件只说明光标在不在**输入条**里，
    /// 靠它判「指针在不在 dock 上」有盲区——快速划过时 dock 滑入比指针慢，根本没收到
    /// 过 enter；leave 也未必准时。到期时先查一次光标和 dock 在合成器里的真实位置：
    /// 光标还在露出来的条上（见 `cursor_on_strip`）就继续留，否则才收起。
    /// 上一版拿整块表面当「dock 可见范围」，多算了 196px 宽的透明气泡带：光标停在离
    /// 屏幕边 280px 以内 dock 就永远不收（2026-12-11 用户实测）
    /// None = 没有在途的核查；Some(代号) = 在途（逐次 +1 防止迟到结果误判）
    hide_check: Option<(u32, Instant)>,
    hide_check_stamp: u32,
    /// 在途的几何核对 (代号, 发出时刻)，同一时刻只查一次；发出后迟迟不回（hyprctl
    /// 卡住）超时丢弃，见 `Message::Tick`
    geom_check: Option<(u32, Instant)>,
    /// dock 显示 / 收起状态的代号，每次变化 +1：几何核对的迟到结果（期间状态又变了）
    /// 按它作废
    geom_stamp: u32,
    /// 上一次 switcher-alt 按下到达的时刻：60ms 内的重复按下当同一个键丢弃，见
    /// `shortcut_event`
    last_advance_press: Option<Instant>,
    /// 跑马灯：滚动偏移、标签量出来的宽度（None = 还没量）和可滚动余量
    marquee_offset: f32,
    tip_content: Option<f32>,
    tip_scroll_max: f32,
    /// 上次悬停查询时的光标位置：挪动了才重新查，不逐事件查
    last_hover_query: Option<Point>,
    /// 表面的逻辑尺寸（布局时记下，算输入区域用；view 不可变，用 Cell 记）
    surface_size: std::cell::Cell<Option<Size>>,
    /// 输入区域是按哪份几何设置的（尺寸 / 厚度 / 贴边变了就重设）
    region_for: Option<(Size, u32, Edge)>,
    /// 居中显示时上一次发给合成器的条长（窗口/固定数量变了就重排）
    len_for: Option<u32>,
    /// 自动隐藏的触发热区表面（开着自动隐藏才建）：Dock 收起后贴在屏幕边的隐形细带
    hotspot: Option<window::Id>,
    /// Dock 此刻该不该在屏幕上：收起动画的目标状态（动画进行中也已经切过去，
    /// 独占区在动画一开始就让出/收回，见 `hide_dock` / `show_dock`）
    hidden: bool,
    /// 进行中的收起/滑出动画：(要不要收起, 进度 0 = 全显示 … 1 = 全收起)
    slide: Option<(bool, f32)>,
    /// 这段动画是何时开始的（走完时在日志里报它实际用了多久）
    slide_began: Option<Instant>,
    /// 动画刚走完：下一拍立刻核对一次几何，不等两秒一轮的例行核对。dock 停在哪儿是
    /// 这一段动画决定的，末值有没有落地越早核对越好
    geom_due: bool,
    /// 几何核对连续对不上的次数：每对不上一次就让合成器刷几屏，攒到 [`RESEND_ROUNDS`]
    /// 轮还对不上就改重建表面（见 `recreate_surface`）
    geom_miss: u8,
    /// layer 动作的发送端：重排、改位置、建表面都从这里发，按发的先后到达（见
    /// `antdock::ordered`）
    actions: ActionTx<Message>,
    /// 重建时换下来的旧表面，等新的登记好了才收（见 `Message::MainSurface`）。先收旧的
    /// 会有表面数归零的一瞬，事件循环当场结束、进程退出（切换器那边压测踩过）
    retired: Option<window::Id>,
    /// 上一次重建表面的时刻：重建之后一小会儿内不再重建（见 `Message::GeomCheck`）
    recreated_at: Option<Instant>,
    /// 让合成器刷新屏幕的节拍（见 `kick`）：刷到什么时刻为止；此刻是否有一条
    /// `Message::Kick` 在路上
    kick_until: Option<Instant>,
    kick_chain: bool,
    /// 鼠标离开 dock 的时刻：过了 [`HIDE_DELAY`] 还没回来就收起
    pending_hide: Option<Instant>,
    /// Lua 小部件（dock 类插件）的宿主：槽位、重画周期、画面
    widgets: antdock::widgets::Widgets,
}

/// 悬停提示气泡的内容
struct HoverTip {
    target: IconTarget,
    label: String,
    /// 图标在表面里的矩形（气泡贴着它摆，也跟着挪）
    rect: Rectangle,
    since: Instant,
}

/// `to_exwlshell_message` 给这个枚举补上 layer-shell 动作（重排、建弹出面……）的变体：
/// 那些消息运行时直接截下转成动作，不会进 `update`
#[to_exwlshell_message]
#[derive(Debug, Clone)]
enum Message {
    Tick,
    Launch(DesktopApp),
    ActivateWin(u64, String),
    Rescan,
    Settings,
    /// 右端的搜索按钮：呼出 / 关掉启动器（和 Alt+Space 一个效果）
    ToggleLauncher,
    Quit,
    /// 运行时建好了 dock 的 layer 表面，记下它的窗口 id
    MainSurface(window::Id),
    /// 光标在 `window` 上移动到了 `position`
    CursorMoved(window::Id, Point),
    /// 光标进入了 `window`（只有进入这个事实，没有位置）
    CursorEntered(window::Id),
    /// 光标离开了 `window`（进了气泡带上的穿透区，或离开了表面）
    CursorLeft(window::Id),
    /// 在 `window` 上按下了右键
    RightClick(window::Id),
    /// 在 `window` 上按下了左键
    LeftDown(window::Id),
    /// 在 `window` 上松开了左键
    LeftUp(window::Id),
    /// 控件树遍历的结果（见 `Query`）：光标压着哪个图标、每个图标在表面上占哪一块
    IconsFound(Query, Icons),
    /// 在菜单 `menu` 里选了第几项
    MenuPick(window::Id, usize),
    /// 悬停气泡的跑马灯走一格
    MarqueeTick,
    /// 悬停气泡的标签宽度和可滚动余量量出来了
    TooltipMeasured { content: f32, max: f32 },
    /// 一个窗口关了：弹出菜单被合成器收掉时走这条
    WindowClosed(window::Id),
    /// portal 快捷键事件到了（快捷键 id，按下/松开）
    Shortcut(String, shortcut::Ev),
    /// Lua 小部件有了新画面 / 加载完了 / 出错了
    WidgetsDirty,
    /// 一块 Lua 小部件被点了一下（第几块，块内的坐标）
    WidgetClick(usize, f32, f32),
    /// 收起前的光标位置核查结果（stamp 守卫迟到结果；None = 查询失败）
    HideCheck { stamp: u32, inside: Option<bool> },
    /// 几何核对的结果：合成器眼里 dock 的条是什么状态（见 [`Strip`]；查不到为 None），
    /// 和真实光标在不在露出来的条上（stamp 见 `Dock::geom_stamp`）
    GeomCheck { stamp: u32, dock: Option<Strip>, on_strip: Option<bool> },
    /// 表面尺寸变了（合成器 configure）。排布不靠它——见 `Dock::view`；只在日志里留个凭据
    Resized(window::Id, f32, f32),
    /// 收起/滑出动画走一步（16ms 一步，见 `slide_stream`）
    SlideTick,
    /// 刷新节拍的一步到了（见 `Dock::kick_later`）
    Kick,
}

impl Dock {
    fn new(
        top_rx: Arc<Mutex<std::sync::mpsc::Receiver<Vec<WinEntry>>>>,
        top_tx: std::sync::mpsc::Sender<Cmd>,
        shortcut_rx: ShortcutRx,
        backend: toplevel::Backend,
        dock: DockConfig,
    ) -> (Self, Task<Message>) {
        // 启动时配置就开了自动隐藏：表面按收起的位置给（见 main），这里只差热区上岗
        let boot_hidden = dock.auto_hide;
        // 小部件画布的可用区域 = dock 条内容区（厚度 - 上下内边距 24，见
        // `BAR_PADDING`）：竖向条宽高都是它，横向条只有高是它（宽随清单）。
        // 挪进结构体之前先取
        let content = (dock.thickness as f32 - BAR_PADDING * 2.0).max(24.0) as u16;
        let (widget_max_width, widget_height) = if dock.edge.is_horizontal() {
            (u16::MAX, content)
        } else {
            (content, content)
        };
        // layer 动作的转发流随应用启动一起交出去，之后一直活着（见 antdock::ordered）
        let (actions, forward) = antdock::ordered::channel();
        let mut dock = Self {
            win_icons: WinIcons::scan(),
            apps: apps::scan(),
            pinned: Vec::new(),
            wins: Vec::new(),
            backend,
            tick_count: 0,
            dock,
            cfg_watch: config::Watch::default(),
            surface: None,
            cursor: None,
            press: None,
            drag: None,
            menu: None,
            top_rx,
            top_tx,
            shortcut_rx,
            launcher: None,
            switcher: None,
            settings: None,
            panel_born: std::collections::HashMap::new(),
            hover: None,
            pointer_on_dock: false,
            born: std::time::Instant::now(),
            hide_check: None,
            last_advance_press: None,
            hide_check_stamp: 0,
            geom_check: None,
            geom_stamp: 0,
            marquee_offset: 0.0,
            tip_content: None,
            tip_scroll_max: 0.0,
            last_hover_query: None,
            surface_size: std::cell::Cell::new(None),
            region_for: None,
            len_for: None,
            hotspot: None,
            hidden: boot_hidden,
            slide: None,
            slide_began: None,
            geom_due: false,
            geom_miss: 0,
            actions,
            retired: None,
            recreated_at: None,
            kick_until: None,
            kick_chain: false,
            pending_hide: None,
            widgets: antdock::widgets::Widgets::new(widget_max_width, widget_height),
        };
        dock.pinned = dock.pick_pinned();
        let source = if dock.dock.pins == Pins::Auto { "自动" } else { "配置" };
        tracing::info!("antdock: 固定应用（{source}）= {}", pinned_names(&dock.pinned));
        if dock.dock.auto_hide {
            tracing::info!("antdock: 自动隐藏已开启，以收起状态启动（热区等 dock 表面登记后再建）");
        }
        // launcher / switcher 是常驻面板：随 Dock 拉起一次（首个 ~1s 的 iced 初始化
        // 藏在登录风暴里），之后快捷键只发 SIGUSR1 让它们自己显示/隐藏，弹出接近瞬时。
        // 拉起失败不致命：过一会儿 Tick 里的 `keep_panels_alive` 会再试
        for name in ["launcher", "switcher"] {
            dock.start_panel(name);
        }
        tracing::info!("antdock: 常驻面板已拉起（launcher、switcher）");
        (dock, forward)
    }

    /// 按配置挑出固定在 Dock 上的应用（见 `config::Pins`）。索引里找不到的——卸载了，或者
    /// 写错了名字——跳过不显示，配置里原样留着，装回来就又出现
    fn pick_pinned(&self) -> Vec<DesktopApp> {
        self.dock
            .pins
            .ids(&self.apps)
            .iter()
            .filter_map(|id| apps::by_id(&self.apps, id).cloned())
            .collect()
    }

    /// 换一份固定名单并立刻生效。点名的应用在索引里找不到：多半是 Dock 启动之后才装的，
    /// 重扫一遍再挑
    fn apply_pins(&mut self, pins: Pins) {
        self.dock.pins = pins;
        // 名单变了：按着、拖着的那一个可能已经不在原位，这次操作作废
        self.press = None;
        self.drag = None;
        let missing =
            self.dock.pins.ids(&self.apps).iter().any(|id| apps::by_id(&self.apps, id).is_none());
        if missing {
            self.apps = apps::scan();
        }
        self.pinned = self.pick_pinned();
        tracing::info!("dock-ui: 固定应用变化 → {}", pinned_names(&self.pinned));
    }

    /// 按名字呼出/关闭辅助进程。antdock-config 仍是拉起/杀掉的模式；常驻面板走
    /// [`Self::signal_helper`] 的 Toggle 指令
    fn toggle_helper(&mut self, name: &str) -> Task<Message> {
        if name == SETTINGS_BIN {
            let current = &mut self.settings;
            // 已退出但还没在 Tick 里回收的子进程不算在运行
            let running = current
                .as_mut()
                .is_some_and(|child| !child.try_wait().map(|s| s.is_some()).unwrap_or(false));
            if !running {
                tracing::info!("antdock: 拉起 {name}");
                match spawn_helper(name) {
                    Ok(child) => *current = Some(child),
                    Err(e) => tracing::error!("antdock: {name} 启动失败 {e}"),
                }
                return Task::none();
            }
            tracing::info!("antdock: 关闭 {name}");
            if let Some(child) = current.as_mut() {
                let _ = child.kill();
                // 不在这里丢弃 Child：留给 Tick 回收，避免僵尸进程
            }
            return Task::none();
        }
        self.signal_helper(name, antdock::toggle::PanelSig::Toggle)
    }

    /// 给常驻面板发一条控制指令（见 `antdock::toggle::PanelSig`）。面板不在了就先拉起，
    /// 这一拍不发指令：刚拉起还没装好听信器，信号会按默认处置把它杀掉。面板退出后平时
    /// 是 Tick 里的 [`Self::keep_panels_alive`] 一拍之内就把它拉回来，走到这条分支只可能
    /// 是指令恰好落在它退出后的那一拍里
    fn signal_helper(&mut self, name: &str, sig: antdock::toggle::PanelSig) -> Task<Message> {
        let name: &'static str = match name {
            "launcher" => "launcher",
            "switcher" => "switcher",
            _ => return Task::none(),
        };
        // 已退出但还没回收的子进程不算在运行
        let running = self
            .panel_slot(name)
            .as_mut()
            .is_some_and(|child| !child.try_wait().map(|s| s.is_some()).unwrap_or(false));
        if !running {
            self.start_panel(name);
            return Task::none();
        }
        tracing::debug!("antdock: 面板指令 {name} {sig:?}");
        if let Some(child) = self.panel_slot(name).as_ref() {
            antdock::toggle::notify(child.id(), sig);
        }
        // 面板停在屏幕外时重画过的话，它呼出的指令会卡在它自己的提交队列里（见 `kick`）。
        // 面板没有在屏幕上的表面可以替自己刷，由 dock 这边刷
        self.kick_later()
    }

    /// 常驻面板（launcher / switcher）的进程槽位
    fn panel_slot(&mut self, name: &'static str) -> &mut Option<std::process::Child> {
        match name {
            "launcher" => &mut self.launcher,
            _ => &mut self.switcher,
        }
    }

    /// 拉起常驻面板，记下这一回的时刻（节流看它，见 [`Self::keep_panels_alive`]）。失败不
    /// 致命：槽位空着，过了节流时间 Tick 会再试
    fn start_panel(&mut self, name: &'static str) {
        self.panel_born.insert(name, Instant::now());
        match spawn_helper(name) {
            Ok(child) => {
                tracing::info!("antdock: 拉起 {name}");
                *self.panel_slot(name) = Some(child);
            }
            Err(e) => tracing::error!("antdock: {name} 启动失败 {e}"),
        }
    }

    /// 常驻面板不在了就重新拉起：退了之后一拍之内回来，下一次快捷键照常有面板可发。
    /// 以前要等下一次快捷键才拉，那一拍只够把它拉起来、面板并不出现，再按一次才灵。
    /// 刚拉起没多久又退的按 [`PANEL_RESPAWN_COOLDOWN`] 节流，坏了的面板不至于一刻
    /// 不停地起进程
    fn keep_panels_alive(&mut self) {
        let now = Instant::now();
        for name in ["launcher", "switcher"] {
            let exited = self
                .panel_slot(name)
                .as_mut()
                .and_then(|child| child.try_wait().ok().flatten());
            if exited.is_none() && self.panel_slot(name).is_some() {
                continue;
            }
            // 上一回拉起（或者没拉成）还没过多久：先放着，到点了这一拍自然会再走到这里
            if self
                .panel_born
                .get(name)
                .is_some_and(|t| now.duration_since(*t) < PANEL_RESPAWN_COOLDOWN)
            {
                continue;
            }
            match exited {
                Some(status) => tracing::info!("antdock: 常驻面板 {name} 已退出（{status}）——重新拉起"),
                None => tracing::info!("antdock: 常驻面板 {name} 不在——重新拉起"),
            }
            self.start_panel(name);
        }
    }

    /// portal 快捷键事件 → 面板指令。launcher 和 Super/Meta+Tab 的 switcher 只认按下
    /// （老的开关行为）；switcher-alt（Alt+Tab）按下 = 循环推进。提交信号按桌面分：
    /// **Hyprland 上是 switcher-commit**——hyprland.lua 里的 `input.keyboard.key` 钩子
    /// 在左/右 Alt 的 key-up 上派发它（合成器的 release 绑定做不了这件事，原因写在
    /// 那份配置的注释里）；switcher-alt 的松开只是每一下 key-up，忽略。KDE 的
    /// kglobalaccel 没有松开触发，switcher-alt 松开就是唯一的松手信号
    fn shortcut_event(&mut self, id: &str, ev: shortcut::Ev) -> Task<Message> {
        let on_hyprland = self.on_hyprland();
        let action = match (id, ev) {
            ("launcher", shortcut::Ev::Press) => Some(("launcher", antdock::toggle::PanelSig::Toggle)),
            ("switcher", shortcut::Ev::Press) => Some(("switcher", antdock::toggle::PanelSig::Toggle)),
            ("switcher-alt", shortcut::Ev::Press) => {
                // KDE 上 Qt 的自动重复会把按住的那一下再报一遍（~33ms/个），60ms 内的
                // 重复当同一个键丢弃；人的连按 ≥80ms 不受影响。Hyprland 的按键引擎
                // 自己滤掉重复（0.57.2 源码：已按下的键再报按下直接返回），不靠这里
                let now = Instant::now();
                let dup = self
                    .last_advance_press
                    .map(|t| now.duration_since(t) < Duration::from_millis(60))
                    .unwrap_or(false);
                self.last_advance_press = Some(now);
                if dup {
                    tracing::debug!("antdock: 丢弃 switcher-alt 重复按下（自动重复）");
                    None
                } else {
                    Some(("switcher", antdock::toggle::PanelSig::Advance))
                }
            }
            ("switcher-commit", _) => Some(("switcher", antdock::toggle::PanelSig::Commit)),
            ("switcher-alt", shortcut::Ev::Release) if !on_hyprland => {
                Some(("switcher", antdock::toggle::PanelSig::Commit))
            }
            _ => None, // Hyprland 上 switcher-alt 的松开是连按噪音；launcher 的松开没意义
        };
        if let Some((panel, sig)) = action {
            return self.signal_helper(panel, sig);
        }
        Task::none()
    }

    /// 轮询配置文件：位置/尺寸变了就即时重排，固定的应用变了就换图标
    fn poll_dock_config(&mut self) -> Task<Message> {
        let Some(cfg) = self.cfg_watch.poll() else {
            return Task::none();
        };
        let auto_hide = cfg.dock.auto_hide;
        let (relayout, pins_changed) = config_changes(&self.dock, &cfg.dock);
        let pins = cfg.dock.pins.clone();
        let was_auto_hide = self.dock.auto_hide;
        self.dock = cfg.dock;
        if pins_changed {
            self.apply_pins(pins);
        }
        let mut tasks: Vec<Task<Message>> = Vec::new();
        // 插件的开关也写在配置里：小部件对一遍名单（尺寸/方向变了之后加载的也拿新值）
        let content = (self.dock.thickness as f32 - BAR_PADDING * 2.0).max(24.0) as u16;
        let (max_width, height) = if self.dock.edge.is_horizontal() {
            (u16::MAX, content)
        } else {
            (content, content)
        };
        self.widgets.set_area(max_width, height);
        self.widgets.rescan();
        if relayout {
            tracing::info!("dock-ui: 配置变化 → 重排 {:?}", self.dock);
            // 长度标记一并清掉：居中显示的新长度在 Tick 里按数量重算
            self.len_for = None;
            if let Some(id) = self.surface {
                let (anchor, size, _) =
                    config::dock_layer(&self.dock, self.pinned.len(), self.unpinned_wins().len(), self.widgets_arg());
                // margin 也要跟着发：换边之后旧的偏移还挂在另一条边上；收起状态则
                // 按新的厚度把整条推离屏幕
                self.actions.send(Message::LayoutChange { id, anchor, size });
                self.actions.send(Message::ExclusiveZoneChange { id, zone_size: self.zone_now() });
                self.actions.send(Message::MarginChange { id, margin: self.margin_now() });
            }
            // 热区跟着换边（它常驻值班，margin 恒 0，不用动）
            if let Some(hot) = self.hotspot {
                let (anchor, size) = hotspot_layout(&self.dock);
                self.actions.send(Message::LayoutChange { id: hot, anchor, size });
            }
        }
        match (was_auto_hide, auto_hide) {
            (false, true) => {
                tracing::info!("dock-ui: 自动隐藏开启");
                tasks.push(self.ensure_hotspot());
                tasks.push(self.hide_dock());
            }
            (true, false) => {
                tracing::info!("dock-ui: 自动隐藏关闭");
                tasks.push(self.drop_hotspot());
                tasks.push(self.show_dock());
            }
            _ => {}
        }
        if tasks.is_empty() {
            Task::none()
        } else {
            Task::batch(tasks)
        }
    }

    /// 此刻该有的独占区。开着自动隐藏：**恒为 0**——dock 是浮在窗口上面的浮层，
    /// 显示出来也不许挤动现有窗口（macOS 的自动隐藏 Dock 同款行为）；独占区还会把
    /// 贴在同一条边上的热区表面顶得偏离屏幕边。
    /// 没开自动隐藏：显示着 = 条的厚度（居中再加浮起的缝，见 `config::dock_layer`），
    /// 收起着 / 正在收起 = 0，窗口才能补上位子
    fn zone_now(&self) -> i32 {
        if self.dock.auto_hide {
            return 0;
        }
        let hide = self.hidden || matches!(self.slide, Some((true, _)));
        if hide {
            0
        } else {
            config::dock_layer(&self.dock, self.pinned.len(), self.unpinned_wins().len(), self.widgets_arg()).2
        }
    }

    /// 此刻 dock 表面该在的贴边 margin：动画进行中按进度取，停着按状态取
    fn margin_now(&self) -> Margin {
        match self.slide {
            Some((_, progress)) => slide_margin(&self.dock, progress),
            None => {
                if self.hidden {
                    hidden_margin(&self.dock)
                } else {
                    dock_margin(&self.dock)
                }
            }
        }
    }

    /// 开自动隐藏：建触发热区表面（贴在 Dock 那条边的隐形细带，见 `hotspot_layout`）。
    /// 它常驻值班（见 `hotspot_layout` 上方的说明），建好后就一直在屏幕边
    fn ensure_hotspot(&mut self) -> Task<Message> {
        if self.hotspot.is_some() {
            return Task::none();
        }
        let id = window::Id::unique();
        self.hotspot = Some(id);
        let (anchor, size) = hotspot_layout(&self.dock);
        self.actions.send(Message::NewLayerShell {
            settings: NewLayerShellSettings {
                size,
                layer: Layer::Top,
                anchor,
                // 热区不占独占区：Dock 收起后窗口要用满整屏
                exclusive_zone: Some(0),
                // 常驻值班：margin 恒 0，贴着屏幕边
                margin: Some(Margin::default()),
                keyboard_interactivity: KeyboardInteractivity::None,
                // Dock 的表面在哪个屏上，热区也去哪个屏
                output_option: OutputOption::LastOutput,
                events_transparent: false,
                namespace: Some(String::from("antdock-hotspot")),
                ..Default::default()
            },
            id,
        });
        Task::none()
    }

    /// 关自动隐藏：热区下岗（窗口收掉）
    fn drop_hotspot(&mut self) -> Task<Message> {
        self.hotspot.take().map(iced::window::close).unwrap_or_else(Task::none)
    }

    /// 滑出来（自动隐藏下鼠标碰到了屏幕边热区）。独占区立刻收回，动画从当前进度继续。
    /// 热区常驻值班，不用挪（见 struct Dock 上方「热区常驻值班」的说明）。
    /// 动画之前先让合成器刷几屏（`kick`）：熄在屏幕外时重画过的话，位置更新会卡在
    /// 表面的提交队列里
    fn show_dock(&mut self) -> Task<Message> {
        self.pending_hide = None;
        if !self.hidden && !matches!(self.slide, Some((true, _))) {
            return Task::none();
        }
        tracing::info!(
            "[+{}ms] dock-ui: show_dock（hidden={}）",
            self.born.elapsed().as_millis(),
            self.hidden
        );
        self.geom_stamp += 1;
        self.hidden = false;
        match self.slide {
            Some((true, progress)) => self.slide = Some((false, progress)),
            None => {
                self.slide_began = Some(Instant::now());
                self.slide = Some((false, 1.0));
            }
            Some((false, _)) => {}
        }
        let Some(id) = self.surface else {
            return Task::none();
        };
        self.actions.send(Message::ExclusiveZoneChange { id, zone_size: self.zone_now() });
        self.kick_later()
    }

    /// 收起前查一次真实情况（`hyprctl`，仅 Hyprland）：光标在不在**露出来的条**上
    /// （见 `cursor_on_strip`）。子进程阻塞，放在这个 future 里跑（执行器线程，~20ms 量级）。
    /// 查不到返回 None，调用方照旧收起
    fn spawn_hide_check(&self, stamp: u32) -> Task<Message> {
        let edge = self.dock.edge;
        let thickness = self.dock.thickness as f32;
        Task::future(async move {
            let inside = hyprlayer::query(DOCK_NAMESPACE)
                .zip(query_cursor())
                .map(|(geom, (cx, cy))| cursor_on_strip(geom, edge, thickness, cx, cy));
            Message::HideCheck { stamp, inside }
        })
    }

    /// 几何核对（仅 Hyprland，见 `Message::GeomCheck`）：问合成器 dock 的条此刻是什么
    /// 状态，和真实光标在不在露出来的条上。`delay` = 先等这么久再查
    fn spawn_geom_check(&self, stamp: u32, delay: Duration) -> Task<Message> {
        let edge = self.dock.edge;
        let thickness = self.dock.thickness as f32;
        Task::future(async move {
            let _ = futures_timer::Delay::new(delay).await;
            let seen = hyprlayer::query(DOCK_NAMESPACE)
                .zip(query_cursor())
                .map(|(geom, (cx, cy))| {
                    (strip_state(geom, edge, thickness), cursor_on_strip(geom, edge, thickness, cx, cy))
                });
            let (dock, on_strip) = match seen {
                Some((dock, on_strip)) => (Some(dock), Some(on_strip)),
                None => (None, None),
            };
            Message::GeomCheck { stamp, dock, on_strip }
        })
    }

    /// 把此刻该有的位置原样再发一次
    fn resend_margin(&self) {
        if let Some(id) = self.surface {
            self.actions.send(Message::MarginChange { id, margin: self.margin_now() });
        }
    }

    /// 合成器是不是 Hyprland（只有它上面才有 `kick` 要对付的那个提交队列）
    fn on_hyprland(&self) -> bool {
        matches!(self.backend, toplevel::Backend::Hyprland)
    }

    /// 让合成器刷新一屏（仅 Hyprland）：在一块**在屏幕上**的表面——自动隐藏的热区，
    /// 没有热区就是显示着的 dock——原样再提交一次 margin。合成器为它重画，顺带放行
    /// 各块表面排在最前面的那一帧。
    ///
    /// 为什么需要（Hyprland 0.57.2，`CFifoResource`）：一块表面每处理完一帧
    /// （`wp_fifo` 的 set_barrier）就被标成「等下一次刷新」，它之后的帧提交要等显示器
    /// 真的刷出一屏才处理；提交队列先进先出，排在后面只改位置的提交（`set_margin`）
    /// 跟着一起等。停在屏幕外的表面自己不会让屏幕刷新，所以它熄在屏幕外时重画过
    /// （窗口列表 / 配置变了，或刚收起时），滑出来、呼出的指令就一直卡在队列里，直到
    /// 屏幕上别的东西刷新——时钟跳秒、别的窗口动。屏幕上没东西动就一直卡着，这正是
    /// 「一会儿好一会儿不好」。2026-12-12 实测：熄着时改一次 thickness 再碰左边缘，
    /// 滑动的位置一条都没落地（「合成器里条没露」×4），靠重建表面才出来。
    /// 新表面的队列是空的，所以重建救得回来，只是慢一拍、没有动画。
    ///
    /// 每刷一屏只放行一帧，所以要连着刷（`kick_later`）。KDE 没有这回事，不发
    fn kick(&self) {
        if !self.on_hyprland() {
            return;
        }
        match self.hotspot {
            // 热区的 margin 恒为 0（见 `ensure_hotspot`）
            Some(id) => self.actions.send(Message::MarginChange { id, margin: Margin::default() }),
            None => self.resend_margin(),
        }
    }

    /// 刷新节拍的一步：现在刷一屏；窗口（见 `kick_later`）还没过完，隔 [`KICK_EVERY`]
    /// 再走下一步
    fn kick_step(&mut self) -> Task<Message> {
        self.kick();
        self.kick_chain = self.kick_until.is_some_and(|until| Instant::now() < until);
        if !self.kick_chain {
            self.kick_until = None;
            return Task::none();
        }
        Task::future(async move {
            futures_timer::Delay::new(KICK_EVERY).await;
            Message::Kick
        })
    }

    /// 现在刷一屏，并在之后 [`KICK_WINDOW`] 里持续刷（见 `kick`）。滑出、收起、给面板发
    /// 指令之前调用：那时屏幕本来就在逐帧重画，多出来的几屏不算额外负担。已有节拍在走
    /// 就只把截止时刻往后挪，不另起一条
    fn kick_later(&mut self) -> Task<Message> {
        self.kick_until = Some(Instant::now() + KICK_WINDOW);
        if self.kick_chain {
            return Task::none();
        }
        self.kick_step()
    }

    /// 请求一轮几何核对：`delay` 之后查，结果回来之前不再发第二轮
    fn start_geom_check(&mut self, delay: Duration) -> Task<Message> {
        let stamp = self.geom_stamp;
        self.geom_check = Some((stamp, Instant::now()));
        self.spawn_geom_check(stamp, delay)
    }

    /// 兜底：重发几轮都对不上，这张表面在合成器那边已经说不清了——重建。
    /// 新表面按此刻该有的位置直接建出来。只认第一个新表面为 dock 自己的（见
    /// `Message::MainSurface`），所以先把旧的从记录里摘掉再建；旧的等新的登记好了
    /// 才收（见 `Dock::retired`）
    fn recreate_surface(&mut self) -> Task<Message> {
        tracing::warn!(
            "[+{}ms] dock-ui: 几何核对一直对不上，重建 dock 表面",
            self.born.elapsed().as_millis()
        );
        self.retired = self.surface.take();
        // 挂在旧表面上的右键菜单跟着一起没了；输入区域、条长要按新表面重新设
        self.menu = None;
        self.region_for = None;
        self.len_for = None;
        self.surface_size.set(None);
        self.slide = None;
        self.slide_began = None;
        self.geom_miss = 0;
        self.geom_stamp += 1;
        self.recreated_at = Some(Instant::now());
        let (anchor, size, _) =
            config::dock_layer(&self.dock, self.pinned.len(), self.unpinned_wins().len(), self.widgets_arg());
        self.actions.send(Message::NewLayerShell {
            settings: NewLayerShellSettings {
                size,
                layer: Layer::Top,
                anchor,
                exclusive_zone: Some(self.zone_now()),
                margin: Some(self.margin_now()),
                namespace: Some(String::from(DOCK_NAMESPACE)),
                ..Default::default()
            },
            id: iced::window::Id::unique(),
        });
        // 新表面登记好了再核对一遍（MainSurface 那里会触发）
        Task::none()
    }

    /// 收起来（指针不在 dock 上满 [`HIDE_DELAY`]，见 `Tick` 的看门狗；或配置刚开自动隐藏）。
    /// 独占区立刻让出去，动画走完时热区才上岗（见 `SlideTick`）
    fn hide_dock(&mut self) -> Task<Message> {
        self.pending_hide = None;
        if self.hidden && self.slide.is_none() {
            return Task::none();
        }
        tracing::info!(
            "[+{}ms] dock-ui: hide_dock",
            self.born.elapsed().as_millis()
        );
        self.geom_stamp += 1;
        self.hidden = true;
        match self.slide {
            Some((false, progress)) => self.slide = Some((true, progress)),
            None => {
                self.slide_began = Some(Instant::now());
                self.slide = Some((true, 0.0));
            }
            Some((true, _)) => {}
        }
        let Some(id) = self.surface else {
            return Task::none();
        };
        self.actions.send(Message::ExclusiveZoneChange { id, zone_size: self.zone_now() });
        self.kick_later()
    }

    /// dock 上的图标，按布局里的先后顺序：先固定的应用，再打开的窗口
    fn icon_targets(&self) -> Vec<IconTarget> {
        (0..self.pinned.len())
            .map(IconTarget::Pinned)
            .chain(self.unpinned_wins().iter().map(|w| IconTarget::Window(w.id)))
            .collect()
    }

    /// 图标背后的应用，以及它此刻固定着没有。窗口图标要认得出窗口类名对应的 desktop 文件
    /// 才有应用（见 `WinIcons::app_id`）
    fn icon_app(&self, target: IconTarget) -> (Option<&DesktopApp>, bool) {
        let app = match target {
            IconTarget::Pinned(index) => self.pinned.get(index),
            IconTarget::Window(slot) => self
                .wins
                .iter()
                .find(|w| w.id == slot)
                .and_then(|w| self.win_icons.app_id(&[w.app_id.as_str(), w.app_name.as_str()]))
                .and_then(|id| apps::by_id(&self.apps, id)),
        };
        let pinned = app.is_some_and(|app| self.pinned.iter().any(|p| p.id == app.id));
        (app, pinned)
    }

    /// 窗口是不是某个固定应用开出来的（窗口类名经 `WinIcons` 对回 desktop 文件名）
    fn window_of_pinned(&self, w: &WinEntry) -> bool {
        self.pinned.iter().any(|app| {
            self.win_icons
                .app_id(&[w.app_id.as_str(), w.app_name.as_str()])
                .is_some_and(|id| id == app.id)
        })
    }

    /// 窗口区里放的窗口：不属于任何固定应用的。固定应用开着的窗口在固定图标上
    /// 画圆点表示（见 `app_buttons`）
    fn unpinned_wins(&self) -> Vec<&WinEntry> {
        self.wins.iter().filter(|w| !self.window_of_pinned(w)).collect()
    }

    /// 某个固定应用当前开着的窗口
    fn windows_of(&self, app: &DesktopApp) -> Vec<&WinEntry> {
        self.wins
            .iter()
            .filter(|w| {
                self.win_icons
                    .app_id(&[w.app_id.as_str(), w.app_name.as_str()])
                    .is_some_and(|id| id == app.id)
            })
            .collect()
    }

    /// 在 dock 上按了右键。光标压着的是哪个图标要问布局——遍历控件树，结果稍后以
    /// `Message::IconsFound` 回来——所以分两步走
    fn open_menu(&mut self, surface: window::Id) -> Task<Message> {
        // 只管 dock 自己表面上的右键；左键按着、拖着的时候不弹
        if Some(surface) != self.surface || self.press.is_some() || self.drag.is_some() {
            return Task::none();
        }
        let Some(cursor) = self.cursor else {
            return Task::none();
        };
        menu::icons_at(Query::Menu, cursor, self.icon_targets())
    }

    /// 在 dock 上按下了左键。多半是点一下（启动应用，由按钮自己处理），也可能是拖动排序的
    /// 开头：先记下按在哪，再问布局按到的是不是固定栏的图标
    fn left_down(&mut self, surface: window::Id) -> Task<Message> {
        if Some(surface) != self.surface || self.menu.is_some() || self.drag.is_some() {
            return Task::none();
        }
        let Some(cursor) = self.cursor else {
            return Task::none();
        };
        self.press = Some(Press::new(cursor));
        menu::icons_at(Query::Press, cursor, self.icon_targets())
    }

    /// 布局答复了光标悬停在哪个图标上：同一个图标就跟着挪，换了图标就重置跑马灯
    fn hover_found(&mut self, found: &Icons) {
        if self.menu.is_some() || self.drag.is_some() || self.press.is_some() {
            self.hover = None;
            return;
        }
        match found.hit {
            Some((target, rect)) => {
                let same = self.hover.as_ref().is_some_and(|tip| tip.target == target);
                if same {
                    if let Some(tip) = self.hover.as_mut() {
                        tip.rect = rect;
                    }
                } else if let Some(label) = self.hover_label(target) {
                    self.hover = Some(HoverTip { target, label, rect, since: Instant::now() });
                    self.marquee_offset = 0.0;
                    self.tip_content = None;
                    self.tip_scroll_max = 0.0;
                } else {
                    // 目标序号对不上号（窗口刚关了之类）：没有可显示的
                    self.hover = None;
                }
            }
            None => self.hover = None,
        }
    }

    /// 悬停图标背后的标签
    fn hover_label(&self, target: IconTarget) -> Option<String> {
        match target {
            IconTarget::Pinned(i) => self.pinned.get(i).map(|app| app.name.clone()),
            IconTarget::Window(slot) => self.wins.iter().find(|w| w.id == slot).map(|w| {
                let label = if w.title.is_empty() { w.app_id.clone() } else { w.title.clone() };
                truncate(&label, 80)
            }),
        }
    }

    /// 当前该画的悬停气泡（[`Self::tip_showing`] 为真时才有）
    fn hover_tip(&self) -> Option<&HoverTip> {
        self.tip_showing().then_some(()).and(self.hover.as_ref())
    }

    /// 悬停气泡该不该显示：同一个图标上停了一小会儿，且没开菜单、没在拖动
    fn tip_showing(&self) -> bool {
        self.menu.is_none()
            && self.drag.is_none()
            && self.press.is_none()
            && self.hover.as_ref().is_some_and(|tip| tip.since.elapsed() >= Duration::from_millis(300))
    }

    /// 布局答复了左键按在哪
    fn press_found(&mut self, found: &Icons) {
        // 答复还没到左键就已经松开：那次按下已经算点击了
        let Some(press) = self.press.as_mut() else {
            return;
        };
        let icon = match found.hit {
            Some((IconTarget::Pinned(index), _)) => Some(index),
            _ => None,
        };
        press.found(icon, &found.rects, self.pinned.len());
    }

    /// 光标在 dock 上挪动。按着的左键过了阈值，这次按下就成了拖动；拖着的话图标跟着光标走
    fn follow_pointer(&mut self, cursor: Point) {
        if let Some(drag) = self.drag.as_mut() {
            drag.cursor = cursor;
            return;
        }
        let Some(press) = self.press.as_ref() else {
            return;
        };
        let Some(drag) = press.drag(cursor) else {
            return;
        };
        self.press = None;
        // 按下之后固定栏变过（配置文件改了）：那个位置上可能已经是别的图标，不拖
        let Some(app) = self.pinned.get(drag.from) else {
            return;
        };
        tracing::debug!("dock-ui: 拖动固定图标 {}", app.name);
        self.drag = Some(drag);
    }

    /// 在 dock 上松开了左键。没拖着的话这次是点击，按钮自己处理过了；拖着的话就落下
    fn left_up(&mut self, surface: window::Id) -> Task<Message> {
        self.press = None;
        let drag = self.drag.take();
        if Some(surface) != self.surface {
            return Task::none();
        }
        match drag {
            Some(drag) => self.drop_pinned(drag),
            None => Task::none(),
        }
    }

    /// 拖动松手。落点不是原来那一格，才把新顺序写进配置
    fn drop_pinned(&mut self, drag: Drag) -> Task<Message> {
        let count = self.pinned.len();
        let Some(drop) = drag.drop(self.dock.edge.is_horizontal()).filter(|_| drag.from < count) else {
            return Task::none();
        };
        if drop == drag.from {
            tracing::debug!("dock-ui: 放回原位");
            return Task::none();
        }
        tracing::debug!("dock-ui: 固定应用排序：{} 挪到第 {} 个", self.pinned[drag.from].name, drop + 1);
        let ids: Vec<String> =
            order(count, drag.from, drop).into_iter().map(|index| self.pinned[index].id.clone()).collect();
        let mut cfg = Config::load();
        cfg.dock.pins.reorder(&self.apps, &ids);
        self.save_pins(cfg);
        Task::none()
    }

    /// 光标压着的图标查出来了：给它配菜单项，建弹出面
    fn show_menu(&mut self, hit: Option<(IconTarget, Rectangle)>) -> Task<Message> {
        let Some((target, bounds)) = hit else {
            return Task::none();
        };
        let Some(parent) = self.surface else {
            return Task::none();
        };
        let (app, pinned) = self.icon_app(target);
        let entries = menu::entries(target, app, pinned, self.dock.pins == Pins::Auto);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
        tracing::debug!("dock-ui: 右键菜单 {target:?} → {}", labels.join(" / "));
        let settings = menu::popup(
            parent,
            self.dock.edge,
            bounds,
            self.dock.thickness as f32,
            entries.len(),
        );
        let id = window::Id::unique();
        // 上一个菜单此刻肯定已经不在屏幕上了——它要是还开着，输入都被它抓着，右键到不了 dock。
        // 它的关闭事件万一没来，这里顺手把它的窗口收掉（窗口已经没了就是空操作）
        let old = self
            .menu
            .replace(Menu { id, entries })
            .map(|menu| iced::window::close(menu.id));
        Task::batch([
            Task::done(Message::NewPopUp { settings, id }),
            old.unwrap_or_else(Task::none),
        ])
    }

    /// 在菜单 `menu` 里选了第 `index` 项：做事，然后请合成器把弹出面收掉
    fn pick_menu_item(&mut self, menu: window::Id, index: usize) -> Task<Message> {
        if self.menu.as_ref().is_none_or(|open| open.id != menu) {
            // 旧菜单里的点击：菜单已经换了
            return Task::none();
        }
        let action = self
            .menu
            .as_ref()
            .and_then(|menu| menu.entries.get(index))
            .and_then(|entry| entry.action.clone());
        match action {
            Some(MenuAction::Pin(id)) => self.set_pinned(&id, true),
            Some(MenuAction::Unpin(id)) => self.set_pinned(&id, false),
            Some(MenuAction::Auto) => self.restore_default_pins(),
            // 说明行，或者菜单已经不在了
            None => return Task::none(),
        }
        // 菜单留到关闭事件来了再忘掉：窗口收掉之前它还会来要视图
        let Some(menu) = self.menu.as_ref() else {
            return Task::none();
        };
        iced::window::close(menu.id)
    }

    /// 固定 / 取消固定一个应用：写进配置文件的 `[dock] pinned`，Dock 这边立刻换图标
    fn set_pinned(&mut self, id: &str, pin: bool) {
        let mut cfg = Config::load();
        if pin {
            cfg.dock.pins.pin(&self.apps, id);
        } else {
            cfg.dock.pins.unpin(&self.apps, id);
        }
        self.save_pins(cfg);
    }

    /// 回到自动选择：配置里不再写名单，Dock 按系统默认应用重新挑
    fn restore_default_pins(&mut self) {
        let mut cfg = Config::load();
        cfg.dock.pins = Pins::Auto;
        self.save_pins(cfg);
    }

    /// 保存改了固定名单的配置（其它段原样带回）。写不进去就什么都不动，只在日志里说
    fn save_pins(&mut self, cfg: Config) {
        let pins = cfg.dock.pins.clone();
        match cfg.save() {
            // 盯文件的轮询稍后看到的也是这份名单，和这里对得上，不会再刷一遍
            Ok(()) => self.apply_pins(pins),
            Err(e) => tracing::error!("dock-ui: 固定名单没有保存上：{e}"),
        }
    }

    fn namespace() -> String {
        String::from(DOCK_NAMESPACE)
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            Subscription::run(tick_stream),
            // portal 快捷键事件（专用 25ms 节拍，见 shortcut_stream）
            Subscription::run_with(self.shortcut_rx.clone(), |rx| shortcut_stream(rx.0.clone())),
            // Lua 小部件的答复信号灯（新画面 / 加载完 / 出错）
            Subscription::run_with(self.widgets.notify(), |notify| widget_stream(notify.clone())),
            // 悬停气泡开着时才跑的跑马灯节拍（150ms 的主节拍带动不了动画）
            if self.tip_showing() {
                Subscription::run(marquee_stream)
            } else {
                Subscription::none()
            },
            // 收起/滑出动画进行中才跑的节拍
            if self.slide.is_some() {
                Subscription::run(slide_stream)
            } else {
                Subscription::none()
            },
            // 右键菜单和拖动排序靠这几样：光标在哪、左右键按没按、左键松没松。表面尺寸变化
            // 只用来记日志（启动时没有这个事件，排布不能依赖它）
            iced::event::listen_with(|event, _status, window| match event {
                iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
                    Some(Message::CursorMoved(window, position))
                }
                iced::Event::Mouse(iced::mouse::Event::CursorEntered) => {
                    Some(Message::CursorEntered(window))
                }
                iced::Event::Mouse(iced::mouse::Event::CursorLeft) => {
                    Some(Message::CursorLeft(window))
                }
                iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right)) => {
                    Some(Message::RightClick(window))
                }
                iced::Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Left)) => {
                    Some(Message::LeftDown(window))
                }
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
                    Some(Message::LeftUp(window))
                }
                iced::Event::Window(iced::window::Event::Resized(size)) => {
                    Some(Message::Resized(window, size.width, size.height))
                }
                _ => None,
            }),
            // 弹出菜单被合成器收掉（点了菜单外面）时，靠这个知道它没了
            iced::window::close_events().map(Message::WindowClosed),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                self.tick_count += 1;
                if let Ok(rx) = self.top_rx.lock() {
                    while let Ok(snap) = rx.try_recv() {
                        self.wins = snap;
                    }
                }
                // 回收已退出的设置窗口（常驻面板退了要重拉，见 keep_panels_alive）
                let slot = &mut self.settings;
                if let Some(child) = slot {
                    if child.try_wait().map(|s| s.is_some()).unwrap_or(false) {
                        *slot = None;
                    }
                }
                self.keep_panels_alive();
                // Lua 小部件：到周期的派重画，答复落槽；插件文件变了也对一遍
                // （Watch 只在这里问，改了 main.lua 不用重启 dock）
                self.widgets.sync();
                self.widgets.tick(Duration::from_millis(150), Instant::now());
                // 悬停提示：光标在表面上挪动了才重新查压着哪个图标（每 150ms 一次足够）
                let mut tasks: Vec<Task<Message>> = Vec::new();
                // 输入区域 = 只有条本身：气泡带里的点击穿透回下面的窗口。
                // 几何（尺寸 / 厚度 / 贴边）变了就重设一次
                let size = self.surface_size.get();
                if let Some(size) = size {
                    let key = (size, self.dock.thickness, self.dock.edge);
                    if self.region_for != Some(key) {
                        self.region_for = Some(key);
                        if let Some(id) = self.surface {
                            let edge = self.dock.edge;
                            let thickness = self.dock.thickness as f32;
                            self.actions.send(Message::SetInputRegion {
                                id,
                                callback: RegionActionCB::new(move |region| {
                                    // 这里的 region 一开始是空的：把条本身加进去，
                                    // 气泡带（条朝屏幕内侧的那条）自然就是点击穿透的。
                                    // wl_region 的坐标是 surface-local（逻辑像素）；
                                    // 之前对空区域 subtract 气泡带，等于把输入区域
                                    // 清成了零——整个 dock 都点不动（血的教训）
                                    let (x, y, w, h) = match edge {
                                        Edge::Left => (0.0, 0.0, thickness, size.height),
                                        Edge::Right => (size.width - thickness, 0.0, thickness, size.height),
                                        Edge::Top => (0.0, 0.0, size.width, thickness),
                                        Edge::Bottom => (0.0, size.height - thickness, size.width, thickness),
                                    };
                                    let _ = region.add(x as i32, y as i32, w as i32, h as i32);
                                }),
                            });
                        }
                    }
                }
                match self.cursor {
                    Some(cursor) => {
                        if self.last_hover_query != Some(cursor) {
                            self.last_hover_query = Some(cursor);
                            tasks.push(menu::icons_at(Query::Hover, cursor, self.icon_targets()));
                        }
                    }
                    None => self.hover = None,
                }
                if self.hover.as_ref().is_some_and(|tip| self.hover_label(tip.target).is_none()) {
                    // 悬停的图标没了（窗口关了 / 固定名单变了）：气泡跟着消失
                    self.hover = None;
                }
                // 配置文件变化 → 即时重排（每两个 tick 查一次，约 300ms）
                if self.tick_count % 2 == 0 {
                    tasks.push(self.poll_dock_config());
                }
                // 居中显示：长度跟内容走（窗口、固定、小部件的数量都算）
                self.sync_centered_length();
                // 几何核对（仅 Hyprland，见 `Message::GeomCheck`）：显示 / 收起全靠 margin，
                // 合成器实际把 dock 放在哪以它为准——和 dock 自己以为的对不上就把 margin
                // 重发一遍（2026-12-11/12 实测踩中：dock 以为显示着、其实还在屏幕外，
                // 用户看到的是「弹不出来」；反过来的一次是以为收起了、其实一直在屏幕上）。
                // 动画刚走完立刻查一次（`geom_due`），平时约每两秒一轮；动画进行中不查；
                // 发出后迟迟不回（hyprctl 卡住）丢弃
                if self.geom_check.is_some_and(|(_, at)| at.elapsed() >= Duration::from_secs(3)) {
                    self.geom_check = None;
                }
                if self.dock.auto_hide
                    && self.slide.is_none()
                    && self.geom_check.is_none()
                    && (std::mem::take(&mut self.geom_due) || self.tick_count % 13 == 0)
                    && std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
                {
                    tasks.push(self.start_geom_check(Duration::ZERO));
                }
                // 自动隐藏的收起看门狗：dock 显示着而指针不在它上面（离开了，或快速
                // 划过时 dock 滑入比指针快、根本没收到过 enter），稳住 [`HIDE_DELAY`]
                // 就收起。指针回来了 / 菜单、拖动、按下期间不作数，倒计时作废
                if self.dock.auto_hide
                    && !self.hidden
                    && self.slide.is_none()
                    && self.menu.is_none()
                    && self.press.is_none()
                    && self.drag.is_none()
                {
                    if self.pointer_on_dock {
                        self.pending_hide = None;
                    } else {
                        match self.pending_hide {
                            Some(at) if at.elapsed() >= HIDE_DELAY => {
                                // 到期不直接收：Hyprland 上先查一次光标在不在露出来的条上
                                // （见 `cursor_on_strip`）——指针事件未必说出了实情，
                                // 在就继续留，每拍再查，直到它真离开
                                if self.hide_check.is_none()
                                    && std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
                                {
                                    let stamp = self.hide_check_stamp + 1;
                                    self.hide_check_stamp = stamp;
                                    self.hide_check = Some((stamp, Instant::now()));
                                    tasks.push(self.spawn_hide_check(stamp));
                                } else if let Some((stamp, at)) = self.hide_check {
                                    // 核查卡死了（hyprctl 没回话，>1s）：丢弃，照旧收起
                                    if at.elapsed() >= Duration::from_secs(1) {
                                        self.hide_check = None;
                                        self.hide_check_stamp += 1;
                                        tracing::info!(
                                            "[+{}ms] dock-ui: 看门狗收起（指针不在 dock 上）",
                                            self.born.elapsed().as_millis()
                                        );
                                        tasks.push(self.hide_dock());
                                    }
                                } else if self.hide_check.is_none() {
                                    tracing::info!(
                                        "[+{}ms] dock-ui: 看门狗收起（指针不在 dock 上）",
                                        self.born.elapsed().as_millis()
                                    );
                                    tasks.push(self.hide_dock());
                                }
                            }
                            Some(_) => {}
                            None => self.pending_hide = Some(Instant::now()),
                        }
                    }
                }
                return Task::batch(tasks);
            }
            Message::MarqueeTick => {
                if !self.tip_showing() {
                    return Task::none();
                }
                // 还没量过标签宽度：等布局好后量一次（气泡宽度跟着修正）
                if self.tip_content.is_none() {
                    return operate(MeasureMarquee {
                        id: TOOLTIP_SCROLL_ID.clone(),
                        content: None,
                        max: None,
                    });
                }
                marquee_step(&mut self.marquee_offset, self.tip_scroll_max, MARQUEE_STEP);
                return operate(scroll_to::<Message>(
                    TOOLTIP_SCROLL_ID.clone(),
                    AbsoluteOffset { x: Some(self.marquee_offset), y: None },
                ));
            }
            Message::TooltipMeasured { content, max: _ } => {
                // 可滚动余量按「气泡宽 = 标签 + 内边距，上限 180」直接推：
                // 量测当时的视口宽度是估算宽度的，不能直接信
                self.tip_content = Some(content);
                let bubble = (content + 16.0).clamp(48.0, antdock::config::TOOLTIP_WIDTH as f32);
                self.tip_scroll_max = (content - (bubble - 8.0)).max(0.0);
            }
            Message::Launch(app) => {
                tracing::info!("dock-ui: 点击应用图标 Launch");
                // 应用住进它自己的 scope。放到线程里做：要等 systemd 回包，不能卡住界面
                std::thread::spawn(move || {
                    if let Err(e) = antdock::launch::spawn(&app.id, &app.exec) {
                        tracing::error!("dock-ui: 启动 {} 失败：{e}", app.name);
                    }
                });
                return Task::done(Message::Rescan);
            }
            Message::ActivateWin(slot, uuid) => {
                tracing::info!("dock-ui: 点击窗口按钮 slot={slot} uuid={uuid}");
                match self.backend {
                    toplevel::Backend::Kde => {
                        // KWin：spawn 激活辅助进程（先切桌面再聚焦，原生跟随工作区）
                        let path = std::env::current_exe()
                            .ok()
                            .and_then(|p| p.parent().map(|d| d.join("kwinact")))
                            .unwrap_or_else(|| std::path::PathBuf::from("kwinact"));
                        if let Err(e) = std::process::Command::new(path).arg(uuid).spawn() {
                            tracing::error!("dock-ui: kwinact 启动失败 {e}");
                        }
                    }
                    toplevel::Backend::Hyprland => {
                        let _ = self.top_tx.send(Cmd::Activate(slot));
                    }
                }
            }
            Message::Rescan => {
                self.apps = apps::scan();
                self.win_icons = WinIcons::scan();
                self.pinned = self.pick_pinned();
            }
            Message::Settings => return self.toggle_helper(SETTINGS_BIN),
            Message::WidgetsDirty => {
                // 小部件的画面落槽；长度变化交给 Tick 里的 sync_centered_length
                self.widgets.drain(Instant::now());
                return Task::none();
            }
            Message::WidgetClick(index, x, y) => {
                self.widgets.click(index, x, y, Instant::now());
                return Task::none();
            }
            Message::ToggleLauncher => return self.toggle_helper("launcher"),
            Message::Shortcut(id, ev) => return self.shortcut_event(&id, ev),
            Message::HideCheck { stamp, inside } => {
                // 迟到的结果（期间指针又进来了 / 新一轮核查已发出）作废
                if matches!(self.hide_check, Some((g, _)) if g == stamp) {
                    self.hide_check = None;
                    match inside {
                        // 指针还悬在露出来的条上：继续留；看门狗下一拍还发现指针不在
                        // 输入条上会再查一轮，直到它真离开
                        Some(true) => self.pending_hide = None,
                        _ => return self.hide_dock(),
                    };
                }
            }
            Message::GeomCheck { stamp, dock, on_strip } => {
                // 迟到的结果（期间显示 / 收起又变了，或新一轮核对已发出）作废
                if !matches!(self.geom_check, Some((g, _)) if g == stamp) {
                    return Task::none();
                }
                self.geom_check = None;
                // 动画进行中的位置本来就在变；查不到（还没建好 / hyprctl 没回话）等下一轮
                if self.slide.is_some() {
                    return Task::none();
                }
                // 查询发出之后显示 / 收起又变过：这份是过期的。不拦的话，收起那一刻
                // 查到的「没露」会被当成「以为显示着、其实没露」，把刚显示出来的又推回去
                if stamp != self.geom_stamp {
                    return Task::none();
                }
                let Some(dock) = dock else {
                    return Task::none();
                };
                let want = if self.hidden { Strip::Hidden } else { Strip::Shown };
                if dock != want {
                    self.geom_miss = self.geom_miss.saturating_add(1);
                    // 刷了这么多轮还对不上：重建表面。刚重建过不久就不再重建（防止
                    // 某种对不上的几何让它无限重建），照旧刷
                    let cool = self.recreated_at.is_some_and(|at| at.elapsed() < Duration::from_secs(10));
                    if self.geom_miss > RESEND_ROUNDS && !cool {
                        return self.recreate_surface();
                    }
                    let name = |s: Strip| match s {
                        Strip::Hidden => "没露",
                        Strip::Partial => "露了一截",
                        Strip::Shown => "整条都在",
                    };
                    tracing::debug!(
                        "[+{}ms] dock-ui: 几何校正（第 {} 次）：合成器里条{}，应为{}——让合成器刷新",
                        self.born.elapsed().as_millis(),
                        self.geom_miss,
                        name(dock),
                        name(want)
                    );
                    // 多半是位置更新卡在表面的提交队列里（见 `kick`）：刷几屏放行，稍等再查
                    return Task::batch([
                        self.kick_later(),
                        self.start_geom_check(Duration::from_millis(80)),
                    ]);
                }
                self.geom_miss = 0;
                // 位置对得上、显示着，真实光标却不在条上：leave 事件丢了，
                // `pointer_on_dock` 还停在 true。按事实改回来，收起交给看门狗
                // （菜单 / 拖动 / 按下期间照旧不作数）
                if !self.hidden
                    && self.pointer_on_dock
                    && self.menu.is_none()
                    && self.press.is_none()
                    && self.drag.is_none()
                    && on_strip == Some(false)
                {
                    tracing::info!(
                        "[+{}ms] dock-ui: 光标不在 dock 上，但没有收到 leave——按事实收起",
                        self.born.elapsed().as_millis()
                    );
                    self.pointer_on_dock = false;
                }
                return Task::none();
            }
            Message::MainSurface(id) => {
                // on_new_shell 对每个新 layer 表面都会来：只认第一个（dock 自己的）。
                // 热区（见 ensure_hotspot）建好时也会来一次，不能让它顶掉 dock 的 id——
                // 否则之后所有重排/隐藏动作都打在热区上，dock 纹丝不动
                if self.surface.is_none() {
                    self.surface = Some(id);
                    // 接班的表面登记好了，换下来的旧表面现在才收（见 `Dock::retired`）
                    let retire = self.retired.take().map(iced::window::close).unwrap_or_else(Task::none);
                    // 新表面登记好了：核对一次它真在该在的位置。重建出来的要等一等——
                    // 旧的这时还没收掉、新的也还没显示出来，立刻查只会查到换班的过渡状态
                    let settle = if self.recreated_at.is_some() {
                        self.start_geom_check(Duration::from_millis(500))
                    } else {
                        self.geom_due = true;
                        Task::none()
                    };
                    // 开机就是自动隐藏配置：dock 表面登记好了，现在才建热区
                    //（和运行时开启的顺序一致：主表面在先、热区在后，见探针验证）
                    // 重建出来的表面建在热区之后，会压在热区上面。把热区也重建一次，恢复
                    // 「热区在上」的层序——指针停在屏幕最边上时落点要在热区上，显示 /
                    // 收起的信号线才稳（见结构体上方「热区常驻值班」的说明）
                    let layers = match (self.dock.auto_hide, self.hotspot.is_some()) {
                        (true, false) => {
                            tracing::info!("antdock: 自动隐藏已开启，建触发热区");
                            self.ensure_hotspot()
                        }
                        (true, true) => Task::batch([self.drop_hotspot(), self.ensure_hotspot()]),
                        _ => Task::none(),
                    };
                    return Task::batch([layers, settle, retire]);
                }
            }
            Message::CursorMoved(surface, position) => {
                // 触发热区上的指针：唤出 Dock；并且算「指针在 dock 一侧」——热区常驻
                // 值班，指针停在屏幕最边上时落点在它上面而不是 dock 条上，合成器未必
                // 给 dock 补 enter，这根信号线不能断（否则弹出立刻又被看门狗收走）
                if Some(surface) == self.hotspot {
                    self.pointer_on_dock = true;
                    self.pending_hide = None;
                    return self.show_dock();
                }
                // 弹出菜单上的光标移动不关 dock 的事
                if Some(surface) == self.surface {
                    self.cursor = Some(position);
                    self.pointer_on_dock = true;
                    // 指针回来了：收起的倒计时作废
                    self.pending_hide = None;
                    self.follow_pointer(position);
                }
            }
            Message::CursorEntered(surface) => {
                let kind = if Some(surface) == self.hotspot {
                    "hotspot"
                } else if Some(surface) == self.surface {
                    "dock"
                } else {
                    "其他"
                };
                tracing::debug!(
                    "[+{}ms] dock-ui: enter {kind}（{surface:?}）",
                    self.born.elapsed().as_millis()
                );
                // 滑入的 dock 表面从静止的指针底下经过时，合成器会补一个 enter（没有
                // 位置）；热区上同理——都算「指针在 dock 一侧」
                if Some(surface) == self.hotspot {
                    self.pointer_on_dock = true;
                    self.pending_hide = None;
                    self.hide_check = None;
                    return self.show_dock();
                }
                if Some(surface) == self.surface {
                    self.pointer_on_dock = true;
                    self.pending_hide = None;
                    self.hide_check = None;
                }
            }
            Message::CursorLeft(surface) => {
                let kind = if Some(surface) == self.hotspot {
                    "hotspot"
                } else if Some(surface) == self.surface {
                    "dock"
                } else {
                    "其他"
                };
                tracing::debug!(
                    "[+{}ms] dock-ui: leave {kind}（{surface:?}）",
                    self.born.elapsed().as_millis()
                );
                // 光标离开热区（往窗口方向去了）或离开 dock 表面（进了气泡带的穿透区）：
                // 悬停结束；收起交给 Tick 的看门狗。热区→dock 条的过渡会先来热区的
                // leave 再来 dock 的 enter，看门狗的下一次 Tick 在它们之后
                if Some(surface) == self.hotspot {
                    self.pointer_on_dock = false;
                } else if Some(surface) == self.surface {
                    tracing::debug!(
                        "[+{}ms] dock-ui: leave 位置 = {:?}（条宽 {} 逻辑像素，越界即真离开）",
                        self.born.elapsed().as_millis(),
                        self.cursor,
                        self.dock.thickness
                    );
                    self.cursor = None;
                    self.hover = None;
                    self.last_hover_query = None;
                    self.pointer_on_dock = false;
                }
            }
            Message::RightClick(surface) => return self.open_menu(surface),
            Message::LeftDown(surface) => return self.left_down(surface),
            Message::LeftUp(surface) => return self.left_up(surface),
            Message::IconsFound(Query::Menu, found) => return self.show_menu(found.hit),
            Message::IconsFound(Query::Press, found) => self.press_found(&found),
            Message::IconsFound(Query::Hover, found) => self.hover_found(&found),
            Message::MenuPick(menu, index) => return self.pick_menu_item(menu, index),
            Message::WindowClosed(id) => {
                if self.menu.as_ref().is_some_and(|menu| menu.id == id) {
                    tracing::debug!("dock-ui: 右键菜单已关闭");
                    self.menu = None;
                    // 菜单多半是在 dock 外面点掉的；收起交给 Tick 的看门狗（菜单开着时
                    // 它不作数，现在清掉了，倒计时自然开始）
                }
                // dock 自己的表面没了：重建时旧的已经先摘掉，不会走到这里；到这里是
                // 被合成器收掉了。按当前该有的状态再建一个（刚重建过不久就不再重建，
                // 免得建一个收一个地打转）
                if self.surface == Some(id) {
                    self.surface = None;
                    self.region_for = None;
                    self.len_for = None;
                    self.surface_size.set(None);
                    if self.recreated_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(10)) {
                        return self.recreate_surface();
                    }
                }
            }
            Message::Resized(surface, width, height) => {
                // 物理 / 逻辑尺寸的比例变了（改显示缩放）：输入区域按旧比例算的，重设
                if Some(surface) == self.surface {
                    self.region_for = None;
                }
                tracing::debug!("dock-ui: 表面尺寸 {width}×{height}（窗口 {surface:?}）");
            }
            Message::SlideTick => {
                let Some((hiding, progress)) = self.slide.as_mut() else {
                    return Task::none();
                };
                *progress = if *hiding {
                    (*progress + SLIDE_STEP).min(1.0)
                } else {
                    (*progress - SLIDE_STEP).max(0.0)
                };
                let (hiding, progress) = (*hiding, *progress);
                let done = progress == 0.0 || progress == 1.0;
                // 每一步的位置都发（经那条唯一的长存流，先后有保证）：节拍积压时一口气
                // 涌出一串也没关系，合成器一路合并下去，末值一定是最后落地的那一个
                if let Some(id) = self.surface {
                    self.actions.send(Message::MarginChange {
                        id,
                        margin: slide_margin(&self.dock, progress),
                    });
                }
                if done {
                    self.slide = None;
                    self.geom_stamp += 1;
                    self.geom_due = true;
                    let what = if hiding { "已收起（自动隐藏）" } else { "已滑出" };
                    match self.slide_began.take() {
                        Some(at) => tracing::debug!("dock-ui: {what}，{}ms", at.elapsed().as_millis()),
                        None => tracing::debug!("dock-ui: {what}"),
                    }
                }
            }
            Message::Quit => {
                for slot in [&mut self.launcher, &mut self.switcher, &mut self.settings] {
                    if let Some(child) = slot {
                        let _ = child.kill();
                    }
                }
                std::process::exit(0);
            }
            Message::Kick => {
                // 在路上的那一步到了：还在窗口内就接着走，否则收摊（见 `kick_step`）
                self.kick_chain = false;
                return self.kick_step();
            }
            // 其余是 to_exwlshell_message 生成的 layer-shell 动作：运行时就截下转成动作了，
            // 到不了这里
            _ => {}
        }
        Task::none()
    }

    /// 每个窗口各有一份视图：弹出菜单的窗口画菜单，触发热区什么都不画（它只用来接
    /// 指针碰到屏幕边的事件），其余的（dock 自己的表面）画 dock
    fn view(&self, window: window::Id) -> Element<'_, Message> {
        if Some(window) == self.hotspot {
            return Space::new().width(Length::Fill).height(Length::Fill).into();
        }
        match self.menu.as_ref().filter(|menu| menu.id == window) {
            Some(menu) => menu::view(menu),
            None => Responsive::new(|size| self.content(size)).into(),
        }
    }

    /// 表面的内容：竖的（靠左/靠右）应用在上、窗口在下，横的（靠上/靠下）应用在左。
    /// 横/竖排布和两栏的长度都跟着表面的实际尺寸走。这个尺寸要到布局时才知道——启动时
    /// 并没有尺寸事件，占满整条边的 dock 更是只有合成器说了算——所以放在 Responsive 里，
    /// 布局时按当时的尺寸现搭。改配置后合成器一 configure，视图就与新几何一致
    ///
    /// 最外面始终是「内容 + 浮在上面的一层」：拖动排序时上面那层是跟着光标走的图标，平时是
    /// 空的。这样拖动开始、结束时变的只是固定栏里的控件，两栏的滚动位置之类的状态不受牵连
    fn content(&self, size: Size) -> Element<'_, Message> {
        self.surface_size.set(Some(size));
        let floating = match self.drag.as_ref().and_then(|drag| self.pinned.get(drag.from).map(|app| (drag, app))) {
            Some((drag, app)) => floating_icon(app, drag.cursor, size),
            None => Space::new().into(),
        };
        let mut layers = vec![self.body(size), floating];
        // 悬停气泡铺在最上面：贴着图标、画在气泡带里
        if let Some(tip) = self.hover_tip() {
            layers.push(self.tooltip_bubble(tip, size));
        }
        Stack::with_children(layers).into()
    }

    /// 悬停气泡：一条带里放一个横向滚动区（装不下的标签跑马灯滚动），
    /// 两侧叠一条渐变，文字靠近边缘就渐渐隐进气泡底色里
    fn tooltip_bubble<'a>(&self, tip: &HoverTip, surface: Size) -> Element<'a, Message> {
        // 宽度自适应文字：量出来之前按字符估个八九不离十；上限 15 个字符的文字区
        // （180px）+ 左右内边距，更长的标签靠跑马灯展示
        let width = match self.tip_content {
            Some(content) => (content + 16.0).clamp(48.0, antdock::config::TOOLTIP_WIDTH as f32),
            None => estimate_label_width(&tip.label),
        };
        let height = 26.0;
        let fade = 10.0;
        let at = tip_position(
            self.dock.edge,
            self.dock.thickness as f32,
            tip.rect,
            surface,
            width,
            height,
        );

        // 装得下的标签居中显示；要滚动的靠左（右边留出让文字滑过来的空间）
        let fits = self.tip_scroll_max <= 0.0;
        let text = text(tip.label.clone())
            .size(SIZE_CAPTION)
            .color(antdock::style::TEXT_PRIMARY)
            .width(Length::Shrink)
            .align_x(if fits {
                text::Alignment::Center
            } else {
                text::Alignment::Left
            })
            .wrapping(text::Wrapping::None);      // 单行：装不下交给跑马灯，不许折行
        let viewport = container(
            scrollable(text)
                .id(TOOLTIP_SCROLL_ID.clone())
                .direction(Direction::Horizontal(Scrollbar::hidden()))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([5, 8]);

        // 渐变条：颜色和气泡底一样，文字经过边缘就隐进去
        let tip_color = |a: f32| Color { r: 15.0 / 255.0, g: 17.0 / 255.0, b: 21.0 / 255.0, a };
        let fade_strip = |at_start: bool| -> Element<'_, Message> {
            container(Space::new().width(Length::Fixed(fade)).height(Length::Fill))
                .width(Length::Fixed(fade))
                .height(Length::Fill)
                .style(move |_t| container::Style {
                    background: Some(Background::Gradient(
                        gradient::Linear::new(0.0)
                            .add_stop(0.0, tip_color(if at_start { 1.0 } else { 0.0 }))
                            .add_stop(1.0, tip_color(if at_start { 0.0 } else { 1.0 }))
                            .into(),
                    )),
                    // 外缘配和气泡一样的小圆角，别把气泡的圆角盖成直角
                    border: Border {
                        radius: iced::border::Radius {
                            top_left: if at_start { 8.0 } else { 0.0 },
                            top_right: if at_start { 0.0 } else { 8.0 },
                            bottom_right: if at_start { 0.0 } else { 8.0 },
                            bottom_left: if at_start { 8.0 } else { 0.0 },
                        },
                        ..Border::default()
                    },
                    ..container::Style::default()
                })
                .into()
        };

        // 装得下的标签完整显示，不渐隐；滚动途中才渐隐（滚到结尾停住后，
        // 结尾的文字也要能完整读出来）
        let scrolling = self.tip_scroll_max > 0.0 && self.marquee_offset < self.tip_scroll_max - 0.5;
        let mut layers = vec![viewport.into()];
        if scrolling {
            layers.push(fade_strip(true).into());
            layers.push(
                container(fade_strip(false))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(iced::Alignment::End)
                    .align_y(iced::Alignment::Center)
                    .into(),
            );
        }
        let bubble = container(Stack::with_children(layers))
            .width(Length::Fixed(width))
            .height(Length::Fixed(height))
            .style(antdock::style::tooltip_style);
        // 铺满表面的一层里用内边距把气泡挪到带里（和拖动时的浮动图标同一个办法）
        container(bubble)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding { top: at.y, left: at.x, right: 0.0, bottom: 0.0 })
            .into()
    }

    /// 浮层下面的那一层：dock 本身。表面透明，比条多出一条朝屏幕内侧的
    /// [`antdock::config::TOOLTIP_WIDTH`]（悬停气泡画在那里，不压图标）；圆角的条
    /// 由这层 container 画——贴边占满只圆内侧两角，居中显示四角全圆
    /// （[`antdock::style::dock_radii`]），并且贴着屏幕边那一侧放
    fn body(&self, size: Size) -> Element<'_, Message> {
        // 横竖按配置的贴靠方向算，不看表面的宽高比：居中显示时表面比条宽得多，
        // 窗口少时长度甚至可能比气泡带窄，宽高比会判断错
        let horizontal = self.dock.edge.is_horizontal();
        let inner = if horizontal {
            self.view_horizontal(size.width)
        } else {
            self.view_vertical(size.height)
        };
        let thickness = self.dock.thickness as f32;
        let bar = container(inner)
            .width(if horizontal { Length::Fill } else { Length::Fixed(thickness) })
            .height(if horizontal { Length::Fixed(thickness) } else { Length::Fill })
            .padding(BAR_PADDING)
            .style(move |_t| antdock::style::panel(BG_DOCK, dock_radii(self.dock.edge, self.dock.align)));
        let dock = match self.dock.edge {
            Edge::Top => container(bar).align_y(iced::Alignment::Start),
            Edge::Bottom => container(bar).align_y(iced::Alignment::End),
            Edge::Left => container(bar).align_x(iced::Alignment::Start),
            Edge::Right => container(bar).align_x(iced::Alignment::End),
        };
        dock.width(Length::Fill).height(Length::Fill).into()
    }

    /// 控制按钮的悬停提示内容（气泡带宽够用，单行放得下）
    fn tooltip_label<'a>(&self, label: String) -> Element<'a, Message> {
        text(label).size(SIZE_CAPTION).color(antdock::style::TEXT_PRIMARY).into()
    }

    /// 固定栏每一格里放哪个应用。平时就是固定名单；拖动排序时是预览——被拖走的图标那一格
    /// 空着，其余的已经挪到松手后会在的位置上
    fn pinned_view(&self) -> Vec<Option<&DesktopApp>> {
        let Some(drag) = &self.drag else {
            return self.pinned.iter().map(Some).collect();
        };
        let count = self.pinned.len();
        if drag.from >= count {
            return self.pinned.iter().map(Some).collect();
        }
        let drop = drag.drop(self.dock.edge.is_horizontal()).unwrap_or(drag.from);
        preview(count, drag.from, drop)
            .into_iter()
            .map(|index| index.and_then(|index| self.pinned.get(index)))
            .collect()
    }

    /// 悬停提示画在远离屏幕边缘的一侧
    fn tooltip_side(&self) -> tooltip::Position {
        match self.dock.edge {
            Edge::Top => tooltip::Position::Bottom,
            Edge::Bottom => tooltip::Position::Top,
            Edge::Left => tooltip::Position::Right,
            Edge::Right => tooltip::Position::Left,
        }
    }

    /// 横向条（靠上/靠下），沿边缘方向长 `length`。
    /// 占满显示：窗口栏吃掉剩余宽度，控制按钮推到边缘；
    /// 居中显示：各栏都按内容给（窗口数自适应，见 `center_sections`），没有弹性空隙
    /// 居中显示：长度跟内容走（窗口、固定、小部件的数量都算）。变了就发新的
    /// layer 尺寸（Tick 每拍核对，小部件加载完/撤下后 150ms 内就会跟上）
    fn sync_centered_length(&mut self) {
        if self.dock.align != Align::Center {
            return;
        }
        let Some(id) = self.surface else { return };
        let len = config::dock_content_length(self.pinned.len(), self.unpinned_wins().len(), self.widgets_arg())
            .min(self.dock.center_size as f32)
            .round() as u32;
        if self.len_for == Some(len) {
            return;
        }
        self.len_for = Some(len);
        let (anchor, size, _) =
            config::dock_layer(&self.dock, self.pinned.len(), self.unpinned_wins().len(), self.widgets_arg());
        self.actions.send(Message::LayoutChange { id, anchor, size });
        // 收起状态下条也在变长变短（只是看不见），独占区保持 0
        self.actions.send(Message::ExclusiveZoneChange { id, zone_size: self.zone_now() });
    }

    /// 配置几何用的「小部件区域」长度：各块宽度 + 它们之间的间距（布局用
    /// [`ITEM_SPACING]` 的行距，见 `config::dock_content_length`）；没有就是 0
    fn widgets_arg(&self) -> f32 {
        let slots = self.widgets.slots();
        if slots.is_empty() {
            return 0.0;
        }
        self.widgets.widths_total() + (slots.len() - 1) as f32 * ITEM_SPACING
    }

    /// Lua 小部件的画布：每块一个 canvas，宽度按清单的 width
    fn widget_items(&self) -> Vec<Element<'_, Message>> {
        self.widgets
            .slots()
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                canvas(WidgetCanvas::new(slot, index, Message::WidgetClick))
                    .width(Length::Fixed(slot.width))
                    .height(Length::Fill)
                    .into()
            })
            .collect()
    }

    fn view_horizontal(&self, length: f32) -> Element<'_, Message> {
        let side = self.tooltip_side();
        let center = self.dock.align == Align::Center;
        let (pinned_len, wins_len) = self.section_widths(length, self.unpinned_wins().len());
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if !self.pinned.is_empty() {
            items.push(
                icon_scrollable(row(self.app_buttons()).spacing(GAP).into(), false)
                    .width(Length::Fixed(pinned_len))
                    .height(Length::Shrink)
                    .into(),
            );
            items.push(divider(true));
        }
        let wins_item = icon_scrollable(row(self.win_buttons()).spacing(GAP).into(), false)
            .height(Length::Shrink);
        items.push(
            if center {
                wins_item.width(Length::Fixed(wins_len)).into()
            } else {
                wins_item.width(Length::Fill).into()
            },
        );
        // Lua 小部件（时钟之类）摆在这里：窗口栏和右端按钮之间
        let widgets = self.widget_items();
        if !widgets.is_empty() {
            items.push(divider(true));
            items.extend(widgets);
        }
        if !center {
            // 窗口列表和右端的按钮之间留弹性空隙
            items.push(Space::new().width(Length::Fill).height(Length::Fixed(0.0)).into());
        }
        items.push(self.controls(side, false));
        row(items)
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(iced::Alignment::Center)
            .into()
    }

    /// 竖向条（靠左/靠右），沿边缘方向长 `length`：应用图标与窗口图标竖排，
    /// 名称/标题放不下，靠悬停提示
    fn view_vertical(&self, length: f32) -> Element<'_, Message> {
        let side = self.tooltip_side();
        let center = self.dock.align == Align::Center;
        let (pinned_len, wins_len) = self.section_widths(length, self.unpinned_wins().len());
        let mut items: Vec<Element<'_, Message>> = Vec::new();
        if !self.pinned.is_empty() {
            items.push(
                icon_scrollable(column(self.app_buttons()).spacing(GAP).into(), true)
                    .width(Length::Shrink)
                    .height(Length::Fixed(pinned_len))
                    .into(),
            );
            items.push(divider(false));
        }
        let wins_item = icon_scrollable(column(self.win_buttons()).spacing(GAP).into(), true)
            .height(Length::Shrink);
        items.push(
            if center {
                wins_item.height(Length::Fixed(wins_len)).into()
            } else {
                wins_item.height(Length::Fill).into()
            },
        );
        let widgets = self.widget_items();
        if !widgets.is_empty() {
            items.push(divider(false));
            items.extend(widgets);
        }
        if !center {
            items.push(Space::new().width(Length::Fixed(0.0)).height(Length::Fill).into());
        }
        items.push(self.controls(side, true));
        column(items)
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::Alignment::Center)
            .into()
    }

    /// 各栏的宽度（逻辑像素）：占满显示按剩余长度分配（窗口栏吃掉余量，由
    /// `view_*` 处理）；居中显示按内容给——固定栏 / 窗口栏各归各位，总量超过
    /// 居中长度上限时固定栏让位（最多六成），窗口栏吃剩下的，滚动看
    fn section_widths(&self, length: f32, wins: usize) -> (f32, f32) {
        let pins = self.pinned.len();
        if self.dock.align != Align::Center {
            return (pinned_section_len(pins, length, CHROME_HORIZONTAL), 0.0);
        }
        let widgets = self.widgets_arg();
        // 和 `config::dock_content_length` 一致：小部件区前面有一道分隔线
        // （两段行距 + 线 1px），行距那两段在窗口栏和小部件之间
        let widgets_all = if widgets > 0.0 { ITEM_SPACING * 2.0 + 1.0 + widgets } else { 0.0 };
        let total = config::dock_content_length(pins, wins, widgets)
            .min(self.dock.center_size as f32);
        let section = |n: usize| n as f32 * BTN + n.saturating_sub(1) as f32 * GAP;
        // 与 config::dock_content_length 的几何一致：内边距 24、控制按钮 128、
        // 栏间距 8×2 + 分隔线 1（有固定栏时）
        let ctrl = CONTROLS_LEN + GAP;
        let divider_gap = if pins > 0 { ITEM_SPACING * 2.0 + 1.0 } else { 0.0 };
        let win_area = (total - 24.0 - ctrl - divider_gap - widgets_all).max(BTN);
        if total >= config::dock_content_length(pins, wins, widgets) {
            // 没到上限：各栏都按需要给
            (section(pins), section(wins).max(BTN))
        } else {
            // 超过上限：固定栏最多占窗口栏的六成，两栏都滚动看
            let pinned_len = pinned_section_len(pins, total, total - section(wins).max(BTN));
            let wins_len = (win_area - pinned_len).max(BTN);
            (pinned_len, wins_len)
        }
    }

    /// 右端的三颗图标按钮：启动器、设置、退出
    fn controls(&self, side: tooltip::Position, vertical: bool) -> Element<'_, Message> {
        let specs = [
            ("启动器（Alt+Space）", Glyph::Search, Message::ToggleLauncher),
            ("设置", Glyph::Gear, Message::Settings),
            ("退出", Glyph::Power, Message::Quit),
        ];
        let btns: Vec<Element<'_, Message>> = specs
            .into_iter()
            .map(|(tip, g, msg)| {
                tooltip(
                    // 按钮默认内边距是 {5, 10}：字形 20px 在 40px 的按钮里要 padding 10 才正好居中
                    button(glyph(g, CTRL_GLYPH, TEXT_SECONDARY))
                        .padding((CTRL - CTRL_GLYPH) / 2.0)
                        .width(Length::Fixed(CTRL))
                        .height(Length::Fixed(CTRL))
                        .on_press(msg)
                        .style(app_button_style),
                    self.tooltip_label(tip.to_string()),
                    side,
                )
                .gap(6)
                .style(tooltip_style)
                .into()
            })
            .collect();
        if vertical { column(btns).spacing(GAP).into() } else { row(btns).spacing(GAP).into() }
    }

    /// 固定应用的图标（BTN×BTN，悬停显示名称）。
    ///
    /// 拖动排序期间这里没有按钮，只有不能点的图标（`icon_cell`）：被按下的那个按钮要是还留在
    /// 控件树里，松手时 iced 会把它当成一次点击，把应用启动出来；别的图标挪到它的位置上
    /// 也会继承「按下了」的状态。按钮全是松手才触发的，所以拖动一开始就把它们全换掉
    fn app_buttons(&self) -> Vec<Element<'_, Message>> {
        let mut btns: Vec<Element<'_, Message>> = Vec::new();
        for slot in self.pinned_view() {
            let Some(app) = slot else {
                // 被拖走的图标那一格：空着，等着它落下
                btns.push(Space::new().width(Length::Fixed(BTN)).height(Length::Fixed(BTN)).into());
                continue;
            };
            if self.drag.is_some() {
                btns.push(icon_cell(app));
                continue;
            }
            // 已在运行的固定应用：点击切换到它的窗口（不再开新的），图标上画圆点
            let windows = self.windows_of(app);
            let on_press = match windows.first() {
                Some(w) => Message::ActivateWin(w.id, w.uuid.clone()),
                None => Message::Launch(app.clone()),
            };
            let mut content: Vec<Element<'_, Message>> = vec![app_icon(app, ICON).into()];
            if !windows.is_empty() {
                content.push(running_dot(self.dock.edge));
            }
            btns.push(
                button(Stack::with_children(content).width(Length::Fill).height(Length::Fill))
                    .padding(ICON_PAD)
                    .on_press(on_press)
                    .style(app_button_style)
                    .width(Length::Fixed(BTN))
                    .height(Length::Fixed(BTN))
                    .into(),
            );
        }
        btns
    }

    /// 窗口按钮：未固定应用开出来的窗口（固定应用的窗口在固定图标上画圆点）。
    /// 所属应用的图标（BTN×BTN），完整标题靠悬停提示；同一应用的多个窗口图标相同，
    /// 只能靠提示区分
    fn win_buttons(&self) -> Vec<Element<'_, Message>> {
        let mut btns: Vec<Element<'_, Message>> = Vec::new();
        for w in self.unpinned_wins() {
            let label = if w.title.is_empty() { w.app_id.clone() } else { w.title.clone() };
            btns.push(
                button(icon(
                    self.win_icons.icon(&[w.app_id.as_str(), w.app_name.as_str()]).as_deref(),
                    &label,
                    36.0,
                ))
                .padding((BTN - 36.0) / 2.0)
                .on_press(Message::ActivateWin(w.id, w.uuid.clone()))
                .style(window_tile_style)
                .width(Length::Fixed(BTN))
                .height(Length::Fixed(BTN))
                .into(),
            );
        }
        btns
    }

    /// 表面本身透明，圆角的 dock 条由 `body` 里的 container 画
    fn style(_d: &Dock, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: antdock::style::TEXT_PRIMARY }
    }
}

/// 应用栏和窗口栏之间的一条分隔线（横排是竖线，竖排是横线）
fn divider(horizontal_dock: bool) -> Element<'static, Message> {
    let (width, height) = if horizontal_dock { (1.0, 28.0) } else { (28.0, 1.0) };
    container(Space::new().width(Length::Fixed(width)).height(Length::Fixed(height)))
        .style(|_t| container::Style {
            background: Some(Background::Color(LINE_STRONG)),
            ..container::Style::default()
        })
        .into()
}

/// 悬停气泡摆在哪：落在朝屏幕内侧的气泡带里，**靠条的一侧对齐**（离条 4px，
/// 离图标近才顺眼），沿条的方向对着图标居中，出表面的往里收
fn tip_position(edge: Edge, thickness: f32, rect: Rectangle, surface: Size, width: f32, height: f32) -> Point {
    let gap = 4.0;
    let (mut x, mut y) = match edge {
        Edge::Left => (thickness + gap, rect.y + rect.height / 2.0 - height / 2.0),
        Edge::Right => (surface.width - thickness - gap - width, rect.y + rect.height / 2.0 - height / 2.0),
        Edge::Top => (rect.x + rect.width / 2.0 - width / 2.0, thickness + gap),
        Edge::Bottom => (rect.x + rect.width / 2.0 - width / 2.0, surface.height - thickness - gap - height),
    };
    x = x.clamp(0.0, (surface.width - width).max(0.0));
    y = y.clamp(0.0, (surface.height - height).max(0.0));
    Point::new(x, y)
}

/// 跑马灯走一格：只往结尾滚一次，到结尾就停住（不循环）
fn marquee_step(offset: &mut f32, max: f32, step: f32) {
    if max > 0.0 {
        *offset = (*offset + step).min(max);
    } else {
        // 标签装得下：不滚
        *offset = 0.0;
    }
}

/// 粗略估一段标签在 12px 字号下的显示宽度（含气泡左右内边距）。量准确值要等
/// 布局，先用它把气泡的宽度定个八九不离十，量出来后再修正
fn estimate_label_width(label: &str) -> f32 {
    let mut width = 16.0;
    for ch in label.chars() {
        let code = ch as u32;
        width += if code >= 0x2E80 {
            12.0        // CJK 和全角符号：一字一格
        } else if ch.is_ascii_uppercase() {
            8.0
        } else if ch.is_ascii_digit() {
            7.0
        } else {
            6.0
        };
    }
    width
}

/// 悬停气泡的滚动区 id（同一时刻只有一个气泡，共用一个 id 就够）
static TOOLTIP_SCROLL_ID: std::sync::LazyLock<iced::widget::Id> =
    std::sync::LazyLock::new(|| iced::widget::Id::new("tooltip-marquee"));
/// 跑马灯每格（50ms）滚动的距离（逻辑像素）
const MARQUEE_STEP: f32 = 1.5;

/// 悬停气泡开着时的跑马灯节拍
fn marquee_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(8, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(50)).await;
            let _ = output.try_send(Message::MarqueeTick);
        }
    })
}

/// 量一量悬停气泡：标签的真实宽度和可滚动余量（结果以
/// [`Message::TooltipMeasured`] 回来）
struct MeasureMarquee {
    id: iced::widget::Id,
    content: Option<f32>,
    max: Option<f32>,
}

impl Operation<Message> for MeasureMarquee {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Message>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&iced::widget::Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        _translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        if id == Some(&self.id) {
            if self.content.is_none() {
                self.content = Some(content_bounds.width);
            }
            if self.max.is_none() {
                self.max = Some((content_bounds.width - bounds.width).max(0.0));
            }
        }
    }

    fn finish(&self) -> Outcome<Message> {
        Outcome::Some(Message::TooltipMeasured {
            content: self.content.unwrap_or(0.0),
            max: self.max.unwrap_or(0.0),
        })
    }
}

/// 按字符数截断，超出部分以省略号结尾
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max).collect();
    format!("{head}…")
}

/// 一格不能点的图标：占的地方、图案的大小都和平时的图标按钮一样，只是它不是按钮。
/// 拖动排序时固定栏里的图标和跟着光标走的那个都用它
fn icon_cell<'a>(app: &DesktopApp) -> Element<'a, Message> {
    container(app_icon(app, ICON))
        .width(Length::Fixed(BTN))
        .height(Length::Fixed(BTN))
        .padding(ICON_PAD)
        .into()
}

/// 固定图标上的「运行中」圆点：贴着屏幕边那一侧（dock 在下 → 圆点在图标下方）。
/// 深色小圆牌打底——琥珀点直接叠在满幅的图标上（比如 Firefox）会看不见
fn running_dot(edge: Edge) -> Element<'static, Message> {
    let dot = container(Space::new().width(Length::Fixed(4.0)).height(Length::Fixed(4.0)))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(iced::Alignment::Center)
        .align_y(iced::Alignment::Center)
        .style(|_t| container::Style {
            background: Some(Background::Color(antdock::style::ACCENT)),
            border: Border { radius: 2.0.into(), ..Border::default() },
            ..container::Style::default()
        });
    let plate = container(dot)
        .width(Length::Fixed(10.0))
        .height(Length::Fixed(10.0))
        .style(|_t| container::Style {
            background: Some(Background::Color(antdock::style::BG_BASE)),
            border: Border { radius: 5.0.into(), ..Border::default() },
            ..container::Style::default()
        });
    let (align_x, align_y) = match edge {
        Edge::Left => (iced::Alignment::Start, iced::Alignment::Center),
        Edge::Right => (iced::Alignment::End, iced::Alignment::Center),
        Edge::Top => (iced::Alignment::Center, iced::Alignment::Start),
        Edge::Bottom => (iced::Alignment::Center, iced::Alignment::End),
    };
    container(plate)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(align_x)
        .align_y(align_y)
        .into()
}

/// 拖动排序时跟着光标走的图标：铺满表面的一层里，用内边距把它摆到光标下
fn floating_icon<'a>(app: &DesktopApp, cursor: Point, surface: Size) -> Element<'a, Message> {
    let at = floating_at(cursor, surface);
    container(icon_cell(app))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding { top: at.y, right: 0.0, bottom: 0.0, left: at.x })
        .into()
}

/// 跟着光标走的图标（边长 BTN）摆在哪：图标正中对齐光标，但不超出表面的范围——光标拖着
/// 按住的左键是可以离开 dock 表面的，图标画不出去
fn floating_at(cursor: Point, surface: Size) -> Point {
    Point::new(
        (cursor.x - BTN / 2.0).clamp(0.0, (surface.width - BTN).max(0.0)),
        (cursor.y - BTN / 2.0).clamp(0.0, (surface.height - BTN).max(0.0)),
    )
}

/// 图标列表的滚动容器：沿列表方向可滚，但不画滚动条。
///
/// `scrollable()` 默认只能纵向滚动，内容一溢出就画一条 10px 宽的灰条压在图标上；拿它包
/// 横向条里的一行图标时，溢出的部分还会被直接裁掉、滚不出来——所以方向必须跟列表一致。
/// 滚轮照常能滚：纵向列表直接滚，横向列表用 Shift+滚轮或触摸板横扫
fn icon_scrollable<'a>(
    content: Element<'a, Message>,
    vertical: bool,
) -> iced::widget::Scrollable<'a, Message> {
    scrollable(content).direction(if vertical {
        Direction::Vertical(Scrollbar::hidden())
    } else {
        Direction::Horizontal(Scrollbar::hidden())
    })
}

/// 新配置相对当前配置变了什么：(位置/尺寸要不要重排, 固定的应用有没有变)
fn config_changes(old: &DockConfig, new: &DockConfig) -> (bool, bool) {
    let relayout = old.edge != new.edge
        || old.align != new.align
        || old.thickness != new.thickness
        || old.center_size != new.center_size;
    (relayout, old.pins != new.pins)
}

/// 固定应用的名字，顿号分隔；一个都没有时写明「无」（日志用）
fn pinned_names(pinned: &[DesktopApp]) -> String {
    let names: Vec<&str> = pinned.iter().map(|app| app.name.as_str()).collect();
    if names.is_empty() { "（无）".to_string() } else { names.join("、") }
}

/// `count` 个图标的那一栏在长度为 `length` 的 dock 里占多长（逻辑像素）：图标排开所需的
/// 长度，但不超过 dock 去掉固定开销 `chrome` 后的五分之三（超出的滚动看）；dock 再短也至少
/// 留一个图标的宽度。`chrome` 是两栏之外的固定开销（内边距、分隔线、提示文字、设置/退出）
fn pinned_section_len(count: usize, length: f32, chrome: f32) -> f32 {
    let needed = count as f32 * BTN + count.saturating_sub(1) as f32 * GAP;
    needed.min((length - chrome) * 3.0 / 5.0).max(BTN)
}

/// 启动同目录下的辅助进程（launcher / switcher / antdock-config）
fn spawn_helper(name: &str) -> std::io::Result<std::process::Child> {
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .unwrap_or_else(|| std::path::PathBuf::from(name));
    std::process::Command::new(path).spawn()
}

#[cfg(test)]
mod tests {
    use super::{
        config_changes, cursor_on_strip, dock_margin, estimate_label_width, floating_at, hidden_margin,
        marquee_step, pinned_names, pinned_section_len, slide_margin, strip_on_screen, strip_state, tip_position,
        truncate, CHROME_HORIZONTAL, CHROME_VERTICAL, BTN, Placement, Strip,
    };
    use antdock::apps::DesktopApp;
    use antdock::config::{Align, DockConfig, Edge, Pins};
    use iced::{Point, Rectangle, Size};

    /// 收起是把整条表面**推出屏幕外**（贴边一侧负的 margin），不是往屏幕里推——
    /// 正负号反了的话「隐藏」的 Dock 会停在屏幕中间
    #[test]
    fn hidden_margin_pushes_off_screen() {
        let flush = DockConfig { edge: Edge::Left, ..DockConfig::default() };
        let shown = dock_margin(&flush);
        let hidden = hidden_margin(&flush);
        assert_eq!(shown.left, 0);
        assert!(hidden.left < 0, "贴边占满时收起要往屏幕外推，got {:?}", hidden.left);
        // 居中显示：从 +4 的浮起缝一路走到负的收起位
        let centered = DockConfig { edge: Edge::Bottom, align: Align::Center, ..DockConfig::default() };
        assert_eq!(dock_margin(&centered).bottom, antdock::config::DOCK_FLOAT_GAP);
        assert!(hidden_margin(&centered).bottom < 0);
        assert_eq!(slide_margin(&centered, 0.0).bottom, dock_margin(&centered).bottom);
        assert_eq!(slide_margin(&centered, 1.0), hidden_margin(&centered));
        // 中途点在两者之间
        let mid = slide_margin(&centered, 0.5).bottom;
        assert!(mid < dock_margin(&centered).bottom && mid > hidden_margin(&centered).bottom);
        // 自动隐藏没有浮缝：显示位贴边——触发滑出的指针就停在屏幕最边上，
        // 留了缝的话指针落不到 dock 上，看门狗会立刻把它收回去
        let auto = DockConfig {
            edge: Edge::Left,
            align: Align::Center,
            auto_hide: true,
            ..DockConfig::default()
        };
        assert_eq!(dock_margin(&auto).left, 0);
        let span = 72 + antdock::config::TOOLTIP_WIDTH as i32;
        assert_eq!(hidden_margin(&auto).left, -span);
        assert_eq!(slide_margin(&auto, 0.0).left, 0);
        assert_eq!(slide_margin(&auto, 1.0).left, -span);
    }

    /// 看门狗和几何核对认的「dock 在屏幕上的范围」是露出来的**条**，不是整块表面
    /// （条 + 196px 的透明气泡带），并且裁到显示器之内
    #[test]
    fn strip_on_screen_is_the_strip_clipped_to_the_monitor() {
        // mjr 的实际几何：贴左、条厚 72、表面 268×429、显示器 1600×900
        let left = |x: f32| Placement { rect: [x, 253.0, 268.0, 429.0], mon: [0.0, 0.0, 1600.0, 900.0] };
        let shown = left(0.0);
        assert_eq!(strip_on_screen(shown, Edge::Left, 72.0), Some([0.0, 253.0, 72.0, 682.0]));
        // 气泡带里（条的右边）不算在 dock 上：2026-12-11 光标停在 x=269，dock 从此不收
        assert!(!cursor_on_strip(shown, Edge::Left, 72.0, 269.0, 376.0));
        // 条两端之外（沿边方向）也不算
        assert!(!cursor_on_strip(shown, Edge::Left, 72.0, 40.0, 100.0));
        assert!(cursor_on_strip(shown, Edge::Left, 72.0, 40.0, 400.0));
        // 条的边界外放宽几像素
        assert!(cursor_on_strip(shown, Edge::Left, 72.0, 75.0, 400.0));
        assert!(!cursor_on_strip(shown, Edge::Left, 72.0, 80.0, 400.0));
        // 收起位：整块表面在屏幕外，条一点没露
        let hidden = left(-268.0);
        assert_eq!(strip_on_screen(hidden, Edge::Left, 72.0), None);
        assert_eq!(strip_state(hidden, Edge::Left, 72.0), Strip::Hidden);
        assert_eq!(strip_state(shown, Edge::Left, 72.0), Strip::Shown);
        // 滑出到一半：露了一截，既不算显示位也不算收起位
        assert_eq!(strip_state(left(-36.0), Edge::Left, 72.0), Strip::Partial);
        // 其它三条边：条贴着锚的那条边
        let mon = [0.0, 0.0, 1600.0, 900.0];
        let right = Placement { rect: [1332.0, 253.0, 268.0, 429.0], mon };
        assert_eq!(strip_on_screen(right, Edge::Right, 72.0), Some([1528.0, 253.0, 1600.0, 682.0]));
        let top = Placement { rect: [300.0, 0.0, 1000.0, 268.0], mon };
        assert_eq!(strip_on_screen(top, Edge::Top, 72.0), Some([300.0, 0.0, 1300.0, 72.0]));
        let bottom = Placement { rect: [300.0, 632.0, 1000.0, 268.0], mon };
        assert_eq!(strip_on_screen(bottom, Edge::Bottom, 72.0), Some([300.0, 828.0, 1300.0, 900.0]));
    }

    #[test]
    fn truncate_adds_ellipsis_only_when_needed() {
        assert_eq!(truncate("短标题", 24), "短标题");
        assert_eq!(truncate("一二三四五", 3), "一二三…");
        assert_eq!(truncate("", 3), "");
    }

    #[test]
    fn the_dragged_icon_follows_the_cursor_but_stays_on_the_surface() {
        // 底部横条 800×72：光标在条的正中高度上，图标也正好在高度上居中（两边各 12）
        let surface = Size::new(800.0, 72.0);
        assert_eq!(floating_at(Point::new(300.0, 36.0), surface), Point::new(276.0, 12.0));
        // 光标拖出条的上下、左右：图标停在边上，不出表面
        assert_eq!(floating_at(Point::new(300.0, -40.0), surface), Point::new(276.0, 0.0));
        assert_eq!(floating_at(Point::new(300.0, 500.0), surface), Point::new(276.0, 24.0));
        assert_eq!(floating_at(Point::new(-30.0, 36.0), surface), Point::new(0.0, 12.0));
        assert_eq!(floating_at(Point::new(3000.0, 36.0), surface), Point::new(752.0, 12.0));
        // 表面比图标还小：贴着左上角
        assert_eq!(floating_at(Point::new(5.0, 5.0), Size::new(20.0, 20.0)), Point::new(0.0, 0.0));
    }

    #[test]
    fn only_relevant_changes_trigger_relayout_or_a_pin_refresh() {
        let dock = |edge: Edge, pins: Pins| DockConfig { edge, pins, ..DockConfig::default() };
        let list = |ids: &[&str]| Pins::List(ids.iter().map(|s| s.to_string()).collect());

        // 什么都没变 → 什么都不做
        let same = dock(Edge::Bottom, Pins::Auto);
        assert_eq!(config_changes(&same, &same), (false, false));
        // 只换了固定的应用 → 只换图标，不重排
        let pinned = dock(Edge::Bottom, list(&["firefox"]));
        assert_eq!(config_changes(&dock(Edge::Bottom, Pins::Auto), &pinned), (false, true));
        // 只动了位置 → 只重排
        assert_eq!(config_changes(&pinned, &dock(Edge::Left, list(&["firefox"]))), (true, false));
        // 两样都变了 → 都做
        assert_eq!(
            config_changes(&dock(Edge::Bottom, Pins::Auto), &dock(Edge::Left, list(&[]))),
            (true, true)
        );

        let mut thinner = dock(Edge::Bottom, Pins::Auto);
        thinner.align = Align::Center;
        thinner.thickness = 96;
        thinner.center_size = 600;
        assert_eq!(config_changes(&dock(Edge::Bottom, Pins::Auto), &thinner), (true, false));
    }

    #[test]
    fn pinned_names_joins_with_a_pause_mark_and_says_so_when_empty() {
        let app = |name: &str| DesktopApp {
            id: name.to_lowercase(),
            name: name.to_string(),
            exec: String::new(),
            icon: None,
            lower: String::new(),
            py_full: String::new(),
            py_initial: String::new(),
            py_name: String::new(),
            py_name_i: String::new(),
        };
        assert_eq!(pinned_names(&[]), "（无）");
        assert_eq!(pinned_names(&[app("Dolphin"), app("Ghostty")]), "Dolphin、Ghostty");
    }

    /// 悬停气泡落在朝屏幕内侧的气泡带里：靠条的一侧对齐（离条 4px），沿条的
    /// 方向对着图标居中，出表面的往里收
    #[test]
    fn the_hover_bubble_sits_in_the_band_facing_the_icon() {
        let surface = Size::new(112.0, 800.0);
        let rect = Rectangle { x: 52.0, y: 300.0, width: BTN, height: BTN };
        // 靠右的 dock：带在左边，气泡右缘离条 4px（112 - 72 - 4 - 40 = -4，被收进 0），
        // 纵向对着图标居中
        assert_eq!(
            tip_position(Edge::Right, 72.0, rect, surface, 40.0, 24.0),
            Point::new(0.0, 312.0)
        );
        // 窄一点的气泡：贴着条
        assert_eq!(
            tip_position(Edge::Right, 72.0, rect, surface, 20.0, 24.0),
            Point::new(16.0, 312.0)
        );
        // 图标在表面顶端：气泡对中后还在表面里（12 ≥ 0），不用收
        let near_top = Rectangle { x: 52.0, y: 0.0, width: BTN, height: BTN };
        assert_eq!(
            tip_position(Edge::Right, 72.0, near_top, surface, 40.0, 24.0),
            Point::new(0.0, 12.0)
        );
        // 靠左的 dock：带在右边，气泡左缘离条 4px
        assert_eq!(
            tip_position(Edge::Left, 72.0, rect, surface, 20.0, 24.0),
            Point::new(76.0, 312.0)
        );
        // 靠下的横向 dock：带在条上面，气泡底缘离条 4px，横向对着图标居中
        let wide = Size::new(800.0, 112.0);
        let icon = Rectangle { x: 300.0, y: 52.0, width: BTN, height: BTN };
        assert_eq!(
            tip_position(Edge::Bottom, 72.0, icon, wide, 40.0, 24.0),
            Point::new(304.0, 12.0)
        );
        // 横向：气泡横着对中图标（对中后 x = 16，还在表面里，不用收）
        let near_left = Rectangle { x: 12.0, y: 52.0, width: BTN, height: BTN };
        assert_eq!(
            tip_position(Edge::Bottom, 72.0, near_left, wide, 40.0, 24.0),
            Point::new(16.0, 12.0)
        );
    }

    /// 估算宽度：CJK 比拉丁宽，气泡内边距也算在内
    #[test]
    fn label_width_estimate_counts_cjk_double() {
        let latin = estimate_label_width("ab");
        let cjk = estimate_label_width("甲乙");
        assert!((latin - 28.0).abs() < 0.01, "latin = {latin}");
        assert!((cjk - 40.0).abs() < 0.01, "cjk = {cjk}");
        assert!(cjk > latin);
    }

    /// 跑马灯只往结尾滚一次，到结尾停住；装得下（max 0）就不滚
    #[test]
    fn the_marquee_scrolls_once_to_the_end() {
        let mut offset = 0.0;
        marquee_step(&mut offset, 10.0, 6.0);
        assert_eq!(offset, 6.0);
        marquee_step(&mut offset, 10.0, 6.0);
        assert_eq!(offset, 10.0);
        // 到了结尾就停住，不会翻回去
        marquee_step(&mut offset, 10.0, 6.0);
        assert_eq!(offset, 10.0);
        // 标签比视口短：不滚
        let mut offset = 3.0;
        marquee_step(&mut offset, 0.0, 6.0);
        assert_eq!(offset, 0.0);
    }

    #[test]
    fn pinned_section_is_as_long_as_it_needs_and_never_starves_the_windows() {
        // 4 个图标排开要 204，不到上限：需要多少给多少，余下的归窗口列表
        assert_eq!(pinned_section_len(4, 800.0, CHROME_VERTICAL), 204.0);
        // 12 个要 620，但最多占 (800 - 170) 的五分之三，超出的滚动看
        assert_eq!(pinned_section_len(12, 800.0, CHROME_VERTICAL), 378.0);
        // 横向的开销更大（右端一排三颗图标按钮），上限随之变小
        assert_eq!(pinned_section_len(12, 800.0, CHROME_HORIZONTAL), 366.0);
        // dock 再短也至少留一个图标
        assert_eq!(pinned_section_len(4, 200.0, CHROME_HORIZONTAL), 48.0);
    }
}
