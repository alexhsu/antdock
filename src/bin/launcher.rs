//! antdock 启动器（**常驻进程**）：键盘独占的搜索面板，默认靠上占满 340px。
//!
//! Dock 启动时把本进程拉起来一次，之后常驻后台：快捷键只让 Dock 对它发 `SIGUSR1`
//! （见 antdock::toggle），面板自己建/关 layer 表面来完成显示/隐藏——弹出不用再
//! 付每次拉起进程的 ~1s iced 初始化。Esc 或启动应用后隐藏表面（进程留着）。
//! 位置/宽度/高度取自配置文件的 `[runner]` 段（见 antdock::config），每次呼出时读取；
//! 应用索引在呼出时于后台线程重扫，不挡显示。
//!
//! 输入即过滤，↑↓ 选择、回车打开选中的那一项（和切换器一个交互）。
//!
//! 列表里除了应用还有 Lua 插件交回的东西（见 antdock::plugin）：输入框下面直接给出的
//! 答案（算式的结果，回车复制）、插件的结果行（带命令的直接执行，不带的回调插件）。
//! 插件各占一个线程，这边只发请求、收答复——应用是现成的所以先列出来，插件的答复
//! 到了就插进去（见 `antdock::plugin::panel`）。

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Background, Border, Color, Element, Length, Subscription, Task};
use iced_exwlshell::daemon;
use iced_exwlshell::reexport::{
    KeyboardInteractivity, Layer, NewLayerShellSettings, OutputOption,
};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_exwlshell_message;

use antdock::apps::{self, DesktopApp, WinIcons};
use antdock::config::{self, Config, PanelConfig};
use antdock::plugin::panel::{Item, ItemKey};
use antdock::plugin;
use antdock::style::{
    app_icon, glyph, hairline, icon, kbd_chip, list_row, panel, panel_radii, tile, Glyph, ACCENT,
    BG_PANEL, DANGER, SELECTED, SIZE_BODY, SIZE_CAPTION, SIZE_DISPLAY, SIZE_LABEL, TEXT_PRIMARY, TEXT_SECONDARY,
    TEXT_TERTIARY,
};

fn main() -> Result<(), iced_exwlshell::Error> {
    // 先装 SIGUSR1 处理：装上之前来的信号会按默认行为杀掉进程
    let toggle = Arc::new(Mutex::new(antdock::toggle::install_listener()));
    antdock::logging::init();
    let (rescan_tx, rescan_rx) = std::sync::mpsc::channel();
    let rescan_rx = Arc::new(Mutex::new(rescan_rx));
    let panel_cfg = Config::load().runner;
    daemon(
        move || {
            Launcher::new(panel_cfg.clone(), toggle.clone(), rescan_tx.clone(), rescan_rx.clone())
        },
        Launcher::namespace,
        Launcher::update,
        Launcher::view,
    )
    .style(Launcher::style)
    .subscription(Launcher::subscription)
    // 后台启动：不建初始表面（常驻进程，呼出时才建，见 `show`）
    .wl_settings(ExWlSettings {
        layer_settings: LayerShellSettings { start_mode: StartMode::Background, ..Default::default() },
        ..Default::default()
    })
    .on_new_shell(|info: iced_exwlshell::shell::ShellInfo| Some(Message::Surface(info.window)))
    .run()
}

/// 列表里图标位的边长（应用图标、插件图标都是这个数）
const ROW_ICON: f32 = 32.0;

