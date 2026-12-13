//! Dock 小部件的绘制语言：`kind = "dock"` 的插件在 `draw` 回调里交回一张原语表，
//! 宿主把它画到 dock 条上的一块 iced canvas 里。
//!
//! 一个原语是一张表，`k` 字段挑形状，坐标是小部件自己的（左上角为原点，单位逻辑像素，
//! 高度 = dock 条的内容高度）：
//!
//! ```lua
//! { k = "rect",   x = 0, y = 0, w = 40, h = 20, color = "#204e8a", radius = 6 }
//! { k = "circle", x = 36, y = 36, r = 20, color = "#e8eaed" }              -- 实心
//! { k = "ring",   x = 36, y = 36, r = 20, width = 3, color = "#e8eaed" }   -- 描边
//! { k = "line",   x1 = 36, y1 = 36, x2 = 50, y2 = 26, width = 2, color = "#e8eaed" }
//! { k = "arc",    x = 36, y = 36, r = 20, a1 = 0, a2 = 270, width = 3, color = "#e8eaed" }
//! { k = "text",   x = 8, y = 44, text = "12:34", size = 16, color = "#e8eaed" }
//! ```
//!
//! 颜色是 `"#RRGGBB"` 或 `"#RRGGBBAA"`。角度从 +x 轴起顺时针（度）。
//! `draw` 交回一张原语数组；也接受单张原语表。原语个数上限用 [`Limits::rows`]。

use iced::advanced::text::{Alignment as TextAlign, LineHeight, Shaping};
use iced::border::Radius;
use iced::font::Font;
use iced::widget::canvas::{self, Frame, Path, Stroke, Text};
use iced::{Color, Pixels, Point, Radians, Size, alignment};

use super::Limits;

/// 一条绘制指令
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// 实心矩形（左上角 + 宽高）
    Rect { x: f32, y: f32, w: f32, h: f32, color: Color, radius: f32 },
    /// 实心圆（圆心 + 半径）
    Circle { x: f32, y: f32, r: f32, color: Color },
    /// 圆环（描边圆）
    Ring { x: f32, y: f32, r: f32, width: f32, color: Color },
    /// 线段
    Line { x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: Color },
    /// 圆弧（描边；角度从 +x 轴起顺时针，单位度）
    Arc { x: f32, y: f32, r: f32, a1: f32, a2: f32, width: f32, color: Color },
    /// 文字（左上角位置）
    Text { x: f32, y: f32, text: String, size: f32, color: Color },
}

impl Shape {
    /// 画到 iced 的画布上
    pub fn render(&self, frame: &mut Frame) {
        match self {
            Shape::Rect { x, y, w, h, color, radius } => {
                if *radius > 0.0 {
                    let path = Path::rounded_rectangle(
                        Point::new(*x, *y),
                        Size::new(*w, *h),
                        Radius::from(*radius),
                    );
                    frame.fill(&path, *color);
                } else {
                    frame.fill_rectangle(Point::new(*x, *y), Size::new(*w, *h), *color);
                }
            }
            Shape::Circle { x, y, r, color } => {
                frame.fill(&Path::circle(Point::new(*x, *y), *r), *color);
            }
            Shape::Ring { x, y, r, width, color } => {
                frame.stroke(&Path::circle(Point::new(*x, *y), *r), stroke(*width, *color));
            }
            Shape::Line { x1, y1, x2, y2, width, color } => {
                frame.stroke(
                    &Path::line(Point::new(*x1, *y1), Point::new(*x2, *y2)),
                    stroke(*width, *color),
                );
            }
            Shape::Arc { x, y, r, a1, a2, width, color } => {
                let (center, radius) = (Point::new(*x, *y), *r);
                let path = Path::new(|builder| {
                    builder.arc(canvas::path::Arc {
                        center,
                        radius,
                        start_angle: Radians(a1.to_radians()),
                        end_angle: Radians(a2.to_radians()),
                    });
                });
                frame.stroke(&path, stroke(*width, *color));
            }
            Shape::Text { x, y, text, size, color } => {
                frame.fill_text(Text {
                    content: text.clone(),
                    position: Point::new(*x, *y),
                    max_width: f32::INFINITY,
                    color: *color,
                    size: Pixels(*size),
                    line_height: LineHeight::default(),
                    font: Font::default(),
                    align_x: TextAlign::Left,
                    align_y: alignment::Vertical::Top,
                    shaping: Shaping::Basic,
                });
            }
        }
    }
}

