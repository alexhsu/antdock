//! Dock 进程这头的小部件宿主：`kind = "dock"` 的 Lua 插件跑在 [`Hub`] 里（每个插件
//! 一个线程），这里管它们在 dock 条上的位置、重画周期和交给 iced 的画面。
//!
//! 界面线程只见 [`Widgets`]：定时器到点派 [`Request::Tick`]，点击派 [`Request::Click`]，
//! 答复（一份 [`Shape`] 画面）从 [`Widgets::drain`] 里取，画进每块小部件自己的
//! canvas [`Cache`]。启动器那头的查询状态机（[`crate::plugin::panel`]）在这里没有
//! 对应物——小部件没有输入框，只有「重画」这一件事。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::mouse;
use iced::widget::canvas::{self, Cache};
use iced::Rectangle;

use crate::config::Config;
use crate::plugin::widget::Shape;
use crate::plugin::{self, Event, Hub, Notify, Plugin, Request};

/// 一块小部件在宿主里的槽位
pub struct Slot {
    pub id: String,
    /// 清单里的宽度（逻辑像素）
    pub width: f32,
    /// 清单里的重画周期；None = 只在点击 / 加载后画一次
    timer: Option<Duration>,
    /// 距上次派 Tick 攒了多久（Tick 150ms 一拍，这里凑整）
    elapsed: Duration,
    /// 最新画面 + iced 的重画缓存
    pub view: View,
}

/// 一块小部件画布的状态：插件交来的画面和它的几何缓存。
/// 画布在 [`WidgetCanvas`]（`Program`）里画；新画面到了就 [`View::replace`]
pub struct View {
    frame: Arc<Vec<Shape>>,
    cache: Cache,
}

impl View {
    fn empty() -> View {
        View { frame: Arc::new(Vec::new()), cache: Cache::default() }
    }

    /// 换上插件刚交来的画面，下一帧重画
    fn replace(&mut self, frame: Vec<Shape>) {
        self.frame = Arc::new(frame);
        self.cache.clear();
    }
}

/// dock 条上一块小部件的画布：把 [`View`] 里攒的原语画出来，左键按下时把
/// 小部件内的坐标发回宿主。消息怎么造由调用方给（lib 不知道 dock 的 [`crate`]
/// 消息类型），`to_msg(idx, x, y)` 返回 `Some` 就发布
pub struct WidgetCanvas<'a, M> {
    slot: &'a Slot,
    /// 第几块小部件（点到了要找到它是谁）
    index: usize,
    to_msg: fn(usize, f32, f32) -> M,
}

impl<'a, M> WidgetCanvas<'a, M> {
    pub fn new(slot: &'a Slot, index: usize, to_msg: fn(usize, f32, f32) -> M) -> Self {
        WidgetCanvas { slot, index, to_msg }
    }
}

impl<M: 'static> canvas::Program<M> for WidgetCanvas<'_, M> {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let view = &self.slot.view;
        let geometry = view.cache.draw(renderer, bounds.size(), |frame| {
            for shape in view.frame.iter() {
                shape.render(frame);
            }
        });
        vec![geometry]
    }

    fn update(
        &self,
        _state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<M>> {
        let iced::event::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event else {
            return None;
        };
        let at = cursor.position_in(bounds)?;
        Some(canvas::Action::publish((self.to_msg)(self.index, at.x, at.y)))
    }
}

/// dock 条上的全部小部件
pub struct Widgets {
    /// 发现的 dock 类插件（含停用的、出错的），设置面板之外这里只用来对名单
    found: Vec<Plugin>,
    hub: Hub,
    watch: plugin::Watch,
    slots: Vec<Slot>,
}



impl Widgets {
    /// 发现插件并把该跑的加载起来（加载在各自线程上，这里不等）。
    /// `max_width` / `height`：dock 条里小部件画布的可用区域（竖向条两个都是
    /// 厚度 - 24，横向条高是厚度 - 24、宽随清单）
    pub fn new(max_width: u16, height: u16) -> Widgets {
        let mut widgets = Widgets {
            found: Vec::new(),
            hub: Hub::start(&[], None),
            watch: plugin::Watch::default(),
            slots: Vec::new(),
        };
        widgets.hub.set_widget_area(max_width, height);
        widgets.sync();
        widgets
    }

    /// 可用区域变了（厚度/方向变了）：之后（重新）加载的拿到新值，
    /// 现有槽位的宽度也按新的最大宽收一遍
    pub fn set_area(&mut self, max_width: u16, height: u16) {
        self.hub.set_widget_area(max_width, height);
        for slot in &mut self.slots {
            slot.width = slot.width.min(max_width as f32);
        }
    }

