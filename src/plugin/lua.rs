//! Lua 插件的引擎：建虚拟机、装上防失控的闸、加载插件、调用它的函数。
//!
//! 一个 [`Engine`] 从建到丢只在插件自己的线程上用（见 [`worker`]），不跨线程。
//! 每次调用失败都交回一段报错文字：第一行是错在哪，后面是调用栈（有的话）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use mlua::chunk::ChunkMode;
use mlua::{Function, HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState};

use super::{After, Answer, Icon, Kind, Limits, Manifest, Reply, Request, Results, Row, DEFAULT_LIMITS};

/// 每跑这么多条指令看一眼预算。取小了开销大，取大了超限后要多跑一阵才被拦下
const HOOK_EVERY: u32 = 20_000;

/// 指令预算用完时抛给插件的报错的记号。带 antdock: 前缀，插件自己 `error()` 出来的话不会和它撞车
const BUDGET_TAG: &str = "antdock: 超出指令预算";
/// 给人看的说法
const BUDGET_DETAIL: &str = "超出指令预算——这次回调跑的指令超过了上限，多半是死循环，已被中断";

/// 加载插件之前先在虚拟机里跑的一段 Lua：把几样会让宿主出事的东西收起来。
/// （里面有个 `"#"`，所以用两个井号的原始字符串）
const BOOTSTRAP: &str = r##"
-- 找模块只认插件目录和系统的目录：默认路径里的 ./?.lua 是相对 antdock 的当前目录的，
-- 插件 require 到什么不该看 antdock 从哪儿启动
local dir, parts = antdock.dir, {}
for p in package.path:gmatch("[^;]+") do
  if p:sub(1, 2) ~= "./" then parts[#parts + 1] = p end
end
package.path = dir .. "/?.lua;" .. dir .. "/?/init.lua;" .. table.concat(parts, ";")
-- 只留 Lua 写的模块：原生模块（C 写的 .so）不加载——这里的虚拟机是静态链接的，没有导出
-- 符号，硬加载只会把整个进程带崩
for i = #package.searchers, 3, -1 do package.searchers[i] = nil end
package.loadlib = nil
package.cpath = ""

-- 只收源码：预编译的字节码不经过校验，能让虚拟机崩掉
local load, loadfile = load, loadfile
local function text_only(mode)
  if type(mode) ~= "string" then return "t" end
  mode = mode:gsub("b", "")
  return mode ~= "" and mode or "t"
end
_G.load = function(chunk, name, mode, env) return load(chunk, name, text_only(mode), env) end
_G.loadfile = function(name, mode, env) return loadfile(name, "t", env) end
_G.dofile = function(name) return assert(loadfile(name, "t"))() end

-- os.exit 会把 antdock 本身一起结束掉
function os.exit() error("插件里不能调用 os.exit：它会把 antdock 一起结束掉", 2) end

-- print 走宿主的日志（带上插件名），和原版一样逐个 tostring、用制表符隔开
function print(...)
  local args, n = table.pack(...), select("#", ...)
  for i = 1, n do args[i] = tostring(args[i]) end
  antdock._log(table.concat(args, "\t", 1, n))
end
"##;

/// 一个加载好的插件：它的虚拟机和入口函数（按 kind 各取所需，见 [`Engine::load`]）
pub struct Engine {
    id: String,
    dir: PathBuf,
    /// 虚拟机本身。入口函数只是弱引用它：这个句柄一丢，再调用插件函数就 panic
    /// （"Lua instance is destroyed"），所以引擎得一直拿着
    _lua: Lua,
    /// 启动器插件：输入框的查询（必填）、回车回调（可选）
    query: Option<Function>,
    activate: Option<Function>,
    /// Dock 小部件：画一幅画面（必填）、周期回调（可选）、点击回调（可选）
    draw: Option<Function>,
    tick: Option<Function>,
    click: Option<Function>,
    budget: Arc<Budget>,
    limits: Limits,
}

/// 这一次回调已经跑了多少条指令。报过预算超限之后插件还在跑（它把中断接住了）就冻结线程
#[derive(Default)]
struct Budget {
    used: AtomicU64,
    flagged: AtomicBool,
}

impl Budget {
    fn reset(&self) {
        self.used.store(0, Ordering::Relaxed);
        self.flagged.store(false, Ordering::Relaxed);
    }
}

impl Engine {
    /// 建虚拟机、装闸、跑入口文件。入口文件跑在调用方（插件线程）上，失败交回原因。
    /// `widget_max_width` / `widget_height`：Dock 小部件画布的可用区域，写进
    /// `antdock.width`（和清单的 width 取小——竖向条的宽超不出厚度 - 24）/ `antdock.height`
    fn load(
        id: &str,
        dir: &Path,
        manifest: &Manifest,
        limits: Limits,
        widget_max_width: u16,
        widget_height: u16,
    ) -> Result<Engine, String> {
        // ALL_SAFE 不含 debug 库：有了它能拆掉下面这道预算
        let lua = Lua::new_with(StdLib::ALL_SAFE, LuaOptions::default())
            .map_err(|e| format!("建不出 Lua 环境：{e}"))?;
        lua.set_memory_limit(limits.memory).map_err(|_| String::from("设不上内存上限"))?;

        let budget = Arc::new(Budget::default());
        {
            let budget = budget.clone();
            lua.set_global_hook(HookTriggers::new().every_nth_instruction(HOOK_EVERY), move |_lua, _debug| {
                let used = budget.used.fetch_add(HOOK_EVERY as u64, Ordering::Relaxed) + HOOK_EVERY as u64;
                if used > limits.instructions {
                    if budget.flagged.swap(true, Ordering::Relaxed) {
                        // 已经报过一次了，插件还在跑：它把中断接住了。不让它空转烧 CPU——
                        // 这个线程就停在这儿，宿主那边到期会把它停用
                        loop {
                            std::thread::park();
                        }
                    }
                    return Err(mlua::Error::RuntimeError(format!("{BUDGET_TAG}：{BUDGET_DETAIL}")));
                }
                Ok(VmState::Continue)
            })
            .map_err(|_| String::from("装不上指令预算"))?;
        }

        // 宿主交给插件的东西：自己的目录、写日志的口子、（小部件的）画布尺寸
        let antdock = lua.create_table().map_err(lua_str)?;
        antdock.set("dir", dir.to_string_lossy().to_string()).map_err(lua_str)?;
        antdock.set("width", f32::from(manifest.width.min(widget_max_width))).map_err(lua_str)?;
        antdock.set("height", f32::from(widget_height)).map_err(lua_str)?;
        let owner = id.to_string();
        let log = lua
            .create_function(move |_lua, text: String| {
                tracing::info!("[插件 {owner}] {text}");
                Ok(())
            })
            .map_err(lua_str)?;
        antdock.set("_log", log).map_err(lua_str)?;
        lua.globals().set("antdock", antdock).map_err(lua_str)?;
        lua.load(BOOTSTRAP).set_name("antdock/bootstrap.lua").exec().map_err(lua_str)?;

        let entry = dir.join(&manifest.entry);
        let source = std::fs::read_to_string(&entry)
            .map_err(|e| format!("读不到入口文件 {id}/{}：{e}", manifest.entry))?;
        budget.reset();
        let failed = |e: &mlua::Error| {
            let text = show(e, dir, id, limits.memory);
            if text.contains(BUDGET_TAG) {
                return format!("加载 {} 失败：入口文件里有死循环（{BUDGET_DETAIL}）", manifest.entry);
            }
            format!("加载 {} 失败：{}", manifest.entry, text)
        };
        // 名字写成「<id>/main.lua」：报错里一眼看得出是哪个插件的哪个文件。开头的 @ 是给 Lua
        // 看的：有它才当成文件名，报错里写成「<id>/main.lua:7:」；没有就是一长串 [string "…"]
        let chunk = lua.load(source).set_name(format!("@{id}/{}", manifest.entry)).set_mode(ChunkMode::Text);
        let value: Value = chunk.into_function().map_err(|e| failed(&e))?.call(()).map_err(|e| failed(&e))?;
        // 入口文件把中断接住了照样算：它跑的指令已经超了
        if budget.flagged.load(Ordering::Relaxed) {
            return Err(failed(&mlua::Error::RuntimeError(String::from(BUDGET_TAG))));
        }

        let Value::Table(plugin) = value else {
            return Err(format!(
                "加载 {} 失败：文件没有 return 一张插件表（最后一行写成 return {{ … }}）",
                manifest.entry
            ));
        };
        let function = |field: &str| -> Result<Option<Function>, String> {
            match plugin.raw_get::<Value>(field).map_err(lua_str)? {
                Value::Nil => Ok(None),
                Value::Function(f) => Ok(Some(f)),
                _ => Err(format!("加载 {} 失败：{field} 应是函数", manifest.entry)),
            }
        };
        // 各类别收自己的入口函数：启动器要 query，Dock 小部件要 draw
        let (query, activate, draw, tick, click) = match manifest.kind {
            Kind::Launcher => {
                let query = function("query")?
                    .ok_or_else(|| format!("加载 {} 失败：插件表里没有 query 函数", manifest.entry))?;
                (Some(query), function("activate")?, None, None, None)
            }
            Kind::Dock => {
                let draw = function("draw")?
                    .ok_or_else(|| format!("加载 {} 失败：插件表里没有 draw 函数", manifest.entry))?;
                (None, None, Some(draw), function("tick")?, function("click")?)
            }
            // 切换器行为还没有宿主（规划里）——先不让它加载，免得静默没反应
            Kind::Switcher => {
                return Err(String::from("切换器行为的插件还没有宿主，暂时用不了"));
            }
        };
        Ok(Engine {
            _lua: lua,
            id: id.to_string(),
            dir: dir.to_path_buf(),
            query,
            activate,
            draw,
            tick,
            click,
            budget,
            limits,
        })
    }

    /// 问插件 `text` 能出什么
    fn query(&self, text: &str) -> Result<Results, String> {
        let Some(query) = &self.query else {
            return Err(String::from("启动器查询打在了非启动器插件上"));
        };
        self.budget.reset();
        let value: Value = query.call(text).map_err(|e| self.describe(&e, "query"))?;
        self.spent("query")?;
        to_results(&value, &self.dir, self.limits).map_err(|e| format!("query 交回的结果不对：{e}"))
    }

    /// Dock 小部件：跑一次 `draw`，交回画面
    fn draw_frame(&self) -> Result<Vec<super::widget::Shape>, String> {
        let Some(draw) = &self.draw else {
            return Err(String::from("小部件重画打在了非小部件插件上"));
        };
        self.budget.reset();
        let value: Value = draw.call(()).map_err(|e| self.describe(&e, "draw"))?;
        self.spent("draw")?;
        super::widget::to_frame(&value, self.limits).map_err(|e| format!("draw 交回的结果不对：{e}"))
    }

    /// Dock 小部件：到周期了，先跑 `tick`（插件写着自己的状态，比如问一次天气），
    /// 然后照例交回一幅新画面。没有 `tick` 就是纯重画
    fn tick_and_draw(&self) -> Result<Vec<super::widget::Shape>, String> {
        if let Some(tick) = &self.tick {
            self.budget.reset();
            let _: Value = tick.call(()).map_err(|e| self.describe(&e, "tick"))?;
            self.spent("tick")?;
        }
        self.draw_frame()
    }

    /// Dock 小部件：被点了一下，先跑 `click`（小部件自己的坐标），然后交回新画面。
    /// 没有 `click` 就是纯重画
    fn click_and_draw(&self, x: f32, y: f32) -> Result<Vec<super::widget::Shape>, String> {
        if let Some(click) = &self.click {
            self.budget.reset();
            let _: Value = click.call((x, y)).map_err(|e| self.describe(&e, "click"))?;
            self.spent("click")?;
        }
        self.draw_frame()
    }

    /// 用户在 `id` 这一行按了回车。插件没给 `activate` 就只是关掉面板
    fn activate(&self, id: &str, text: &str) -> Result<After, String> {
        let Some(activate) = &self.activate else {
            return Ok(After { close: true, results: None });
        };
        self.budget.reset();
        let value: Value = activate.call((id, text)).map_err(|e| self.describe(&e, "activate"))?;
        self.spent("activate")?;
        let bad = |what: &str| format!("activate 交回的结果不对：{what}");
        Ok(match value {
            // 什么都没交回 = 和没写 activate 一样：关掉面板
            Value::Nil => After { close: true, results: None },
            Value::Boolean(close) => After { close, results: None },
            Value::Table(t) => {
                let close = t.raw_get::<Value>("close").map_err(lua_str)?;
                let (answer, rows) = (has(&t, "answer")?, has(&t, "rows")?);
                // 交回一张光秃秃的结果行数组也算「关掉」；写了 close 才按它来。
                // 只有 close、什么结果都没有的表（{ close = false }）不换面板上的内容
                let bare = !answer && !rows && matches!(close, Value::Nil);
                let results =
                    (bare || answer || rows).then(|| to_results(&Value::Table(t), &self.dir, self.limits)).transpose()?;
                let close = match close {
                    Value::Nil | Value::Boolean(true) => true,
                    Value::Boolean(false) => false,
                    _ => return Err(bad("close 应是 true / false")),
                };
                After { close, results }
            }
            _ => return Err(bad("应交回 nil / true / false，或一张 { close = …, rows = … } 表")),
        })
    }

    /// 把一次调用的报错整理成给人看的文字：插件目录下的文件只写「<id>/xxx.lua」
    fn describe(&self, error: &mlua::Error, hook: &str) -> String {
        let text = show(error, &self.dir, &self.id, self.limits.memory);
        if text.contains(BUDGET_TAG) {
            return self.cut(hook);
        }
        format!("{hook} 出错：{text}")
    }

    /// 一次回调的收尾：插件把预算中断接住了（比如在协程里 resume，错误交回来了却没人看）
    /// 调用看着是正常回来的，预算却确实用完了——一样报出来
    fn spent(&self, hook: &str) -> Result<(), String> {
        if self.budget.flagged.load(Ordering::Relaxed) {
            Err(self.cut(hook))
        } else {
            Ok(())
        }
    }

    /// 预算超限的报错。多半是死循环，调用栈停在循环里那一行，没有看的价值：只留这一句
    fn cut(&self, hook: &str) -> String {
        format!("{hook} 出错：{BUDGET_DETAIL}")
    }
}

fn has(t: &Table, key: &str) -> Result<bool, String> {
    Ok(!matches!(t.raw_get::<Value>(key).map_err(lua_str)?, Value::Nil))
}

fn lua_str(e: mlua::Error) -> String {
    e.to_string()
}

/// 插件交回的值 → 结果。nil 是「什么都没有」；一张表可以是结果行的数组，
/// 也可以是 `{ rows = …, answer = … }`
fn to_results(value: &Value, dir: &Path, limits: Limits) -> Result<Results, String> {
    match value {
        Value::Nil => Ok(Results::default()),
        Value::Table(t) => {
            let answer = t.raw_get::<Value>("answer").map_err(lua_str)?;
            let rows = t.raw_get::<Value>("rows").map_err(lua_str)?;
            if matches!(answer, Value::Nil) && matches!(rows, Value::Nil) {
                return Ok(Results { answer: None, rows: to_rows(t, dir, limits)? });
            }
            let answer = match answer {
                Value::Nil => None,
                Value::Table(a) => Some(to_answer(&a)?),
                _ => return Err(String::from("answer 应是一张 { text = …, copy = … } 表")),
            };
            let rows = match rows {
                Value::Nil => Vec::new(),
                Value::Table(r) => to_rows(&r, dir, limits)?,
                _ => return Err(String::from("rows 应是结果行的数组")),
            };
            Ok(Results { answer, rows })
        }
        _ => Err(String::from("应交回 nil、结果行的数组，或一张 { rows = …, answer = … } 表")),
    }
}

fn to_answer(t: &Table) -> Result<Answer, String> {
    let text = match t.raw_get::<Value>("text").map_err(lua_str)? {
        Value::Nil => return Err(String::from("answer.text 没写")),
        Value::String(s) => s.to_string_lossy().to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => n.to_string(),
        _ => return Err(String::from("answer.text 应是一串文字")),
    };
    let copy = match t.raw_get::<Value>("copy").map_err(lua_str)? {
        Value::Nil => None,
        Value::String(s) => Some(s.to_string_lossy().to_string()),
        _ => return Err(String::from("answer.copy 应是一串文字")),
    };
    Ok(Answer { text, copy })
}

fn to_rows(t: &Table, dir: &Path, limits: Limits) -> Result<Vec<Row>, String> {
    // 先把值都取出来再逐个看：遍历期间不再碰虚拟机
    let values: Vec<Value> = t.sequence_values::<Value>().collect::<mlua::Result<_>>().map_err(lua_str)?;
    let mut rows = Vec::new();
    for (i, value) in values.into_iter().enumerate().take(limits.rows) {
        let Value::Table(row) = value else {
            return Err(format!("第 {} 行不是一张表", i + 1));
        };
        rows.push(to_row(&row, i + 1, dir, limits)?);
    }
    Ok(rows)
}

/// 绝对路径原样，相对路径按插件目录补全
fn resolve(s: &str, dir: &Path) -> PathBuf {
    let path = Path::new(s);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        dir.join(path)
    }
}

