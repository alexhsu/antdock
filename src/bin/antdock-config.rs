//! antdock 设置面板（独立进程 `antdock-config`）：Dock / 启动器 / 切换器 / 插件 四页配置。
//!
//! 由 Dock 的齿轮按钮呼出，再点一次关闭（单实例，见 `antdock::instance`）。
//! 改动即写入配置文件（见 antdock::config）：Dock 轮询到变化后即时重排，
//! 启动器（runner）/切换器下次呼出时生效。Esc 或「关闭」退出。
//!
//! 面板是屏幕正中的普通 layer 表面（Top 层、键盘按需焦点），不独占键盘：
//! 面板开着时仍可照常使用其它窗口、呼出启动器试效果。
//!
//! 「位置」用一张小屏幕示意图点选（见 `picker_dock` / `picker_panel`），比四个文字按钮直观。
//!
//! 「插件」页列出插件目录里的插件（见 antdock::plugin）：开关即时生效；出错的插件开关是关的，
//! 行里写明原因，点开能看完整的报错和调用栈（见 `plugins_page`）。这一页自己不跑插件——
//! 只读插件目录和出错记录，隔半秒看一眼有没有变。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::{LineHeight, Wrapping};
use iced::widget::{button, column, container, mouse_area, row, scrollable, slider, space, text, Space, Stack};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Subscription, Task};
use iced_exwlshell::layershell::application;
use iced_exwlshell::reexport::{Anchor, KeyboardInteractivity, Layer, LayerSize};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;

use antdock::apps::WinIcons;
use antdock::config::{
    Align, Config, DockConfig, Edge, PanelConfig, VPos, CENTER_SIZE_RANGE, PANEL_HEIGHT_RANGE,
    PANEL_WIDTH_RANGE, THICKNESS_RANGE,
};
use antdock::plugin::{self, Icon, Kind, Plugin};
use antdock::style::{
    app_button_style, clear_button_style, glyph, icon, kbd_chip, panel, solid_border, tile, ACCENT, ACTIVE,
    BG_CARD, DANGER, DANGER_SOFT, Glyph, HAIRLINE, HOVER, LINE_STRONG, ON_ACCENT, RAISED, SIZE_BODY, SIZE_CAPTION,
    SIZE_LABEL, SIZE_TITLE, TEXT_PRIMARY, TEXT_SECONDARY, TEXT_TERTIARY,
};

/// 面板表面宽度（逻辑像素），屏幕正中。高度不写死：按内容精算（见 `Panel::page_h`），
/// 换页签 / 增减设置行时运行时跟着变，和设计稿一样是张随内容收缩的卡片
const PANEL_W: u32 = 720;

/// 设置行的高：标签是 14px 文本，iced 默认行高 1.3 → 14 × 1.3
const TEXT_ROW_H: f32 = 18.2;
/// 12px 的小字一行的高
const CAPTION_H: f32 = 15.6;
/// 页脚的高：快捷键小片 = 12×1.3 的文本 + 上下各 3 内边距 + 上下各 1 边框
const FOOTER_H: f32 = 23.6;
/// 路径小片的高：小字一行 + 上下各 4 内边距 + 上下各 1 边框
const CHIP_H: f32 = 25.6;
/// 带图标的文字按钮（「打开插件目录」「复制」）的高
const TEXT_BUTTON_H: f32 = 32.0;
/// 左侧页签栏的高：内边距 4 + 四颗 36 的页签 + 三个 4 的间隙
const SIDEBAR_H: f32 = 160.0;

/// 位置选择器（小屏幕示意图）的尺寸（逻辑像素）
const PICKER_W: f32 = 168.0;
const PICKER_H: f32 = 104.0;
/// 选中位置的条（Dock 的粗细 / 面板的高度）和没选中时的小刻度
const BAR: f32 = 8.0;
const PANEL_BAR_H: f32 = 24.0;
const TICK: f32 = 4.0;

/// 插件列表（设计稿的 Plugin row）：一行的高、带报错条的一行的高、行间的距离、顶上工具条的高
const PLUGIN_ROW: f32 = 64.0;
const PLUGIN_ROW_ERROR: f32 = 96.0;
const PLUGIN_ROW_GAP: f32 = 4.0;
const PLUGIN_TOOLBAR_H: f32 = 32.0;
/// 展开的报错里每行文字的高
const TRACE_LINE: f32 = 16.0;
/// 列表最高这么高，再多的滚动看
const MAX_LIST_H: f32 = 440.0;
/// 报错条里的字最多多少个「字宽」（汉字算 1，其余算 0.58，见 `units`）。
/// 右边内容区宽 536（面板内宽 672 − 页签栏 120 − 间距 16）：内容区 536 − 行内边距 24 − 报错条缩进 52 − 条内边距 16 − 图标和间距 48，再留一格给省略号
const STRIP_UNITS: f32 = 32.0;
/// 展开的报错里每行最多多少个字宽（内容区宽见 `STRIP_UNITS`）：536 − 缩进 64 − 内边距 24，调用栈那几行再少一格
const DETAIL_UNITS: f32 = 36.0;

