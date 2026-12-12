//! antdock 启动器（**常驻进程**）：键盘独占的搜索面板，默认靠上占满 340px。
//!
//! Dock 启动时把本进程拉起来一次，之后常驻后台：快捷键只让 Dock 对它发 `SIGUSR1`
//! （见 antdock::toggle），面板自己建/关 layer 表面来完成显示/隐藏——弹出不用再
//! 付每次拉起进程的 ~1s iced 初始化。Esc 或启动应用后隐藏表面（进程留着）。
//! 位置/宽度/高度取自配置文件的 `[runner]` 段（见 antdock::config），每次呼出时读取；
//! 应用索引在呼出时于后台线程重扫，不挡显示。
//!
//! 输入即过滤，↑↓ 选择、回车打开选中的那一项（和切换器一个交互）。

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use iced::widget::{button, column, container, row, scrollable, space, text, text_input};
use iced::{Background, Border, Color, Element, Length, Subscription, Task};
use iced_exwlshell::daemon;
use iced_exwlshell::reexport::{
    KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption,
};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_exwlshell_message;

use antdock::apps::{self, DesktopApp};
use antdock::config::{self, Config, PanelConfig};
use antdock::style::{
    app_icon, glyph, hairline, kbd_chip, list_row, panel, panel_radii, text_style, Glyph, BG_PANEL, SELECTED,
    SIZE_BODY, SIZE_CAPTION, SIZE_DISPLAY, TEXT_PRIMARY, TEXT_SECONDARY, TEXT_TERTIARY,
};

fn main() -> Result<(), iced_exwlshell::Error> {
    // 先装 SIGUSR1 处理：装上之前来的信号会按默认行为杀掉进程
    let toggle = Arc::new(Mutex::new(antdock::toggle::install_listener()));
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

struct Launcher {
    /// 面板几何（表面比面板大一圈投影带，圆角也按位置定，见 view）
    cfg: PanelConfig,
    apps: Vec<DesktopApp>,
    query: String,
    /// 选中的行号（↑↓ 选择，回车打开）
    selected: usize,
    /// 面板表面（None = 隐藏中；常驻进程按需建/关，见 `show` / `hide`）
    surface: Option<iced::window::Id>,
    /// 关闭已请求、Closed 事件没到：期间视图画空
    closing: bool,
    /// Dock 的 SIGUSR1（呼出/隐藏切换）
    toggle: Arc<Mutex<Receiver<u8>>>,
    /// 后台重扫应用索引的接收端（呼出时触发一次，见 `show`）
    rescan: Arc<Mutex<Receiver<Vec<DesktopApp>>>>,
    rescan_tx: Sender<Vec<DesktopApp>>,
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
    Launch(DesktopApp),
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
                query: String::new(),
                selected: 0,
                surface: None,
                closing: false,
                toggle,
                rescan,
                rescan_tx,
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
            // 面板显示着才需要节拍（重新聚焦，防焦点丢失）；隐藏时零开销
            if self.surface.is_some() {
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
                })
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

    fn matched(&self) -> Vec<&DesktopApp> {
        let q = self.query.to_lowercase();
        self.apps.iter().filter(|a| apps::matches(a, &q)).take(12).collect()
    }

    /// 回车：打开选中的那一项（没有选择时是第一项；空查询什么都不做）
    fn submit(&self) -> Message {
        if self.query.is_empty() {
            return Message::Tick;
        }
        self.matched()
            .get(self.selected)
            .map(|a| Message::Launch(DesktopApp::clone(a)))
            .unwrap_or(Message::Tick)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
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
                    eprintln!("launcher: 面板已隐藏");
                }
            }
            Message::Rescan(apps) => self.apps = apps,
            Message::QueryChanged(q) => {
                self.query = q;
                self.selected = 0;
            }
            Message::Launch(app) => {
                // spawn 会等几毫秒，等 systemd 把应用挪进它自己的scope；面板随即隐藏（进程留着）
                if let Err(e) = antdock::launch::spawn(&app.id, &app.exec) {
                    eprintln!("launcher: 启动 {} 失败：{e}", app.name);
                }
                return self.hide();
            }
            Message::KeyPressed(key) => {
                let n = self.matched().len();
                match key {
                    iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape) => return self.hide(),
                    iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowDown) if n > 0 => {
                        self.selected = (self.selected + 1).min(n - 1);
                    }
                    iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowUp) => {
                        self.selected = self.selected.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            Message::Tick => {
                // 后台重扫的应用索引到了就换上
                if let Ok(rx) = self.rescan.lock() {
                    while let Ok(apps) = rx.try_recv() {
                        self.apps = apps;
                    }
                }
                // 重新聚焦（防止启动早期焦点丢失）
                return iced::widget::operation::focus(INPUT_ID.clone());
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
        let results = self.matched();
        let selected = self.selected.min(results.len().saturating_sub(1));
        let typing = !self.query.is_empty();

        // 搜索行：前导的字形在输入时变琥珀色（设计稿的 Typing 状态）
        let search = row![
            glyph(Glyph::Search, 20.0, if typing { antdock::style::ACCENT } else { TEXT_TERTIARY }),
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
        let list: Element<'_, Message> = if results.is_empty() {
            let (title, detail) = if typing {
                ("没有匹配的应用", format!("没有找到 “{}” · 换个关键词试试，或按 Esc 关闭", self.query))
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
            let mut rows: Vec<Element<'_, Message>> = Vec::new();
            for (i, app) in results.iter().enumerate() {
                let is_selected = i == selected;
                let mut line = row![app_icon(app, 32.0), text(&app.name).size(SIZE_BODY)]
                    .spacing(12)
                    // 按钮不居中子控件：行自己撑满按钮的高度，align_y 才有居中的余地
                    .height(Length::Fill)
                    .align_y(iced::Alignment::Center);
                line = line.push(space::horizontal());
                line = line.push(text("应用").size(SIZE_CAPTION).color(TEXT_TERTIARY));
                if is_selected {
                    // 选中的行多一枚回车提示（设计稿的 Active 状态）
                    line = line.push(kbd_chip("↵"));
                }
                rows.push(
                    button(line)
                        .on_press(Message::Launch(DesktopApp::clone(app)))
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
            text(format!("{} 个结果", results.len())).size(SIZE_CAPTION).color(TEXT_TERTIARY),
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

    /// 表面本身透明，面板底色由 view 里的 container 画
    fn style(_l: &Launcher, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: TEXT_PRIMARY }
    }
}
