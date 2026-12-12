//! antdock 设置面板（独立进程 `antdock-config`）：Dock / 启动器 / 切换器 三页配置。
//!
//! 由 Dock 的齿轮按钮呼出，再点一次关闭（单实例，见 `antdock::instance`）。
//! 改动即写入配置文件（见 antdock::config）：Dock 轮询到变化后即时重排，
//! 启动器（runner）/切换器下次呼出时生效。Esc 或「关闭」退出。
//!
//! 面板是屏幕正中的普通 layer 表面（Top 层、键盘按需焦点），不独占键盘：
//! 面板开着时仍可照常使用其它窗口、呼出启动器试效果。
//!
//! 「位置」用一张小屏幕示意图点选（见 `picker_dock` / `picker_panel`），比四个文字按钮直观。

use iced::widget::{button, column, container, row, slider, space, text, Space, Stack};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Subscription, Task};
use iced_exwlshell::layershell::application;
use iced_exwlshell::reexport::{Anchor, KeyboardInteractivity, Layer, LayerSize};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;

use antdock::config::{
    Align, Config, DockConfig, Edge, PanelConfig, VPos, CENTER_SIZE_RANGE, PANEL_HEIGHT_RANGE,
    PANEL_WIDTH_RANGE, THICKNESS_RANGE,
};
use antdock::style::{
    app_button_style, clear_button_style, glyph, kbd_chip, panel, solid_border, ACCENT, ACTIVE, BG_CARD, DANGER,
    Glyph, HAIRLINE, HOVER, LINE_STRONG, SIZE_BODY, SIZE_CAPTION, SIZE_LABEL, SIZE_TITLE, TEXT_PRIMARY,
    TEXT_SECONDARY, TEXT_TERTIARY,
};

/// 面板表面宽度（逻辑像素），屏幕正中。高度不写死：按内容精算（见 `content_h`），
/// 换页签 / 增减设置行时运行时跟着变，和设计稿一样是张随内容收缩的卡片
const PANEL_W: u32 = 720;

/// 设置行的高：标签是 14px 文本，iced 默认行高 1.3 → 14 × 1.3
const TEXT_ROW_H: f32 = 18.2;
/// 页脚的高：快捷键小片 = 12×1.3 的文本 + 上下各 3 内边距 + 上下各 1 边框
const FOOTER_H: f32 = 23.6;

/// 位置选择器（小屏幕示意图）的尺寸（逻辑像素）
const PICKER_W: f32 = 168.0;
const PICKER_H: f32 = 104.0;
/// 选中位置的条（Dock 的粗细 / 面板的高度）和没选中时的小刻度
const BAR: f32 = 8.0;
const PANEL_BAR_H: f32 = 24.0;
const TICK: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dock,
    Runner,
    Switcher,
}

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Tab::Dock => "Dock",
            Tab::Runner => "启动器",
            Tab::Switcher => "切换器",
        }
    }
}

/// `to_layer_message` 给这个枚举补上 layer-shell 动作的变体（改表面大小的 `LayoutChange`）：
/// 那些消息运行时直接截下转成动作，不会进 `update`
#[to_layer_message]
#[derive(Debug, Clone)]
enum Message {
    SwitchTab(Tab),
    DockEdge(Edge),
    DockAlign(Align),
    DockAutoHide(bool),
    DockThickness(u32),
    DockCenterSize(u32),
    PanelPos(Tab, VPos),
    PanelAlign(Tab, Align),
    PanelHeight(Tab, u32),
    PanelWidth(Tab, u32),
    Close,
    KeyPressed(iced::keyboard::Key),
}

struct Panel {
    cfg: Config,
    tab: Tab,
    save_error: Option<String>,
    /// 表面当前的高度；内容高度变了就发 `LayoutChange` 调整
    h: u32,
}

impl Panel {
    fn new() -> (Self, Task<Message>) {
        let mut panel = Panel { cfg: Config::load(), tab: Tab::Dock, save_error: None, h: 0 };
        panel.h = panel.page_h();
        (panel, Task::none())
    }

    fn namespace() -> String {
        String::from("antdock-config")
    }