/// 没有插件时那一页的高（设计稿的空状态）：上下内边距各 32，中间是图标 64、标题一行、
/// 「说明一行 + 路径小片」、按钮、提示一行，各组之间隔 16
const EMPTY_H: f32 = 32.0
    + 64.0
    + 16.0
    + TEXT_ROW_H
    + 16.0
    + (CAPTION_H + 4.0 + CHIP_H)
    + 16.0
    + TEXT_BUTTON_H
    + 16.0
    + CAPTION_H
    + 32.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dock,
    Runner,
    Switcher,
    Plugins,
}

impl Tab {
    fn title(self) -> &'static str {
        match self {
            Tab::Dock => "Dock",
            Tab::Runner => "启动器",
            Tab::Switcher => "切换器",
            Tab::Plugins => "插件",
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
    /// 拨了一个插件的开关。打开 = 再试一次（抹掉它的出错记录）
    PluginSwitch(String, bool),
    /// 展开 / 收起一个插件的报错
    PluginToggle(String),
    /// 鼠标进了 / 离开了一个插件的行
    PluginHover(Option<String>),
    /// 打开插件目录（没有就建一个）
    PluginDir,
    /// 把一个插件的整段报错复制走
    PluginCopy(String),
    /// 隔半秒一拍：看看插件目录、出错记录有没有变
    PluginsTick,
    Close,
    KeyPressed(iced::keyboard::Key),
}

struct Panel {
    cfg: Config,
    tab: Tab,
    save_error: Option<String>,
    /// 表面当前的高度；内容高度变了就发 `LayoutChange` 调整
    h: u32,
    /// 插件目录里找到的插件（见 `refresh_plugins`）
    plugins: Vec<Plugin>,
    /// 出了错的插件和整段报错；键是插件文件夹的名字
    failures: HashMap<String, String>,
    /// 插件的图标文件（清单里的 `icon`）；没写、找不到的不在里面
    icons: HashMap<String, PathBuf>,
    /// 图标索引：清单里写的是主题图标名时用它找，用到才建
    icons_index: Option<WinIcons>,
    /// 插件目录、出错记录有没有变
    watch: plugin::Watch,
    /// 鼠标停在哪一行、哪一行的报错展开着
    hover: Option<String>,
    opened: Option<String>,
    /// 刚点过「复制」的插件和那一刻：按钮上亮两秒「已复制」
    copied: Option<(String, Instant)>,
}

impl Panel {
    fn new() -> (Self, Task<Message>) {
        let tab = initial_tab();
        let mut panel = Panel {
            cfg: Config::load(),
            tab,
            save_error: None,
            h: Self::initial_h(tab),
            plugins: Vec::new(),
            failures: HashMap::new(),
            icons: HashMap::new(),
            icons_index: None,
            watch: plugin::Watch::default(),
            hover: None,
            opened: None,
            copied: None,
        };
        panel.refresh_plugins();
        // 现在的样子记下来：之后只在新装、改动、出错时重扫
        panel.watch.poll();
        // 插件页的表面是先按页签栏的高建的（见 `initial_h`）：立刻走一拍 update，把它调到正好贴住内容
        let start = if tab == Tab::Plugins { Task::done(Message::PluginsTick) } else { Task::none() };
        (panel, start)
    }

    /// 表面刚建时的高（`main` 里建表面用，得和这里记的 `h` 一致）。Dock / 启动器 / 切换器页
    /// 按配置精算，之后不用再调；插件页有多高要看目录里有什么插件，建表面那会儿还不知道——
    /// 先按页签栏的高建，打开后第一拍 `update` 再调
    fn initial_h(tab: Tab) -> u32 {
        match tab {
            Tab::Plugins => frame_h(SIDEBAR_H),
            tab => {
                let cfg = Config::load();
                frame_h(main_h(tab, &cfg.dock, &cfg.runner, &cfg.switcher))
            }
        }
    }

