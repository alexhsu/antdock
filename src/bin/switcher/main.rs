//! antdock 窗口切换器（**常驻进程**，Contexts 式）：面板列出全部窗口，
//! 打字过滤、方向键选择、回车/点击激活。Esc 隐藏（进程留着）。
//!
//! Dock 启动时把本进程拉起来一次，之后常驻后台：快捷键只让 Dock 对它发控制信号
//! （见 antdock::toggle），面板自己建/关 layer 表面来完成显示/隐藏——弹出不用再
//! 付每次拉起进程的 ~1s iced 初始化。窗口列表在后台一直收集，呼出即是最新的。
//!
//! 两套呼出动作：
//! - Super/Meta+Tab（SIGUSR1）：老开关——隐藏则显示（指第一条），开着则收掉；
//! - Alt+Tab（实时信号一对，`b'a'` / `b'c'`）：经典 Alt+Tab——按下时隐藏则显示
//!   （初始指向**焦点窗口的下一条**），开着则指向循环推进到下一条；**提交时刻是
//!   修饰键松开**（portal 看不到 Alt，面板有键盘独占焦点，Alt 的按下/松开直接送进
//!   面板）。快速点按（松手比面板建出来还快）时 Alt 状态早已是松开的，表面就绪后
//!   等 `[switcher] commit_delay_ms` 自动提交兜底。
//!
//! 面板开着期间窗口列表实时更新：新开的窗口会冒出来，关掉的会消失；
//! 选中的那一行跟着窗口走，而不是跟着行号走。
//!
//! 位置/宽度/高度取自配置文件的 `[switcher]` 段（见 antdock::config），每次呼出时读取。
//!
//! 双后端（各自在后台线程里收集窗口、推送快照）：
//! - Hyprland（hypr.rs）：wlr-foreign-toplevel（State 事件跟焦点）；激活交给 `actseq`
//!   辅助进程，等面板表面真正销毁后再启动它
//! - KDE（kde.rs）：WindowsRunner Match 列窗口，类名靠 getWindowInfo，焦点靠
//!   `active-probe` 脚本回报；激活走 KWin 脚本（先切桌面再聚焦）

mod hypr;
mod kde;

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use antdock::apps::WinIcons;
use antdock::config::{self, Config, PanelConfig};
use antdock::hyprlayer;
use antdock::kwinscript;
use antdock::ordered::ActionTx;
use antdock::style::{
    glyph, hairline, icon, kbd_chip, list_row, panel, panel_radii, Glyph, BG_PANEL, SELECTED,
    SIZE_BODY, SIZE_CAPTION, SIZE_DISPLAY, TEXT_PRIMARY, TEXT_TERTIARY,
};

use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Background, Border, Color, Element, Length, Subscription, Task};
use iced_exwlshell::daemon;
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, Margin, NewLayerShellSettings, OutputOption,
};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_exwlshell_message;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Hyprland,
    Kde,
}

fn detect() -> Backend {
    let kde = std::env::var("KDE_FULL_SESSION").map(|v| !v.is_empty()).unwrap_or(false)
        || std::env::var("XDG_CURRENT_DESKTOP")
            .map(|v| v.to_uppercase().contains("KDE"))
            .unwrap_or(false);
    if kde { Backend::Kde } else { Backend::Hyprland }
}

#[derive(Clone, Debug, PartialEq)]
struct SwitchWin {
    /// 激活用的标识：Hyprland 为槽位号字符串，KDE 为 krunner id（"0_{uuid}"）
    key: String,
    /// 窗口的类名：Hyprland 的 app_id，KDE 的 resourceClass
    app_id: String,
    /// KDE 的 resourceName（X11 应用的实例名），找图标时的第二个名字；Hyprland 为空
    app_name: String,
    title: String,
}

/// 窗口列表快照：列表 + 当前焦点窗口的 key（后端探测不到 = None）
struct Snapshot {
    wins: Vec<SwitchWin>,
    /// 当前焦点窗口的 key。Alt+Tab 呼出时的初始指向在它后面（见 `alt_tab_start`）
    active_key: Option<String>,
}

/// 收集线程推的一条消息：快照，或者收集失败的原因
type SnapshotMsg = Result<Snapshot, String>;

/// 快照收件箱。包一层是为了「只看有没有、不取走」：std 的 Receiver 取了就是取了，
/// 而收起时只想知道有没有新快照到了（到了才发消息去处理，见 `snapshot_stream`），
/// 探视时取出来的那一份先留在 `held` 里，轮到处理时一起带走
#[derive(Default)]
struct Inbox {
    rx: Option<Receiver<SnapshotMsg>>,
    held: Option<SnapshotMsg>,
}

impl Inbox {
    fn new(rx: Receiver<SnapshotMsg>) -> Self {
        Inbox { rx: Some(rx), held: None }
    }

    /// 有没有没处理过的快照
    fn is_fresh(&mut self) -> bool {
        if self.held.is_some() {
            return true;
        }
        self.held = self.rx.as_mut().and_then(|rx| rx.try_recv().ok());
        self.held.is_some()
    }

    /// 取走积压里最新的一份（只取最新：积压的几份之间列表已经变了，没必要逐份重放）
    fn latest(&mut self) -> Option<SnapshotMsg> {
        let mut latest = self.held.take();
        while let Ok(snapshot) = self.rx.as_mut()?.try_recv() {
            latest = Some(snapshot);
        }
        latest
    }
}

