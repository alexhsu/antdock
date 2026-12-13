//! 各表面共用的 UI 底座：设计 tokens 与公共部件。
//!
//! 配色、字号、圆角全部来自 FigCraft 设计稿的 tokens（design/gen/tokens.py，变量集合
//! `antdock`）。所有表面自己画深色面板，文字颜色必须显式给亮色：iced 0.14 的
//! `button::Style::default()` 的 `text_color` 是黑色，自定义按钮样式若用
//! `..Default::default()` 收尾就会变成深底黑字。

use std::path::Path;
use std::sync::LazyLock;

use iced::widget::{button, container, image, svg, text, Space};
use iced::border::Radius;
use iced::{Background, Border, Color, Element, Length, Shadow, Vector};

use crate::apps::DesktopApp;
use crate::config::{Align, Edge, VPos};

// ---------------------------------------------------------------- 颜色

/// 不透明底色 #1A1D24
pub const BG_BASE: Color = Color { r: 26.0 / 255.0, g: 29.0 / 255.0, b: 36.0 / 255.0, a: 1.0 };
/// Dock 表面 #1A1D24EB（92%）
pub const BG_DOCK: Color = Color { r: 26.0 / 255.0, g: 29.0 / 255.0, b: 36.0 / 255.0, a: 235.0 / 255.0 };
/// 启动器 / 切换器面板 #1A1D24F5（96%）
pub const BG_PANEL: Color = Color { r: 26.0 / 255.0, g: 29.0 / 255.0, b: 36.0 / 255.0, a: 245.0 / 255.0 };
/// 设置面板卡片 #1A1D24FA（98%）
pub const BG_CARD: Color = Color { r: 26.0 / 255.0, g: 29.0 / 255.0, b: 36.0 / 255.0, a: 250.0 / 255.0 };
/// 提示气泡 #0F1115F2
pub const BG_TOOLTIP: Color = Color { r: 15.0 / 255.0, g: 17.0 / 255.0, b: 21.0 / 255.0, a: 242.0 / 255.0 };
/// 凸起的表面：快捷键提示、窗口图标底（白 6%）
pub const RAISED: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 15.0 / 255.0 };
/// 悬停底色（白 10%）
pub const HOVER: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 26.0 / 255.0 };
/// 选中的分段（白 15%）
pub const ACTIVE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 38.0 / 255.0 };
/// 选中的列表行（琥珀 18%）
pub const SELECTED: Color = Color { r: 245.0 / 255.0, g: 181.0 / 255.0, b: 68.0 / 255.0, a: 46.0 / 255.0 };
/// 发丝线（白 8%）
pub const HAIRLINE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 20.0 / 255.0 };
/// 重一点的线：面板里的分隔线（白 16%）
pub const LINE_STRONG: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 41.0 / 255.0 };
/// 选中列表行的描边（琥珀 35%）
pub const LINE_ACCENT: Color = Color { r: 245.0 / 255.0, g: 181.0 / 255.0, b: 68.0 / 255.0, a: 89.0 / 255.0 };
/// 正文
pub const TEXT_PRIMARY: Color = Color { r: 236.0 / 255.0, g: 238.0 / 255.0, b: 242.0 / 255.0, a: 1.0 };
/// 次要文字
pub const TEXT_SECONDARY: Color = Color { r: 166.0 / 255.0, g: 173.0 / 255.0, b: 187.0 / 255.0, a: 1.0 };
/// 辅助文字：页脚提示、占位符
pub const TEXT_TERTIARY: Color = Color { r: 129.0 / 255.0, g: 138.0 / 255.0, b: 156.0 / 255.0, a: 1.0 };
/// 强调色（琥珀）
pub const ACCENT: Color = Color { r: 245.0 / 255.0, g: 181.0 / 255.0, b: 68.0 / 255.0, a: 1.0 };
/// 强调色底上的文字
pub const ON_ACCENT: Color = Color { r: 28.0 / 255.0, g: 21.0 / 255.0, b: 8.0 / 255.0, a: 1.0 };
/// 危险（保存失败等）
pub const DANGER: Color = Color { r: 1.0, g: 122.0 / 255.0, b: 122.0 / 255.0, a: 1.0 };
/// 危险色的淡底（出错的报错条）
pub const DANGER_SOFT: Color = Color { r: 1.0, g: 122.0 / 255.0, b: 122.0 / 255.0, a: 41.0 / 255.0 };
/// 成功
pub const SUCCESS: Color = Color { r: 90.0 / 255.0, g: 210.0 / 255.0, b: 152.0 / 255.0, a: 1.0 };