/// `index` 是第几行（从 1 数），只用来写报错
fn to_row(t: &Table, index: usize, dir: &Path, limits: Limits) -> Result<Row, String> {
    let bad = |field: &str, what: &str| format!("第 {index} 行的 {field} {what}");
    // 文字类的字段：数字也当文字收下（插件里算出来的标题常是数字）
    let text = |field: &str| -> Result<Option<String>, String> {
        Ok(match t.raw_get::<Value>(field).map_err(lua_str)? {
            Value::Nil => None,
            Value::String(s) => Some(clip(&s.to_string_lossy(), limits.text)),
            Value::Integer(i) => Some(i.to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => return Err(bad(field, "应是一串文字")),
        })
    };
    let icon = match t.raw_get::<Value>("icon").map_err(lua_str)? {
        Value::Nil => None,
        Value::String(s) => Some(Icon::from_text(&s.to_string_lossy(), dir)),
        // { text = "搜" } / { name = "web-browser" } / { path = "logo.png" }
        Value::Table(i) => {
            let named = |key: &str| -> Result<Option<String>, String> {
                match i.raw_get::<Value>(key).map_err(lua_str)? {
                    Value::Nil => Ok(None),
                    Value::String(s) => Ok(Some(s.to_string_lossy().to_string())),
                    _ => Err(bad("icon", &format!("里的 {key} 应是一串文字"))),
                }
            };
            let icon = named("text")?
                .map(Icon::Text)
                .or(named("name")?.map(Icon::Theme))
                .or(named("path")?.map(|p| Icon::File(resolve(&p, dir))));
            Some(icon.ok_or_else(|| bad("icon", "应是一串文字，或 { text = … } / { name = … } / { path = … }"))?)
        }
        _ => return Err(bad("icon", "应是一串文字（主题图标名或图片路径）")),
    };
    Ok(Row {
        id: text("id")?.unwrap_or_else(|| index.to_string()),
        title: text("title")?.ok_or_else(|| bad("title", "没写"))?,
        subtitle: text("subtitle")?,
        icon,
        command: text("command")?.filter(|c| !c.is_empty()),
    })
}

/// 超过 `max` 个字符就截到那儿（按字符数，不切断多字节的字）
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

/// 报错文字：Lua 自己的内存错误说不出是哪条上限，这里替它说清楚
fn show(error: &mlua::Error, dir: &Path, id: &str, memory: usize) -> String {
    let text = if out_of_memory(error) {
        format!("插件用的内存超过了上限（{} MiB）", memory >> 20)
    } else {
        plain(error)
    };
    let prefix = format!("{}/", dir.display());
    text.replace(&prefix, &format!("{id}/"))
}

fn out_of_memory(error: &mlua::Error) -> bool {
    match error {
        mlua::Error::MemoryError(_) => true,
        mlua::Error::CallbackError { cause, .. } => out_of_memory(cause),
        _ => false,
    }
}

/// 错误自己说的话，也就是 Lua 原本那段（「xxx.lua:3: …」加调用栈）。mlua 的 Display 会加上
/// 「runtime error: 」「syntax error: 」这些前缀，那是给 Rust 这边看的
fn plain(error: &mlua::Error) -> String {
    // CallbackError 一层套一层：话取最底下那个原因，调用栈取最外层（最完整）的那份
    let (mut cause, mut traceback) = (error, None);
    while let mlua::Error::CallbackError { cause: inner, traceback: frames } = cause {
        cause = inner;
        traceback = Some(frames.as_str());
    }
    let message = match cause {
        mlua::Error::RuntimeError(message) | mlua::Error::SyntaxError { message, .. } => message.clone(),
        other => other.to_string(),
    };
    match traceback {
        Some(frames) => format!("{message}\n{}", frames.trim_end()),
        None => message,
    }
}

// ---------------------------------------------------------------- 插件线程

/// 一个插件的线程：收到什么请求就做什么，做完把答复送回 `replies`，再拨一下信号灯 `notify`
/// （界面的订阅流只看灯，见 `Notify`）。信箱一关（宿主不要这个插件了）就退出。
/// 出错也是答复的一种——送完就退出：宿主会把这个插件停用，不会再有请求来
pub fn worker(
    id: String,
    dir: PathBuf,
    manifest: Manifest,
    generation: u64,
    // 出错记录写到哪个插件目录；None = 不记
    root: Option<PathBuf>,
    notify: super::Notify,
    // Dock 小部件画布的可用区域 (最大宽, 高)；加载时写进 `antdock.width`/`height`
    widget_max_width: u16,
    widget_height: u16,
    rx: Receiver<Request>,
    replies: Sender<Reply>,
) {
    let mut engine: Option<Engine> = None;
    while let Ok(request) = rx.recv() {
        // 虚拟机在 Rust 这边崩了（不是插件的 Lua 报错）也当成这个插件出错：别让一个插件带走整个进程
        let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            step(&request, &mut engine, &id, &dir, &manifest, generation, widget_max_width, widget_height)
        }));
        let reply = match step {
            Ok(Ok(reply)) => reply,
            Ok(Err(detail)) => {
                record(&root, &id, &detail);
                failed(&request, generation, &id, detail)
            }
            Err(payload) => {
                let detail = format!("插件运行时出了内部错误：{}", panic_message(payload.as_ref()));
                record(&root, &id, &detail);
                failed(&request, generation, &id, detail)
            }
        };
        // 送不出去 = 宿主已经不在了
        if replies.send(reply).is_err() {
            return;
        }
        // 答复已经在通道里了，这才拨灯：界面看到灯亮就来取，一定取得到
        notify.0.fetch_add(1, Ordering::Release);
    }
}