struct Switcher {
    backend: Backend,
    /// 面板几何（表面比面板大一圈投影带，圆角也按位置定，见 view）
    cfg: PanelConfig,
    /// 最近一次拿到的窗口列表
    wins: Vec<SwitchWin>,
    /// 最近一次快照里的焦点窗口（列表外/探测不到 = None）
    active_key: Option<String>,
    /// 第一份快照到没到。没到之前显示「正在读取窗口…」
    loaded: bool,
    /// 第一份快照就失败时的原因，照实显示在面板上
    error: Option<String>,
    /// 窗口类名 → 应用图标
    icons: Arc<WinIcons>,
    query: String,
    /// 选中的行号，以及它对应的窗口（见 `locate`）
    selected: usize,
    selected_key: Option<String>,
    snapshots: Arc<Mutex<Inbox>>,
    /// 面板表面。常驻布局（绝大多数）只在启动时建一次、永不销毁——显示/隐藏只是
    /// 挪 margin + 抓/放键盘（见 `open` / `hide`）；销毁重建一次要 ~400ms 的 GL
    /// 初始化，按住 Alt+Tab 等不起。None = 还没建（非常驻布局按需建，或表面被
    /// 合成器收掉后等下次呼出重建）
    surface: Option<iced::window::Id>,
    /// 面板是否处于收起状态（常驻 = margin 在屏幕外 + 键盘已让出；非常驻 = 表面
    /// 已收/在收）：期间视图画空、不收键盘事件、不聚焦
    hidden: bool,
    /// Dock 发来的控制信号（b't' 开关 / b'a' 循环 / b'c' 提交）
    toggle: Arc<Mutex<Receiver<u8>>>,
    /// 已排队、还没到点的提交（代号守卫：中途来了 Advance 或 Alt 被按下就作废）。
    /// 只有一种排队：portal 报 Tab 松开、而键盘一个事件都没送进来过（键盘抓取失败
    /// 的信号——正常按住时 KeyReleased(Alt) 会来、快速点按时也来）时，等
    /// `commit_delay_ms` 兜底自动提交
    pending_commit: Option<u32>,
    /// 提交排队的代号，逐次 +1（防抖计时器回来看代号对不对得上）
    commit_stamp: u32,
    /// 面板此刻看到的 Alt 键状态。portal 只报「Tab 松开了」，Alt 的状态只能靠面板
    /// 自己的键盘事件。**修饰键状态事件实测会整批迟到**（按住全程不知道 Alt 按着，
    /// 松手那一刻才到），所以它不再作为提交信号，只用来辅助作废兜底计时器
    mods_alt: bool,
    /// 呼出后面板收到过键盘事件没有。**false = 键盘抓取失败**（正常抓取成功时，
    /// Alt 松开的 KeyReleased 一定会送到，那才是提交时刻）。portal 的 Tab 松开到达
    /// 而它还是 false → 排兜底自动提交
    kb_alive: bool,
    /// 进程启动时刻：诊断日志的时间戳基准
    born: std::time::Instant,
    /// 本次面板是 Alt+Tab 呼出的（区别于 Super+Tab 老开关）：提交信号只认这种会话
    alt_tab_open: bool,
    /// 呼出 / 收起的轮次代号：迟到的「显示核对」（期间又收起或又呼出了）按它作废
    epoch: u64,
    /// layer 动作的发送端：呼出 / 收起的几个动作必须分先后，全从这里按序发（见
    /// `antdock::ordered`）
    actions: ActionTx<Message>,
    /// Hyprland 上待激活的窗口：非resident提交路径先收面板、表面真正销毁
    /// （WindowClosed）后交给 actseq——面板还开着时合成器不肯切焦点。
    /// 常驻路径没有 WindowClosed，提交当场就让键盘、当场交给 actseq（见 `hide`）
    pending_activate: Option<SwitchWin>,
    /// 重建表面时换下来的旧表面，等新的登记好了才收（见 `Message::Surface`）。不能先收
    /// 旧的：进程是以 Active 模式启动的，表面数一旦归零事件循环就当场结束，整个进程
    /// 退出（2026-12-12 压测踩中，约百分之一的概率——新表面经通道晚到一步）
    retired: Option<iced::window::Id>,
}

static INPUT_ID: std::sync::LazyLock<iced::widget::Id> =
    std::sync::LazyLock::new(|| iced::widget::Id::new("switcher-input"));

/// 面板表面在 layer-shell 里的名字（`hyprctl layers` 里按它找）
const NAMESPACE: &str = "antdock-switcher";

#[to_exwlshell_message]
#[derive(Debug, Clone)]
enum Message {
    /// 控制信号 b't'：老开关（Super/Meta+Tab）——隐藏则显示，开着则收掉
    Toggle,
    /// 控制信号 b'a'：Alt+Tab 按下——隐藏则显示（指向焦点的下一条），开着则循环推进
    Advance,
    /// 控制信号 b'c'。Hyprland：hyprland.lua 的钩子报 Alt 松开 = 权威提交信号。
    /// KDE：portal 报 Tab 松开——Alt 还按着就继续等（真正的提交在 Alt 松开那一刻，
    /// 见 `KeyReleased`）；键盘一个事件都没送进来过就排队兜底提交
    Commit,
    /// 排队的提交到点了（快速点按的自动提交）；代号对不上（中途又按了）就作废
    CommitFire(u32),
    /// 运行时建好了面板表面（见 `show`）
    Surface(iced::window::Id),
    /// 表面被收掉了（隐藏完成）
    WindowClosed(iced::window::Id),
    /// 呼出 / 收起过一会儿之后的位置核对（代号见 `Switcher::epoch`；`retried` = 这是第二次查）
    PlaceCheck { epoch: u64, retried: bool },
    Tick,
    QueryChanged(String),
    KeyPressed(iced::keyboard::Key),
    /// 修饰键松开 = 经典 Alt+Tab 的提交时刻（portal 看不到 Alt，只有面板看得见）
    KeyReleased(iced::keyboard::Key),
    /// 修饰键状态变化：跟踪 Alt 是否按着，松开时提交
    ModsChanged(iced::keyboard::Modifiers),
    Activate(SwitchWin),
}

fn tick_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(150)).await;
            let _ = output.try_send(Message::Tick);
        }
    })
}

/// 快照接收端的订阅包装：`Subscription::run_with` 要求 data 实现 `Hash`，按 Arc 的
/// 指针地址判等（同 `antdock::toggle::ToggleRx`）
#[derive(Clone)]
struct SnapRx(Arc<Mutex<Inbox>>);

