//! Dock 图标的右键菜单：菜单里有什么、弹出面摆在哪、右键落在哪个图标上。
//!
//! 菜单是一个 xdg_popup——iced_exwlshell 多窗口模式下的另一个 iced 窗口，`Dock::view` 按窗口
//! id 分发视图。合成器让它抓取输入：点菜单外面，它自己就关了（关闭事件回到 Dock 清状态）。

use iced::advanced::widget::operation::Scrollable;
use iced::advanced::widget::{operate, operation::{Operation, Outcome}};
use iced::widget::{button, column, container, text};
use iced::{Element, Length, Point, Rectangle, Task, Vector, window};
use iced_exwlshell::actions::IcedNewPopupSettings;
use iced_exwlshell::reexport::{PixelSize, PopupAnchor, PopupGravity, Position};

use antdock::apps::DesktopApp;
use antdock::config::Edge;
use antdock::style::{plain_btn_style, text_style, BTN, BG_CARD, TEXT_TERTIARY};

use crate::Message;

/// 菜单弹出面的宽度（逻辑像素）
const WIDTH: u32 = 220;
/// 一行菜单项的高度、弹出面的内边距（逻辑像素）
const ROW: f32 = 32.0;
const PAD: f32 = 6.0;
/// 菜单和 dock 表面之间留的缝（逻辑像素）
const CLEARANCE: f32 = 4.0;

/// 右键菜单是为哪个图标弹的
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconTarget {
    /// 固定栏里的第几个应用
    Pinned(usize),
    /// 窗口栏里的哪个窗口（toplevel 槽位 id）
    Window(u64),
}

/// 选了菜单项之后要做的事
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    Pin(String),
    Unpin(String),
    /// 回到自动选择：系统默认的文件管理器 / 终端 / 浏览器 / 邮件客户端
    Auto,
}

/// 菜单里的一行。`action` 为空的是说明文字，点了没反应
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub label: String,
    pub action: Option<MenuAction>,
}

/// 开着的菜单：弹出面的窗口 id 和它的条目
#[derive(Debug, Clone)]
pub struct Menu {
    pub id: window::Id,
    pub entries: Vec<MenuEntry>,
}

/// 给一个图标配菜单项。
///
/// `app` 是图标背后的应用：固定栏的图标一定有；窗口图标要认得出窗口类名对应的 desktop 文件
/// 才有，认不出就只能说明一句。`pinned` 是这个应用此刻固定着没有，`auto` 是固定名单还处于
/// 自动选择
pub fn entries(target: IconTarget, app: Option<&DesktopApp>, pinned: bool, auto: bool) -> Vec<MenuEntry> {
    let Some(app) = app else {
        return vec![note("认不出所属应用，无法固定")];
    };
    let entry = if pinned {
        MenuEntry {
            label: format!("取消固定 {}", app.name),
            action: Some(MenuAction::Unpin(app.id.clone())),
        }
    } else {
        MenuEntry {
            label: format!("固定 {}", app.name),
            action: Some(MenuAction::Pin(app.id.clone())),
        }
    };
    let mut entries = vec![entry];
    // 名单一旦被用户改过就不再自动跟着系统默认程序走，所以在固定栏图标的菜单里留一条回去的路
    if matches!(target, IconTarget::Pinned(_)) && !auto {
        entries.push(MenuEntry {
            label: String::from("恢复默认的固定应用"),
            action: Some(MenuAction::Auto),
        });
    }
    entries
}

fn note(label: &str) -> MenuEntry {
    MenuEntry { label: String::from(label), action: None }
}

/// `rows` 行菜单的弹出面多大
pub fn size(rows: usize) -> PixelSize {
    let height = (rows.max(1) as f32 * ROW + 2.0 * PAD).ceil() as u32;
    PixelSize::try_px(WIDTH, height).expect("菜单的宽高都不会是 0")
}

