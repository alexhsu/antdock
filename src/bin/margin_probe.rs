//! margin 运行时改动探针 v2：逐个加入 dock 的要素，定位哪个环节把后续的 layer-shell
//! 动作卡住。时间线（每步都打日志）：
//!   t=2s  MarginChange 主表面（v1 已证实在锁屏会话里也能生效，作为对照）
//!   t=4s  NewLayerShell 建第二个表面（模拟自动隐藏的热区）
//!   t=6s  SetInputRegion 主表面（dock 把输入区域设成只有条本身）
//!   t=8s  MarginChange 主表面（如果这步不动而 t=2s 动了，就是前两步弄坏了管线）
//!   t=10s MarginChange 第二个表面
//! `hyprctl layers` 里看 namespace margin-probe / margin-probe-hot 的 xywh。

use iced::widget::text;
use iced::{Element, Subscription, Task};
use iced_exwlshell::daemon;
use iced_exwlshell::reexport::{Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_exwlshell_message;

#[to_exwlshell_message]
#[derive(Debug, Clone)]
enum Message {
    /// 运行时建好了表面，记下它的窗口 id（同 dock 的 MainSurface）
    Surface(iced::window::Id),
    /// 计时步：第几秒
    Step(u32),
}

struct Probe {
    main: Option<iced::window::Id>,
    hot: Option<iced::window::Id>,
}

impl Probe {
    fn namespace() -> String {
        String::from("margin-probe")
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::run(|| {
            iced::stream::channel(8, async |mut output| {
                let mut t = 0u32;
                loop {
                    futures_timer::Delay::new(std::time::Duration::from_secs(1)).await;
                    t += 1;
                    let _ = output.try_send(Message::Step(t));
                }
            })
        })
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Surface(id) => {
                eprintln!("probe: 新表面 {id:?}");
                if self.main.is_none() {
                    self.main = Some(id);
                } else if self.hot.is_none() {
                    self.hot = Some(id);
                }
                Task::none()
            }
            Message::Step(t) => {
                let mut task = Task::none();
                // t≥10 之后每秒都给两个表面各发一次 margin（left 按 t 抖动），反复观察；
                // t=16 结束
                if t >= 10 {
                    if t >= 16 {
                        eprintln!("probe: 结束");
                        std::process::exit(0);
                    }
                    eprintln!(
                        "probe: t={t} MarginChange 主→{:?} hot→{:?}",
                        self.main.is_some(),
                        self.hot.is_some()
                    );
                    task = Task::batch([
                        self.margin(self.main, -500 - (t - 10) as i32),
                        self.margin(self.hot, -20 - (t - 10) as i32),
                    ]);
                    return task;
                }
                match t {
                    2 => {
                        eprintln!("probe: t=2 MarginChange 主表面 left=-300");
                        task = self.margin(self.main, -300);
                    }
                    4 => {
                        eprintln!("probe: t=4 NewLayerShell 第二个表面");
                        let id = iced::window::Id::unique();
                        self.hot = Some(id);
                        task = Task::done(Message::NewLayerShell {
                            settings: NewLayerShellSettings {
                                size: LayerSize::fill_height(6),
                                layer: Layer::Top,
                                anchor: Anchor::Left | Anchor::Top | Anchor::Bottom,
                                exclusive_zone: Some(0),
                                margin: Some(Margin::default()),
                                keyboard_interactivity: KeyboardInteractivity::None,
                                output_option: OutputOption::LastOutput,
                                events_transparent: false,
                                namespace: Some(String::from("margin-probe-hot")),
                                ..Default::default()
                            },
                            id,
                        });
                    }
                    6 => {
                        let Some(id) = self.main else { return Task::none() };
                        eprintln!("probe: t=6 SetInputRegion 主表面（只剩上半 300 物理像素的输入区）");
                        task = Task::done(Message::SetInputRegion {
                            id,
                            callback: iced_exwlshell::actions::RegionActionCB::new(move |region| {
                                let _ = region.add(0, 0, 10000, 300);
                            }),
                        });
                    }
                    8 => {
                        eprintln!("probe: t=8 MarginChange 主表面 left=-500");
                        task = self.margin(self.main, -500);
                    }
                    _ => {}
                }
                task
            }
            _ => Task::none(),
        }
    }

    fn margin(&self, id: Option<iced::window::Id>, left: i32) -> Task<Message> {
        let Some(id) = id else { return Task::none() };
        Task::done(Message::MarginChange { id, margin: Margin { left, top: 0, right: 0, bottom: 0 } })
    }

    fn view(&self, window: iced::window::Id) -> Element<'_, Message> {
        if Some(window) == self.hot {
            return iced::widget::Space::new().into();
        }
        text("probe").into()
    }

    fn style(_p: &Probe, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: iced::Color::from_rgba(0.2, 0.4, 0.8, 0.6),
            text_color: iced::Color::WHITE,
        }
    }
}

fn main() -> Result<(), iced_exwlshell::Error> {
    daemon(
        || (Probe { main: None, hot: None }, Task::none()),
        Probe::namespace,
        Probe::update,
        Probe::view,
    )
    .style(Probe::style)
    .subscription(Probe::subscription)
    .on_new_shell(|info: iced_exwlshell::shell::ShellInfo| {
        (info.shell == iced_exwlshell::shell::ShellType::LayerShell)
            .then_some(Message::Surface(info.window))
    })
    .wl_settings(ExWlSettings {
        layer_settings: LayerShellSettings {
            size: LayerSize::fill_height(100),
            exclusive_zone: 0,
            anchor: Anchor::Left | Anchor::Top | Anchor::Bottom,
            layer: Layer::Top,
            start_mode: StartMode::Active,
            margin: Margin { left: 10, top: 0, right: 0, bottom: 0 },
            ..Default::default()
        },
        ..Default::default()
    })
    .run()
}