    fn namespace() -> String {
        String::from("antdock-config")
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            // listen_with 不做过滤：Esc 即使被按钮吃掉也能收到
            iced::event::listen_with(|event, _status, _window| match event {
                iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, .. }) => {
                    Some(Message::KeyPressed(key))
                }
                _ => None,
            }),
            Subscription::run(|| {
                iced::stream::channel(4, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
                    loop {
                        let _ = futures_timer::Delay::new(Duration::from_millis(500)).await;
                        let _ = output.try_send(Message::PluginsTick);
                    }
                })
            }),
        ])
    }

    /// 重新看一遍插件目录：有哪些插件、谁出了错、图标在哪
    fn refresh_plugins(&mut self) {
        self.plugins = plugin::discover();
        let root = plugin::user_dir();
        self.failures = self
            .plugins
            .iter()
            .filter_map(|p| plugin::failure(&root, &p.id).map(|detail| (p.id.clone(), detail)))
            .collect();
        self.icons.clear();
        for p in &self.plugins {
            let Some(spec) = p.manifest.as_ref().and_then(|m| m.icon.as_deref()) else { continue };
            let path = match Icon::from_text(spec, &p.dir) {
                Icon::File(path) => Some(path),
                // 清单里的 icon 不是图片路径：当主题图标名找
                Icon::Theme(name) => self.icons_index.get_or_insert_with(WinIcons::scan).named(&name),
                Icon::Text(_) => None,
            };
            if let Some(path) = path.filter(|path| path.is_file()) {
                self.icons.insert(p.id.clone(), path);
            }
        }
        // 卸载了的插件不留悬停 / 展开状态
        let gone = |id: &String| !self.plugins.iter().any(|p| p.id == *id);
        if self.hover.as_ref().is_some_and(gone) {
            self.hover = None;
        }
        if self.opened.as_ref().is_some_and(gone) {
            self.opened = None;
        }
    }

    /// 这个插件为什么没在跑：出错记录里的原因，或者清单本身的问题。没毛病返回 None
    fn problem<'a>(&'a self, p: &'a Plugin) -> Option<&'a str> {
        self.failures.get(&p.id).map(String::as_str).or(p.error.as_deref())
    }

    /// 行上的开关是不是开着的。跑出过错的插件开关一定是关的：重新打开 = 再试一次
    fn switched_on(&self, p: &Plugin) -> bool {
        p.is_enabled(&self.cfg.plugins.disabled) && !self.failures.contains_key(&p.id)
    }

    /// 这个插件此刻展开着的报错（没展开、没毛病 → None）
    fn opened_detail<'a>(&'a self, p: &'a Plugin) -> Option<&'a str> {
        if self.opened.as_deref() == Some(p.id.as_str()) {
            self.problem(p)
        } else {
            None
        }
    }

    /// 插件列表自然有多高（没滚动的时候）
    fn list_h(&self) -> f32 {
        self.plugins
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let broken = self.problem(p).is_some();
                let mut h = if i > 0 { PLUGIN_ROW_GAP } else { 0.0 };
                h += if broken { PLUGIN_ROW_ERROR } else { PLUGIN_ROW };
                if let Some(detail) = self.opened_detail(p) {
                    h += PLUGIN_ROW_GAP + detail_h(detail);
                }
                h
            })
            .sum()
    }

    /// 目标面板页（Runner / Switcher）；Dock 页、插件页不是面板，返回 None
    fn panel_mut(&mut self, tab: Tab) -> Option<&mut PanelConfig> {
        match tab {
            Tab::Runner => Some(&mut self.cfg.runner),
            Tab::Switcher => Some(&mut self.cfg.switcher),
            Tab::Dock | Tab::Plugins => None,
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

    /// 表面应有的高度，见 `main_h`
    fn page_h(&self) -> u32 {
        let main = match self.tab {
            Tab::Plugins => {
                let body = if self.plugins.is_empty() {
                    EMPTY_H
                } else {
                    8.0 + PLUGIN_TOOLBAR_H + 12.0 + self.list_h().min(MAX_LIST_H) + 24.0
                };
                body.max(SIDEBAR_H)
            }
            tab => main_h(tab, &self.cfg.dock, &self.cfg.runner, &self.cfg.switcher),
        };
        frame_h(main)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SwitchTab(tab) => {
                self.tab = tab;
                // 切到插件页就现看一遍，不等下一拍
                if tab == Tab::Plugins {
                    self.refresh_plugins();
                    self.watch.poll();
                }
            }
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
            Message::PluginSwitch(id, on) => {
                self.cfg.plugins.set_disabled(&id, !on);
                self.save();
                // 打开开关 = 再试一次：抹掉出错记录，启动器看到记录没了就重新加载它
                if on {
                    plugin::clear_failure(&plugin::user_dir(), &id);
                }
                self.refresh_plugins();
                self.watch.poll();
            }
            Message::PluginToggle(id) => {
                self.opened = if self.opened.as_deref() == Some(id.as_str()) { None } else { Some(id) };
            }
            Message::PluginHover(id) => self.hover = id,
            Message::PluginDir => {
                let dir = plugin::user_dir();
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    self.save_error = Some(format!("建不出插件目录 {}：{e}", dir.display()));
                } else if let Err(e) = antdock::launch::spawn("file-manager", &format!("xdg-open {}", quote(&dir))) {
                    self.save_error = Some(format!("打不开插件目录：{e}"));
                }
            }
            Message::PluginCopy(id) => {
                let text = self.problem_text(&id);
                self.save_error = antdock::clipboard::copy(&text).err();
                if self.save_error.is_none() {
                    self.copied = Some((id, Instant::now()));
                }
            }
            Message::PluginsTick => {
                if self.copied.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(2)) {
                    self.copied = None;
                }
                if self.watch.poll() {
                    self.refresh_plugins();
                }
            }
            Message::Close => std::process::exit(0),
            Message::KeyPressed(key) => {
                if let iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape) = key {
                    std::process::exit(0);
                }
            }
            // 其余是 to_layer_message 生成的 layer-shell 动作：运行时就截下转成动作了，到不了这里
            _ => {}
        }
        // 内容高度变了（换页签 / 增减设置行 / 展开报错）→ 把表面调成正好贴住内容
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

    /// 一个插件的整段报错（「复制」复制的就是它）
    fn problem_text(&self, id: &str) -> String {
        self.plugins
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| self.problem(p))
            .unwrap_or("")
            .to_string()
    }

    fn view(&self) -> Element<'_, Message> {
        let body: Element<'_, Message> = match self.tab {
            Tab::Dock => Self::dock_page(&self.cfg.dock),
            Tab::Runner => Self::panel_page(Tab::Runner, &self.cfg.runner),
            Tab::Switcher => Self::panel_page(Tab::Switcher, &self.cfg.switcher),
            Tab::Plugins => self.plugins_page(),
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

        // 四个页签在左侧竖排，右边是当前页签的内容（设计稿的 Sidebar）。
        // 有插件出错了，插件页签的右上角点一个红点
        let tabs = sidebar_tabs(
            vec![
                (Tab::Dock.title(), self.tab == Tab::Dock, Message::SwitchTab(Tab::Dock)),
                (Tab::Runner.title(), self.tab == Tab::Runner, Message::SwitchTab(Tab::Runner)),
                (Tab::Switcher.title(), self.tab == Tab::Switcher, Message::SwitchTab(Tab::Switcher)),
                (Tab::Plugins.title(), self.tab == Tab::Plugins, Message::SwitchTab(Tab::Plugins)),
            ],
            self.plugins.iter().any(|p| self.problem(p).is_some()),
        );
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

    /// 插件页：顶上一行数量和「打开插件目录」，下面是插件列表（多了滚动看）
    fn plugins_page(&self) -> Element<'_, Message> {
        if self.plugins.is_empty() {
            return self.plugins_empty();
        }
        let mut on = 0;
        let mut broken = 0;
        for p in &self.plugins {
            on += self.switched_on(p) as usize;
            broken += self.problem(p).is_some() as usize;
        }
        let suffix = if broken > 0 { format!(" · {broken} 个出错") } else { String::new() };
        let count = format!("{} 个插件 · {on} 个已启用{suffix}", self.plugins.len());
        let toolbar = row![
            text(count).size(SIZE_CAPTION).color(TEXT_TERTIARY),
            space::horizontal(),
            text_button(Glyph::Folder, String::from("打开插件目录"), Message::PluginDir),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .padding([0, 12])
        .height(Length::Fixed(PLUGIN_TOOLBAR_H))
        .width(Length::Fill);
        let list = column(self.plugins.iter().map(|p| self.plugin_row(p)))
            .spacing(PLUGIN_ROW_GAP)
            .width(Length::Fill);
        // 列表正好是它内容的高（高过上限就停在上限，滚动看）；滚动条不画。
        // 只开竖向滚动：双向的滚动容器会把里面所有 Fill 的宽「压缩」成 0（内容本来可以无限宽），
        // 而这些行全靠 Fill 撑满——第一版用了 Both，整行被压成零宽，列表看着是空的
        let list = scrollable(list)
            .height(Length::Fixed(self.list_h().min(MAX_LIST_H)))
            .direction(Direction::Vertical(Scrollbar::hidden()));
        column![toolbar, list]
            .spacing(12)
            .width(Length::Fill)
            .padding(Padding { top: 8.0, right: 0.0, bottom: 24.0, left: 0.0 })
            .into()
    }

    /// 插件目录里什么都没有：说明插件放哪儿，给出打开目录的按钮
    fn plugins_empty(&self) -> Element<'_, Message> {
        let how = column![
            text("把插件文件夹放进插件目录，它就会出现在这里").size(SIZE_CAPTION).color(TEXT_TERTIARY),
            container(text(home_tilde(&plugin::user_dir())).size(SIZE_CAPTION).color(TEXT_SECONDARY))
                .padding([4, 8])
                .style(|_t| raised_box(8.0)),
        ]
        .spacing(4)
        .align_x(Alignment::Center);
        column![
            container(glyph(Glyph::Puzzle, 40.0, TEXT_SECONDARY))
                .width(Length::Fixed(64.0))
                .height(Length::Fixed(64.0))
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(|_t| raised_box(32.0)),
            text("还没有安装插件").size(SIZE_BODY).color(TEXT_SECONDARY),
            how,
            text_button(Glyph::Folder, String::from("打开插件目录"), Message::PluginDir),
            text("插件是 Lua 脚本，和 antdock 本体有相同的权限，只安装信得过的插件")
                .size(SIZE_CAPTION)
                .color(TEXT_TERTIARY),
        ]
        .spacing(16)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding([32, 24])
        .into()
    }

    /// 插件列表里的一行：图标、名字 + 版本、类型、开关；有毛病的下面再挂一条报错条，
    /// 展开着的话再往下是整段报错
    fn plugin_row<'a>(&'a self, p: &'a Plugin) -> Element<'a, Message> {
        let id = p.id.as_str();
        let on = self.switched_on(p);
        let kind = match &p.manifest {
            None => String::from("清单有问题，用不了"),
            // Dock 小部件、切换器插件的宿主还没做：说清楚，免得拨了开关没动静以为是坏了
            Some(m) if m.kind != Kind::Launcher => format!("{} · 这一版还不会运行", m.kind.label()),
            Some(m) => match &m.keyword {
                Some(keyword) => format!("{} · 关键词 {keyword}", m.kind.label()),
                None => m.kind.label().to_string(),
            },
        };
        let version = p.manifest.as_ref().map_or("", |m| m.version.as_str());
        let main = row![
            self.plugin_icon(p),
            column![
                // 版本号贴着底边：名字 14px 和版本 12px 的基线只差一点点
                row![
                    text(p.name()).size(SIZE_BODY).color(TEXT_PRIMARY),
                    Space::new().width(Length::Fixed(8.0)),
                    text(version).size(SIZE_CAPTION).color(TEXT_TERTIARY),
                ]
                .align_y(Alignment::End),
                text(kind).size(SIZE_CAPTION).color(TEXT_TERTIARY),
            ]
            .spacing(4)
            .width(Length::Fill),
            switch(on, Message::PluginSwitch(id.to_string(), !on)),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .height(Length::Fixed(40.0))
        .width(Length::Fill);

        let hovered = self.hover.as_deref() == Some(id);
        let mut card = column![main].width(Length::Fill);
        if self.problem(p).is_some() {
            // 报错条和右边的文字列对齐（行内边距 12 + 图标 40）
            let detail =
                container(self.error_strip(id)).padding(Padding { top: 8.0, left: 52.0, ..Padding::ZERO });
            card = card.push(detail);
        }
        let card: Element<'a, Message> = container(card)
            .padding(12)
            .width(Length::Fill)
            .style(move |_t| container::Style {
                background: hovered.then(|| Background::Color(HOVER)),
                border: solid_border(12.0),
                ..container::Style::default()
            })
            .into();
        let area: Element<'a, Message> = mouse_area(card)
            .on_enter(Message::PluginHover(Some(id.to_string())))
            .on_exit(Message::PluginHover(None))
            .into();
        match self.opened_detail(p) {
            // 整段报错挂在行下面，左边缘和报错条对齐（行内边距 12 + 报错条的缩进 52）
            Some(detail) => column![
                area,
                container(self.error_detail(id, detail))
                    .padding(Padding { left: 64.0, ..Padding::ZERO }),
            ]
            .spacing(PLUGIN_ROW_GAP)
            .width(Length::Fill)
            .into(),
            None => area,
        }
    }

    /// 行左边的图标位：插件自己的图标（清单里的 `icon`），没有就用通用的拼图
    fn plugin_icon<'a>(&'a self, p: &'a Plugin) -> Element<'a, Message> {
        let content = match self.icons.get(&p.id) {
            Some(path) => icon(Some(path.as_path()), p.name(), 24.0),
            None => glyph(Glyph::Puzzle, 24.0, TEXT_PRIMARY),
        };
        tile(content, 40.0)
    }

    /// 行里的报错条：淡红的底、一行红字（报错的第一行，太长就截断）、右边的折角点了展开 / 收起
    fn error_strip<'a>(&'a self, id: &'a str) -> Element<'a, Message> {
        let first = self.problem_text(id);
        let first = first.lines().next().unwrap_or("");
        let opened = self.opened.as_deref() == Some(id);
        let content = row![
            glyph(Glyph::Warn, 16.0, DANGER),
            container(
                text(ellipsize(first, STRIP_UNITS))
                    .size(SIZE_CAPTION)
                    .color(DANGER)
                    .wrapping(Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true),
            glyph(if opened { Glyph::ChevronUp } else { Glyph::ChevronDown }, 16.0, DANGER),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        container(
            button(content)
                .padding([4, 8])
                .width(Length::Fill)
                .height(Length::Fixed(24.0))
                .on_press(Message::PluginToggle(id.to_string()))
                .style(clear_button_style),
        )
        .width(Length::Fill)
        .style(|_t| container::Style {
            background: Some(Background::Color(DANGER_SOFT)),
            border: solid_border(8.0),
            ..container::Style::default()
        })
        .into()
    }

    /// 展开的整段报错：一行一行（每行正好一行高）+「复制」
    fn error_detail<'a>(&'a self, id: &'a str, detail: &'a str) -> Element<'a, Message> {
        let mut lines = column![].width(Length::Fill);
        for (line, frame) in detail_lines(detail) {
            lines = lines.push(
                container(
                    text(line)
                        .size(SIZE_CAPTION)
                        .color(TEXT_SECONDARY)
                        .line_height(LineHeight::Absolute(TRACE_LINE.into()))
                        .wrapping(Wrapping::None),
                )
                // 调用栈里的一层往里缩一点
                .padding(Padding { left: if frame { 12.0 } else { 0.0 }, ..Padding::ZERO })
                .width(Length::Fill)
                .clip(true),
            );
        }
        let copied = self.copied.as_ref().is_some_and(|(p, _)| p == id);
        let copy = text_button(
            Glyph::Copy,
            String::from(if copied { "已复制" } else { "复制" }),
            Message::PluginCopy(id.to_string()),
        );
        container(column![lines, copy].spacing(12).width(Length::Fill))
            .padding(12)
            .width(Length::Fill)
            .style(|_t| container::Style {
                background: Some(Background::Color(RAISED)),
                border: solid_border(8.0),
                ..container::Style::default()
            })
            .into()
    }

    fn style(_p: &Panel, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style { background_color: Color::TRANSPARENT, text_color: TEXT_PRIMARY }
    }
}