struct Launcher {
    /// 面板几何（表面比面板大一圈投影带，圆角也按位置定，见 view）
    cfg: PanelConfig,
    apps: Vec<DesktopApp>,
    /// 插件结果行写的是主题图标名时，按它到图标主题里去找（带缓存）
    win_icons: WinIcons,
    query: String,
    /// 选中的行号（↑↓ 选择，回车打开）
    selected: usize,
    /// 选中的是哪一行：结果陆续到了，行的位置会变，记着它才跟得住（见 `cursor`）
    selected_key: Option<ItemKey>,
    /// 面板表面（None = 隐藏中；常驻进程按需建/关，见 `show` / `hide`）
    surface: Option<iced::window::Id>,
    /// 关闭已请求、Closed 事件没到：期间视图画空
    closing: bool,
    /// Dock 的 SIGUSR1（呼出/隐藏切换）
    toggle: Arc<Mutex<Receiver<u8>>>,
    /// 后台重扫应用索引的接收端（呼出时触发一次，见 `show`）
    rescan: Arc<Mutex<Receiver<Vec<DesktopApp>>>>,
    rescan_tx: Sender<Vec<DesktopApp>>,
    /// 插件：在跑的有哪些、这次查询各自答了什么
    plugins: plugin::panel::Panel,
    /// 面板上此刻的行（答案、插件的结果、应用）。每次 update 之后重算一遍存在这儿：
    /// 画界面时各行借用的是这里的数据，不是哪个函数里的临时变量
    items: Vec<Item>,
    /// 直接答案回车时出错的原因（比如系统里没有 wl-copy）：写在答案那一行
    answer_error: Option<String>,
}

static INPUT_ID: std::sync::LazyLock<iced::widget::Id> =
    std::sync::LazyLock::new(|| iced::widget::Id::new("launcher-input"));

#[to_exwlshell_message]
#[derive(Debug, Clone)]
enum Message {
    /// Dock 的 SIGUSR1（呼出/隐藏切换）
    Toggle,
    /// 运行时建好了面板表面（见 `show`）
    Surface(iced::window::Id),
    /// 表面被收掉了（隐藏完成）
    WindowClosed(iced::window::Id),
    /// 后台重扫出的应用索引
    Rescan(Vec<DesktopApp>),
    QueryChanged(String),
    /// 选中了一项（回车或点了它）：应用、插件的答案、插件的结果行
    Pick(Item),
    /// 插件的答复通道里有东西了（订阅流轮到的）
    PluginReply,
    KeyPressed(iced::keyboard::Key),
    Tick,
}

/// 控制信号的轮询流：信号线程把字节转进 mpsc，这里 25ms 一拍取出来（呼出延迟的上限）。
/// launcher 只认开关（b't'），Alt+Tab 那对指令是 switcher 的事
fn toggle_stream(rx: Arc<Mutex<Receiver<u8>>>) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(8, async move |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(25)).await;
            let hit = rx
                .lock()
                .map(|rx| {
                    let mut hit = false;
                    while let Ok(b't') = rx.try_recv() {
                        hit = true;
                    }
                    hit
                })
                .unwrap_or(false);
            if hit {
                let _ = output.try_send(Message::Toggle);
            }
        }
    })
}

/// 插件答复的信号灯轮询流（25ms 一拍，和控制信号同一个办法）：灯亮了（有新答复）就发一个
/// 消息，答复本身还是等 `update` 来取（`settle_plugins`）。这里**只看灯、不碰答复通道**——
/// 标准库的通道没有「偷看」，伸进去就等于把答复取走，第一版就这么把插件的答复吃掉了
fn plugin_stream(notify: plugin::Notify) -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(8, async move |mut output| {
        let mut seen = 0;
        loop {
            futures_timer::Delay::new(std::time::Duration::from_millis(25)).await;
            notify.notice(&mut seen, || output.try_send(Message::PluginReply).is_ok());
        }
    })
}

impl Launcher {
    fn new(
        cfg: PanelConfig,
        toggle: Arc<Mutex<Receiver<u8>>>,
        rescan_tx: Sender<Vec<DesktopApp>>,
        rescan: Arc<Mutex<Receiver<Vec<DesktopApp>>>>,
    ) -> (Self, Task<Message>) {
        (
            Self {
                cfg,
                apps: apps::scan(),
                win_icons: WinIcons::scan(),
                query: String::new(),
                selected: 0,
                selected_key: None,
                surface: None,
                closing: false,
                toggle,
                rescan,
                rescan_tx,
                // 现在就把插件加载起来（加载在各插件自己的线程上）：第一次呼出时它们已经就绪
                plugins: plugin::panel::Panel::new(),
                items: Vec::new(),
                answer_error: None,
            },
            Task::none(),
        )
    }

