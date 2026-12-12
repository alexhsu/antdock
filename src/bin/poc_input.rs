//! PoC-4: layer-shell 表面里的中文输入。
//!
//! 验证项：fcitx5 能否通过 text_input_v3 协议向 iced_exwlshell 的 layer surface
//! 提交拼音输入（预编辑 + 上屏）。这是 PoC 清单中风险最高的一项：
//! 如果 layershellev 没有实现 text_input_v3，此测试会暴露该缺口。
//!
//! 操作：点击底部输入框获得键盘焦点，用 fcitx5 拼音输入任意中文。
//! 程序实时回显已收到的内容；"退出"按钮或 timeout 结束运行。

use iced::widget::{button, row, text, text_input};
use iced::{Color, Element, Length, Task};
use iced_exwlshell::layershell::application;
use iced_exwlshell::reexport::{Anchor, Layer, LayerSize};
use iced_exwlshell::settings::{ExWlSettings, LayerShellSettings, StartMode};
use iced_exwlshell::to_layer_message;

fn main() -> Result<(), iced_exwlshell::Error> {
    application(Input::new, Input::namespace, Input::update, Input::view)
        .style(Input::style)
        .wl_settings(ExWlSettings {
            layer_settings: LayerShellSettings {
                size: LayerSize::fill_width(56),
                exclusive_zone: 56,
                anchor: Anchor::Bottom | Anchor::Left | Anchor::Right,
                layer: Layer::Top,
                start_mode: StartMode::Active,
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
}

struct Input {
    value: String,
    committed_log: String,
}

#[to_layer_message]
#[derive(Debug, Clone)]
enum Message {
    Changed(String),
    Submitted(String),
    Quit,
}

impl Input {
    fn new() -> (Self, Task<Message>) {
        // 点击输入框即可获得键盘焦点（keyboard_interactivity 默认 OnDemand）
        (Self { value: String::new(), committed_log: String::new() }, Task::none())
    }

    fn namespace() -> String {
        String::from("antdock-poc-input")
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Changed(v) => self.value = v,
            Message::Submitted(v) => {
                self.committed_log.push_str(&v);
                self.committed_log.push_str(" ⏎ ");
                self.value.clear();
            }
            Message::Quit => std::process::exit(0),
            _ => {}
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let input = text_input("在这里用拼音输入中文（如 nihao）…", &self.value)
            .on_input(Message::Changed)
            .on_submit(Message::Submitted(self.value.clone()))
            .size(16)
            .padding(8)
            .width(Length::FillPortion(3));
        let echo = text(format!(
            "已上屏: {}{}",
            self.committed_log, self.value
        ))
        .size(14)
        .width(Length::FillPortion(2));
        row![input, echo, button("退出").on_press(Message::Quit)]
            .spacing(16)
            .padding([8, 14])
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(iced::Alignment::Center)
            .into()
    }

    fn style(_s: &Input, theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: Color::from_rgba(0.07, 0.07, 0.10, 0.94),
            text_color: theme.palette().text,
        }
    }
}