    fn subscription(&self) -> Subscription<Message> {
        // listen_with 不做过滤：Esc 即使被按钮吃掉也能收到
        iced::event::listen_with(|event, _status, _window| match event {
            iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, .. }) => {
                Some(Message::KeyPressed(key))
            }
            _ => None,
        })
    }

    /// 目标面板页（Runner / Switcher）；Dock 页不是面板，返回 None
    fn panel_mut(&mut self, tab: Tab) -> Option<&mut PanelConfig> {
        match tab {
            Tab::Runner => Some(&mut self.cfg.runner),
            Tab::Switcher => Some(&mut self.cfg.switcher),
            Tab::Dock => None,
        }
    }

    /// 改 Runner / Switcher 页的一项设置并保存
    fn update_panel(&mut self, tab: Tab, change: impl FnOnce(&mut PanelConfig)) {
        if let Some(p) = self.panel_mut(tab) {
            change(p);
        }
        self.save();
    }

    /// 改动即保存；失败只在面板上提示，不打断调整
    fn save(&mut self) {
        self.save_error = self.cfg.save().err();
    }

    /// 表面应有的高度，见 `content_h`
    fn page_h(&self) -> u32 {
        content_h(self.tab, &self.cfg.dock, &self.cfg.runner, &self.cfg.switcher)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SwitchTab(tab) => self.tab = tab,
            Message::DockEdge(edge) => {
                self.cfg.dock.edge = edge;
                self.save();
            }
            Message::DockAlign(align) => {
                self.cfg.dock.align = align;
                self.save();
            }
            Message::DockAutoHide(v) => {
                self.cfg.dock.auto_hide = v;
                self.save();
            }
            Message::DockThickness(v) => {
                self.cfg.dock.thickness = v;
                self.save();
            }
            Message::DockCenterSize(v) => {
                self.cfg.dock.center_size = v;
                self.save();
            }
            Message::PanelPos(tab, pos) => self.update_panel(tab, |p| p.pos = pos),
            Message::PanelAlign(tab, align) => self.update_panel(tab, |p| p.align = align),
            Message::PanelHeight(tab, h) => self.update_panel(tab, |p| p.height = h),
            Message::PanelWidth(tab, w) => self.update_panel(tab, |p| p.center_width = w),
            Message::Close => std::process::exit(0),
            Message::KeyPressed(key) => {
                if let iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape) = key {
                    std::process::exit(0);
                }
            }
            // 其余是 to_layer_message 生成的 layer-shell 动作：运行时就截下转成动作了，到不了这里
            _ => {}
        }
        // 内容高度变了（换页签 / 第四行出现或收起）→ 把表面调成正好贴住内容
        let want = self.page_h();
        if want != self.h {
            self.h = want;
            return Task::done(Message::LayoutChange {
                anchor: Anchor::empty(),
                size: LayerSize::px(PANEL_W, want),
            });
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let body: Element<'static, Message> = match self.tab {
            Tab::Dock => Self::dock_page(&self.cfg.dock),
            Tab::Runner => Self::panel_page(Tab::Runner, &self.cfg.runner),
            Tab::Switcher => Self::panel_page(Tab::Switcher, &self.cfg.switcher),
        };

        let footer: Element<'_, Message> = match &self.save_error {
            Some(err) => text(err.as_str()).size(SIZE_CAPTION).color(DANGER).into(),
            None => row![
                text("改动即时保存并生效：Dock 立即重排，其余下次呼出时生效")
                    .size(SIZE_CAPTION)
                    .color(TEXT_TERTIARY),
                space::horizontal(),
                kbd_chip("Esc"),
                text("关闭").size(SIZE_CAPTION).color(TEXT_TERTIARY),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .into(),
        };

        let header = row![
            text("antdock 设置").size(SIZE_TITLE).color(TEXT_PRIMARY),
            space::horizontal(),
            button(glyph(Glyph::Close, 20.0, TEXT_SECONDARY))
                .padding(10.0)
                .width(Length::Fixed(40.0))
                .height(Length::Fixed(40.0))
                .on_press(Message::Close)
                .style(app_button_style),
        ]
        .align_y(Alignment::Center)
        .width(Length::Fill);

        // 三个页签在左侧竖排，右边是当前页签的内容（设计稿的 Sidebar）
        let tabs = sidebar_tabs(vec![
            (Tab::Dock.title(), self.tab == Tab::Dock, Message::SwitchTab(Tab::Dock)),
            (Tab::Runner.title(), self.tab == Tab::Runner, Message::SwitchTab(Tab::Runner)),
            (Tab::Switcher.title(), self.tab == Tab::Switcher, Message::SwitchTab(Tab::Switcher)),
        ]);
        let main = row![tabs, body]
            .spacing(16)
            .align_y(Alignment::Start)
            .width(Length::Fill);

        let content = column![header, main, footer]
            .spacing(18)
            .padding([20, 24])
            .width(Length::Fill)
            .height(Length::Fill);

        // 表面本身透明，圆角卡片由这层 container 绘制
        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_t| panel(BG_CARD, 20.0))
            .into()
    }

    fn dock_page(d: &DockConfig) -> Element<'static, Message> {
        let mut page = column![
            item("位置", picker_dock(d.edge, d.align)),
            item("延伸方式", segmented_align(d.align, Message::DockAlign)),
            item(
                "自动隐藏",
                segmented(vec![
                    ("关闭", !d.auto_hide, Message::DockAutoHide(false)),
                    ("开启", d.auto_hide, Message::DockAutoHide(true)),
                ])
            ),
            slider_item("厚度", d.thickness, THICKNESS_RANGE, 4, Message::DockThickness),
        ]
        .spacing(20)
        .width(Length::Fill);
        if d.align == Align::Center {
            page = page.push(slider_item(
                "最大长度",
                d.center_size,
                CENTER_SIZE_RANGE,
                20,
                Message::DockCenterSize,
            ));
        }
        page.into()
    }

    fn panel_page(tab: Tab, p: &PanelConfig) -> Element<'static, Message> {
        let mut page = column![
            item("位置", picker_panel(p.pos, p.align, tab)),
            item("宽度", segmented_align(p.align, move |a| Message::PanelAlign(tab, a))),
            slider_item("高度", p.height, PANEL_HEIGHT_RANGE, 10, move |v| {
                Message::PanelHeight(tab, v)
            }),
        ]
        .spacing(20)
        .width(Length::Fill);
        if p.align == Align::Center {
            page = page.push(slider_item(
                "居中宽度",
                p.center_width,
                PANEL_WIDTH_RANGE,
                20,
                move |v| Message::PanelWidth(tab, v),
            ));
        }
        page.into()
    }

    fn style(_p: &Panel, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: TEXT_PRIMARY }
    }
}