/// 正文（旧名，= `TEXT_PRIMARY`）
pub const TEXT: Color = TEXT_PRIMARY;
/// 次要文字（旧名，= `TEXT_SECONDARY`）
pub const DIM: Color = TEXT_SECONDARY;

// ---------------------------------------------------------------- 字号与尺寸

/// 输入文字（启动器 / 切换器的搜索框）
pub const SIZE_DISPLAY: f32 = 20.0;
/// 面板标题
pub const SIZE_TITLE: f32 = 18.0;
/// 正文：列表行、设置项
pub const SIZE_BODY: f32 = 14.0;
/// 按钮、页签、提示气泡
pub const SIZE_LABEL: f32 = 13.0;
/// 页脚提示、次要信息
pub const SIZE_CAPTION: f32 = 12.0;

/// Dock 图标按钮的边长（逻辑像素）。菜单靠「这么大的是图标按钮」在控件树里认它们
pub const BTN: f32 = 48.0;

// ---------------------------------------------------------------- 表面与控件样式

/// 一个不带颜色（即不显形）的圆角描边，或者配 HAIRLINE 当发丝线用
pub fn solid_border(radius: f32) -> Border {
    Border { radius: radius.into(), ..Border::default() }
}

/// 自定义按钮样式的公共底座（文字用亮色）
pub fn text_style() -> button::Style {
    button::Style { text_color: TEXT, ..button::Style::default() }
}

/// 无底色的文字按钮：悬停、按下时一块淡圆角底。右键菜单项用它
pub fn plain_btn_style(_t: &iced::Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(Background::Color(HOVER)),
        _ => None,
    };
    button::Style { background, border: solid_border(8.0), ..text_style() }
}

/// 面板底：底色 + 圆角 + 1px 发丝描边 + 投影。投影画在表面范围外会被裁掉，
/// 所以启动器 / 切换器的表面比面板大一圈（见 `config::panel_surface`）；
/// 裁掉的地方（Dock、设置面板）投影不显形，无害
pub fn panel(bg: Color, radii: impl Into<Radius>) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: Border { radius: radii.into(), color: HAIRLINE, width: 1.0 },
        shadow: Shadow { color: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.35 }, offset: Vector::new(0.0, 12.0), blur_radius: 28.0 },
        ..container::Style::default()
    }
}

/// Dock 条的圆角（24）：贴边占满时只圆内侧两角，居中显示时四角全圆
pub fn dock_radii(edge: Edge, align: Align) -> Radius {
    let (top_left, top_right, bottom_right, bottom_left) = match (align, edge) {
        (Align::Center, _) => (24.0, 24.0, 24.0, 24.0),
        (_, Edge::Top) => (0.0, 0.0, 24.0, 24.0),
        (_, Edge::Bottom) => (24.0, 24.0, 0.0, 0.0),
        (_, Edge::Left) => (0.0, 24.0, 24.0, 0.0),
        (_, Edge::Right) => (24.0, 0.0, 0.0, 24.0),
    };
    Radius { top_left, top_right, bottom_right, bottom_left }
}

/// 启动器 / 切换器面板的圆角（20）：贴上 / 下边的那一侧不圆
pub fn panel_radii(pos: VPos) -> Radius {
    let (top_left, top_right, bottom_right, bottom_left) = match pos {
        VPos::Top => (0.0, 0.0, 20.0, 20.0),
        VPos::Center => (20.0, 20.0, 20.0, 20.0),
        VPos::Bottom => (20.0, 20.0, 0.0, 0.0),
    };
    Radius { top_left, top_right, bottom_right, bottom_left }
}

/// 启动器 / 切换器的列表行。选中 = 琥珀 18% 的底 + 琥珀描边；悬停 = 白 10%
pub fn list_row(selected: bool, hovered: bool) -> button::Style {
    let background = if selected {
        Some(Background::Color(SELECTED))
    } else if hovered {
        Some(Background::Color(HOVER))
    } else {
        None
    };
    let border = if selected {
        Border { radius: 12.0.into(), color: LINE_ACCENT, width: 1.0 }
    } else {
        solid_border(12.0)
    };
    button::Style { background, border, ..text_style() }
}

/// Dock 固定栏的应用图标按钮：平时透明，悬停一块圆角底
pub fn app_button_style(_t: &iced::Theme, status: button::Status) -> button::Style {
    let background =
        (status == button::Status::Hovered || status == button::Status::Pressed).then_some(Background::Color(HOVER));
    button::Style { background, border: solid_border(16.0), ..text_style() }
}