impl PartialEq for SnapRx {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for SnapRx {}
impl std::hash::Hash for SnapRx {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

/// 窗口快照的轮询流：有新快照才发一条 Tick。收起时没必要空转，所以那个 150ms 节拍
/// 只在显示时跑；隐藏期间列表变了（窗口开关）才换一份，呼出时再补最新的（见
/// `Switcher::drain_snapshots`）
fn snapshot_stream(rx: Arc<Mutex<Inbox>>) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(16, async move |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(150)).await;
            let fresh = rx.lock().map(|mut inbox| inbox.is_fresh()).unwrap_or(false);
            if fresh {
                let _ = output.try_send(Message::Tick);
            }
        }
    })
}

/// 过一会儿核对一次面板是不是真的到了该在的地方（见 `Message::PlaceCheck`）：给呼出 /
/// 收起的那几个动作留够落地的时间；第一次没对上隔一会儿再查一次（`retried`）
fn place_later(epoch: u64, retried: bool) -> Task<Message> {
    let delay = if retried { 200 } else { 250 };
    Task::future(async move {
        let _ = futures_timer::Delay::new(std::time::Duration::from_millis(delay)).await;
        Message::PlaceCheck { epoch, retried }
    })
}

/// 控制信号的轮询流（见 launcher 的 `toggle_stream`，同一个办法）。**每个字节一条
/// 消息，不合并**：Alt+Tab 快速连按几次就要推进几步
fn toggle_stream(rx: Arc<Mutex<Receiver<u8>>>) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(64, async move |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(25)).await;
            let bytes: Vec<u8> = match rx.lock() {
                Ok(rx) => {
                    let mut bytes = Vec::new();
                    while let Ok(byte) = rx.try_recv() {
                        bytes.push(byte);
                    }
                    bytes
                }
                Err(_) => Vec::new(),
            };
            for byte in bytes {
                let message = match byte {
                    b't' => Message::Toggle,
                    b'a' => Message::Advance,
                    b'c' => Message::Commit,
                    _ => continue,
                };
                let _ = output.try_send(message);
            }
        }
    })
}

/// Alt+Tab 呼出时的初始指向：焦点窗口在列表里的下一条（循环）。焦点不在列表里
/// （刚关了 / 没探测到）就指第一条；空列表返回 0 不出界
fn alt_tab_start(list: &[SwitchWin], active_key: Option<&str>) -> usize {
    match active_key.and_then(|k| list.iter().position(|w| w.key == k)) {
        Some(i) => (i + 1) % list.len().max(1),
        None => 0,
    }
}

/// 循环推进的下一个行号（空列表不出界）
fn next_row(selected: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (selected + 1) % len
    }
}

/// 循环退回的上一个行号（空列表不出界）
fn prev_row(selected: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (selected + len - 1) % len
    }
}

/// 按 key 在 `list` 里找回选中的行号。
///
/// 列表是实时刷新的，行号会变，所以选中的状态记的是窗口的 key。
/// 选中的窗口已经不在列表里时留在原来的行号 `cursor` 上（越界则退到最后一行）；
/// 还没有选中过（刚改了过滤词）就是第一行
fn locate(list: &[SwitchWin], cursor: usize, key: Option<&str>) -> usize {
    match key {
        Some(key) => list
            .iter()
            .position(|w| w.key == key)
            .unwrap_or_else(|| cursor.min(list.len().saturating_sub(1))),
        None => 0,
    }
}

/// 同目录下的辅助进程（actseq）
fn sibling(name: &str) -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .unwrap_or_else(|| std::path::PathBuf::from(name))
}

impl Switcher {
    fn namespace() -> String {
        String::from(NAMESPACE)
    }

    /// Alt+Tab 会话在 Hyprland 上不抓键盘（提交信号来自配置钩子，见 `open`）；
    /// 其余情况都抓
    fn keyboard_for(alt_tab: bool, backend: Backend) -> KeyboardInteractivity {
        if alt_tab && matches!(backend, Backend::Hyprland) {
            KeyboardInteractivity::OnDemand
        } else {
            KeyboardInteractivity::Exclusive
        }
    }

    /// 呼出：每次读一遍配置（位置/尺寸改了立刻生效）、清空过滤词，指向 `initial` 行。
    /// `alt_tab` 标记这是 Alt+Tab 的呼出（老开关不是）。Hyprland 上它**不抓键盘**：
    /// 选择靠连按 Tab、提交靠 hyprland.lua 钩子报的 Alt 松开，都不需要面板持有键盘，
    /// 焦点留给原来的窗口。KDE 上要抓：那里只有面板自己的键盘事件看得见 Alt 松开。
    /// 老开关会话（Super/Meta+Tab）一直抓键盘：打字过滤、方向键、回车都要它。
    ///
    /// 常驻布局（绝大多数）：**不建也不销毁表面**——改回展示锚点、margin 归零，近乎
    /// 瞬时。销毁重建一次要 ~400ms 的 GL 初始化，按住 Alt+Tab 时面板迟到、松手就闪没
    /// （2026-12-11 实测踩中）。只有收不起来的布局（Fill+Center）走老路：建新表面、
    /// 收掉销毁
    fn open(&mut self, initial: usize, alt_tab: bool) -> Task<Message> {
        self.cfg = Config::load().switcher;
        self.epoch += 1;
        self.query.clear();
        self.selected = initial;
        self.selected_key = self.filtered().get(initial).map(|w| w.key.clone());
        self.alt_tab_open = alt_tab;
        match config::panel_hidden_anchor_margin(&self.cfg) {
            Some((_, _)) if self.surface.is_some() => {
                let id = self.surface.expect("checked above");
                self.hidden = false;
                self.kb_alive = false;
                // 收起状态锚在左侧（居中布局的 margin 合成器不理会，见 config）：
                // 先改回展示锚点和尺寸，再让 margin 归零回到屏幕里的展示位。三个动作
                // 分先后，经同一条流发出（见 `antdock::ordered`）
                let (anchor, size) = config::panel_surface(&self.cfg);
                self.actions.send(Message::LayoutChange { id, anchor, size });
                self.actions.send(Message::MarginChange { id, margin: Margin::default() });
                self.actions.send(Message::KeyboardInteractivityChange {
                    id,
                    keyboard_interactivity: Self::keyboard_for(alt_tab, self.backend),
                });
                let mut tasks = Vec::new();
                // 老开关会话才有打字/方向键，焦点只对它有意义
                if !alt_tab {
                    tasks.push(iced::widget::operation::focus(INPUT_ID.clone()));
                }
                tracing::info!("switcher: [+{}ms] 呼出（常驻）", self.born.elapsed().as_millis());
                // 呼出之后面板得真的到了屏幕上才算数：稍后核对一次，没到就重建表面
                tasks.push(place_later(self.epoch, false));
                Task::batch(tasks)
            }
            // 非resident布局，或常驻表面被合成器收掉了：建一个新表面
            _ => self.show_new_surface(initial, alt_tab),
        }
    }