fn stroke(width: f32, color: Color) -> Stroke<'static> {
    Stroke::default().with_width(width).with_color(color)
}

/// 把 `draw` 交回的 Lua 值翻译成原语表。数组或单张表都行
pub fn to_frame(value: &mlua::Value, limits: Limits) -> Result<Vec<Shape>, String> {
    let mut items = match value {
        mlua::Value::Nil => return Ok(Vec::new()),
        mlua::Value::Table(t) => {
            // 一张光秃秃的原语表就当只有一条
            if t.get::<String>("k").is_ok() {
                vec![value.clone()]
            } else {
                let mut items = Vec::new();
                for v in t.clone().sequence_values::<mlua::Value>() {
                    items.push(v.map_err(mlua_err)?);
                }
                items
            }
        }
        _ => return Err(String::from("应交回一张原语数组")),
    };
    if items.len() > limits.rows {
        // 超限的丢掉，不算错（跟启动器的结果行一个待遇）
        items.truncate(limits.rows);
    }
    items.iter().map(|item| to_shape(item, limits)).collect()
}

fn to_shape(value: &mlua::Value, limits: Limits) -> Result<Shape, String> {
    let mlua::Value::Table(t) = value else {
        return Err(String::from("原语应是表"));
    };
    let bad = |what: &str| format!("原语的 {what} 不对");
    let kind: String = t.get("k").map_err(|_| bad("k（形状）"))?;
    let num = |field: &str| -> Result<f32, String> { t.get::<f32>(field).map_err(|_| bad(field)) };
    let has = |field: &str| !matches!(t.get::<mlua::Value>(field), Ok(v) if v.is_nil());
    let opt_num = |field: &str| -> Result<Option<f32>, String> {
        if !has(field) {
            return Ok(None);
        }
        Ok(Some(num(field)?))
    };
    let color = match t.get::<String>("color") {
        Ok(c) => parse_color(&c).ok_or_else(|| bad(&format!("color（{c:?} 不是 #RRGGBB(AA)）")))?,
        Err(_) => return Err(bad("color")),
    };
    let width = |d: f32| -> Result<f32, String> { Ok(opt_num("width")?.unwrap_or(d).max(0.5)) };
    let shape = match kind.as_str() {
        "rect" => Shape::Rect {
            x: num("x")?,
            y: num("y")?,
            w: num("w")?.max(0.0),
            h: num("h")?.max(0.0),
            color,
            radius: opt_num("radius")?.unwrap_or(0.0).max(0.0),
        },
        "circle" => Shape::Circle { x: num("x")?, y: num("y")?, r: num("r")?.max(0.0), color },
        "ring" => Shape::Ring { x: num("x")?, y: num("y")?, r: num("r")?.max(0.0), width: width(2.0)?, color },
        "line" => Shape::Line {
            x1: num("x1")?,
            y1: num("y1")?,
            x2: num("x2")?,
            y2: num("y2")?,
            width: width(2.0)?,
            color,
        },
        "arc" => Shape::Arc {
            x: num("x")?,
            y: num("y")?,
            r: num("r")?.max(0.0),
            a1: num("a1")?,
            a2: num("a2")?,
            width: width(2.0)?,
            color,
        },
        "text" => {
            let text: String = t.get("text").map_err(|_| bad("text"))?;
            Shape::Text {
                x: num("x")?,
                y: num("y")?,
                text: text.chars().take(limits.text).collect(),
                size: opt_num("size")?.unwrap_or(14.0).clamp(6.0, 64.0),
                color,
            }
        }
        other => {
            return Err(bad(&format!(
                "k（{other:?} 不认识，rect/circle/ring/line/arc/text）"
            )));
        }
    };
    Ok(shape)
}