/// 面板内容区的精确高度：iced 文本的高 = 字号 × 1.3（默认行高 `LineHeight::Relative(1.3)`），
/// 滑块默认高 16，其余控件都是固定尺寸，整页可以精算出来
fn content_h(tab: Tab, dock: &DockConfig, runner: &PanelConfig, switcher: &PanelConfig) -> u32 {
    let align = match tab {
        Tab::Dock => dock.align,
        Tab::Runner => runner.align,
        Tab::Switcher => switcher.align,
    };
    // 位置选择器 104 + 行距 + 延伸方式（36 的分段 + 上下 4 内边距 = 44）+ 行距 +
    // 自动隐藏一行 + 行距 + 高度滑块一行
    let mut body = 104.0 + 20.0 + 44.0 + 20.0 + TEXT_ROW_H + 20.0 + TEXT_ROW_H;
    if align == Align::Center {
        body += 20.0 + TEXT_ROW_H;      // 居中显示时的下一行（最大长度 / 居中宽度）
    }
    // 左侧页签：上下内边距 4 + 三颗 36 的页签 + 两个 4 的间隙
    let main = body.max(4.0 + 3.0 * 36.0 + 2.0 * 4.0);
    // 上内边距 20 + 标题栏 40（关闭按钮）+ 列间距 18 + 内容 + 列间距 18 + 页脚 + 下内边距 20
    (20.0 + 40.0 + 18.0 + main + 18.0 + FOOTER_H + 20.0).ceil() as u32
}

/// 占满 / 居中的二选一（Dock 和启动器 / 切换器页共用）
fn segmented_align(align: Align, on_change: impl Fn(Align) -> Message + 'static) -> Element<'static, Message> {
    segmented(vec![
        ("占满屏幕", align == Align::Fill, on_change(Align::Fill)),
        ("居中显示", align == Align::Center, on_change(Align::Center)),
    ])
}

/// 一行设置：左边固定宽的标签，右边控件
fn item<'a>(label: &'static str, control: Element<'a, Message>) -> Element<'a, Message> {
    row![
        container(text(label).size(SIZE_BODY).color(TEXT_SECONDARY)).width(Length::Fixed(104.0)),
        control,
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .width(Length::Fill)
    .into()
}

/// 分段控件：一块凸起的底，选中的那一段亮起来（设计稿的 Segment）
fn segmented<'a>(options: Vec<(&'static str, bool, Message)>) -> Element<'a, Message> {
    raised(row(segment_buttons(options)).spacing(4))
}