    /// 老呼出路径：新建 layer 表面（非常驻布局用；常驻表面被收掉后也走这里重建，
    /// 之后恢复常驻的挪 margin 模式）
    fn show_new_surface(&mut self, initial: usize, alt_tab: bool) -> Task<Message> {
        self.cfg = Config::load().switcher;
        let (anchor, size) = config::panel_surface(&self.cfg);
        self.query.clear();
        self.selected = initial;
        self.selected_key = self.filtered().get(initial).map(|w| w.key.clone());
        self.alt_tab_open = alt_tab;
        self.hidden = false;
        let id = iced::window::Id::unique();
        self.surface = Some(id);
        self.actions.send(Message::NewLayerShell {
            settings: NewLayerShellSettings {
                size,
                layer: Layer::Overlay,
                anchor,
                exclusive_zone: Some(0),
                margin: None,
                keyboard_interactivity: Self::keyboard_for(alt_tab, self.backend),
                output_option: OutputOption::LastOutput,
                events_transparent: false,
                namespace: Some(String::from(NAMESPACE)),
                ..Default::default()
            },
            id,
        });
        Task::none()
    }

    /// 换上积压的窗口快照里最新的一份（见 `Inbox::latest`）。收起时的节拍是停的，
    /// 呼出前先换上最新的列表，初始选择才指得准
    fn drain_snapshots(&mut self) {
        if let Some(snapshot) = self.snapshots.lock().ok().and_then(|mut inbox| inbox.latest()) {
            self.apply(snapshot);
        }
    }

    /// 收起面板，同时作废已排队的提交、忘掉 Alt+Tab 呼出的来历、清掉 Alt 状态
    /// （收起后它的松开事件送不到这里，留着是脏值）。收起的路径不止一条（Esc /
    /// 老开关 / 提交本身），迟到的 CommitFire 不许在收起的面板上、或下一轮呼出里
    /// 再提交一次。
    ///
    /// 常驻布局：margin 推出屏幕 + 键盘让出（OnDemand），表面留着下次直接用；
    /// 非常驻布局：销毁表面（Closed 事件来了才算收完）
    fn hide(&mut self) -> Task<Message> {
        self.epoch += 1;
        self.pending_commit = None;
        self.alt_tab_open = false;
        self.mods_alt = false;
        let id = match self.surface {
            Some(id) if !self.hidden => id,
            _ => return Task::none(),
        };
        self.hidden = true;
        match config::panel_hidden_anchor_margin(&self.cfg) {
            Some((anchor, margin)) => {
                let (_, size) = config::panel_surface(&self.cfg);
                // 三个动作分先后（先让键盘、再改锚点、最后推离屏幕），经同一条流发出
                self.actions.send(Message::KeyboardInteractivityChange {
                    id,
                    keyboard_interactivity: KeyboardInteractivity::OnDemand,
                });
                // 锚到收起位（居中布局要改锚到左侧，见 config）再推离屏幕
                self.actions.send(Message::LayoutChange { id, anchor, size });
                self.actions.send(Message::MarginChange { id, margin });
                // 常驻模式没有 WindowClosed 可等：键盘一让出就交给 actseq（它内部
                // 有自己的时序处理）；激活行不行看合成器——不行的话再改路径
                if let Some(win) = self.pending_activate.take() {
                    tracing::info!("switcher: 提交（常驻），交给 actseq 激活 {}", win.title);
                    if let Err(e) =
                        std::process::Command::new(sibling("actseq")).arg(&win.app_id).arg(&win.title).spawn()
                    {
                        tracing::error!("switcher: 启动 actseq 失败：{e}");
                    }
                }
                // 收起之后面板得真的离开了屏幕才算数：稍后核对一次，还在就重建表面
                Task::batch([place_later(self.epoch, false)])
            }
            None => iced::window::close(id),
        }
    }