/// 展开的报错的高：内边距上下各 12 + 每行 16 + 行距 12 + 「复制」按钮 32
fn detail_h(detail: &str) -> f32 {
    24.0 + detail_lines(detail).len() as f32 * TRACE_LINE + 12.0 + TEXT_BUTTON_H
}

/// 整段报错拆成屏幕上的一行行：(文字, 是不是调用栈里的一层)。每一行都正好占一行高，太长的
/// 按字宽折开——不靠文字控件自己折行，列表的高度才算得准。最后那层「[C]: in ?」是宿主自己
/// 调进来的，没有看头，不列
fn detail_lines(detail: &str) -> Vec<(String, bool)> {
    detail
        .lines()
        .filter(|line| line.trim() != "[C]: in ?")
        .flat_map(|line| {
            let frame = line.starts_with(['\t', ' ']);
            let max = if frame { DETAIL_UNITS - 1.0 } else { DETAIL_UNITS };
            fold(line.trim(), max).into_iter().map(move |piece| (piece, frame))
        })
        .collect()
}

/// 一个字大概多宽（按 12px 的字算，单位是「字宽」）：汉字和全角标点一个字宽，字母、数字、
/// 半角标点按 0.58 个——取得宽一点，宁可不占满也不溢出
fn units(s: &str) -> f32 {
    s.chars().map(|c| if c.is_ascii() { 0.58 } else { 1.0 }).sum()
}