/// `"#RRGGBB"` / `"#RRGGBBAA"` → 颜色
pub fn parse_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        6 => Some(Color {
            r: byte(0)? as f32 / 255.0,
            g: byte(2)? as f32 / 255.0,
            b: byte(4)? as f32 / 255.0,
            a: 1.0,
        }),
        8 => Some(Color {
            r: byte(0)? as f32 / 255.0,
            g: byte(2)? as f32 / 255.0,
            b: byte(4)? as f32 / 255.0,
            a: byte(6)? as f32 / 255.0,
        }),
        _ => None,
    }
}

fn mlua_err(e: mlua::Error) -> String {
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits { instructions: 1, memory: 1, rows: 50, text: 200 }
    }

    fn shapes(lua_code: &str) -> Vec<Shape> {
        let lua = mlua::Lua::new();
        let value: mlua::Value = lua.load(lua_code).eval().unwrap();
        to_frame(&value, limits()).unwrap()
    }

    #[test]
    fn a_plugin_answers_primitives_in_an_array_or_as_one_table() {
        let got = shapes(
            r##"return {
                { k = "rect", x = 0, y = 0, w = 40, h = 20, color = "#204e8a", radius = 6 },
                { k = "circle", x = 36, y = 36, r = 20, color = "#ffffff" },
            }"##,
        );
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], Shape::Circle { x: 36.0, y: 36.0, r: 20.0, color: Color::WHITE });

        let one = shapes(r##"return { k = "text", x = 4, y = 30, text = "12:34", size = 15, color = "#e8eaedcc" }"##);
        assert_eq!(
            one,
            vec![Shape::Text {
                x: 4.0,
                y: 30.0,
                text: String::from("12:34"),
                size: 15.0,
                color: parse_color("#e8eaedcc").unwrap()
            }]
        );
    }

    #[test]
    fn missing_fields_and_unknown_kinds_are_errors_that_name_the_cause() {
        let lua = mlua::Lua::new();
        let value: mlua::Value = lua.load(r#"return { { k = "circle", x = 1, y = 1 } }"#).eval().unwrap();
        let err = to_frame(&value, limits()).unwrap_err();
        assert!(err.contains("r"), "{err}");

        let value: mlua::Value = lua.load(r##"return { { k = "blob", color = "#ffffff" } }"##).eval().unwrap();
        assert!(to_frame(&value, limits()).unwrap_err().contains("不认识"));

        let value: mlua::Value =
            lua.load(r#"return { { k = "rect", x = 0, y = 0, w = 1, h = 1, color = "red" } }"#).eval().unwrap();
        assert!(to_frame(&value, limits()).unwrap_err().contains("color"));

        // 没写的可选字段走默认：描边宽 2、字号 14
        let got = shapes(r##"return { k = "ring", x = 0, y = 0, r = 10, color = "#ffffff" }"##);
        assert_eq!(got[0], Shape::Ring { x: 0.0, y: 0.0, r: 10.0, width: 2.0, color: Color::WHITE });
        let got = shapes(r##"return { k = "text", x = 0, y = 0, text = "hi", color = "#ffffff" }"##);
        assert_eq!(got[0], Shape::Text { x: 0.0, y: 0.0, text: String::from("hi"), size: 14.0, color: Color::WHITE });
    }

    #[test]
    fn extra_primitives_are_dropped_not_an_error() {
        let lua = mlua::Lua::new();
        let value: mlua::Value = lua
            .load(r##"local t = {} for i = 1, 60 do t[i] = { k = "circle", x = i, y = 1, r = 1, color = "#ffffff" } end return t"##)
            .eval()
            .unwrap();
        let limits = Limits { rows: 50, ..limits() };
        assert_eq!(to_frame(&value, limits).unwrap().len(), 50);
    }

    #[test]
    fn colors_accept_six_or_eight_hex_digits_only() {
        assert!(parse_color("#204e8a").is_some());
        assert!(parse_color("#204e8a99").is_some());
        assert!(parse_color("red").is_none());
        assert!(parse_color("#204").is_none());
        assert!(parse_color("#204e8").is_none());
        assert!(parse_color("#204e8z").is_none());
    }
}