    /// 按收起位重建常驻表面：旧表面关掉，新表面直接建在屏幕外（收起后核对发现面板
    /// 还露在屏幕上时用，见 `Message::PlaceCheck`）。之后照旧走挪 margin 的常驻模式
    fn rebuild_parked(&mut self, anchor: Anchor, margin: Margin) -> Task<Message> {
        let (_, size) = config::panel_surface(&self.cfg);
        let id = iced::window::Id::unique();
        self.surface = Some(id);
        self.actions.send(Message::NewLayerShell {
            settings: NewLayerShellSettings {
                size,
                layer: Layer::Overlay,
                anchor,
                exclusive_zone: Some(0),
                margin: Some(margin),
                // 收起状态不抢键盘
                keyboard_interactivity: KeyboardInteractivity::OnDemand,
                output_option: OutputOption::LastOutput,
                events_transparent: false,
                namespace: Some(String::from(NAMESPACE)),
                ..Default::default()
            },
            id,
        });
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            // 快照来了才发消息：收起时不能有无谓的重绘（见 `snapshot_stream`）
            Subscription::run_with(SnapRx(self.snapshots.clone()), |rx| snapshot_stream(rx.0.clone())),
            // 150ms 节拍只在显示时跑（重新聚焦，防焦点丢失）
            if self.surface.is_some() && !self.hidden {
                Subscription::run(tick_stream)
            } else {
                Subscription::none()
            },
            iced::event::listen_with(|event, _status, _window| match event {
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, .. }) => {
                    Some(Message::KeyPressed(key))
                }
                iced::Event::Keyboard(iced::keyboard::Event::KeyReleased { key, .. }) => {
                    Some(Message::KeyReleased(key))
                }
                iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(mods)) => {
                    Some(Message::ModsChanged(mods))
                }
                _ => None,
            }),
            iced::window::close_events().map(Message::WindowClosed),
            // Dock 发来的控制信号（开关 / 循环 / 提交）
            Subscription::run_with(
                antdock::toggle::ToggleRx(self.toggle.clone()),
                |rx| toggle_stream(rx.0.clone()),
            ),
        ])
    }

    fn filtered(&self) -> Vec<SwitchWin> {
        let q = self.query.to_lowercase();
        self.wins
            .iter()
            .filter(|w| {
                q.is_empty()
                    || w.title.to_lowercase().contains(&q)
                    || w.app_id.to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    /// 换上新的窗口列表。列表已经有内容时，之后某一次收集失败不打断面板，继续显示上一份
    fn apply(&mut self, snapshot: SnapshotMsg) {
        match snapshot {
            Ok(snap) => {
                self.loaded = true;
                self.error = None;
                self.active_key = snap.active_key;
                if snap.wins != self.wins {
                    self.wins = snap.wins;
                    self.realign_selection();
                }
            }
            Err(message) if !self.loaded => {
                self.loaded = true;
                self.error = Some(message);
            }
            Err(_) => {}
        }
    }

    /// 列表变了之后，把行号对回选中的那个窗口上
    fn realign_selection(&mut self) {
        let list = self.filtered();
        self.selected = locate(&list, self.selected, self.selected_key.as_deref());
        self.selected_key = list.get(self.selected).map(|w| w.key.clone());
    }

    fn remember_selection(&mut self) {
        self.selected_key = self.filtered().get(self.selected).map(|w| w.key.clone());
    }

    /// 排队一次延迟提交（唯一用途：Alt+Tab 呼出后表面就绪时 Alt 没按着——快速点按，
    /// 两个键都早已松手、portal 的松开事件那时没处可投——`commit_delay_ms` 后自动
    /// 提交）。代号守卫：期间 Alt 又按上了、或又按了 Tab、或面板收掉了，到点的
    /// 计时器对不上号就作废
    fn arm_commit(&mut self) -> Task<Message> {
        let stamp = self.commit_stamp;
        self.commit_stamp += 1;
        self.pending_commit = Some(stamp);
        let delay = std::time::Duration::from_millis(self.cfg.commit_delay_ms as u64);
        Task::future(async move {
            futures_timer::Delay::new(delay).await;
            Message::CommitFire(stamp)
        })
    }

    /// 立刻提交：激活指向的窗口并收起面板（修饰键松开 / 两个键都松的 Tab 松开 /
    /// 快速点按计时器到点共用）。面板没开着或在收起中就没得提交
    fn commit_now(&mut self) -> Task<Message> {
        if self.surface.is_none() || self.hidden {
            return Task::none();
        }
        match self.filtered().get(self.selected) {
            Some(win) => self.activate(win),
            None => self.hide(),
        }
    }

    /// 激活窗口，然后把面板收掉（进程留着）。
    /// 面板还显示着的时候 activate 不生效（Overlay + 键盘独占的表面在，合成器不切
    /// 焦点）：KDE 的脚本异步发出去（旧路径同步等 ~0.5s，提交手感差），面板立刻收掉；
    /// Hyprland 记下待激活的窗口，`WindowClosed`（表面真正销毁）后再交给 actseq——
    /// 那一刻起合成器才肯切焦点，actseq 里等销毁的固定 250ms 也就省成了多余保险
    fn activate(&mut self, win: &SwitchWin) -> Task<Message> {
        match self.backend {
            Backend::Kde => {
                // 标识的形状不对就什么都不做，面板留着让用户换一个窗口
                let Some(uuid) = kde::runner_uuid(&win.key) else { return Task::none() };
                kwinscript::spawn(&kwinscript::activate_script(uuid), "switch");
            }
            Backend::Hyprland => {
                self.pending_activate = Some(win.clone());
            }
        }
        self.hide()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Toggle => {
                self.drain_snapshots();
                if self.hidden || self.surface.is_none() {
                    return self.open(0, false);
                }
                return self.hide();
            }
            Message::Advance => {
                // 还有键在按：之前排队的提交作废
                self.pending_commit = None;
                // Alt+Tab 接管本轮会话（哪怕面板是 Super+Tab 先开出来的）：之后
                // Alt 松开就提交。Hyprland 的 Alt+Tab 会话不需要键盘，接管瞬间让出去
                let takeover = !self.alt_tab_open && matches!(self.backend, Backend::Hyprland);
                self.alt_tab_open = true;
                self.drain_snapshots();
                if self.hidden || self.surface.is_none() {
                    let list = self.filtered();
                    let start = alt_tab_start(&list, self.active_key.as_deref());
                    tracing::info!("switcher: Alt+Tab 呼出，指向第 {start} 条");
                    return self.open(start, true);
                }
                let n = self.filtered().len();
                if n > 0 {
                    self.selected = next_row(self.selected, n);
                    self.remember_selection();
                }
                if takeover {
                    if let Some(id) = self.surface {
                        self.actions.send(Message::KeyboardInteractivityChange {
                            id,
                            keyboard_interactivity: KeyboardInteractivity::OnDemand,
                        });
                    }
                }
            }
            Message::Commit => {
                // 含义按桌面分：
                // - Hyprland：'c' 来自 switcher-commit——hyprland.lua 钩子在 Alt 松开
                //   时派发的，**权威提交信号**（这里不再复查修饰键状态事件——面板的
                //   键盘事件整批迟到靠不住，而且这种会话根本不抓键盘）
                // - KDE：'c' 来自 switcher-alt 的松开 = Tab 每一下 key-up，按住慢挑
                //   时每一下都来，必须防抖等真松手
                if self.surface.is_some() && !self.hidden {
                    match self.backend {
                        Backend::Hyprland => {
                            if self.alt_tab_open {
                                tracing::info!(
                                    "[+{}ms] switcher: Alt 松开（switcher-commit），提交第 {} 条",
                                    self.born.elapsed().as_millis(),
                                    self.selected
                                );
                                return self.commit_now();
                            }
                            tracing::debug!("switcher: Alt 松开（非 Alt+Tab 会话），忽略");
                        }
                        Backend::Kde => {
                            if self.kb_alive {
                                tracing::debug!(
                                    "[+{}ms] switcher: Tab 松开（键盘活着，等 KeyReleased）",
                                    self.born.elapsed().as_millis()
                                );
                            } else {
                                tracing::debug!(
                                    "[+{}ms] switcher: Tab 松开且键盘无事件（抓取失败？），排队兜底提交",
                                    self.born.elapsed().as_millis()
                                );
                                return self.arm_commit();
                            }
                        }
                    }
                }
            }
            Message::CommitFire(stamp) => {
                if self.pending_commit == Some(stamp) {
                    self.pending_commit = None;
                    if self.mods_alt {
                        // 计时器等着裁决的期间，ALT 状态证实了（事件迟到但到了）：
                        // 不是快速点按，作废，继续等 Alt 松开
                        tracing::debug!("switcher: 计时器到点时 Alt 已证实按着，作废自动提交");
                        return Task::none();
                    }
                    tracing::info!("switcher: 快速点按（Alt 未按住），自动提交第 {} 条", self.selected);
                    return self.commit_now();
                }
            }
            Message::Surface(id) => {
                if self.surface.is_none() {
                    // 常驻表面第一次登记（启动时收起状态建的那个），或非常驻布局
                    // 的呼出表面
                    self.surface = Some(id);
                }
                // 接班的表面登记好了，换下来的旧表面现在才收（见 `Switcher::retired`）
                let mut tasks: Vec<Task<Message>> = self.retired.take().map(iced::window::close).into_iter().collect();
                if self.surface == Some(id) && !self.hidden {
                    // 非常驻布局的新表面：登记好了立刻抓键盘焦点；Alt+Tab 呼出且
                    // Alt 状态未证实的，排裁决计时器（到点复核，见 CommitFire）
                    tasks.push(iced::widget::operation::focus(INPUT_ID.clone()));
                    // 裁决计时器只是 KDE 的事：那里 Alt 的状态只有面板的键盘看得见
                    if self.alt_tab_open && !self.mods_alt && matches!(self.backend, Backend::Kde) {
                        tracing::debug!("switcher: 表面就绪，Alt 状态未证实，排队裁决计时器");
                        tasks.push(self.arm_commit());
                    }
                }
                return Task::batch(tasks);
            }
            Message::PlaceCheck { epoch, retried } => {
                // 迟到的核对（期间又呼出 / 收起了）、或者位置已经对得上，就没事。仅 Hyprland
                // 上说得清「在不在屏幕上」：查不到位置的桌面（KDE）不作数
                if epoch != self.epoch || hyprlayer::is_showing(NAMESPACE, 1.0) != Some(self.hidden) {
                    return Task::none();
                }
                if !retried {
                    // 多半只是系统正忙、那几个动作还没落地：隔一会儿再查一次，别急着重建
                    return place_later(epoch, true);
                }
                // 对不上：面板该在屏幕上却一点没露，或者该收起却还露着。挪 margin 到不了，
                // 这张常驻表面靠不住了（原因见 `antdock::hyprlayer` 模块文档）。按此刻该在
                // 的位置直接重建一张——新表面的位置是建出来就有的，不经那几个动作。
                // **先建新的、旧的后收**：旧表面记在 `retired` 里，等新的登记好了（见
                // `Message::Surface`）才收掉，进程里任何时刻都至少有一块表面
                let at = self.born.elapsed().as_millis();
                let mut tasks = Vec::new();
                self.retired = self.surface.take();
                if self.hidden {
                    tracing::warn!("switcher: [+{at}ms] 收起后面板还在屏幕上，按收起位重建表面");
                    if let Some((anchor, margin)) = config::panel_hidden_anchor_margin(&self.cfg) {
                        tasks.push(self.rebuild_parked(anchor, margin));
                    }
                } else {
                    tracing::warn!("switcher: [+{at}ms] 呼出后面板还不在屏幕上，重建表面");
                    tasks.push(self.show_new_surface(self.selected, self.alt_tab_open));
                }
                return Task::batch(tasks);
            }
            Message::WindowClosed(id) => {
                if self.surface == Some(id) {
                    self.surface = None;
                    self.hidden = true;
                    tracing::info!("switcher: 面板已隐藏");
                    // 非常驻路径：表面没了，合成器肯切焦点了，这时才能交给 actseq 激活
                    if let Some(win) = self.pending_activate.take() {
                        if let Err(e) = std::process::Command::new(sibling("actseq"))
                            .arg(&win.app_id)
                            .arg(&win.title)
                            .spawn()
                        {
                            tracing::error!("switcher: 启动 actseq 失败：{e}");
                        }
                    }
                }
            }
            Message::Tick => {
                self.drain_snapshots();
                // 面板显示着才需要重新聚焦；隐藏时什么都不做
                if self.surface.is_some() && !self.hidden {
                    return iced::widget::operation::focus(INPUT_ID.clone());
                }
            }
            Message::QueryChanged(q) => {
                self.query = q;
                self.selected = 0;
                self.selected_key = None;
                self.realign_selection();
            }
            Message::KeyPressed(key) => {
                self.kb_alive = true;
                match key {
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape) => return self.hide(),
                iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowDown) => {
                    let n = self.filtered().len();
                    if n > 0 {
                        self.selected = next_row(self.selected, n);
                        self.remember_selection();
                    }
                }
                iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowUp) => {
                    let n = self.filtered().len();
                    if n > 0 {
                        self.selected = prev_row(self.selected, n);
                        self.remember_selection();
                    }
                }
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Enter) => {
                    return match self.filtered().get(self.selected) {
                        Some(win) => self.activate(win),
                        None => self.hide(),
                    };
                }
                // 修饰键按下：Alt 按上了（兜底提交作废——它松开的 KeyReleased 才是
                // 提交时刻）
                iced::keyboard::Key::Named(name @ (iced::keyboard::key::Named::Alt
                | iced::keyboard::key::Named::Control
                | iced::keyboard::key::Named::Meta
                | iced::keyboard::key::Named::Shift)) => {
                    self.kb_alive = true;
                    if name == iced::keyboard::key::Named::Alt && !self.mods_alt {
                        self.mods_alt = true;
                        self.pending_commit = None;
                    }
                }
                _ => {}
                }
            }
            Message::KeyReleased(key) => {
                self.kb_alive = true;
                // Alt+Tab 会话的提交时刻：Alt 松开。portal 看不到修饰键，只有抓着
                // 键盘的面板看得见（常驻表面抓键盘是瞬时的，快速点按的松开也收得到；
                // 修饰键状态事件反而整批迟到，靠不住——见 ModsChanged）。
                // **只认 Alt，且只认 Alt+Tab 呼出的会话**：Super/Meta+Tab 的老开关
                // 会话里松开 Super（Meta）不许把面板收掉（2026-12-11 用户纠正）
                if let iced::keyboard::Key::Named(iced::keyboard::key::Named::Alt) = key {
                    if self.alt_tab_open {
                        tracing::info!(
                            "[+{}ms] switcher: Alt 松开，提交第 {} 条",
                            self.born.elapsed().as_millis(),
                            self.selected
                        );
                        self.mods_alt = false;
                        return self.commit_now();
                    }
                    tracing::debug!("switcher: Alt 松开（非 Alt+Tab 会话，忽略）");
                }
            }
            Message::ModsChanged(mods) => {
                // 修饰键状态**只记录，不提交**：实测会整批迟到（按住全程 alt=false、
                // 松手那一刻才冒出来），拿它提交会把按住慢挑误判成松手（面板闪没）。
                // ALT 证实按着时把兜底提交作废
                self.kb_alive = true;
                let now = mods.alt();
                if now && !self.mods_alt {
                    self.pending_commit = None;
                }
                self.mods_alt = now;
            }
            Message::Activate(win) => return self.activate(&win),
            // 其余是 to_exwlshell_message 生成的 layer-shell 动作：运行时截下转成动作了，
            // 到不了这里
            _ => {}
        }
        Task::none()
    }

    fn view(&self, window: iced::window::Id) -> Element<'_, Message> {
        // 收掉中 / 不是我们的表面：画空（进程常驻，大部分时候表面根本不存在）
        if self.hidden || Some(window) != self.surface {
            return space::vertical().width(Length::Fill).height(Length::Fill).into();
        }
        let search = row![
            glyph(Glyph::Search, 20.0, if self.query.is_empty() { TEXT_TERTIARY } else { antdock::style::ACCENT }),
            text_input("切换窗口…", &self.query)
                .id(INPUT_ID.clone())
                .on_input(Message::QueryChanged)
                .size(SIZE_DISPLAY)
                .width(Length::Fill)
                .style(|_t, _s| text_input::Style {
                    background: Background::Color(Color::TRANSPARENT),
                    border: Border::default(),
                    icon: TEXT_TERTIARY,
                    value: TEXT_PRIMARY,
                    placeholder: TEXT_TERTIARY,
                    selection: SELECTED,
                }),
        ]
        .spacing(12)
        .padding([0, 20])
        .height(Length::Fixed(64.0))
        .align_y(iced::Alignment::Center)
        .width(Length::Fill);

        let list = self.filtered();
        let mut rows: Vec<Element<'_, Message>> = Vec::new();
        let status = |s: String| -> Element<'_, Message> {
            text(s).size(SIZE_CAPTION).color(TEXT_TERTIARY).into()
        };
        if let Some(err) = &self.error {
            let failed = text(format!("读取窗口列表失败：{err}")).size(SIZE_CAPTION).color(antdock::style::DANGER);
            rows.push(failed.into());
        } else if !self.loaded {
            rows.push(status(String::from("正在读取窗口…")));
        } else if list.is_empty() {
            let empty = if self.query.is_empty() { "没有打开的窗口" } else { "没有匹配的窗口" };
            rows.push(status(String::from(empty)));
        }
        for (i, w) in list.iter().enumerate() {
            let label = if w.title.is_empty() { w.app_id.clone() } else { w.title.clone() };
            let label = if label.chars().count() > 60 {
                let t: String = label.chars().take(60).collect();
                format!("{t}…")
            } else {
                label
            };
            let is_selected = i == self.selected;
            let mut line = row![
                icon(
                    self.icons.icon(&[w.app_id.as_str(), w.app_name.as_str()]).as_deref(),
                    &label,
                    32.0,
                ),
                text(label).size(SIZE_BODY),
            ]
            .spacing(12)
            // 按钮不居中子控件：行自己撑满按钮的高度，align_y 才有居中的余地
            .height(Length::Fill)
            .align_y(iced::Alignment::Center);
            line = line.push(space::horizontal());
            line = line.push(text("窗口").size(SIZE_CAPTION).color(TEXT_TERTIARY));
            if is_selected {
                // 选中的行多一枚回车提示（设计稿的 Active 状态）
                line = line.push(kbd_chip("↵"));
            }
            rows.push(
                button(line)
                    .on_press(Message::Activate(w.clone()))
                    .style(move |_t, s| list_row(is_selected, s == button::Status::Hovered))
                    .width(Length::Fill)
                    .height(Length::Fixed(52.0))
                    .padding([0, 12])
                    .into(),
            );
        }

        let hint = |s: &'static str| text(s).size(SIZE_CAPTION).color(TEXT_TERTIARY);
        let footer = row![
            kbd_chip("↑↓"),
            hint("选择"),
            kbd_chip("↵"),
            hint("切换"),
            kbd_chip("Esc"),
            hint("关闭"),
            space::horizontal(),
            text(format!("{} 个窗口", list.len())).size(SIZE_CAPTION).color(TEXT_TERTIARY),
        ]
        .padding([0, 20])
        .height(Length::Fixed(44.0))
        .spacing(8)
        .align_y(iced::Alignment::Center)
        .width(Length::Fill);

        // 表面透明：外面一圈是投影带，圆角面板由这层 container 画
        let panel = container(
            column![search, hairline(), scrollable(column(rows).padding([8, 12]).spacing(4)).height(Length::Fill), hairline(), footer]
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_t| panel(BG_PANEL, panel_radii(self.cfg.pos)));
        container(panel)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(config::panel_view_padding(&self.cfg))
            .into()
    }

    /// 表面本身透明，面板底色由 view 里的 container 画
    fn style(_s: &Switcher, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: TEXT_PRIMARY }
    }
}

