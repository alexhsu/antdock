//! 固定栏的拖动排序：按住一个固定应用的图标拖动，其余图标实时让位，松手后新顺序写进配置。
//!
//! 左键按下的那一刻分不清是「点一下启动应用」还是「拖动」，所以先只记下按在哪（[`Press`]），
//! 光标挪过 [`THRESHOLD`] 才算拖动（[`Drag`]）。一旦拖动开始，固定栏就不再用按钮画（见
//! `Dock::app_buttons`）：被按下的那个按钮要是还留在控件树里，松手时 iced 会把它当成一次点击，
//! 把应用启动出来。

use iced::{Point, Rectangle};

/// 光标按下后挪动多远才算拖动、而不是点一下（逻辑像素）
pub const THRESHOLD: f32 = 6.0;

/// 左键按下了，还在等两件事：布局答复按在了哪，以及光标动不动
#[derive(Debug, Clone)]
pub struct Press {
    /// 按下时光标在哪
    pub at: Point,
    /// 按在固定栏的第几个图标上。不是固定栏的图标就是 None：窗口图标、空白处拖不动
    pub icon: Option<usize>,
    /// 固定栏每个槽位在表面上的矩形。拖动期间槽位不动，动的只是里面的图标
    pub slots: Vec<Rectangle>,
}

impl Press {
    pub fn new(at: Point) -> Self {
        Self { at, icon: None, slots: Vec::new() }
    }

    /// 布局的答复：光标压着第 `icon` 个图标（`None` = 没压着），每个图标在表面上的矩形是 `rects`。
    /// 固定栏一共有 `pinned` 个图标；矩形数比它还少，槽位的位置就不可靠，不拖
    pub fn found(&mut self, icon: Option<usize>, rects: &[Rectangle], pinned: usize) {
        let Some(icon) = icon else { return };
        if icon >= pinned || rects.len() < pinned {
            return;
        }
        self.icon = Some(icon);
        self.slots = rects[..pinned].to_vec();
    }

    /// 光标挪到了 `cursor`：按在固定栏的图标上、并且挪过了 [`THRESHOLD`]，就开始拖动
    pub fn drag(&self, cursor: Point) -> Option<Drag> {
        let from = self.icon?;
        (cursor.distance(self.at) >= THRESHOLD).then(|| Drag { from, slots: self.slots.clone(), cursor })
    }
}

/// 进行中的拖动
#[derive(Debug, Clone)]
pub struct Drag {
    /// 拖的是固定栏里第几个图标
    pub from: usize,
    /// 固定栏每个槽位在表面上的矩形（开始拖动时的布局）
    pub slots: Vec<Rectangle>,
    /// 光标现在的位置
    pub cursor: Point,
}

impl Drag {
    /// 松手会落在第几个槽位
    pub fn drop(&self, horizontal: bool) -> Option<usize> {
        let distance = |slot: &Rectangle| {
            if horizontal {
                (slot.center_x() - self.cursor.x).abs()
            } else {
                (slot.center_y() - self.cursor.y).abs()
            }
        };
        // 光标沿着 dock 的方向，离哪个槽位的中线最近就是哪个；拖到 dock 外面也照这个算
        self.slots
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
            .map(|(index, _)| index)
    }
}

/// `count` 个图标里把第 `from` 个挪到第 `drop` 个位置之后的新顺序：每一格放的是原来第几个图标
pub fn order(count: usize, from: usize, drop: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..count).filter(|index| *index != from).collect();
    if from < count {
        order.insert(drop.min(order.len()), from);
    }
    order
}