/// 弹出面的摆法：贴着图标朝 dock 外的那一侧展开，沿着 dock 的方向对着图标居中，和 dock
/// 表面之间留一条缝。`bounds` 是图标在 dock 表面里的矩形，`thickness` 是 dock 的粗细
pub fn popup(
    parent: window::Id,
    edge: Edge,
    bounds: Rectangle,
    thickness: f32,
    rows: usize,
) -> IcedNewPopupSettings {
    // 图标在 dock 的粗细方向上居中，到表面边缘的距离由此算
    let inset = (thickness - BTN) / 2.0;
    let gap = inset + CLEARANCE;
    // 锚点矩形 = 图标矩形朝 dock 外挪 gap；锚在矩形朝外的那条边上，菜单从那条边往外长
    let (x, y, anchor, gravity) = match edge {
        Edge::Bottom => (bounds.x, bounds.y - gap, PopupAnchor::Top, PopupGravity::Top),
        Edge::Top => (bounds.x, bounds.y + gap, PopupAnchor::Bottom, PopupGravity::Bottom),
        Edge::Right => (bounds.x - gap, bounds.y, PopupAnchor::Left, PopupGravity::Left),
        Edge::Left => (bounds.x + gap, bounds.y, PopupAnchor::Right, PopupGravity::Right),
    };
    let position = Position::new(x.round() as i32, y.round() as i32);
    let anchor_size = PixelSize::try_px(bounds.width.round() as u32, bounds.height.round() as u32)
        .expect("图标按钮不会是 0 像素");
    IcedNewPopupSettings::new(parent, size(rows), position, anchor_size)
        .anchor(anchor)
        .gravity(gravity)
}

/// 弹出面的内容：一列菜单项。说明行画成暗字，点不出任何东西。
/// 菜单底是一张圆角卡片——弹出面的表面背景是透明的（dock 的样式全局生效），
/// 卡片由这层 container 画
pub fn view(menu: &Menu) -> Element<'_, Message> {
    let items = menu.entries.iter().enumerate().map(|(index, entry)| {
        let item = button(text(entry.label.as_str()).size(14))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([0, 10]);
        match entry.action {
            // 带上菜单的窗口 id：消息回来时好认出是哪一个菜单里点的
            Some(_) => item.on_press(Message::MenuPick(menu.id, index)).style(plain_btn_style).into(),
            None => item.style(note_style).into(),
        }
    });
    container(column(items).padding(PAD).width(Length::Fill).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| antdock::style::panel(BG_CARD, 12.0))
        .into()
}

/// 说明行：暗字，不画悬停底色
fn note_style(_t: &iced::Theme, _status: button::Status) -> button::Style {
    button::Style { text_color: TEXT_TERTIARY, ..text_style() }
}

/// 这趟控件树遍历是为谁跑的：右键菜单要的是光标压着的图标，拖动排序要的是固定栏每个槽位的位置
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    Menu,
    Press,
    /// 悬停提示：光标压着哪个图标（不弹菜单、不参与拖动）
    Hover,
}

/// 控件树遍历的结果
#[derive(Debug, Clone)]
pub struct Icons {
    /// 光标压着的图标，和它在表面上露出来的那一部分；没压着图标是 None
    pub hit: Option<(IconTarget, Rectangle)>,
    /// 每个图标在表面上的矩形，先后顺序同遍历时给的名单（先固定的应用，后打开的窗口）
    pub rects: Vec<Rectangle>,
}

/// 遍历 dock 的控件树，找出图标的位置；结果以 [`Message::IconsFound`] 回来
pub fn icons_at(query: Query, cursor: Point, targets: Vec<IconTarget>) -> Task<Message> {
    operate(IconAt {
        query,
        cursor,
        targets,
        seen: 0,
        last: None,
        scrolled: Vec::new(),
        hit: None,
        rects: Vec::new(),
    })
}