/// Dock 的窗口图标按钮：常驻一块淡底（和启动器里的窗口图标一个意思），悬停略亮
pub fn window_tile_style(_t: &iced::Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(Background::Color(HOVER)),
        _ => Some(Background::Color(RAISED)),
    };
    button::Style { background, border: solid_border(12.0), ..text_style() }
}

/// 无处不在的透明按钮（位置选择器里只画内容、按钮本身不显形的那些）
pub fn clear_button_style(_t: &iced::Theme, _status: button::Status) -> button::Style {
    button::Style { ..text_style() }
}

/// 提示气泡的底：更深的底色 + 发丝描边
pub fn tooltip_style(_t: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_TOOLTIP)),
        border: Border { radius: 8.0.into(), color: HAIRLINE, width: 1.0 },
        ..container::Style::default()
    }
}

/// 一条 1px 的水平发丝分隔线
pub fn hairline<'a, Message: 'a>() -> Element<'a, Message> {
    container(Space::new().width(Length::Fill).height(Length::Fixed(1.0)))
        .width(Length::Fill)
        .style(|_t| container::Style {
            background: Some(Background::Color(HAIRLINE)),
            ..container::Style::default()
        })
        .into()
}

/// 页脚里的快捷键提示（Esc / ↵ / ↑↓ 这样的按键小片）
pub fn kbd_chip<'a, Message: 'a>(key: &'static str) -> Element<'a, Message> {
    container(text(key).size(SIZE_CAPTION).color(TEXT_SECONDARY))
        .padding([3, 8])
        .style(|_t| container::Style {
            background: Some(Background::Color(RAISED)),
            border: Border { radius: 8.0.into(), color: HAIRLINE, width: 1.0 },
            ..container::Style::default()
        })
        .into()
}

// ---------------------------------------------------------------- 图标字形

/// 界面自带的几个小图标（24×24 线条，白色描边，用 `.color()` 染色）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Search,
    Gear,
    Power,
    Close,
    /// 警告：出错的报错条
    Warn,
    /// 展开 / 收起（折角朝下 / 朝上）
    ChevronDown,
    ChevronUp,
    /// 「打开插件目录」按钮
    Folder,
    /// 「复制」按钮
    Copy,
    /// 插件的通用图标：插件没给自己配图标时用
    Puzzle,
}

/// 头四个字形当初是照着设计稿手写的（描边 2）；后面的直接取自设计稿的路径（描边 1.75）
const SEARCH_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><path d="M21 21l-4.35-4.35"/></svg>"##;
const GEAR_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>"##;
const POWER_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18.36 6.64a9 9 0 1 1-12.73 0"/><line x1="12" y1="2" x2="12" y2="10"/></svg>"##;
const CLOSE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>"##;
const WARN_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="8.5"/><path d="M12 7.8v4.8"/><path d="M11.99 15.8h.02"/></svg>"##;
const CHEVRON_DOWN_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M6 9l6 6 6-6"/></svg>"##;
const CHEVRON_UP_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M6 15l6-6 6 6"/></svg>"##;
const FOLDER_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7.2v11.2h18V9.4a1 1 0 0 0-1-1h-9.4l-2-2.2H4a1 1 0 0 0-1 1z"/></svg>"##;
const COPY_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><rect x="7.25" y="7.25" width="13" height="13" rx="2.2"/><path d="M3.75 15.25V5.75a2 2 0 0 1 2-2h9.5"/></svg>"##;
/// 拼图块：上边和右边各凸出一个圆头
const PUZZLE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 19.5V7.5h5a3 3 0 0 1 6 0h5v3a3 3 0 0 1 0 6v3z"/></svg>"##;

static SEARCH_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(SEARCH_SVG.as_bytes()));
static GEAR_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(GEAR_SVG.as_bytes()));
static POWER_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(POWER_SVG.as_bytes()));
static CLOSE_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(CLOSE_SVG.as_bytes()));
static WARN_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(WARN_SVG.as_bytes()));
static CHEVRON_DOWN_HANDLE: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(CHEVRON_DOWN_SVG.as_bytes()));
static CHEVRON_UP_HANDLE: LazyLock<svg::Handle> =
    LazyLock::new(|| svg::Handle::from_memory(CHEVRON_UP_SVG.as_bytes()));
static FOLDER_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(FOLDER_SVG.as_bytes()));
static COPY_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(COPY_SVG.as_bytes()));
static PUZZLE_HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| svg::Handle::from_memory(PUZZLE_SVG.as_bytes()));