    /// 该跑的插件有没有变化（插件文件、出错记录）：变了就对一遍。返回有没有动过
    pub fn sync(&mut self) -> bool {
        if !self.watch.poll() {
            return false;
        }
        self.rescan();
        true
    }

    /// 无条件对一遍名单。配置里的开关（`[plugins] disabled`）变了 Watch 看不见——
    /// 它只盯着插件目录——配置变化那边得直接调这个
    pub fn rescan(&mut self) {
        let disabled = Config::load().plugins.disabled;
        self.reconcile(plugin::discover(), &disabled, &plugin::user_dir());
    }

    /// 对一遍该跑的小部件：新来的加载起来，不该跑的停掉、槽位撤下
    fn reconcile(&mut self, found: Vec<Plugin>, disabled: &[String], root: &Path) {
        self.hub.set_root(root);
        let usable: Vec<Plugin> = found
            .iter()
            .filter(|p| {
                // 小部件宿主只要 dock 类；开关关着或出过错的不跑
                let Some(m) = &p.manifest else { return false };
                m.kind == plugin::Kind::Dock && p.is_enabled(disabled) && plugin::failure(root, &p.id).is_none()
            })
            .cloned()
            .collect();
        self.found = found;
        let keep: HashSet<String> = usable.iter().map(|p| p.id.clone()).collect();
        let gone: Vec<String> =
            self.hub.ids().filter(|id| !keep.contains(*id)).map(str::to_string).collect();
        for id in gone {
            self.hub.remove(&id);
        }
        self.slots.retain(|s| keep.contains(&s.id));
        // 名单里还没进宿主的按顺序加载（清单宽度按可用区域的最大宽收一遍）
        let max_width = self.hub.widget_max_width();
        let fresh: Vec<&Plugin> = usable.iter().filter(|p| !self.hub.has(&p.id)).collect();
        for p in fresh {
            self.hub.add(p);
            let m = p.manifest.as_ref().expect("usable 过滤过的都有清单");
            self.slots.push(Slot {
                id: p.id.clone(),
                width: m.width.min(max_width) as f32,
                timer: (m.timer_ms > 0).then(|| Duration::from_millis(m.timer_ms as u64)),
                elapsed: Duration::ZERO,
                view: View::empty(),
            });
        }
    }

    /// 有新答复了就来这一下：把画面落到槽位上、刚加载完的派第一次重画、
    /// 出错的把槽位撤下
    pub fn drain(&mut self, now: Instant) {
        for event in self.hub.drain(now) {
            match event {
                Event::Loaded { plugin, result: Ok(()) } => {
                    // 首帧：加载完就画一次（没有 timer 的点击型小部件也靠它露出内容）
                    self.hub.send(&plugin, Request::Tick);
                }
                Event::Frame { plugin, frame } => {
                    if let Some(slot) = self.slots.iter_mut().find(|s| s.id == plugin) {
                        slot.view.replace(frame);
                    }
                }
                Event::Failed { plugin, detail } => {
                    tracing::warn!("widgets: {plugin} 被停用：{detail}");
                    self.slots.retain(|s| s.id != plugin);
                }
                // 启动器那两类事件到不了这儿（宿主里只有 dock 类插件）
                Event::Loaded { result: Err(_), .. } | Event::Results { .. } | Event::Activated { .. } => {}
            }
        }
    }

    /// 每拍（Tick 150ms）攒计时，到点的派 Tick 重画。`dt` 是这一拍多长
    pub fn tick(&mut self, dt: Duration, now: Instant) {
        let mut due = Vec::new();
        for slot in &mut self.slots {
            let Some(timer) = slot.timer else { continue };
            slot.elapsed += dt;
            if slot.elapsed >= timer {
                slot.elapsed = Duration::ZERO;
                due.push(slot.id.clone());
            }
        }
        for id in due {
            self.hub.send(&id, Request::Tick);
        }
        self.drain(now);
    }

    /// 第 `index` 块小部件被点了一下（画布内的坐标）
    pub fn click(&mut self, index: usize, x: f32, y: f32, now: Instant) {
        let Some(slot) = self.slots.get(index) else { return };
        let id = slot.id.clone();
        self.hub.send(&id, Request::Click { x, y });
        self.drain(now);
    }

    /// 界面订阅用的信号灯
    pub fn notify(&self) -> Notify {
        self.hub.notify()
    }

    /// 现在摆着的槽位（画布、宽度都从这儿取）
    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    /// 小部件的总宽度（逻辑像素，不含彼此的间距——间距归布局那头算）
    pub fn widths_total(&self) -> f32 {
        self.slots.iter().map(|s| s.width).sum()
    }
}