/// 左侧页签：同一套分段样式竖着排（设计稿的 Sidebar）
fn sidebar_tabs<'a>(options: Vec<(&'static str, bool, Message)>) -> Element<'a, Message> {
    raised(column(segment_buttons(options)).spacing(4))
}

/// 分段控件共用的凸起底座
fn raised<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(4)
        .style(|_t| container::Style {
            background: Some(Background::Color(antdock::style::RAISED)),
            border: solid_border(12.0),
            ..container::Style::default()
        })
        .into()
}

/// 分段控件的一颗颗按钮（Segment 变体）
fn segment_buttons<'a>(options: Vec<(&'static str, bool, Message)>) -> Vec<Element<'a, Message>> {
    options
        .into_iter()
        .map(|(label, selected, on_press)| {
            // 按钮不居中子控件：文字包一层撑满的 container 才能真正居中
            button(
                container(text(label).size(SIZE_LABEL))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fixed(112.0))
            .height(Length::Fixed(36.0))
            .on_press(on_press)
                .style(move |_t, status| segment_style(selected, status))
                .into()
        })
        .collect()
}

fn segment_style(selected: bool, status: button::Status) -> button::Style {
    let (background, text_color) = if selected {
        (Some(Background::Color(ACTIVE)), TEXT_PRIMARY)
    } else {
        let hovered = status == button::Status::Hovered || status == button::Status::Pressed;
        (None, if hovered { TEXT_PRIMARY } else { TEXT_SECONDARY })
    };
    button::Style { background, text_color, border: solid_border(8.0), ..button::Style::default() }
}

/// 位置选择器（Dock 页）：一张 168×104 的小屏幕示意图，中间画个小窗口，四条边各是一条
/// 窄窄的感应带。选中的边画成一条琥珀色的 Dock（居中显示时条短一半），其它边只留一小段
/// 刻度提示可以点
fn picker_dock<'a>(edge: Edge, align: Align) -> Element<'a, Message> {
    let center = align == Align::Center;
    let strip = |selected: bool, x: f32, y: f32, w: f32, h: f32, msg| {
        let horizontal = w > h;
        let content = if selected {
            let (bw, bh) = if horizontal {
                (if center { 64.0 } else { 152.0 }, BAR)
            } else {
                (BAR, if center { 64.0 } else { 88.0 })
            };
            picker_bar(bw, bh, ACCENT)
        } else {
            let (tw, th) = if horizontal { (40.0, TICK) } else { (TICK, 40.0) };
            picker_bar(tw, th, LINE_STRONG)
        };
        placed(x, y, w, h, content, msg)
    };
    container(Stack::with_children(vec![
        // 中间的小窗口示意
        container(Space::new().width(Length::Fixed(88.0)).height(Length::Fixed(44.0)))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(|_t| container::Style {
                background: Some(Background::Color(HOVER)),
                border: solid_border(4.0),
                ..container::Style::default()
            })
            .into(),
        strip(edge == Edge::Top, 8.0, 0.0, 152.0, 24.0, Message::DockEdge(Edge::Top)),
        strip(edge == Edge::Bottom, 8.0, 80.0, 152.0, 24.0, Message::DockEdge(Edge::Bottom)),
        strip(edge == Edge::Left, 0.0, 8.0, 24.0, 88.0, Message::DockEdge(Edge::Left)),
        strip(edge == Edge::Right, 144.0, 8.0, 24.0, 88.0, Message::DockEdge(Edge::Right)),
    ]))
    .width(Length::Fixed(PICKER_W))
    .height(Length::Fixed(PICKER_H))
    .style(|_t| container::Style {
        background: Some(Background::Color(antdock::style::RAISED)),
        border: Border { radius: 12.0.into(), color: HAIRLINE, width: 1.0 },
        ..container::Style::default()
    })
    .into()
}