fn width(c: char) -> f32 {
    if c.is_ascii() {
        0.58
    } else {
        1.0
    }
}

/// 太长就截到 `max` 个字宽，末尾换成省略号
fn ellipsize(s: &str, max: f32) -> String {
    if units(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0.0;
    for c in s.chars() {
        if used + width(c) > max - 1.0 {
            break;
        }
        out.push(c);
        used += width(c);
    }
    while out.ends_with(['\t', ' ']) {
        out.pop();
    }
    out.push('…');
    out
}

/// 折行：每段不超过 `max` 个字宽，不从字中间断
fn fold(s: &str, max: f32) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    let mut used = 0.0;
    for c in s.chars() {
        if used + width(c) > max && !current.is_empty() {
            pieces.push(std::mem::take(&mut current));
            used = 0.0;
        }
        current.push(c);
        used += width(c);
    }
    pieces.push(current);
    pieces
}

/// 路径写在用户目录下的就写成 `~/…`（别的地方原样）
fn home_tilde(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// 给 shell 用的加引号的路径
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// 面板内容区的精确高度：iced 文本的高 = 字号 × 1.3（默认行高 `LineHeight::Relative(1.3)`），
/// 滑块默认高 16，其余控件都是固定尺寸，整页可以精算出来
fn main_h(tab: Tab, dock: &DockConfig, runner: &PanelConfig, switcher: &PanelConfig) -> f32 {
    let align = match tab {
        Tab::Dock => dock.align,
        Tab::Runner => runner.align,
        Tab::Switcher => switcher.align,
        Tab::Plugins => unreachable!("插件页的高度见 Panel::page_h"),
    };
    // 位置选择器 104 + 行距 + 延伸方式（36 的分段 + 上下 4 内边距 = 44）+ 行距 +
    // 自动隐藏一行 + 行距 + 高度滑块一行
    let mut body = 104.0 + 20.0 + 44.0 + 20.0 + TEXT_ROW_H + 20.0 + TEXT_ROW_H;
    if align == Align::Center {
        body += 20.0 + TEXT_ROW_H; // 居中显示时的下一行（最大长度 / 居中宽度）
    }
    body.max(SIDEBAR_H)
}

/// 一块凸起的圆角底（空状态里的路径小片、图标底）
fn raised_box(radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(RAISED)),
        border: solid_border(radius),
        ..container::Style::default()
    }
}