fn main() -> Result<(), iced_exwlshell::Error> {
    // 先装信号处理：装上之前来的信号会按默认行为杀掉进程（SIGWINCH 类默认忽略的除外）
    let toggle = Arc::new(Mutex::new(antdock::toggle::install_listener()));
    antdock::logging::init();
    tracing::info!("switcher: 启动");
    // 单实例保护：已有实例存活 → 新实例直接退出（正常情况下 Dock 是唯一的拉起方）
    if !antdock::instance::claim("antdock-switcher") {
        return Ok(());
    }

    let backend = detect();
    let panel_cfg = Config::load().switcher;
    // 常驻布局：启动就把表面建出来（收起在屏幕外 + 键盘不抢，OnDemand），呼出/收起
    // 只是改锚挪 margin + 抓/放键盘——销毁重建一次 ~400ms 的 GL 初始化，按住 Alt+Tab
    // 等不起（2026-12-11 实测：面板迟到、松手闪没）。收不起来的布局退回后台启动
    let resident_hidden = config::panel_hidden_anchor_margin(&panel_cfg);
    let (_, size) = config::panel_surface(&panel_cfg);
    let resident = resident_hidden.is_some();
    let (boot_anchor, boot_margin) = resident_hidden.clone().map(|(a, m)| (a, m)).unwrap_or_else(|| {
        // 非常驻布局 Background 启动不建表面，几何随便给（用展示几何占位）
        (config::panel_surface(&panel_cfg).0, Margin::default())
    });
    tracing::info!(
        "switcher: 常驻表面 = {resident}（{}）",
        if resident { "启动即建，收在屏幕外" } else { "呼出时建" }
    );
    let icons = Arc::new(WinIcons::scan());
    let snapshots = match backend {
        Backend::Hyprland => hypr::spawn_collector(),
        Backend::Kde => kde::spawn_collector(),
    };
    let snapshots = Arc::new(Mutex::new(Inbox::new(snapshots)));
    daemon(
        move || {
            // layer 动作的转发流随应用启动一起交出去，之后一直活着（见 antdock::ordered）
            let (actions, forward) = antdock::ordered::channel();
            (
                Switcher {
                    backend,
                    cfg: panel_cfg.clone(),
                    wins: Vec::new(),
                    active_key: None,
                    loaded: false,
                    error: None,
                    icons: icons.clone(),
                    query: String::new(),
                    selected: 0,
                    selected_key: None,
                    snapshots: snapshots.clone(),
                    surface: None,
                    hidden: true,
                    toggle: toggle.clone(),
                    pending_commit: None,
                    commit_stamp: 0,
                    mods_alt: false,
                    kb_alive: false,
                    born: std::time::Instant::now(),
                    alt_tab_open: false,
                    epoch: 0,
                    actions: actions.clone(),
                    pending_activate: None,
                    retired: None,
                },
                forward,
            )
        },
        Switcher::namespace,
        Switcher::update,
        Switcher::view,
    )
    .style(Switcher::style)
    .subscription(Switcher::subscription)
    .wl_settings(ExWlSettings {
        layer_settings: LayerShellSettings {
            start_mode: if resident { StartMode::Active } else { StartMode::Background },
            size,
            anchor: boot_anchor,
            exclusive_zone: 0,
            layer: Layer::Overlay,
            // 收起状态不抢键盘（抢了会把所有窗口的输入截走）；呼出时切 Exclusive
            keyboard_interactivity: if resident {
                KeyboardInteractivity::OnDemand
            } else {
                KeyboardInteractivity::None
            },
            margin: boot_margin,
            ..Default::default()
        },
        ..Default::default()
    })
    .on_new_shell(|info: iced_exwlshell::shell::ShellInfo| Some(Message::Surface(info.window)))
    .run()
}