/// 位置选择器（启动器 / 切换器页）：三条横向的感应带，选中的位置画成一块琥珀色的面板
/// （居中显示时窄一半），其它位置只留一小段刻度
fn picker_panel<'a>(pos: VPos, align: Align, tab: Tab) -> Element<'a, Message> {
    let center = align == Align::Center;
    let strip = |selected: bool, y: f32, h: f32, msg| {
        let content = if selected {
            picker_bar(if center { 72.0 } else { 152.0 }, PANEL_BAR_H, ACCENT)
        } else {
            picker_bar(40.0, TICK, LINE_STRONG)
        };
        placed(8.0, y, 152.0, h, content, msg)
    };
    container(Stack::with_children(vec![
        strip(pos == VPos::Top, 0.0, 36.0, Message::PanelPos(tab, VPos::Top)),
        strip(pos == VPos::Center, 36.0, 32.0, Message::PanelPos(tab, VPos::Center)),
        strip(pos == VPos::Bottom, 68.0, 36.0, Message::PanelPos(tab, VPos::Bottom)),
    ]))
    .width(Length::Fixed(PICKER_W))
    .height(Length::Fixed(PICKER_H))
    .style(|_t| container::Style {
        background: Some(Background::Color(antdock::style::RAISED)),
        border: Border { radius: 12.0.into(), color: HAIRLINE, width: 1.0 },
        ..container::Style::default()
    })
    .into()
}

/// 选择器里的一条色块（选中的琥珀条 / 没选中的一小段刻度）
fn picker_bar<'a>(w: f32, h: f32, color: Color) -> Element<'a, Message> {
    container(Space::new().width(Length::Fixed(w)).height(Length::Fixed(h)))
        .style(move |_t| container::Style {
            background: Some(Background::Color(color)),
            border: solid_border((w.min(h) / 2.0).max(1.0)),
            ..container::Style::default()
        })
        .into()
}

/// 把一块固定大小的按钮摆到小屏幕示意图的 (x, y) 上：铺满整张示意图的容器里用
/// 内边距挪位置（和 Dock 拖动时的浮动图标同一个办法）。按钮本身不显形，只有里面的
/// 色块看得见，但整条感应带都能点
fn placed<'a>(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    content: Element<'static, Message>,
    msg: Message,
) -> Element<'a, Message> {
    container(
        button(
            container(content)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center),
        )
        .on_press(msg)
        .width(Length::Fixed(w))
        .height(Length::Fixed(h))
        .style(clear_button_style),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(Padding { top: y, left: x, right: 0.0, bottom: 0.0 })
    .into()
}

/// 一行设置：标签 + 滑块 + 当前值
fn slider_item(
    label: &'static str,
    value: u32,
    range: (u32, u32),
    step: u32,
    on_change: impl Fn(u32) -> Message + 'static,
) -> Element<'static, Message> {
    let control = row![
        slider(range.0..=range.1, value, on_change).step(step).style(slider_style),
        text(format!("{value} px"))
            .size(SIZE_LABEL)
            .color(TEXT_PRIMARY)
            .width(Length::Fixed(72.0)),
    ]
    .spacing(16)
    .align_y(Alignment::Center)
    .width(Length::Fill);
    item(label, control.into())
}

fn slider_style(_t: &iced::Theme, _s: slider::Status) -> slider::Style {
    slider::Style {
        rail: slider::Rail {
            backgrounds: (Background::Color(ACTIVE), Background::Color(ACCENT)),
            width: 4.0,
            border: Border::default(),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 8.0 },
            background: Background::Color(TEXT_PRIMARY),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

fn main() -> Result<(), iced_exwlshell::Error> {
    // 已有一份面板在运行 → 把它关掉，本次不显示
    if !antdock::instance::claim("antdock-config") {
        return Ok(());
    }
    // 初始高度按当前配置精算，之后高度变化走 `LayoutChange`
    let cfg = Config::load();
    let h = content_h(Tab::Dock, &cfg.dock, &cfg.runner, &cfg.switcher);
    application(Panel::new, Panel::namespace, Panel::update, Panel::view)
        .style(Panel::style)
        .subscription(Panel::subscription)
        .wl_settings(ExWlSettings {
            layer_settings: LayerShellSettings {
                size: LayerSize::px(PANEL_W, h),
                exclusive_zone: 0,
                // 不贴任何边 → 屏幕正中
                anchor: Anchor::empty(),
                layer: Layer::Top,
                start_mode: StartMode::Active,
                keyboard_interactivity: KeyboardInteractivity::OnDemand,
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
}