/// 整个表面的高：上内边距 20 + 标题栏 40（关闭按钮）+ 列间距 18 + 内容 + 列间距 18 + 页脚 + 下内边距 20
fn frame_h(main: f32) -> u32 {
    (20.0 + 40.0 + 18.0 + main + 18.0 + FOOTER_H + 20.0).ceil() as u32
}

/// 刚打开时停在哪个页签。平时是 Dock；环境变量 `ANTDOCK_TAB`（dock / runner / switcher / plugins）
/// 可以指定——给没法点页签的场合用（比如从 SSH 里拉开面板、截图核对某一页）
fn initial_tab() -> Tab {
    match std::env::var("ANTDOCK_TAB").ok().as_deref() {
        Some("runner") => Tab::Runner,
        Some("switcher") => Tab::Switcher,
        Some("plugins") => Tab::Plugins,
        _ => Tab::Dock,
    }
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

/// 左侧页签：同一套分段样式竖着排（设计稿的 Sidebar）。`alert`：最后一颗页签的右上角
/// 点一个红点（有插件出错了）
fn sidebar_tabs<'a>(options: Vec<(&'static str, bool, Message)>, alert: bool) -> Element<'a, Message> {
    let mut buttons = segment_buttons(options);
    if alert {
        if let Some(last) = buttons.pop() {
            buttons.push(alert_dot(last));
        }
    }
    raised(column(buttons).spacing(4))
}

