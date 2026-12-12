//! PoC-3: layer-shell 测试条。
//!
//! 验证项：iced_exwlshell 的 layer-shell surface 能否在真实合成器（KWin / Hyprland）上
//! 显示、锚定底边、通过 exclusive_zone 预留空间、正确处理点击输入。
//!
//! 预期表现：屏幕底部出现一条 48px 高、通宽的深色测试条，点击"点我"计数、点击"退出"关闭。
//! 用 `timeout 10 ./poc_bar` 方式运行可自动退出。

use iced::widget::{button, row, text};
use iced::{Color, Element, Length, Task};
use iced_exwlshell::layershell::application;
use iced_exwlshell::reexport::{Anchor, Layer, LayerSize};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;

fn main() -> Result<(), iced_exwlshell::Error> {
    application(Bar::new, Bar::namespace, Bar::update, Bar::view)
        .style(Bar::style)
        .wl_settings(ExWlSettings {
            layer_settings: LayerShellSettings {
                size: LayerSize::fill_width(48),
                exclusive_zone: 48,
                anchor: Anchor::Bottom | Anchor::Left | Anchor::Right,
                layer: Layer::Top,
                start_mode: StartMode::Active,
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
}

struct Bar {
    clicks: u32,
}

#[to_layer_message]
#[derive(Debug, Clone)]
enum Message {
    Clicked,
    Quit,
}

impl Bar {
    fn new() -> (Self, Task<Message>) {
        (Self { clicks: 0 }, Task::none())
    }

    fn namespace() -> String {
        String::from("antdock-poc")
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Clicked => self.clicks += 1,
            Message::Quit => std::process::exit(0),
            _ => {}
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let icon = |glyph: char| -> Element<'_, Message> {
            button(
                text(glyph)
                    .size(22)
                    .font(iced::Font::with_name("Noto Sans CJK SC")),
            )
            .on_press(Message::Clicked)
            .style(|_, status| match status {
                button::Status::Hovered => button::Style {
                    background: Some(iced::Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.15))),
                    ..Default::default()
                },
                _ => button::Style::default(),
            })
            .width(Length::Fixed(44.0))
            .height(Length::Fixed(36.0))
            .into()
        };
        row![
            text(format!("antdock PoC 测试条 · 点击 {} 次", self.clicks)).size(15),
            icon('始'),
            icon('文'),
            icon('A'),
            button("退出").on_press(Message::Quit),
        ]
        .spacing(10)
        .padding([6, 12])
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(iced::Alignment::Center)
        .into()
    }

    fn style(_bar: &Bar, theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: Color::from_rgba(0.07, 0.07, 0.10, 0.94),
            text_color: theme.palette().text,
        }
    }
}