#[cfg(test)]
mod tests {
    use super::{SwitchWin, alt_tab_start, locate, next_row, prev_row};

    fn win(key: &str) -> SwitchWin {
        SwitchWin { key: key.into(), app_id: String::new(), app_name: String::new(), title: String::new() }
    }

    #[test]
    fn selection_follows_the_window_not_the_row() {
        // 选中的是第二行（b）；一个新窗口排到最前面后 b 变成第三行，选中项要跟过去
        let grown = [win("new"), win("a"), win("b"), win("c")];
        assert_eq!(locate(&grown, 1, Some("b")), 2);
        // 选中的窗口关掉了：留在原来的行号上
        let shrunk = [win("a"), win("c")];
        assert_eq!(locate(&shrunk, 1, Some("b")), 1);
        // 原来的行号也没了：退到最后一行
        assert_eq!(locate(&[win("a")], 2, Some("b")), 0);
        // 还没选过（刚改了过滤词）：第一行；空列表不出界
        assert_eq!(locate(&grown, 3, None), 0);
        assert_eq!(locate(&[], 3, Some("b")), 0);
    }

    #[test]
    fn alt_tab_starts_after_the_active_window() {
        let list = [win("a"), win("b"), win("c")];
        // 焦点在第一条：初始指向第二条（经典 Alt+Tab 的「切到上一个用过的窗口」）
        assert_eq!(alt_tab_start(&list, Some("a")), 1);
        // 焦点在最后一条：回绕到第一条
        assert_eq!(alt_tab_start(&list, Some("c")), 0);
        // 焦点不在列表里（关了 / 没探测到）：第一条
        assert_eq!(alt_tab_start(&list, Some("gone")), 0);
        assert_eq!(alt_tab_start(&list, None), 0);
        // 空列表不出界
        assert_eq!(alt_tab_start(&[], Some("a")), 0);
    }

    #[test]
    fn rows_cycle_instead_of_clamping() {
        assert_eq!(next_row(0, 3), 1);
        assert_eq!(next_row(2, 3), 0); // 尾部回绕
        assert_eq!(prev_row(0, 3), 2); // 头部回绕
        assert_eq!(prev_row(1, 3), 0);
        // 空列表不出界
        assert_eq!(next_row(0, 0), 0);
        assert_eq!(prev_row(0, 0), 0);
    }
}