fn record(root: &Option<PathBuf>, id: &str, detail: &str) {
    if let Some(root) = root {
        super::record_failure(root, id, detail);
    }
}

fn step(
    request: &Request,
    engine: &mut Option<Engine>,
    id: &str,
    dir: &Path,
    manifest: &Manifest,
    generation: u64,
    widget_max_width: u16,
    widget_height: u16,
) -> Result<Reply, String> {
    let plugin = id.to_string();
    match request {
        Request::Load => {
            *engine = Some(Engine::load(id, dir, manifest, DEFAULT_LIMITS, widget_max_width, widget_height)?);
            Ok(Reply::Loaded { plugin, generation, result: Ok(()) })
        }
        // Load 一定是第一个请求
        Request::Query { seq, text } => {
            let results = engine.as_ref().expect("插件没加载就被查询").query(text)?;
            Ok(Reply::Results { plugin, generation, seq: *seq, results: Ok(results) })
        }
        Request::Activate { seq, id: row, text } => {
            let after = engine.as_ref().expect("插件没加载就被回车").activate(row, text)?;
            Ok(Reply::Activated { plugin, generation, seq: *seq, after: Ok(after) })
        }
        Request::Tick => {
            let frame = engine.as_ref().expect("插件没加载就到周期").tick_and_draw()?;
            Ok(Reply::Frame { plugin, generation, frame: Ok(frame) })
        }
        Request::Click { x, y } => {
            let frame = engine.as_ref().expect("插件没加载就被点击").click_and_draw(*x, *y)?;
            Ok(Reply::Frame { plugin, generation, frame: Ok(frame) })
        }
    }
}