/// 拖动时固定栏的样子：每一格里是原来第几个图标，被拖走的那个（它那一格空着）是 None
pub fn preview(count: usize, from: usize, drop: usize) -> Vec<Option<usize>> {
    order(count, from, drop).into_iter().map(|index| (index != from).then_some(index)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 横排的三个图标：从 12 起，每个隔 4
    fn icon(index: usize) -> Rectangle {
        Rectangle { x: 12.0 + index as f32 * 48.0, y: 14.0, width: 44.0, height: 44.0 }
    }

    #[test]
    fn a_press_becomes_a_drag_only_beyond_the_threshold_and_only_on_a_pinned_icon() {
        let slots = [icon(0), icon(1), icon(2)];
        // 按在空白处：之后怎么挪都不是拖动
        let mut press = Press::new(Point::new(200.0, 36.0));
        press.found(None, &slots, 3);
        assert!(press.drag(Point::new(260.0, 36.0)).is_none());
        // 按在窗口图标上（下标超出了固定栏）：同样拖不动
        let mut press = Press::new(Point::new(36.0, 36.0));
        press.found(Some(3), &slots, 3);
        assert!(press.drag(Point::new(96.0, 36.0)).is_none());
        // 矩形数比固定栏的图标还少（窗口刚好关了之类）：槽位的位置不可靠，不拖
        let mut press = Press::new(Point::new(36.0, 36.0));
        press.found(Some(1), &slots[..2], 3);
        assert!(press.drag(Point::new(96.0, 36.0)).is_none());

        // 按在第二个固定图标上
        let mut press = Press::new(Point::new(36.0, 36.0));
        press.found(Some(1), &slots, 3);
        // 挪了不到 6：还是点一下
        assert!(press.drag(Point::new(41.9, 36.0)).is_none());
        assert!(press.drag(Point::new(40.0, 40.0)).is_none());
        // 过了 6：开始拖动
        let drag = press.drag(Point::new(42.0, 36.0)).expect("过了阈值应该开始拖动");
        assert_eq!(drag.from, 1);
        assert_eq!(drag.slots, slots);
        assert_eq!(drag.cursor, Point::new(42.0, 36.0));
    }

    #[test]
    fn the_drop_slot_is_the_nearest_along_the_dock() {
        // 横排的 dock：只看光标的 x
        let slots = [icon(0), icon(1), icon(2)];
        let drag = |x: f32, y: f32| Drag { from: 1, slots: slots.to_vec(), cursor: Point::new(x, y) };
        assert_eq!(drag(0.0, -500.0).drop(true), Some(0));
        assert_eq!(drag(82.0, 900.0).drop(true), Some(1));
        // 两个槽位中线正中（离两边都是 24）：靠前的那个
        assert_eq!(drag(106.0, 36.0).drop(true), Some(1));
        assert_eq!(drag(106.1, 36.0).drop(true), Some(2));
        assert_eq!(drag(9000.0, 36.0).drop(true), Some(2));

        // 竖排的 dock：只看 y
        let column: Vec<Rectangle> =
            (0..3).map(|index| Rectangle { x: 14.0, y: 6.0 + index as f32 * 48.0, width: 44.0, height: 44.0 }).collect();
        let drag = Drag { from: 2, slots: column, cursor: Point::new(5000.0, 29.0) };
        assert_eq!(drag.drop(false), Some(0));
        // 一个槽位都没有：没有落点
        assert_eq!(Drag { from: 0, slots: Vec::new(), cursor: Point::new(0.0, 0.0) }.drop(false), None);
    }

    #[test]
    fn the_preview_moves_the_dragged_icon_to_the_drop_slot_and_leaves_its_own_slot_empty() {
        // 四个图标，拖第 2 个（下标 1）
        assert_eq!(order(4, 1, 0), [1, 0, 2, 3]);
        assert_eq!(order(4, 1, 1), [0, 1, 2, 3]);
        assert_eq!(order(4, 1, 3), [0, 2, 3, 1]);
        // 落点超出范围：排到最后
        assert_eq!(order(4, 1, 9), [0, 2, 3, 1]);
        // 预览里它那一格空着
        assert_eq!(preview(4, 1, 3), [Some(0), Some(2), Some(3), None]);
        assert_eq!(preview(4, 1, 1), [Some(0), None, Some(2), Some(3)]);
        // 就一个图标：没有可排的
        assert_eq!(preview(1, 0, 0), [None]);
    }
}