/// 页签右上角的红点：按钮外面套一层 Stack，红点按坐标摆（页签 112×36，红点离右边、上边各 8）
fn alert_dot<'a>(tab: Element<'a, Message>) -> Element<'a, Message> {
    let dot = container(picker_bar(8.0, 8.0, DANGER))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding { top: 14.0, left: 96.0, right: 0.0, bottom: 0.0 });
    // Stack 里第一个孩子定大小（那颗页签按钮），后面的跟着铺满
    container(Stack::with_children(vec![tab, dot.into()]))
        .width(Length::Fixed(112.0))
        .height(Length::Fixed(36.0))
        .into()
}

/// 分段控件共用的凸起底座
fn raised<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(4)
        .style(|_t| container::Style {
            background: Some(Background::Color(RAISED)),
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

/// 开关（设计稿的 Switch）：40×24 的轨道，里面一颗 16 的滑块——开着的琥珀色、滑块贴右，
/// 关着的灰、滑块贴左
fn switch<'a>(on: bool, on_press: Message) -> Element<'a, Message> {
    button(picker_bar(16.0, 16.0, if on { ON_ACCENT } else { TEXT_PRIMARY }))
        .width(Length::Fixed(40.0))
        .height(Length::Fixed(24.0))
        // 滑块 16 宽：靠哪一边就用另一边的内边距把它推过去
        .padding(Padding {
            top: 4.0,
            bottom: 4.0,
            left: if on { 20.0 } else { 4.0 },
            right: if on { 4.0 } else { 20.0 },
        })
        .on_press(on_press)
        .style(move |_t, status| switch_style(on, status))
        .into()
}

fn switch_style(on: bool, status: button::Status) -> button::Style {
    let track = match (on, status) {
        (true, _) => ACCENT,
        (false, button::Status::Hovered | button::Status::Pressed) => LINE_STRONG,
        (false, _) => ACTIVE,
    };
    button::Style { background: Some(Background::Color(track)), border: solid_border(12.0), ..button::Style::default() }
}

/// 带图标的文字按钮（设计稿的 Text button）：凸起的底、一道细边，鼠标停上去底亮一点
fn text_button<'a>(g: Glyph, label: String, on_press: Message) -> Element<'a, Message> {
    button(
        row![glyph(g, 16.0, TEXT_SECONDARY), text(label).size(SIZE_LABEL).color(TEXT_PRIMARY)]
            .spacing(8)
            .align_y(Alignment::Center),
    )
    .padding([0, 12])
    .height(Length::Fixed(TEXT_BUTTON_H))
    .on_press(on_press)
    .style(text_button_style)
    .into()
}

fn text_button_style(_t: &iced::Theme, status: button::Status) -> button::Style {
    let hovered = status == button::Status::Hovered || status == button::Status::Pressed;
    button::Style {
        background: Some(Background::Color(if hovered { HOVER } else { RAISED })),
        border: Border { radius: 8.0.into(), color: HAIRLINE, width: 1.0 },
        ..button::Style::default()
    }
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
        background: Some(Background::Color(RAISED)),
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
        background: Some(Background::Color(RAISED)),
        border: Border { radius: 12.0.into(), color: HAIRLINE, width: 1.0 },
        ..container::Style::default()
    })
    .into()
}