/// [`icons_at`] 用的控件树遍历。
///
/// 应用图标、窗口图标的按钮都是 BTN×BTN，在布局里的先后顺序和 `targets` 一致：这么大的
/// 容器数过去第几个，就是第几个图标。顺带记下每个按钮的矩形——弹出菜单要贴着它摆，
/// 拖动排序要拿固定栏的槽位当落点
#[derive(Debug)]
struct IconAt {
    query: Query,
    cursor: Point,
    targets: Vec<IconTarget>,
    /// 已经数过几个图标按钮
    seen: usize,
    /// 上一个数过的图标按钮。每个图标是两层同样大的容器（tooltip 包着按钮），连着出现只算一个
    last: Option<Rectangle>,
    /// 正走过的滚动区：可视范围，和它的内容被滚动的位移。布局里的坐标不带滚动量，
    /// 图标画到表面上时要减掉它
    scrolled: Vec<(Rectangle, Vector)>,
    hit: Option<(IconTarget, Rectangle)>,
    /// 每个图标在表面上的矩形（已经减掉滚动量，没有裁到可视范围里）
    rects: Vec<Rectangle>,
}

impl Operation<Message> for IconAt {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Message>)) {
        operate(self);
    }

    fn container(&mut self, _id: Option<&iced::widget::Id>, bounds: Rectangle) {
        if !is_icon(bounds) || self.last == Some(bounds) {
            return;
        }
        self.last = Some(bounds);
        let index = self.seen;
        self.seen += 1;
        // 减掉滚动量才是图标此刻在表面上的位置
        let mut moved = bounds;
        for (_, shift) in &self.scrolled {
            moved = moved - *shift;
        }
        self.rects.push(moved);
        if self.hit.is_some() {
            return;
        }
        // 滚出可视范围的那部分不感应右键
        let mut shown = moved;
        for (viewport, _) in &self.scrolled {
            let Some(visible) = shown.intersection(viewport) else {
                return;
            };
            shown = visible;
        }
        if shown.contains(self.cursor) {
            self.hit = self.targets.get(index).map(|target| (*target, shown));
        }
    }

    fn scrollable(
        &mut self,
        _id: Option<&iced::widget::Id>,
        bounds: Rectangle,
        _content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        // 走出上一个滚动区以后才会在它外面碰到下一个；套在它里面的（嵌套的）两层都留着
        self.scrolled.retain(|(viewport, _)| bounds.is_within(viewport));
        self.scrolled.push((bounds, translation));
    }

    fn finish(&self) -> Outcome<Message> {
        Outcome::Some(Message::IconsFound(self.query, Icons { hit: self.hit, rects: self.rects.clone() }))
    }
}