fn failed(request: &Request, generation: u64, id: &str, detail: String) -> Reply {
    let plugin = id.to_string();
    match request {
        Request::Load => Reply::Loaded { plugin, generation, result: Err(detail) },
        Request::Query { seq, .. } => Reply::Results { plugin, generation, seq: *seq, results: Err(detail) },
        Request::Activate { seq, .. } => Reply::Activated { plugin, generation, seq: *seq, after: Err(detail) },
        Request::Tick | Request::Click { .. } => Reply::Frame { plugin, generation, frame: Err(detail) },
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        String::from("（没有文字说明）")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{Event, Hub, Plugin, MANIFEST};
    use std::time::{Duration, Instant};

    const LAUNCHER: &str = "kind = \"launcher\"\n";

    /// 往临时目录里放一个插件，按发现流程读回来
    fn place(root: &Path, id: &str, manifest: &str, main: &str) -> Plugin {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST), manifest).unwrap();
        std::fs::write(dir.join("main.lua"), main).unwrap();
        let mut found = Vec::new();
        let _ = crate::plugin::scan(root, false, &mut found);
        found.into_iter().find(|p| p.id == id).expect("插件没被发现")
    }

    fn scratch(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("antdock-lua-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// 在 `root` 下建一个叫 `id` 的插件（只有 main.lua），加载它的引擎
    fn engine(root: &Path, id: &str, main: &str) -> Result<Engine, String> {
        engine_kind(root, id, main, crate::plugin::Kind::Launcher)
    }

    fn engine_kind(root: &Path, id: &str, main: &str, kind: crate::plugin::Kind) -> Result<Engine, String> {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.lua"), main).unwrap();
        let manifest = Manifest {
            name: id.into(),
            version: String::new(),
            kind,
            keyword: None,
            entry: String::from("main.lua"),
            icon: None,
            width: 96,
            timer_ms: 0,
        };
        Engine::load(id, &dir, &manifest, DEFAULT_LIMITS, u16::MAX, 72)
    }

    fn query(root: &Path, id: &str, main: &str, text: &str) -> Result<Results, String> {
        engine(root, id, main)?.query(text)
    }

    fn row(title: &str) -> Row {
        Row { id: String::from("1"), title: title.into(), subtitle: None, icon: None, command: None }
    }

    #[test]
    fn a_plugin_answers_rows_and_a_direct_answer() {
        let root = scratch("rows");
        let main = r#"
return {
  query = function(text)
    if text:match("^%d+[%+%-]?%d*$") then
      return { answer = { text = "= " .. (load("return " .. text))(), copy = "42" } }
    end
    return {
      { title = "搜索 " .. text, subtitle = "用 DuckDuckGo", icon = { text = "搜" },
        command = "xdg-open 'https://duckduckgo.com/?q=" .. text .. "'" },
      { id = 7, title = 3.5, icon = "web-browser" },
      { title = "自带图片", icon = "logo.png" },
      { title = "带相对路径的图标", icon = { path = "img/logo.svg" } },
      { title = string.rep("长", 500) },
    }
  end,
}
"#;
        let found = query(&root, "rows", main, "1+2").unwrap();
        assert_eq!(found.rows, Vec::<Row>::new());
        assert_eq!(found.answer.unwrap(), Answer { text: String::from("= 3"), copy: Some(String::from("42")) });

        let found = query(&root, "rows", main, "abc").unwrap();
        assert_eq!(found.answer, None);
        let dir = root.join("rows");
        let rows = &found.rows;
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].id, "1");
        assert_eq!(rows[0].title, "搜索 abc");
        assert_eq!(rows[0].subtitle.as_deref(), Some("用 DuckDuckGo"));
        assert_eq!(rows[0].icon, Some(Icon::Text(String::from("搜"))));
        assert_eq!(rows[0].command.as_deref(), Some("xdg-open 'https://duckduckgo.com/?q=abc'"));
        // 数字当文字用：id、标题都行；没写 id 就是行号
        assert_eq!((rows[1].id.as_str(), rows[1].title.as_str()), ("7", "3.5"));
        assert_eq!(rows[1].icon, Some(Icon::Theme(String::from("web-browser"))));
        // 相对路径按插件目录补全；过长的文字截到上限
        assert_eq!(rows[2].icon, Some(Icon::File(dir.join("logo.png"))));
        assert_eq!(rows[3].icon, Some(Icon::File(dir.join("img/logo.svg"))));
        assert_eq!(rows[4].title.chars().count(), DEFAULT_LIMITS.text);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_may_return_just_rows_nothing_or_a_wrapped_table() {
        let root = scratch("shapes");
        let shapes = [
            ("nil", "return { query = function() end }", Vec::<Row>::new()),
            ("empty", "return { query = function() return {} end }", Vec::<Row>::new()),
            ("wrapped", "return { query = function() return { rows = { { title = \"a\" } } } end }", vec![row("a")]),
            ("array", "return { query = function() return { { title = \"a\" } } end }", vec![row("a")]),
        ];
        for (name, main, expected) in shapes {
            assert_eq!(query(&root, name, main, "x").unwrap().rows, expected, "形状 {name}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn too_many_rows_are_dropped_without_an_error() {
        let root = scratch("many");
        let found = query(&root, "many", "return { query = function() local t = {} for i = 1, 500 do t[i] = { title = tostring(i) } end return t end }", "x").unwrap();
        let rows = found.rows;
        assert_eq!(rows.len(), DEFAULT_LIMITS.rows);
        assert_eq!((rows[0].title.as_str(), rows[49].title.as_str()), ("1", "50"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_malformed_result_is_an_error_that_names_the_row_and_field() {
        let root = scratch("malformed");
        let cases = [
            ("return { query = function() return { { title = \"ok\" }, 5 } end }", "第 2 行不是一张表"),
            ("return { query = function() return { { subtitle = \"x\" } } end }", "第 1 行的 title 没写"),
            ("return { query = function() return { { title = true } } end }", "第 1 行的 title 应是一串文字"),
            ("return { query = function() return { { title = \"x\", command = {} } } end }", "第 1 行的 command 应是一串文字"),
            ("return { query = function() return { answer = 3 } end }", "answer 应是一张"),
            ("return { query = function() return { answer = {} } end }", "answer.text 没写"),
            ("return { query = function() return { answer = { text = \"x\", copy = 3 } } end }", "answer.copy 应是一串文字"),
            ("return { query = function() return { rows = 3 } end }", "rows 应是结果行的数组"),
            ("return { query = function() return 3 end }", "应交回 nil"),
            ("return { query = function() return { { title = \"x\", icon = { foo = 1 } } } end }", "第 1 行的 icon 应是"),
            ("return { query = function() return { { title = \"x\", icon = { name = 3 } } } end }", "第 1 行的 icon 里的 name 应是一串文字"),
            ("return { query = function() return { { title = \"x\", icon = 3 } } end }", "第 1 行的 icon 应是一串文字"),
        ];
        for (i, (main, expected)) in cases.iter().enumerate() {
            // 结果写得不对不影响加载，是问的时候才报出来
            let err = query(&root, &format!("case{i}"), main, "x").expect_err("应当报错");
            assert!(err.starts_with("query 交回的结果不对："), "第 {i} 个：{err}");
            assert!(err.contains(expected), "第 {i} 个：{err}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn activate_decides_whether_the_panel_closes_and_may_hand_back_new_results() {
        let root = scratch("activate");
        let only_query = "return { query = function() end";
        let cases = [
            (format!("{only_query} }}"), true, None),
            (format!("{only_query}, activate = function() end }}"), true, None),
            (format!("{only_query}, activate = function() return false end }}"), false, None),
            (format!("{only_query}, activate = function() return {{ close = false }} end }}"), false, None),
            (format!("{only_query}, activate = function() return {{ close = false, rows = {{ {{ title = \"next\" }} }} }} end }}"), false, Some("next")),
            (format!("{only_query}, activate = function() return {{ {{ title = \"next\" }} }} end }}"), true, Some("next")),
        ];
        for (i, (main, close, title)) in cases.iter().enumerate() {
            let after = engine(&root, &format!("case{i}"), main).unwrap().activate("1", "text").unwrap();
            assert_eq!(after.close, *close, "第 {i} 个");
            let got = after.results.and_then(|r| r.rows.into_iter().next()).map(|r| r.title);
            assert_eq!(got.as_deref(), *title, "第 {i} 个");
        }
        let bad = engine(&root, "bad", "return { query = function() end, activate = function() return 3 end }").unwrap();
        assert_eq!(bad.activate("1", "t").unwrap_err(), "activate 交回的结果不对：应交回 nil / true / false，或一张 { close = …, rows = … } 表");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_failures_say_what_is_wrong() {
        let root = scratch("load");
        let cases = [
            ("", "没有 return 一张插件表"),
            ("local x = 1", "没有 return 一张插件表"),
            ("return 3", "没有 return 一张插件表"),
            ("return { query = 3 }", "query 应是函数"),
            ("return { query = function() end, activate = 3 }", "activate 应是函数"),
            ("return { query = function() end,\n", "加载 main.lua 失败："),
            ("error('boom', 0)", "加载 main.lua 失败：boom"),
            // 没写级别的 error() 带上出错的位置
            ("error('boom')", "加载 main.lua 失败：case7/main.lua:1: boom"),
        ];
        for (i, (main, expected)) in cases.iter().enumerate() {
            let err = engine(&root, &format!("case{i}"), main).err().unwrap_or_else(|| panic!("第 {i} 个应当加载失败"));
            assert!(err.contains(expected), "第 {i} 个：{err}");
            // 报错里的文件名是「<id>/main.lua」，不是一长串绝对路径
            assert!(!err.contains(&root.display().to_string()), "第 {i} 个：{err}");
        }
        // 入口文件不在
        let dir = root.join("missing");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Engine::load("missing", &dir, &Manifest {
            name: String::new(), version: String::new(), kind: crate::plugin::Kind::Launcher,
            keyword: None, entry: String::from("main.lua"), icon: None, width: 96, timer_ms: 0 }, DEFAULT_LIMITS, u16::MAX, 72)
            .err()
            .unwrap()
            .contains("读不到入口文件 missing/main.lua"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_runtime_error_carries_the_traceback_with_short_file_names() {
        let root = scratch("trace");
        let dir = root.join("trace");
        std::fs::create_dir_all(&dir).unwrap();
        // require 进来的模块也在插件目录里找（package.path 的第一项）
        std::fs::write(dir.join("util.lua"), "local M = {}\nfunction M.bomb(t) return t.length end\nreturn M\n").unwrap();
        // query 里不写成 `return util.bomb(nil)`：那样是尾调用，调用栈里就没有 main.lua 这一层了
        std::fs::write(dir.join("main.lua"), "local util = require('util')\nreturn { query = function() local r = util.bomb(nil) return r end }\n").unwrap();
        let manifest = Manifest {
            name: String::new(), version: String::new(), kind: crate::plugin::Kind::Launcher,
            keyword: None, entry: String::from("main.lua"), icon: None, width: 96, timer_ms: 0,
        };
        let err = Engine::load("trace", &dir, &manifest, DEFAULT_LIMITS, u16::MAX, 72).unwrap().query("x").unwrap_err();
        let lines: Vec<&str> = err.lines().collect();
        assert_eq!(lines[0], "query 出错：trace/util.lua:2: attempt to index a nil value (local 't')");
        assert_eq!(lines[1], "stack traceback:");
        // 最上面一帧是取下标时经过的 C 函数；require 进来的文件也按插件目录里的位置写
        assert!(lines[2].contains("[C]: in metamethod 'index'"), "{err}");
        assert!(lines[3].contains("trace/util.lua:2: in field 'bomb'"), "{err}");
        assert!(lines[4].contains("trace/main.lua:2: in function <trace/main.lua:2>"), "{err}");
        assert!(!err.contains(&root.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_infinite_loop_is_cut_off_by_the_instruction_budget() {
        let root = scratch("loop");
        let spin = "return { query = function() local i = 0 while true do i = i + 1 end end }\n";
        let started = Instant::now();
        let err = query(&root, "loop", spin, "x").unwrap_err();
        assert!(err.contains("超出指令预算"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(5), "死循环该很快被拦下，实际 {} ms", started.elapsed().as_millis());
        // 协程里的死循环一样拦得住（钩子跟着协程走）
        let coroutine = "return { query = function()\n  local co = coroutine.create(function() while true do end end)\n  coroutine.resume(co)\nend }\n";
        assert!(query(&root, "coroutine", coroutine, "x").unwrap_err().contains("超出指令预算"));
        // 入口文件自己的死循环也算
        assert!(engine(&root, "entry", "while true do end\n").err().unwrap().contains("超出指令预算"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_memory_limit_stops_a_plugin_that_hogs_memory() {
        let root = scratch("memory");
        let grow = "return { query = function() local t = {} for i = 1, 1e9 do t[i] = i end end }\n";
        assert!(query(&root, "grow", grow, "x").unwrap_err().contains("内存超过了上限（32 MiB）"));
        // 一次性的大块申请也不行
        let bulk = "return { query = function() return string.rep('x', 1 << 30) end }\n";
        assert!(query(&root, "bulk", bulk, "x").unwrap_err().contains("内存超过了上限"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_vm_has_no_debug_library_native_modules_bytecode_or_os_exit() {
        let root = scratch("guards");
        let main = r#"
local checks = {}
local function probe(name, f) local ok, err = pcall(f) checks[name] = tostring(ok) .. "|" .. tostring(err) end
checks.debug = tostring(debug)
checks.loadlib = tostring(package.loadlib)
checks.searchers = #package.searchers
probe("exit", function() os.exit() end)
probe("exit0", function() os.exit(0, true) end)
-- 预编译的字节码（开头是 Lua 的签名 ESC "Lua"）：哪怕指定 b 模式也不收
local binary = string.char(27) .. "Lua" .. string.rep("\0", 40)
local f, err = load(binary, "x", "b")
checks.bytecode = tostring(f) .. "|" .. tostring(err)
f, err = loadfile(antdock.dir .. "/bin.luac", "b")
checks.bytecode_file = tostring(f) .. "|" .. tostring(err)
checks.text_still_loads = tostring(load("return 1 + 1") ~= nil)
-- 原生模块（C 写的 .so）：系统的那些是给动态库版 Lua 编译的，这里一个都不加载
probe("native", function() return require("cjson") end)
return { query = function()
  local out = {}
  for k, v in pairs(checks) do out[#out + 1] = { title = k, subtitle = v } end
  table.sort(out, function(a, b) return a.title < b.title end)
  return out
end }
"#;
        let dir = root.join("guards");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.lua"), main).unwrap();
        std::fs::write(dir.join("bin.luac"), [27u8]).unwrap();
        let manifest = Manifest {
            name: String::new(), version: String::new(), kind: crate::plugin::Kind::Launcher,
            keyword: None, entry: String::from("main.lua"), icon: None, width: 96, timer_ms: 0,
        };
        let got: std::collections::BTreeMap<String, String> =
            Engine::load("guards", &dir, &manifest, DEFAULT_LIMITS, u16::MAX, 72).unwrap().query("x").unwrap().rows.into_iter().map(|r| (r.title, r.subtitle.unwrap_or_default())).collect();
        let g = |k: &str| got.get(k).map(String::as_str).unwrap_or("<缺>");
        assert_eq!(g("debug"), "nil");
        assert_eq!(g("loadlib"), "nil");
        // 只剩 preload 和「Lua 文件」两个加载器
        assert_eq!(g("searchers"), "2");
        assert!(g("exit").starts_with("false|guards/main.lua:") && g("exit").contains("os.exit"), "{}", g("exit"));
        assert!(g("exit0").starts_with("false|") && g("exit0").contains("os.exit"), "{}", g("exit0"));
        assert!(g("bytecode").starts_with("nil|") && g("bytecode").contains("binary"), "{}", g("bytecode"));
        assert!(g("bytecode_file").starts_with("nil|") && g("bytecode_file").contains("binary"), "{}", g("bytecode_file"));
        assert_eq!(g("text_still_loads"), "true");
        assert!(g("native").starts_with("false|") && g("native").contains("not found"), "{}", g("native"));
        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------ 宿主（线程、看门狗）

    /// 把答复通道里的事件取干净，直到 `done` 说够了或者超时
    fn until(hub: &mut Hub, mut done: impl FnMut(&[Event]) -> bool) -> Vec<Event> {
        let limit = Instant::now() + Duration::from_secs(20);
        let mut all = Vec::new();
        loop {
            all.extend(hub.drain(Instant::now()));
            if done(&all) || Instant::now() > limit {
                return all;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn ask(hub: &mut Hub, plugin: &str, seq: u64, text: &str) -> bool {
        hub.send(plugin, Request::Query { seq, text: text.into() })
    }

    #[test]
    fn the_hub_runs_plugins_on_their_own_threads_and_brings_back_answers() {
        let root = scratch("hub");
        let plugin = place(&root, "calc", LAUNCHER, "return { query = function(t) return { answer = { text = '= ' .. (load('return ' .. t))() } } end }");
        let mut hub = Hub::start(&[&plugin], Some(&root));
        // 加载跑在插件线程上：这边还没去取答复，所以还不算就绪；这时的请求先攒着，不会丢
        assert!(!hub.is_ready("calc"));
        assert!(ask(&mut hub, "calc", 1, "1+1"));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Results { .. })));
        assert_eq!(events.len(), 2, "{events:?}");
        assert!(matches!(&events[0], Event::Loaded { result, .. } if result.is_ok()), "{events:?}");
        match &events[1] {
            Event::Results { plugin, seq, results } => {
                assert_eq!((plugin.as_str(), *seq), ("calc", 1));
                assert_eq!(results.answer.as_ref().map(|a| a.text.as_str()), Some("= 2"));
            }
            other => panic!("应当是结果：{other:?}"),
        }
        assert!(hub.is_ready("calc"));
        // 没给 activate 的插件：回车就是关面板
        assert!(hub.send("calc", Request::Activate { seq: 2, id: String::from("1"), text: String::new() }));
        // 回车的答复是这一批里唯一的事件（加载完成的通知前面已经取走了）
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Activated { .. })));
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(matches!(&events[0], Event::Activated { after, .. } if after.close && after.results.is_none()), "{events:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn activate_goes_back_to_the_plugin_which_can_keep_the_panel_open_with_new_rows() {
        let root = scratch("toggle");
        let plugin = place(
            &root,
            "toggle",
            LAUNCHER,
            "local n = 0\nreturn {\n  query = function() n = 0 return { { id = 'counter', title = '点了 0 次' } } end,\n  activate = function(id)\n    n = n + 1\n    return { close = false, rows = { { id = id, title = '点了 ' .. n .. ' 次' } } }\n  end,\n}",
        );
        let mut hub = Hub::start(&[&plugin], None);
        assert!(ask(&mut hub, "toggle", 1, ""));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Results { .. })));
        match &events[1] {
            Event::Results { seq, results, .. } => {
                assert_eq!(*seq, 1);
                assert_eq!(results.rows[0].title, "点了 0 次");
            }
            other => panic!("应当是结果：{other:?}"),
        }
        assert!(hub.send("toggle", Request::Activate { seq: 2, id: String::from("counter"), text: String::new() }));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Activated { .. })));
        assert_eq!(events.len(), 1, "{events:?}");
        match &events[0] {
            Event::Activated { seq, after, .. } => {
                assert_eq!(*seq, 2);
                assert!(!after.close);
                let rows = after.results.as_ref().unwrap().rows.clone();
                assert_eq!((rows[0].id.as_str(), rows[0].title.as_str()), ("counter", "点了 1 次"));
            }
            other => panic!("应当是 activate 的答复：{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_that_errors_is_stopped_and_the_reason_is_recorded() {
        let root = scratch("fail");
        let plugin = place(&root, "bomb", LAUNCHER, "return { query = function() error('坏了', 0) end }");
        let mut hub = Hub::start(&[&plugin], Some(&root));
        assert!(ask(&mut hub, "bomb", 1, "x"));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Failed { .. })));
        assert!(matches!(&events[0], Event::Loaded { result, .. } if result.is_ok()), "{events:?}");
        assert!(matches!(&events[1], Event::Failed { plugin, detail } if plugin == "bomb" && detail.contains("坏了")), "{events:?}");
        assert!(!hub.is_ready("bomb"));
        assert!(!ask(&mut hub, "bomb", 2, "y"), "停用的插件不再收请求");
        assert!(crate::plugin::failure(&root, "bomb").as_deref().is_some_and(|d| d.contains("坏了")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_load_failure_is_recorded_and_the_plugin_is_stopped() {
        let root = scratch("loadfail");
        let plugin = place(&root, "broken", LAUNCHER, "return { query = function() end\n");
        let mut hub = Hub::start(&[&plugin], Some(&root));
        let events = until(&mut hub, |e| !e.is_empty());
        assert!(matches!(&events[0], Event::Failed { plugin, detail } if plugin == "broken" && detail.contains("加载 main.lua 失败")), "{events:?}");
        assert!(crate::plugin::failure(&root, "broken").is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn requests_sent_while_a_plugin_is_busy_are_kept_only_the_latest() {
        let root = scratch("busy");
        let plugin = place(&root, "echo", LAUNCHER, "return { query = function(t) return { { title = t } } end }");
        let mut hub = Hub::start(&[&plugin], None);
        until(&mut hub, |e| !e.is_empty());
        // 第 1 条在途，后面 3 条接连而来：宿主还没去取第 1 条的答复，它们都算「正忙」
        for (seq, text) in [(1, "a"), (2, "ab"), (3, "abc"), (4, "abcd")] {
            assert!(ask(&mut hub, "echo", seq, text));
        }
        let events = until(&mut hub, |e| e.iter().filter(|e| matches!(e, Event::Results { .. })).count() == 2);
        let got: Vec<(u64, String)> = events
            .iter()
            .filter_map(|e| match e {
                Event::Results { seq, results, .. } => Some((*seq, results.rows[0].title.clone())),
                _ => None,
            })
            .collect();
        // 中间那两条被最后一条顶掉了：插件只回答第一问和最后一问
        assert_eq!(got, [(1, String::from("a")), (4, String::from("abcd"))]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_runaway_loop_is_stopped_by_the_budget_before_the_watchdog_needs_to() {
        // 目录名别和 an_infinite_loop… 的撞上：测试是并排跑的，撞上了会互相删对方的文件
        let root = scratch("watchdog");
        let plugin = place(&root, "loop", LAUNCHER, "return { query = function() local i = 0 while true do i = i + 1 end end }");
        // 缺省的 5 秒期限不动：报的是「超出指令预算」而不是「没有响应」
        let mut hub = Hub::start(&[&plugin], Some(&root));
        assert!(ask(&mut hub, "loop", 1, "x"));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Failed { .. })));
        assert!(matches!(&events[1], Event::Failed { detail, .. } if detail.contains("超出指令预算")), "{events:?}");
        assert!(!hub.is_ready("loop"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_that_keeps_running_after_being_cut_off_is_declared_stalled() {
        let root = scratch("stall");
        // 每次被预算中断都被 pcall 接住、接着跑：线程会被冻结，只能靠看门狗收场
        let plugin = place(
            &root,
            "stall",
            LAUNCHER,
            "return { query = function() while true do pcall(function() local i = 0 while true do i = i + 1 end end) end end }",
        );
        let mut hub = Hub::start(&[&plugin], Some(&root));
        hub.set_timeout(Duration::from_millis(800));
        assert!(ask(&mut hub, "stall", 1, "x"));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Failed { .. })));
        assert!(matches!(&events[1], Event::Failed { detail, .. } if detail.contains("没有响应")), "{events:?}");
        assert!(!hub.is_ready("stall"));
        assert!(crate::plugin::failure(&root, "stall").as_deref().is_some_and(|d| d.contains("没有响应")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_stuck_inside_a_slow_c_call_is_declared_stalled_too() {
        let root = scratch("cstall");
        // 停在字符串查找（纯 C）里：没有指令经过，预算看不见它
        let plugin = place(
            &root,
            "cstall",
            LAUNCHER,
            "return { query = function() return ('x'):rep(30000000):find(string.rep('x', 4000) .. 'y') end }",
        );
        let mut hub = Hub::start(&[&plugin], None);
        hub.set_timeout(Duration::from_millis(400));
        assert!(ask(&mut hub, "cstall", 1, "x"));
        let started = Instant::now();
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Failed { .. })));
        assert!(matches!(&events[1], Event::Failed { detail, .. } if detail.contains("没有响应")), "{events:?}");
        // 宿主这边没有被它拖住
        assert!(started.elapsed() < Duration::from_secs(5), "{} ms", started.elapsed().as_millis());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_removed_plugin_is_replaced_and_its_late_replies_are_dropped() {
        let root = scratch("replace");
        // 每一代线程的头一问都要睡一会儿才答
        let plugin = place(
            &root,
            "swap",
            LAUNCHER,
            "local n = 0\nreturn { query = function(t)\n  n = n + 1\n  if n == 1 then os.execute('sleep 0.3') end\n  return { { title = 'answer ' .. n .. ' for ' .. t } }\nend }",
        );
        let mut hub = Hub::start(&[&plugin], None);
        until(&mut hub, |e| !e.is_empty());
        // 老线程还在睡，这期间插件被换掉了
        assert!(ask(&mut hub, "swap", 1, "old"));
        hub.remove("swap");
        assert!(!ask(&mut hub, "swap", 2, "lost"), "移除之后不收请求");
        hub.add(&plugin);
        assert!(ask(&mut hub, "swap", 3, "new"));
        let mut events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Results { .. })));
        // 再等一会儿，让老线程把迟到的那份答复也送来
        std::thread::sleep(Duration::from_millis(300));
        events.extend(hub.drain(Instant::now()));
        // 老线程迟到的答复（第 1 代）被丢掉；新线程从头加载、从头数，答的是它收到的第一问
        assert!(events.iter().all(|e| !matches!(e, Event::Results { seq: 1, .. })), "{events:?}");
        let answers: Vec<(u64, String)> = events
            .iter()
            .filter_map(|e| match e {
                Event::Results { seq, results, .. } => Some((*seq, results.rows[0].title.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(answers, [(3, String::from("answer 1 for new"))]);
        // 这一批里是第二代线程的加载通知（第一代的那个在前面那次 until 里已经取走了）
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Loaded { .. })).count(), 1, "{events:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 界面的订阅流靠信号灯知道「有新答复」，只许报、不许去通道里拿：拿走一份，宿主就
    /// 少收一份，5 秒后被看门狗当成「没有响应」停掉。第一版用 `try_iter().peek()`「偷看」，
    /// 两个插件的答复就这么被吃掉了
    #[test]
    fn the_notifier_reports_new_replies_without_taking_them() {
        let root = scratch("notify");
        let plugin = place(&root, "echo", LAUNCHER, "return { query = function(t) return { { title = t } } end }");
        let mut hub = Hub::start(&[&plugin], None);
        let notify = hub.notify();
        // 订阅流看到的位置；每一拍：报了信，界面才去取（和启动器里的顺序一样）
        let mut seen = 0;
        let mut events: Vec<Event> = Vec::new();
        fn one_tick(hub: &mut Hub, notify: &crate::plugin::Notify, seen: &mut u64, events: &mut Vec<Event>) {
            notify.notice(seen, || true);
            events.extend(hub.drain(Instant::now()));
        }
        let limit = Instant::now() + Duration::from_secs(20);
        while !hub.is_ready("echo") && Instant::now() < limit {
            one_tick(&mut hub, &notify, &mut seen, &mut events);
            std::thread::sleep(Duration::from_millis(2));
        }
        // 加载的答复没被吃掉
        assert!(hub.is_ready("echo"), "{events:?}");
        for (seq, text) in [(1, "one"), (2, "two")] {
            assert!(ask(&mut hub, "echo", seq, text));
            let limit = Instant::now() + Duration::from_secs(20);
            while !events.iter().any(|e| matches!(e, Event::Results { seq: s, .. } if *s == seq)) && Instant::now() < limit {
                one_tick(&mut hub, &notify, &mut seen, &mut events);
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let titles: Vec<(u64, String)> = events
            .iter()
            .filter_map(|e| match e {
                Event::Results { seq, results, .. } => Some((*seq, results.rows[0].title.clone())),
                _ => None,
            })
            .collect();
        // 两问都答了、都收到了；没有谁被当成「没有响应」
        assert_eq!(titles, [(1, String::from("one")), (2, String::from("two"))]);
        assert!(events.iter().all(|e| !matches!(e, Event::Failed { .. })), "{events:?}");
        assert!(hub.is_ready("echo"));

        // 消息发不出去就不算看过（下一拍接着报）；发得出去才记下，之后没新答复不再报
        let mut seen = 0;
        assert!(!notify.notice(&mut seen, || false));
        assert_eq!(seen, 0);
        assert!(notify.notice(&mut seen, || true));
        assert_eq!(seen, notify.0.load(Ordering::Acquire));
        assert!(!notify.notice(&mut seen, || true));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 面板藏着的时候没人取答复（启动器就是这样：登录时加载好，第一次呼出可能是一分钟之后）。
    /// 取的时候答复在就不算过期——看门狗只管真没答的
    #[test]
    fn a_reply_that_waited_past_the_deadline_still_counts() {
        let root = scratch("late-load");
        let plugin = place(&root, "echo", LAUNCHER, "return { query = function(t) return { { title = t } } end }");
        let mut hub = Hub::start(&[&plugin], Some(&root));
        hub.set_timeout(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(400));
        let events = hub.drain(Instant::now());
        assert!(matches!(&events[..], [Event::Loaded { result: Ok(()), .. }]), "{events:?}");
        assert!(hub.is_ready("echo"));
        assert!(ask(&mut hub, "echo", 1, "x"));
        assert!(crate::plugin::failure(&root, "echo").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_that_was_reloaded_is_really_stopped_when_removed() {
        let root = scratch("twice");
        let plugin = place(&root, "echo", LAUNCHER, "return { query = function(t) return { { title = t } } end }");
        let mut hub = Hub::start(&[&plugin], None);
        until(&mut hub, |e| !e.is_empty());
        // 文件改了，重新加载过：宿主里是新一代的线程（第一代的加载通知上面已经取走了）
        hub.add(&plugin);
        until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Loaded { .. })));
        assert!(hub.is_ready("echo"));
        hub.remove("echo");
        assert!(!hub.has("echo"));
        assert!(!ask(&mut hub, "echo", 1, "x"), "移除之后不收请求");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn without_a_state_dir_failures_are_reported_but_not_recorded() {
        let root = scratch("norecord");
        let plugin = place(&root, "bomb", LAUNCHER, "return { query = function() error('x', 0) end }");
        let mut hub = Hub::start(&[&plugin], None);
        assert!(ask(&mut hub, "bomb", 1, "x"));
        let events = until(&mut hub, |e| e.iter().any(|e| matches!(e, Event::Failed { .. })));
        assert!(matches!(&events[1], Event::Failed { .. }));
        assert_eq!(crate::plugin::failure(&root, "bomb"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Dock 小部件：draw 必填；tick / click 在 draw 之前跑，交回的总是新画面
    #[test]
    fn a_dock_widget_draws_and_runs_tick_click_first() {
        use crate::plugin::widget::Shape;
        let root = scratch("widget");
        let main = r##"
            local clicks, ticks = 0, 0
            return {
                draw = function()
                    return {
                        { k = "ring", x = 36, y = 36, r = 20, color = "#e8eaed" },
                        { k = "text", x = 20, y = 40, text = ticks .. "/" .. clicks, color = "#e8eaed" },
                    }
                end,
                tick = function() ticks = ticks + 1 end,
                click = function() clicks = clicks + 1 end,
            }
        "##;
        let e = engine_kind(&root, "clock", main, crate::plugin::Kind::Dock).unwrap();
        let frame = e.tick_and_draw().unwrap();
        assert_eq!(frame.len(), 2);
        assert!(matches!(&frame[1], Shape::Text { text, .. } if text == "1/0"), "{:?}", frame[1]);
        let frame = e.click_and_draw(3.0, 4.0).unwrap();
        assert!(matches!(&frame[1], Shape::Text { text, .. } if text == "1/1"), "{:?}", frame[1]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 小部件没有 draw 加载不了；切换器行为还没有宿主
    #[test]
    fn dock_widgets_need_draw_and_switcher_plugins_have_no_host() {
        let root = scratch("widget-hosts");
        let err = engine_kind(&root, "nodraw", "return { tick = function() end }", crate::plugin::Kind::Dock)
            .err()
            .unwrap();
        assert!(err.contains("draw"), "{err}");
        let err = engine_kind(&root, "sw", "return { draw = function() end }", crate::plugin::Kind::Switcher)
            .err()
            .unwrap();
        assert!(err.contains("还没有宿主"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