/// 选择器里的一条色块（选中的琥珀条 / 没选中的一小段刻度）；开关的滑块、页签上的红点也是它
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
    let h = Panel::initial_h(initial_tab());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_with_an_ellipsis_and_never_overflows() {
        assert_eq!(ellipsize("init.lua:47: attempt to index a nil value", 40.0), "init.lua:47: attempt to index a nil value");
        let cut = ellipsize("abcdefghijklmnopqrstuvwxyz", 10.0);
        assert!(cut.ends_with('…') && units(&cut) <= 10.0, "{cut}");
        assert!(cut.starts_with("abcdefgh"));
        // 汉字一个算一个字宽
        assert!((units("报错ab") - 3.16).abs() < 1e-3);
    }

    #[test]
    fn folding_keeps_every_piece_within_the_limit_and_loses_nothing() {
        let long = format!("{} {}", "x".repeat(80), "y".repeat(30));
        let pieces = fold(&long, 20.0);
        assert!(pieces.iter().all(|p| units(p) <= 20.0), "{pieces:?}");
        assert_eq!(pieces.concat(), long);
        assert_eq!(fold("短", 20.0), ["短"]);
    }

    #[test]
    fn a_report_becomes_screen_lines_with_the_host_frame_left_out() {
        let detail = "query 出错：weather/init.lua:47: attempt to index a nil value\nstack traceback:\n\tweather/init.lua:47: in function 'refresh'\n\t[C]: in ?";
        let lines = detail_lines(detail);
        let text: Vec<&str> = lines.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, [
            "query 出错：weather/init.lua:47: attempt to index a nil value",
            "stack traceback:",
            "weather/init.lua:47: in function 'refresh'",
        ]);
        assert_eq!(lines.iter().map(|(_, frame)| *frame).collect::<Vec<_>>(), [false, false, true]);
        // 三行文字 + 内边距 24 + 行距 12 + 按钮 32
        assert_eq!(detail_h(detail), 24.0 + 48.0 + 12.0 + 32.0);
    }

    #[test]
    fn home_paths_are_shown_with_a_tilde() {
        let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/home/nobody"));
        assert_eq!(home_tilde(Path::new(&format!("{home}/.config/antdock/plugins"))), "~/.config/antdock/plugins");
        assert_eq!(home_tilde(Path::new("/opt/antdock/plugins")), "/opt/antdock/plugins");
        assert_eq!(quote(Path::new("/tmp/it's")), "'/tmp/it'\\''s'");
    }

    /// 把插件页的每一种样子都搭一遍（空状态、列表、报错条、展开的调用栈、悬停、刚复制过），
    /// 顺带核对算出来的表面高度跟着内容变。只保证搭视图不出 panic：渲染得开面板才看得到。
    /// 不碰会写配置文件的消息（拨开关）——那是用户的配置
    #[test]
    fn the_plugins_page_builds_in_every_state_and_the_height_follows() {
        let make = |id: &str, kind: Option<Kind>| plugin::Plugin {
            id: id.to_string(),
            dir: std::env::temp_dir().join("antdock-config-view"),
            builtin: false,
            manifest: kind.map(|kind| plugin::Manifest {
                name: id.to_string(),
                version: String::from("1.0"),
                kind,
                keyword: None,
                entry: String::from("main.lua"),
                icon: None,
                width: 96,
                timer_ms: 0,
            }),
            error: kind.is_none().then(|| String::from("plugin.toml 的 kind 不认识")),
        };
        let (mut panel, _) = Panel::new();
        let _ = panel.update(Message::SwitchTab(Tab::Plugins));
        // 目录里什么都没有
        panel.plugins.clear();
        assert_eq!(panel.page_h(), frame_h(EMPTY_H));
        let _ = panel.view();

        // 四行：两个好的（其中一个是 Dock 小部件）、一个跑出过错的、一个清单坏的。
        // 清单坏的从一开始就带着报错条（高 96）
        panel.plugins = vec![make("ok", Some(Kind::Launcher)), make("oops", Some(Kind::Launcher)), make("bad", None), make("clock", Some(Kind::Dock))];
        let plain = panel.page_h();
        let _ = panel.view();
        assert_eq!(plain, frame_h(8.0 + PLUGIN_TOOLBAR_H + 12.0 + 3.0 * PLUGIN_ROW + PLUGIN_ROW_ERROR + 3.0 * PLUGIN_ROW_GAP + 24.0));

        // 跑出过错的也挂上报错条：高出 32（8 的间距 + 24 的条）
        let detail = "query 出错：main.lua:3: 坏了\nstack traceback:\n\tmain.lua:3: in function 'query'\n\t[C]: in ?";
        panel.failures.insert(String::from("oops"), detail.to_string());
        let broken = panel.page_h();
        let _ = panel.view();
        assert_eq!(broken - plain, 32);

        let _ = panel.update(Message::PluginToggle(String::from("oops")));
        let _ = panel.update(Message::PluginHover(Some(String::from("ok"))));
        panel.copied = Some((String::from("oops"), Instant::now()));
        let opened = panel.page_h();
        let _ = panel.view();
        // 这份名单展开后高过了列表的上限：高度停在上限，多出来的滚动看
        let list = 2.0 * PLUGIN_ROW + 2.0 * PLUGIN_ROW_ERROR + 3.0 * PLUGIN_ROW_GAP;
        assert_eq!(opened - broken, (MAX_LIST_H - list) as u32);
        // 收起后回到原来的高度
        let _ = panel.update(Message::PluginToggle(String::from("oops")));
        let _ = panel.update(Message::PluginHover(None));
        assert_eq!(panel.page_h(), broken);
        let _ = panel.view();

        // 名单短一点就够不到上限：展开多少高多少
        panel.plugins.truncate(2);
        let before = panel.page_h();
        let _ = panel.update(Message::PluginToggle(String::from("oops")));
        assert_eq!(panel.page_h() - before, (PLUGIN_ROW_GAP + detail_h(detail)) as u32);
        let _ = panel.view();
        let _ = panel.update(Message::PluginToggle(String::from("oops")));
        assert_eq!(panel.page_h(), before);
        let _ = panel.view();

        // 别的页签照旧
        let _ = panel.update(Message::SwitchTab(Tab::Dock));
        let _ = panel.view();
    }
}