/// 是不是图标按钮：边长都是 BTN
fn is_icon(bounds: Rectangle) -> bool {
    (bounds.width - BTN).abs() < 0.5 && (bounds.height - BTN).abs() < 0.5
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::widget::operation::scrollable;
    use iced_exwlshell::reexport::PopupPlacement;

    fn app(id: &str, name: &str) -> DesktopApp {
        DesktopApp {
            id: id.to_string(),
            name: name.to_string(),
            exec: String::new(),
            icon: None,
            lower: String::new(),
            py_full: String::new(),
            py_initial: String::new(),
            py_name: String::new(),
            py_name_i: String::new(),
        }
    }

    fn labels(entries: &[MenuEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.label.as_str()).collect()
    }

    #[test]
    fn a_window_of_an_unknown_app_only_gets_an_explanation() {
        let list = entries(IconTarget::Window(7), None, false, true);
        assert_eq!(labels(&list), ["认不出所属应用，无法固定"]);
        assert_eq!(list[0].action, None);
    }

    #[test]
    fn the_menu_offers_the_opposite_of_the_current_state() {
        let dolphin = app("org.kde.dolphin", "Dolphin");
        // 没固定的应用（多半是窗口图标）：固定它
        let list = entries(IconTarget::Window(3), Some(&dolphin), false, true);
        assert_eq!(labels(&list), ["固定 Dolphin"]);
        assert_eq!(list[0].action, Some(MenuAction::Pin("org.kde.dolphin".into())));

        // 固定着的应用：取消固定。窗口图标上只有这一项
        let list = entries(IconTarget::Window(3), Some(&dolphin), true, false);
        assert_eq!(labels(&list), ["取消固定 Dolphin"]);
        assert_eq!(list[0].action, Some(MenuAction::Unpin("org.kde.dolphin".into())));

        // 自动选择时，固定栏图标的菜单里也只有取消固定
        let list = entries(IconTarget::Pinned(0), Some(&dolphin), true, true);
        assert_eq!(labels(&list), ["取消固定 Dolphin"]);
        // 名单被用户改过以后，固定栏图标的菜单里多一条回到自动选择的路
        let list = entries(IconTarget::Pinned(0), Some(&dolphin), true, false);
        assert_eq!(labels(&list), ["取消固定 Dolphin", "恢复默认的固定应用"]);
        assert_eq!(list[1].action, Some(MenuAction::Auto));
    }

    #[test]
    fn the_popup_sits_centred_on_the_icon_just_outside_the_dock() {
        let parent = window::Id::unique();
        // 靠右的 dock（粗 72）里一个图标：图标在粗细方向上居中，离表面左边缘 12
        let icon = Rectangle { x: 12.0, y: 300.0, width: BTN, height: BTN };
        let settings = popup(parent, Edge::Right, icon, 72.0, 2);
        assert_eq!(settings.parent, Some(parent));
        // 12（居中的留白）+ 4（缝）：锚点矩形挪到表面左边界外 4 像素，菜单贴它的左边往左长，
        // 竖直方向对着图标居中
        assert_eq!(
            settings.placement,
            PopupPlacement::Anchored { position: Position::new(-4, 300), size: PixelSize::px(48, 48) }
        );
        assert_eq!(settings.anchor, PopupAnchor::Left);
        assert_eq!(settings.gravity, PopupGravity::Left);
        // 两行：各 32，加上下内边距
        assert_eq!(settings.size, PixelSize::px(220, 76));

        // 靠下的 dock：锚点矩形挪到图标上方，菜单贴它的上边往上长
        let icon = Rectangle { x: 200.0, y: 12.0, width: BTN, height: BTN };
        let settings = popup(parent, Edge::Bottom, icon, 72.0, 1);
        assert_eq!(
            settings.placement,
            PopupPlacement::Anchored { position: Position::new(200, -4), size: PixelSize::px(48, 48) }
        );
        assert_eq!((settings.anchor, settings.gravity), (PopupAnchor::Top, PopupGravity::Top));

        // 靠上、靠左的 dock：往另一头长。锚点矩形挪到图标下方 / 右方 gap 处（12 + 16 = 28）
        let settings = popup(parent, Edge::Top, icon, 72.0, 1);
        assert_eq!(
            settings.placement,
            PopupPlacement::Anchored { position: Position::new(200, 28), size: PixelSize::px(48, 48) }
        );
        assert_eq!((settings.anchor, settings.gravity), (PopupAnchor::Bottom, PopupGravity::Bottom));
        let settings = popup(parent, Edge::Left, icon, 72.0, 1);
        assert_eq!(
            settings.placement,
            PopupPlacement::Anchored { position: Position::new(216, 12), size: PixelSize::px(48, 48) }
        );
        assert_eq!((settings.anchor, settings.gravity), (PopupAnchor::Right, PopupGravity::Right));

        // dock 更粗时图标离边缘更远（(96 - 48) / 2 = 24），缝不变：12 - 24 - 4 = -16
        let settings = popup(parent, Edge::Bottom, icon, 96.0, 1);
        assert_eq!(
            settings.placement,
            PopupPlacement::Anchored { position: Position::new(200, -16), size: PixelSize::px(48, 48) }
        );
    }

    /// 横向 dock 里第 `index` 个图标的矩形：左边距 12，间距 4，竖直方向居中在 72 里
    fn icon(index: usize) -> Rectangle {
        Rectangle { x: 12.0 + index as f32 * (BTN + 4.0), y: 14.0, width: BTN, height: BTN }
    }

    /// 一个还没走过控件树的遍历（右键菜单那一趟）
    fn walker(targets: Vec<IconTarget>, cursor: Point) -> IconAt {
        IconAt {
            query: Query::Menu,
            cursor,
            targets,
            seen: 0,
            last: None,
            scrolled: Vec::new(),
            hit: None,
            rects: Vec::new(),
        }
    }

    /// 把横向 dock 的控件树按遍历顺序喂给 `IconAt`：整行 → 每个图标两层（tooltip、按钮）→ 右端的图标按钮
    fn walk(targets: Vec<IconTarget>, cursor: Point) -> IconAt {
        let mut op = walker(targets, cursor);
        op.container(None, Rectangle { x: 0.0, y: 0.0, width: 800.0, height: 72.0 });
        for index in 0..3 {
            op.container(None, icon(index));
            op.container(None, icon(index));
        }
        op.container(None, Rectangle { x: 160.0, y: 12.0, width: 40.0, height: 40.0 });
        op
    }

    /// 遍历的最终结果
    fn found(op: &IconAt) -> Icons {
        match op.finish() {
            Outcome::Some(Message::IconsFound(Query::Menu, found)) => found,
            Outcome::Some(_) => panic!("遍历结束应该报出查询的种类"),
            _ => panic!("遍历结束应该报出光标压着的图标"),
        }
    }

    fn hit(op: &IconAt) -> Option<(IconTarget, Rectangle)> {
        found(op).hit
    }

    #[test]
    fn the_walk_reports_the_icon_under_the_cursor_and_skips_its_twin() {
        let targets = vec![IconTarget::Pinned(0), IconTarget::Pinned(1), IconTarget::Window(7)];
        // 压在第二个图标上（它连着出现两次，只算一个，所以后面的序号不会错位）
        let op = walk(targets.clone(), Point::new(12.0 + 48.0 + 20.0, 30.0));
        assert_eq!(hit(&op), Some((IconTarget::Pinned(1), icon(1))));
        // 顺带报出每个图标的位置，顺序同名单——拖动排序拿固定栏的几个当槽位
        assert_eq!(found(&op).rects, [icon(0), icon(1), icon(2)]);
        // 第三个是窗口图标
        let op = walk(targets.clone(), Point::new(12.0 + 96.0 + 43.9, 14.0));
        assert_eq!(hit(&op), Some((IconTarget::Window(7), icon(2))));
        // 第一个图标的左上角正好在按钮上
        let op = walk(targets, Point::new(12.0, 14.0));
        assert_eq!(hit(&op), Some((IconTarget::Pinned(0), icon(0))));
    }

    #[test]
    fn the_walk_ignores_everything_that_is_not_an_icon_button() {
        let targets = vec![IconTarget::Pinned(0), IconTarget::Pinned(1), IconTarget::Window(7)];
        // 两个图标之间的缝、图标外的 dock 空白、右端的图标按钮上：都没有图标
        for cursor in [Point::new(62.0, 30.0), Point::new(500.0, 30.0), Point::new(170.0, 30.0)] {
            let op = walk(targets.clone(), cursor);
            assert_eq!(hit(&op), None, "光标在 {cursor:?}");
        }
        // 图标比名单多（比如窗口刚好关了）：对不上号的那个也不认
        let op = walk(vec![IconTarget::Pinned(0)], Point::new(12.0 + 96.0 + 20.0, 30.0));
        assert_eq!(hit(&op), None);
    }

    /// 测试里滚动区的状态：`scrollable` 回调带着它，遍历不碰它
    struct NoScroll;

    impl Scrollable for NoScroll {
        fn snap_to(&mut self, _offset: scrollable::RelativeOffset<Option<f32>>) {}
        fn scroll_to(&mut self, _offset: scrollable::AbsoluteOffset<Option<f32>>) {}
        fn scroll_by(&mut self, _offset: scrollable::AbsoluteOffset, _bounds: Rectangle, _content: Rectangle) {}
    }

    /// 竖排的滚动区（dock 内容宽 48，可视范围从 6 起长 140），内容长 300，往下滚了 `shift`
    fn scroll_vertical(op: &mut IconAt, x: f32, shift: f32) {
        op.scrollable(
            None,
            Rectangle { x, y: 6.0, width: 48.0, height: 140.0 },
            Rectangle { x, y: 6.0, width: 48.0, height: 300.0 },
            Vector::new(0.0, shift),
            &mut NoScroll,
        );
    }

    /// 竖排列表里第 `index` 个图标：离栏左 2，从 6 起每个隔 4
    fn icon_v(x: f32, index: usize) -> Rectangle {
        Rectangle { x: x + 2.0, y: 6.0 + index as f32 * (BTN + 4.0), width: BTN, height: BTN }
    }

    #[test]
    fn the_walk_follows_a_scrolled_list() {
        let targets = vec![IconTarget::Pinned(0), IconTarget::Pinned(1), IconTarget::Window(7)];
        // 窗口多到要滚动，往下滚了 96：布局里第三个图标从 110 起，屏幕上在 14 起。
        // 压在可视范围最上面的是它；前两个滚出去了，光标够不着
        let mut op = walker(targets.clone(), Point::new(36.0, 28.0));
        scroll_vertical(&mut op, 12.0, 96.0);
        for index in 0..3 {
            op.container(None, icon_v(12.0, index));
            op.container(None, icon_v(12.0, index));
        }
        let moved = |index: usize| Rectangle { y: icon_v(12.0, index).y - 96.0, ..icon_v(12.0, index) };
        // 命中的是露出来的那部分：图标右边缘被 48 宽的可视范围裁掉两个像素
        assert_eq!(
            hit(&op),
            Some((IconTarget::Window(7), Rectangle { x: 14.0, y: 14.0, width: 46.0, height: BTN }))
        );
        // 位置表里滚出去的也有，同样是减掉滚动量以后的位置（前两个在可视范围上面）。
        // 没压着图标时位置表照样给全
        assert_eq!(found(&op).rects, [moved(0), moved(1), moved(2)]);
        let mut op = walker(targets.clone(), Point::new(500.0, 500.0));
        scroll_vertical(&mut op, 12.0, 96.0);
        for index in 0..3 {
            op.container(None, icon_v(12.0, index));
            op.container(None, icon_v(12.0, index));
        }
        assert_eq!(hit(&op), None);
        assert_eq!(found(&op).rects, [moved(0), moved(1), moved(2)]);

        // 只露出顶上的 36：露出来的那半感应右键，菜单贴着露出来的部分摆。
        // 宽度只有 46：图标左边缘在滚动区里 2 处，右边缘被 48 宽的可视范围裁掉
        let mut op = walker(targets.clone(), Point::new(36.0, 6.0));
        scroll_vertical(&mut op, 12.0, 116.0);
        for index in 0..3 {
            op.container(None, icon_v(12.0, index));
            op.container(None, icon_v(12.0, index));
        }
        assert_eq!(
            hit(&op),
            Some((IconTarget::Window(7), Rectangle { x: 14.0, y: 6.0, width: 46.0, height: 36.0 }))
        );

        // 并排的另一栏在它外面：不带前一个的滚动量
        let mut op = walker(targets, Point::new(84.0, 28.0));
        scroll_vertical(&mut op, 12.0, 96.0);
        scroll_vertical(&mut op, 60.0, 0.0);
        op.container(None, icon_v(60.0, 0));
        op.container(None, icon_v(60.0, 0));
        // 同样被 48 宽的可视范围裁掉右边缘两个像素
        assert_eq!(
            hit(&op),
            Some((IconTarget::Pinned(0), Rectangle { x: 62.0, y: 6.0, width: 46.0, height: BTN }))
        );
    }
}