/// 一个界面字形（边长 `size`，染成 `color`）
pub fn glyph<'a, Message>(g: Glyph, size: f32, color: Color) -> Element<'a, Message>
where
    Message: Clone + 'a,
{
    let handle = match g {
        Glyph::Search => &SEARCH_HANDLE,
        Glyph::Gear => &GEAR_HANDLE,
        Glyph::Power => &POWER_HANDLE,
        Glyph::Close => &CLOSE_HANDLE,
        Glyph::Warn => &WARN_HANDLE,
        Glyph::ChevronDown => &CHEVRON_DOWN_HANDLE,
        Glyph::ChevronUp => &CHEVRON_UP_HANDLE,
        Glyph::Folder => &FOLDER_HANDLE,
        Glyph::Copy => &COPY_HANDLE,
        Glyph::Puzzle => &PUZZLE_HANDLE,
    };
    svg::Svg::new(LazyLock::force(handle).clone())
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_t, _s| svg::Style { color: Some(color) })
        .into()
}

/// 图标位的底：一块凸起的圆角小方块，里面放一个字或字形。插件没有图标图片时用它
pub fn tile<'a, Message>(content: Element<'a, Message>, size: f32) -> Element<'a, Message>
where
    Message: Clone + 'a,
{
    container(content)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .align_x(iced::Alignment::Center)
        .align_y(iced::Alignment::Center)
        .style(move |_t| {
            container::Style { background: Some(Background::Color(RAISED)), border: solid_border((size * 0.3).max(8.0)), ..container::Style::default() }
        })
        .into()
}

// ---------------------------------------------------------------- 应用图标部件

/// 图标部件（边长 `size`）。`path` 为空时退化为 `fallback` 的首字母。
///
/// 位图走 image 部件，SVG 必须走 svg 部件：image 部件只接位图解码器，
/// 喂给它 `.svg` 会解码失败并画成一片空白（hicolor 里有大量应用图标是 SVG）。
pub fn icon<'a, Message>(path: Option<&Path>, fallback: &str, size: f32) -> Element<'a, Message>
where
    Message: Clone + 'a,
{
    match path {
        Some(path) if is_svg(path) => svg::Svg::from_path(path.to_path_buf())
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .into(),
        Some(path) => image(path.to_path_buf())
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .into(),
        None => text(fallback.chars().next().unwrap_or('?')).size(size * 0.5).into(),
    }
}

/// 应用图标部件（边长 `size`）。没有图标时退化为名称首字母。
pub fn app_icon<'a, Message>(app: &DesktopApp, size: f32) -> Element<'a, Message>
where
    Message: Clone + 'a,
{
    icon(app.icon.as_deref(), &app.name, size)
}

fn is_svg(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("svg" | "svgz")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 圆角映射：贴边占满只圆内侧两角，居中全圆
    #[test]
    fn dock_radii_rounds_the_inner_corners_when_flush() {
        let r = |tl: f32, tr: f32, br: f32, bl: f32| {
            Radius { top_left: tl, top_right: tr, bottom_right: br, bottom_left: bl }
        };
        assert_eq!(dock_radii(Edge::Bottom, Align::Fill), r(24.0, 24.0, 0.0, 0.0));
        assert_eq!(dock_radii(Edge::Top, Align::Fill), r(0.0, 0.0, 24.0, 24.0));
        assert_eq!(dock_radii(Edge::Left, Align::Fill), r(0.0, 24.0, 24.0, 0.0));
        assert_eq!(dock_radii(Edge::Right, Align::Fill), r(24.0, 0.0, 0.0, 24.0));
        assert_eq!(dock_radii(Edge::Bottom, Align::Center), r(24.0, 24.0, 24.0, 24.0));
        // 面板：贴上边只圆下面的角
        assert_eq!(panel_radii(VPos::Top), r(0.0, 0.0, 20.0, 20.0));
        assert_eq!(panel_radii(VPos::Center), r(20.0, 20.0, 20.0, 20.0));
        assert_eq!(panel_radii(VPos::Bottom), r(20.0, 20.0, 0.0, 0.0));
    }

    /// 字形都能解析成合法的 SVG 句柄
    #[test]
    fn glyphs_parse() {
        for g in [Glyph::Search, Glyph::Gear, Glyph::Power, Glyph::Close] {
            let _ = glyph::<()>(g, 20.0, TEXT_PRIMARY);
        }
    }
}