    fn namespace() -> String {
        String::from("antdock-launcher")
    }

    /// 呼出：每次读一遍配置（位置/尺寸改了立刻生效）、重置输入，后台重扫应用索引，
    /// 然后建 layer 表面（常驻进程第一次呼出才建，之后就是建/关循环）
    fn show(&mut self) -> Task<Message> {
        self.cfg = Config::load().runner;
        let (anchor, size) = config::panel_surface(&self.cfg);
        self.query.clear();
        self.selected = 0;
        self.selected_key = None;
        self.answer_error = None;
        // 面板藏着的时候装进来的、改过的插件，这次呼出就用上
        self.plugins.sync();
        let id = iced::window::Id::unique();
        self.surface = Some(id);
        self.closing = false;
        let tx = self.rescan_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(apps::scan());
        });
        Task::done(Message::NewLayerShell {
            settings: NewLayerShellSettings {
                size,
                layer: Layer::Overlay,
                anchor,
                // 不抢占 Dock 的独占区
                exclusive_zone: Some(0),
                margin: None,
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
                // Dock 的表面在哪个屏上，面板也去哪个屏
                output_option: OutputOption::LastOutput,
                events_transparent: false,
                namespace: Some(String::from("antdock-launcher")),
                ..Default::default()
            },
            id,
        })
    }

    /// 隐藏：把表面收掉（Closed 事件来了才算收完，见 `Message::WindowClosed`）。
    /// 进程常驻，下次呼出再建
    fn hide(&mut self) -> Task<Message> {
        match self.surface {
            Some(id) if !self.closing => {
                self.closing = true;
                iced::window::close(id)
            }
            _ => Task::none(),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            // Esc 立即响应靠键盘事件；listen_with 不做过滤（搜索框会捕获键盘导致
            // listen() 收不到）
            iced::event::listen_with(|event, _status, _window| match event {
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, .. }) => {
                    Some(Message::KeyPressed(key))
                }
                _ => None,
            }),
            // 面板显示着才需要节拍（重新聚焦，防焦点丢失）和插件答复的信号灯；隐藏时零开销
            if self.surface.is_some() {
                Subscription::batch([
                    Subscription::run(|| {
                        iced::stream::channel(
                            8,
                            async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
                                loop {
                                    futures_timer::Delay::new(std::time::Duration::from_millis(250)).await;
                                    let _ = output.try_send(Message::Tick);
                                }
                            },
                        )
                    }),
                    Subscription::run_with(self.plugins.notify(), |notify| plugin_stream(notify.clone())),
                ])
            } else {
                Subscription::none()
            },
            // 弹出菜单被合成器收掉时靠这个知道它没了
            iced::window::close_events().map(Message::WindowClosed),
            // Dock 发来的控制信号（launcher 只认开关）
            Subscription::run_with(
                antdock::toggle::ToggleRx(self.toggle.clone()),
                |rx| toggle_stream(rx.0.clone()),
            ),
        ])
    }

    /// 面板上此刻的行：答案、插件的结果、应用（见 `antdock::plugin::panel::Panel::items`）
    fn items(&self) -> &[Item] {
        &self.items
    }

    /// 选中项的行号：记着的那一行还在就跟着它，不在就停在原来的行号上
    fn cursor(&self, items: &[Item]) -> usize {
        plugin::panel::cursor(items, self.selected, self.selected_key.as_ref())
    }

    /// 回车：对选中的那一项（没选过就是第一项）执行它的动作；空查询什么都不做
    fn submit(&self) -> Message {
        if self.query.is_empty() {
            return Message::Tick;
        }
        let items = self.items();
        items.get(self.cursor(items)).map(|item| Message::Pick(item.clone())).unwrap_or(Message::Tick)
    }

    /// 插件那边的事：答复收进来；插件说「关掉面板」（回车之后）就关
    fn settle_plugins(&mut self) -> Task<Message> {
        for decision in self.plugins.drain(Instant::now()) {
            if decision.close {
                return self.hide();
            }
        }
        Task::none()
    }

    /// 对一项执行它的动作：应用就启动；答案就复制（然后关面板）；结果行带命令的
    /// 直接执行，不带的交给插件处理（面板关不关等它答复）
    fn pick(&mut self, item: Item) -> Task<Message> {
        match item {
            Item::App(app) => {
                // spawn 会等几毫秒，等 systemd 把应用挪进它自己的scope；面板随即隐藏（进程留着）
                if let Err(e) = antdock::launch::spawn(&app.id, &app.exec) {
                    tracing::error!("launcher: 启动 {} 失败：{e}", app.name);
                }
                return self.hide();
            }
            Item::Answer { answer, .. } => {
                if let Some(text) = &answer.copy {
                    if let Err(e) = antdock::clipboard::copy(text) {
                        // 复制不了（多半是系统里没装 wl-copy）：面板留着，把原因写在答案那一行
                        self.answer_error = Some(e);
                        return Task::none();
                    }
                }
                return self.hide();
            }
            Item::Row { plugin, row } => {
                if let Some(command) = row.command {
                    if let Err(e) = antdock::launch::spawn(&format!("antdock-plugin-{plugin}"), &command) {
                        tracing::warn!("launcher: 插件 {plugin} 的命令没能启动：{e}");
                    }
                    return self.hide();
                }
                self.plugins.activate(&plugin, &row.id);
            }
        }
        Task::none()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        // 这一下有没有改到行（输入变了、插件的答复到了、应用索引换了）都重算：反正很便宜
        self.items = self.plugins.items(&self.apps);
        task
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Toggle => {
                if self.surface.is_none() {
                    return self.show();
                }
                return self.hide();
            }
            Message::Surface(id) => {
                // 我们建的那个表面登记好了：立刻抓键盘焦点
                if self.surface == Some(id) && !self.closing {
                    return iced::widget::operation::focus(INPUT_ID.clone());
                }
            }
            Message::WindowClosed(id) => {
                if self.surface == Some(id) {
                    self.surface = None;
                    self.closing = false;
                    tracing::info!("launcher: 面板已隐藏");
                }
            }
            Message::Rescan(apps) => self.apps = apps,
            Message::QueryChanged(q) => {
                self.query = q;
                self.selected = 0;
                self.selected_key = None;
                self.answer_error = None;
                self.plugins.ask(&self.query);
            }
            Message::PluginReply => return self.settle_plugins(),
            Message::Pick(item) => return self.pick(item),
            Message::KeyPressed(key) => {
                // 先算出现在的位置、放开对行的借用，再改选中的那一行
                let (n, at) = {
                    let items = self.items();
                    (items.len(), self.cursor(items))
                };
                use iced::keyboard::key::Named;
                let move_to = match key {
                    iced::keyboard::Key::Named(Named::Escape) => return self.hide(),
                    iced::keyboard::Key::Named(Named::ArrowDown) if n > 0 => Some((at + 1).min(n - 1)),
                    iced::keyboard::Key::Named(Named::ArrowUp) => Some(at.saturating_sub(1)),
                    _ => None,
                };
                if let Some(selected) = move_to {
                    self.selected = selected;
                    self.selected_key = self.items.get(selected).map(Item::key);
                }
            }
            Message::Tick => {
                // 后台重扫的应用索引到了就换上
                if let Ok(rx) = self.rescan.lock() {
                    while let Ok(apps) = rx.try_recv() {
                        self.apps = apps;
                    }
                }
                // 开关拨了、插件文件改了、出错记录被清了：该跑的插件对一遍
                self.plugins.sync();
                let settled = self.settle_plugins();
                // 重新聚焦（防止启动早期焦点丢失）
                return Task::batch([settled, iced::widget::operation::focus(INPUT_ID.clone())]);
            }
            // 其余是 to_exwlshell_message 生成的 layer-shell 动作：运行时截下转成动作了，
            // 到不了这里
            _ => {}
        }
        Task::none()
    }

    fn view(&self, window: iced::window::Id) -> Element<'_, Message> {
        // 收掉中 / 不是我们的表面：画空（进程常驻，大部分时候表面根本不存在）
        if self.closing || Some(window) != self.surface {
            return space::vertical().width(Length::Fill).height(Length::Fill).into();
        }
        let items = &self.items;
        let selected = self.cursor(items);
        let typing = !self.query.is_empty();

        // 搜索行：前导的字形在输入时变琥珀色（设计稿的 Typing 状态）
        let search = row![
            glyph(Glyph::Search, 20.0, if typing { ACCENT } else { TEXT_TERTIARY }),
            text_input("搜索应用…", &self.query)
                .id(INPUT_ID.clone())
                .on_input(Message::QueryChanged)
                .on_submit(self.submit())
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

        // 结果列表；没输入或没结果时给出下一步提示
        let list: Element<'_, Message> = if items.is_empty() {
            let (title, detail) = if typing {
                ("没有匹配的结果", format!("没有找到 “{}” · 换个关键词试试，或按 Esc 关闭", self.query))
            } else {
                ("没有找到应用", String::from("应用的索引是空的，过一会再试"))
            };
            container(column![
                container(glyph(Glyph::Search, 28.0, TEXT_SECONDARY))
                    .width(Length::Fixed(64.0))
                    .height(Length::Fixed(64.0))
                    .align_x(iced::Alignment::Center)
                    .align_y(iced::Alignment::Center)
                    .style(|_t| container::Style {
                        background: Some(Background::Color(antdock::style::RAISED)),
                        border: Border { radius: 32.0.into(), ..Border::default() },
                        ..container::Style::default()
                    }),
                text(title).size(SIZE_BODY).color(TEXT_SECONDARY),
                text(detail).size(SIZE_CAPTION).color(TEXT_TERTIARY),
            ].spacing(12))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::Alignment::Center)
            .align_y(iced::Alignment::Center)
            .into()
        } else {
            let hint = |s: String| -> Element<'_, Message> { text(s).size(SIZE_CAPTION).color(TEXT_TERTIARY).into() };
            let mut rows: Vec<Element<'_, Message>> = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let is_selected = i == selected;
                // 左边是图标位和文字，右边推到底：说明文字，选中时再一枚回车提示（设计稿的 Active 状态）
                let mut line = row![]
                    .spacing(12)
                    // 按钮不居中子控件：行自己撑满按钮的高度，align_y 才有居中的余地
                    .height(Length::Fill)
                    .align_y(iced::Alignment::Center);
                match item {
                    Item::App(app) => {
                        line = line.push(app_icon(app, ROW_ICON)).push(text(app.name.as_str()).size(SIZE_BODY));
                        line = line.push(space::horizontal()).push(hint(String::from("应用")));
                    }
                    Item::Answer { plugin, answer } => {
                        line = line
                            .push(tile(text("=").size(SIZE_BODY).color(ACCENT).into(), ROW_ICON))
                            .push(text(answer.text.as_str()).size(SIZE_DISPLAY).color(TEXT_PRIMARY));
                        let note = match (&answer.copy, &self.answer_error) {
                            (_, Some(err)) => text(err.as_str()).size(SIZE_CAPTION).color(DANGER).into(),
                            (Some(_), None) => hint(String::from("回车复制")),
                            (None, None) => hint(self.plugins.name_of(plugin).to_string()),
                        };
                        line = line.push(space::horizontal()).push(note);
                    }
                    Item::Row { plugin, row } => {
                        let mut words = column![text(row.title.as_str()).size(SIZE_BODY)].spacing(2);
                        if let Some(subtitle) = &row.subtitle {
                            words = words.push(text(subtitle.as_str()).size(SIZE_CAPTION).color(TEXT_TERTIARY));
                        }
                        line = line.push(self.row_icon(&row.icon, &row.title)).push(words);
                        line = line.push(space::horizontal()).push(hint(self.plugins.name_of(plugin).to_string()));
                    }
                }
                if is_selected {
                    line = line.push(kbd_chip("↵"));
                }
                rows.push(
                    button(line)
                        .on_press(Message::Pick(item.clone()))
                        .style(move |_t, status| list_row(is_selected, status == button::Status::Hovered))
                        .width(Length::Fill)
                        .height(Length::Fixed(52.0))
                        .padding([0, 12])
                        .into(),
                );
            }
            scrollable(column(rows).padding([8, 12]).spacing(4)).height(Length::Fill).into()
        };

        let hint = |s: &'static str| text(s).size(SIZE_CAPTION).color(TEXT_TERTIARY);
        let footer = row![
            kbd_chip("↑↓"),
            hint("选择"),
            kbd_chip("↵"),
            hint("打开"),
            kbd_chip("Esc"),
            hint("关闭"),
            space::horizontal(),
            text(format!("{} 个结果", items.len())).size(SIZE_CAPTION).color(TEXT_TERTIARY),
        ]
        .padding([0, 20])
        .height(Length::Fixed(44.0))
        .spacing(8)
        .align_y(iced::Alignment::Center)
        .width(Length::Fill);

        // 表面透明：外面一圈是投影带，圆角面板由这层 container 画
        let panel = container(column![search, hairline(), list, hairline(), footer].width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_t| panel(BG_PANEL, panel_radii(self.cfg.pos)));
        container(panel)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(config::panel_view_padding(&self.cfg))
            .into()
    }

    /// 插件结果行的图标位：插件给的一个字 / 主题图标 / 图片文件；没给就放标题的第一个字
    fn row_icon<'a>(&'a self, icon_spec: &'a Option<plugin::Icon>, title: &'a str) -> Element<'a, Message> {
        let letter = |color| tile(text(title.chars().next().unwrap_or('?')).size(SIZE_LABEL).color(color).into(), ROW_ICON);
        match icon_spec {
            Some(plugin::Icon::Text(t)) => tile(text(t.as_str()).size(SIZE_LABEL).color(TEXT_PRIMARY).into(), ROW_ICON),
            Some(plugin::Icon::Theme(name)) => {
                let path = self.win_icons.named(name);
                icon(path.as_deref(), title, ROW_ICON)
            }
            Some(plugin::Icon::File(path)) => icon(Some(path.as_path()), title, ROW_ICON),
            None => letter(TEXT_SECONDARY),
        }
    }

    /// 表面本身透明，面板底色由 view 里的 container 画
    fn style(_l: &Launcher, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: TEXT_PRIMARY }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 画一遍面板上的每一种行（答案、插件结果行的各种图标、应用），每一行都当一次选中项。
    /// 只保证搭视图不出 panic：真正的渲染得开面板才看得到
    #[test]
    fn the_view_builds_every_kind_of_row() {
        let root = std::env::temp_dir().join(format!("antdock-launcher-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("mine");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(plugin::MANIFEST), "name = \"我的\"\nkind = \"launcher\"\n").unwrap();
        std::fs::write(dir.join("main.lua"), "return { query = function(t)\n  if t == '= x' then return { answer = { text = '= 42', copy = '42' } } end\n  return {\n    { id = 'letter', title = '一个字当图标', icon = { text = '搜' } },\n    { id = 'theme', title = '主题图标', subtitle = '带说明', icon = { name = 'web-browser' } },\n    { id = 'none', title = '没有图标' },\n    { id = 'bare', title = '只写了一句', icon = 'web-browser' },\n    { id = 'file', title = '图片文件', icon = 'logo.png' },\n    { id = 'cmd', title = '带命令', command = 'echo hi' },\n  }\nend }\n").unwrap();
        let (rescan_tx, rescan_rx) = std::sync::mpsc::channel();
        let (mut launcher, _) = Launcher::new(
            Config::default().runner,
            Arc::new(Mutex::new(std::sync::mpsc::channel().1)),
            rescan_tx,
            Arc::new(Mutex::new(rescan_rx)),
        );
        let mine = plugin::Plugin {
            id: String::from("mine"),
            dir,
            builtin: false,
            manifest: Some(plugin::Manifest {
                name: String::from("我的"),
                version: String::new(),
                kind: plugin::Kind::Launcher,
                keyword: None,
                entry: String::from("main.lua"),
                icon: None,
                width: 96,
                timer_ms: 0,
            }),
            error: None,
        };
        launcher.plugins.reconcile(vec![mine], &[], &root);

        // 和真面板一个走法：插件线程拨信号灯 → 订阅流发 PluginReply → update 去取答复、重算行。
        // 订阅流只许看灯：第一版它自己去通道里「偷看」，把答复取走丢了，插件全被当成「没有响应」
        fn settle(launcher: &mut Launcher, notify: &plugin::Notify, seen: &mut u64) {
            let limit = Instant::now() + std::time::Duration::from_secs(10);
            while launcher.plugins.waiting() > 0 && Instant::now() < limit {
                notify.notice(seen, || {
                    let _ = launcher.update(Message::PluginReply);
                    true
                });
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        // 和 QueryChanged 一个做法：输入变了，选中项回到第一行
        fn ask(launcher: &mut Launcher, notify: &plugin::Notify, seen: &mut u64, text: &str) {
            launcher.query = text.to_string();
            launcher.selected = 0;
            launcher.selected_key = None;
            launcher.plugins.ask(text);
            settle(launcher, notify, seen);
        }
        let notify = launcher.plugins.notify();
        let mut seen = 0;
        let window = iced::window::Id::unique();
        launcher.surface = Some(window);
        let (py_full, py_initial) = apps::pinyin_index("app");
        let (py_name, py_name_i) = apps::pinyin_index("应用");
        launcher.apps = vec![DesktopApp {
            id: String::from("app"),
            name: String::from("应用"),
            exec: String::new(),
            icon: None,
            lower: String::from("app"),
            py_full,
            py_initial,
            py_name,
            py_name_i,
        }];

        ask(&mut launcher, &notify, &mut seen, "x");
        assert_eq!(launcher.items.len(), 6);
        // 行从少到多，每一行都当一次选中项：各搭一遍
        for count in 0..=launcher.items.len() {
            launcher.items.truncate(count);
            for selected in 0..count {
                launcher.selected = selected;
                launcher.selected_key = None;
                let _ = launcher.view(window);
            }
        }
        // 方向键在行之间走：选中的那一行跟着变，不越界
        ask(&mut launcher, &notify, &mut seen, "x");
        launcher.update(Message::KeyPressed(iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowDown)));
        assert_eq!(launcher.selected, 1);
        launcher.update(Message::KeyPressed(iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowUp)));
        launcher.update(Message::KeyPressed(iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowUp)));
        assert_eq!(launcher.selected, 0);
        let _ = launcher.view(window);

        ask(&mut launcher, &notify, &mut seen, "= x");
        assert!(matches!(launcher.items.first(), Some(Item::Answer { .. })));
        let _ = launcher.view(window);
        // 复制失败的原因写在答案那一行
        launcher.answer_error = Some(String::from("系统里没有 wl-copy"));
        let _ = launcher.view(window);

        // 隐藏中：视图是空的
        launcher.surface = None;
        let _ = launcher.view(window);
        let _ = std::fs::remove_dir_all(&root);
    }
}
