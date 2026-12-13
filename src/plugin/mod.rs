//! Lua 插件系统。
//!
//! 一个插件是插件目录下的一个文件夹：`<id>/plugin.toml` 写明名字、版本、类型，外加一个
//! Lua 入口文件（缺省 `main.lua`）。入口文件 `return` 一张表，表里的函数就是插件提供的
//! 能力——启动器插件给 `query`（输入框里直接出结果）；Dock 小部件、切换器行为是以后的事。
//!
//! 插件在**本进程内**运行，但每个插件独占一个线程（[`Hub`]）：界面线程从不执行 Lua，
//! 只往插件的信箱里送请求，从共用的答复通道里收结果。插件代码顺序写，可以阻塞（联网、
//! 读文件），卡住的只是它自己。
//!
//! 信任模型和 Hyprland 一致：插件不声明任何东西，标准库（含 `io`、`os`）和宿主接口全都
//! 可用——插件就是用户自己的代码。这里只留几道**防失控**的闸，管的是别让插件把宿主拖垮：
//!
//! - 每次回调有指令预算：死循环、失控的递归跑到预算就被中断（协程里也一样）
//! - 内存有上限
//! - 插件在期限内没有答复（多半卡在某个阻塞调用上）就停用，不再给它派请求
//! - 不加载原生模块（C 写的 `.so`）、不收预编译的字节码、没有 `debug` 库：前两样能让
//!   虚拟机直接崩掉，而虚拟机一崩整个进程就没了；`debug` 库能拆掉上面的预算
//! - `os.exit` 改成报错：它会直接结束宿主进程
//!
//! 出错的插件（加载失败，或者哪次回调报了错）被停用，原因记在插件目录的 `.state/<id>.json`：
//! 设置面板据此把它显示成「关闭 + 出错」，重新打开开关就是再试一次。

pub mod lua;
pub mod panel;
pub mod widget;

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 清单文件名
pub const MANIFEST: &str = "plugin.toml";
/// 出错记录所在的目录（插件目录下）
const STATE_DIR: &str = ".state";
/// 插件多久不答复算卡死
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// 插件的类别：决定由哪个表面加载它
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// Dock 小部件
    Dock,
    /// 启动器：输入框里直接出结果（`query`）
    Launcher,
    /// 切换器的行为
    Switcher,
}

impl Kind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "dock" => Some(Kind::Dock),
            "launcher" => Some(Kind::Launcher),
            "switcher" => Some(Kind::Switcher),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Dock => "Dock 小部件",
            Kind::Launcher => "启动器",
            Kind::Switcher => "切换器",
        }
    }
}

/// `plugin.toml` 的内容
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// 显示名
    pub name: String,
    pub version: String,
    pub kind: Kind,
    /// 启动器插件的关键词：写了就只接 `<keyword> …` 这样的查询，后面的部分归它
    pub keyword: Option<String>,
    /// 入口文件（相对插件目录）
    pub entry: String,
    /// 列表里的图标：主题图标名，或相对插件目录的图片路径；没写用通用的拼图图标
    pub icon: Option<String>,
    /// Dock 小部件的宽度（逻辑像素，缺省 96）；只对 `kind = "dock"` 有意义
    pub width: u16,
    /// Dock 小部件的重画周期（毫秒，缺省 0 = 只在点击后重画）；只对 `kind = "dock"` 有意义
    pub timer_ms: u32,
}

/// 插件目录里找到的一个插件。清单有问题的也列出来（原因在 [`Plugin::error`]），
/// 设置面板要让人看见它为什么用不了
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    /// 目录名
    pub id: String,
    pub dir: PathBuf,
    /// 程序自带的（可执行文件旁边的 `plugins/`，跟着程序走）；否则是用户目录里的
    pub builtin: bool,
    /// 清单解析成功才有
    pub manifest: Option<Manifest>,
    /// 用不了的原因；能用的插件是 None
    pub error: Option<String>,
}

impl Plugin {
    /// 显示名：清单里的 `name`，没写就是目录名
    pub fn name(&self) -> &str {
        self.manifest.as_ref().map_or(self.id.as_str(), |m| m.name.as_str())
    }

    /// 用户没把它关掉
    pub fn is_enabled(&self, disabled: &[String]) -> bool {
        !disabled.iter().any(|id| id == &self.id)
    }
}

/// 用户插件目录：配置文件旁边的 `plugins/`（测试时把 `ANTDOCK_CONFIG` 指到别处，
/// 插件目录跟着走）
pub fn user_dir() -> PathBuf {
    crate::config::Config::path().parent().map_or_else(|| PathBuf::from("plugins"), |d| d.join("plugins"))
}

/// 自带插件的目录：可执行文件上面两级的 `plugins/`（`target/<档位>/antdock` → 仓库的
/// `plugins/`）。没有这个目录（装到别处了）就是没有自带插件
pub fn builtin_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.parent()?.parent()?.join("plugins");
    dir.is_dir().then_some(dir)
}

/// 找出所有插件：先用户目录，再自带目录，同名的以用户目录为准（用户可以拿自己的版本
/// 盖住自带的）。按类别、名称排：Dock 小部件、启动器、切换器，和设置面板的页签一个顺序
pub fn discover() -> Vec<Plugin> {
    let mut plugins = Vec::new();
    let user = user_dir();
    if user.is_dir() {
        if let Err(e) = scan(&user, false, &mut plugins) {
            tracing::warn!("plugin: 读不了插件目录 {}：{e}", user.display());
        }
    }
    if let Some(builtin) = builtin_dir() {
        if let Err(e) = scan(&builtin, true, &mut plugins) {
            tracing::warn!("plugin: 读不了自带插件目录 {}：{e}", builtin.display());
        }
    }
    let mut seen = HashSet::new();
    plugins.retain(|p| seen.insert(p.id.clone()));
    plugins.sort_by(|a, b| {
        let kind = |p: &Plugin| p.manifest.as_ref().map_or(Kind::Switcher, |m| m.kind);
        kind(a).cmp(&kind(b)).then_with(|| a.name().cmp(b.name())).then_with(|| a.id.cmp(&b.id))
    });
    plugins
}

/// 一次查询该问哪些启动器插件、各问什么（按 `plugins` 里的顺序）。
///
/// 写了关键词的插件只接「<关键词> …」：查询的第一个词正是它的关键词时，后面的部分归它
/// 独占，别的插件这次都不问（结果列表是它的）。没写关键词的插件每次都问全文
pub fn route<'a>(plugins: &[&'a Plugin], text: &'a str) -> Vec<(&'a str, &'a str)> {
    let text = text.trim();
    if let Some(owner) = owner(plugins, text) {
        let rest = owner
            .manifest
            .as_ref()
            .and_then(|m| m.keyword.as_deref())
            .and_then(|k| text.strip_prefix(k))
            .unwrap_or(text)
            .trim_start();
        return vec![(owner.id.as_str(), rest)];
    }
    plugins
        .iter()
        .filter(|p| p.manifest.as_ref().is_none_or(|m| m.keyword.is_none()))
        .filter_map(|p| Some((p.id.as_str(), text)))
        .collect()
}

/// 这次的查询归不归某个关键词插件：第一个词正是它的关键词时就是（写在前面的优先）
pub fn owner<'a>(plugins: &[&'a Plugin], text: &str) -> Option<&'a Plugin> {
    let first = text.trim().split_whitespace().next()?;
    plugins.iter().copied().find(|p| p.manifest.as_ref().and_then(|m| m.keyword.as_deref()) == Some(first))
}

/// 列出 `root` 下一层的插件文件夹
pub(crate) fn scan(root: &Path, builtin: bool, out: &mut Vec<Plugin>) -> io::Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(root)?.flatten().map(|e| e.path()).collect();
    entries.sort();
    for dir in entries {
        if !dir.is_dir() || !dir.join(MANIFEST).is_file() {
            continue;
        }
        let Some(id) = dir.file_name().and_then(|n| n.to_str()) else { continue };
        if id.starts_with('.') {
            continue;
        }
        let (manifest, error) = match read_manifest(id, &dir) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        };
        out.push(Plugin { id: id.to_string(), dir, builtin, manifest, error });
    }
    Ok(())
}

/// 读一个插件的清单。目录名只能用字母、数字和 `. - _`：它会被拼进文件路径和 systemd 的单元名
fn read_manifest(id: &str, dir: &Path) -> Result<Manifest, String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
        return Err(format!("插件文件夹的名字只能用字母、数字和 . - _（现在是「{id}」）"));
    }
    let path = dir.join(MANIFEST);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("读不到 {MANIFEST}：{e}"))?;
    let root: toml::Value = toml::from_str(&text).map_err(|e| format!("{MANIFEST} 不是合法的 TOML：{e}"))?;
    let text_field = |key: &str| -> Result<Option<String>, String> {
        match root.get(key) {
            None | Some(toml::Value::String(_)) => {}
            Some(_) => return Err(format!("{MANIFEST} 的 {key} 应为一串文字")),
        }
        Ok(root.get(key).and_then(toml::Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
    };
    let kind = match root.get("kind") {
        None => return Err(format!("{MANIFEST} 缺少 kind（launcher / dock / switcher）")),
        Some(toml::Value::String(s)) => Kind::parse(s).ok_or_else(|| {
            format!("{MANIFEST} 的 kind 不认识：{s:?}（launcher / dock / switcher）")
        })?,
        Some(_) => return Err(format!("{MANIFEST} 的 kind 应为一串文字（launcher / dock / switcher）")),
    };
    let keyword = text_field("keyword")?;
    if keyword.as_ref().is_some_and(|k| k.chars().any(char::is_whitespace)) {
        return Err(format!("{MANIFEST} 的 keyword 中间不能有空格"));
    }
    let entry = text_field("entry")?.unwrap_or_else(|| String::from("main.lua"));
    let normal = Path::new(&entry);
    if normal.is_absolute() || normal.components().any(|c| matches!(c, std::path::Component::ParentDir)) || entry.is_empty() {
        return Err(format!("{MANIFEST} 的 entry 应是插件目录里的文件（现在是「{entry}」）"));
    }
    // Dock 小部件的宽度和重画周期。别的 kind 写了也无妨（现在没人用）
    let int_field = |key: &str, range: std::ops::RangeInclusive<i64>, default: i64| -> Result<i64, String> {
        let Some(v) = root.get(key).and_then(toml::Value::as_integer) else {
            return Ok(default);
        };
        if !matches!(root.get(key), Some(toml::Value::Integer(_))) {
            return Err(format!("{MANIFEST} 的 {key} 应为一个整数"));
        }
        range
            .contains(&v)
            .then_some(v)
            .ok_or_else(|| format!("{MANIFEST} 的 {key} 应在 {}–{} 之间（现在是 {v}）", range.start(), range.end()))
    };
    let width = u16::try_from(int_field("width", 16..=480, 96)?).unwrap_or(96);
    let timer_ms = u32::try_from(int_field("timer", 0..=3_600_000, 0)?).unwrap_or(0);
    Ok(Manifest {
        name: text_field("name")?.unwrap_or_else(|| id.to_string()),
        version: text_field("version")?.unwrap_or_default(),
        kind,
        keyword,
        entry,
        icon: text_field("icon")?,
        width,
        timer_ms,
    })
}

// ---------------------------------------------------------------- 出错记录

fn state_file(root: &Path, id: &str) -> PathBuf {
    root.join(STATE_DIR).join(format!("{id}.json"))
}

/// 这个插件上次被停用的原因（整段报错）；没出错记录返回 None
pub fn failure(root: &Path, id: &str) -> Option<String> {
    let text = std::fs::read_to_string(state_file(root, id)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 记下一个插件被停用的原因；已经记过的会被新的盖掉
pub fn record_failure(root: &Path, id: &str, detail: &str) {
    let path = state_file(root, id);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 先写临时文件再改名：读的一方（设置面板）不会看到半截内容
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string(detail).unwrap_or_else(|_| String::from("\"\"\""))).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// 抹掉一个插件的出错记录（用户重新打开开关 = 再试一次）
pub fn clear_failure(root: &Path, id: &str) {
    let _ = std::fs::remove_file(state_file(root, id));
}

/// 插件这边有没有东西变了：配置文件（开关）、插件目录里的文件（装了、改了、删了插件）、
/// 出错记录（设置面板清掉了哪个插件的出错 = 再试一次）。宿主隔一阵 `poll()` 一次，
/// 报「变了」就把该加载的插件重新对一遍
#[derive(Debug, Default)]
pub struct Watch {
    seen: Option<String>,
}

impl Watch {
    pub fn poll(&mut self) -> bool {
        let now = snapshot();
        if self.seen.as_deref() == Some(now.as_str()) {
            return false;
        }
        self.seen = Some(now);
        true
    }
}

/// 每个文件的路径、修改时间、大小，加上配置文件的内容
fn snapshot() -> String {
    let config = std::fs::read_to_string(crate::config::Config::path()).unwrap_or_default();
    let mut out = format!("config:{config}\n");
    for root in [Some(user_dir()), builtin_dir()].into_iter().flatten() {
        tree(&root, 0, &mut out);
    }
    out
}

/// 目录下每个文件一行（递归，不跟符号链接）
fn tree(dir: &Path, depth: usize, out: &mut String) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_dir() {
            tree(&path, depth + 1, out);
        } else if meta.is_file() {
            let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            out.push_str(&format!("{}|{:?}|{}\n", path.display(), modified, meta.len()));
        }
    }
}

// ---------------------------------------------------------------- 插件交回的数据

/// 一行结果里图标位上画什么
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Icon {
    /// 一个字（或几个字），画在图标位上
    Text(String),
    /// 主题图标名，如 `web-browser`
    Theme(String),
    /// 图片文件的路径
    File(PathBuf),
}

impl Icon {
    /// 清单里的 `icon`、结果行里写成一句话的 `icon`：`/` 开头的是图片文件，否则是主题图标名
    pub fn from_text(text: &str, dir: &Path) -> Icon {
        let path = Path::new(text);
        if path.is_absolute() {
            Icon::File(path.to_path_buf())
        } else if path.extension().is_some_and(|e| e.to_str().is_some_and(is_image)) {
            Icon::File(dir.join(path))
        } else {
            Icon::Theme(text.to_string())
        }
    }
}

fn is_image(ext: &str) -> bool {
    matches!(ext.to_ascii_lowercase().as_str(), "png" | "svg" | "svgz" | "jpg" | "jpeg" | "webp")
}

/// 输入框下面直接给出的那一个答案（如算式的结果）：回车执行 `copy`（复制到剪贴板）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    /// 回车时复制到剪贴板的文字；没写就只是关掉面板
    pub copy: Option<String>,
}

/// 一行结果。回车时：有 `command` 就执行它；没有就回调插件的 `activate`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 回调 `activate` 时用来认这一行；没写就是行号
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub icon: Option<Icon>,
    pub command: Option<String>,
}

/// 一次 `query` 交回的东西
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Results {
    pub answer: Option<Answer>,
    pub rows: Vec<Row>,
}

/// 回车之后面板怎么办
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct After {
    /// 关掉面板（缺省）；false = 留着，给插件改完结果再看的场合
    pub close: bool,
    /// 有就把面板上的内容换成它
    pub results: Option<Results>,
}

/// 防失控的几道闸的数值
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 每次回调最多执行多少条 Lua 指令
    pub instructions: u64,
    /// 每个插件的 Lua 内存上限（字节）
    pub memory: usize,
    /// 一次查询最多收多少行（多出来的丢掉，不算错）
    pub rows: usize,
    /// 标题、副标题这些文字最多多长（字符数，超了截掉）
    pub text: usize,
}

pub const DEFAULT_LIMITS: Limits =
    Limits { instructions: 100_000_000, memory: 32 << 20, rows: 50, text: 200 };

// ---------------------------------------------------------------- 线程与消息

/// 宿主交给一个插件的请求
#[derive(Debug, Clone)]
pub enum Request {
    /// 加载入口文件（每个插件线程收到的第一件事）
    Load,
    /// 用户输入了 `text`
    Query { seq: u64, text: String },
    /// 用户在 `id` 这一行按了回车
    Activate { seq: u64, id: String, text: String },
    /// Dock 小部件：到重画周期了（先跑 `tick` 再取 `draw`）
    Tick,
    /// Dock 小部件：用户在小部件上按了一下（先跑 `click` 再取 `draw`）
    Click { x: f32, y: f32 },
}

/// 插件线程交回的答复。`generation` 是这一代插件的编号：插件重新加载后编号就变了，
/// 旧线程迟到的答复靠它认出来丢掉
#[derive(Debug, Clone)]
pub enum Reply {
    Loaded { plugin: String, generation: u64, result: Result<(), String> },
    Results { plugin: String, generation: u64, seq: u64, results: Result<Results, String> },
    Activated { plugin: String, generation: u64, seq: u64, after: Result<After, String> },
    /// Dock 小部件：一次 `draw` 交回的画面（`tick` / `click` 之后总跟着一份）
    Frame { plugin: String, generation: u64, frame: Result<Vec<widget::Shape>, String> },
}

impl Reply {
    fn plugin(&self) -> &str {
        match self {
            Reply::Loaded { plugin, .. }
            | Reply::Results { plugin, .. }
            | Reply::Activated { plugin, .. }
            | Reply::Frame { plugin, .. } => plugin,
        }
    }
}

/// 宿主要知道的事：插件的答复，或者哪个插件被停用了
#[derive(Debug, Clone)]
pub enum Event {
    Loaded { plugin: String, result: Result<(), String> },
    Results { plugin: String, seq: u64, results: Results },
    Activated { plugin: String, seq: u64, after: After },
    /// Dock 小部件：一份新画面，照着重画就行
    Frame { plugin: String, frame: Vec<widget::Shape> },
    /// 出错（或者没了响应）被停用了；原因已经记进出错记录
    Failed { plugin: String, detail: String },
}

/// 「有新答复了」的信号灯：插件线程每交回一份答复就把它加一。界面的订阅流只看这个数
/// 变没变（见 [`Notify::notice`]），**不去碰答复通道**——答复永远留给 [`Hub::drain`] 来取。
/// 标准库的通道没有「偷看」：`try_iter().peekable().peek()` 看着是看一眼，其实把那条答复
/// 取走了，宿主就再也收不到它，5 秒后被看门狗当成「没有响应」停掉（第一版栽在这儿）。
///
/// 能放进 iced 订阅：`Subscription::run_with` 要求 data 实现 `Hash`，这里按 Arc 的指针地址
/// 判等（同一盏灯 = 同一个订阅）。和 `toggle::ToggleRx` 一个做法
#[derive(Clone, Default)]
pub struct Notify(pub Arc<AtomicU64>);

impl PartialEq for Notify {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Notify {}
impl std::hash::Hash for Notify {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

impl Notify {
    /// 订阅流的每一拍：自上次看过之后有新答复就报一声。`send` 负责把消息发给界面，
    /// 它发不出去（界面那边积压着）就不算看过，下一拍接着报
    pub fn notice(&self, seen: &mut u64, send: impl FnOnce() -> bool) -> bool {
        let now = self.0.load(Ordering::Acquire);
        if now == *seen || !send() {
            return false;
        }
        *seen = now;
        true
    }
}

/// 一组各占一个线程的插件。界面线程通过它和插件说话：派请求不阻塞，
/// 答复从 [`Hub::drain`] 里取——收到答复消息时调一次，平时每隔一阵（Tick）也调一次，
/// 好发现没了响应的插件
pub struct Hub {
    slots: Vec<Slot>,
    /// 所有插件线程共用的答复通道（每个插件线程拿一份发送端）
    tx: Sender<Reply>,
    rx: Arc<Mutex<Receiver<Reply>>>,
    /// 有新答复的信号灯，见 [`Notify`]
    notify: Notify,
    next_gen: u64,
    timeout: Duration,
    /// 出错记录写到哪个插件目录；None = 不记（调试工具用：试一个出错的插件不该把它停用掉）
    root: Option<PathBuf>,
    /// Dock 小部件画布的可用区域 (最大宽, 高)，逻辑像素：竖向条的宽和高都是
    /// 厚度 - 24，横向条的高是厚度 - 24、宽随清单。加载时写进插件的
    /// `antdock.width`（清单的 width 和最大宽取小）和 `antdock.height`；
    /// 只对 `kind = "dock"` 有意义。缺省跟配置的缺省厚度一致
    widget_max_width: u16,
    widget_height: u16,
}

struct Slot {
    id: String,
    generation: u64,
    /// 到插件线程的信箱；None = 这个插件已经停用（出错 / 没了响应），不再派请求
    tx: Option<Sender<Request>>,
    loaded: bool,
    /// 有一个请求在途，还没答复
    busy: bool,
    /// 在途期间又来的请求：只留最新的一条，上一个答复到了就发出去（旧请求的结果反正过时了）
    queued: Option<Request>,
    /// 在途请求的最后期限
    deadline: Option<Instant>,
}

impl Slot {
    fn alive(&self) -> bool {
        self.tx.is_some()
    }

    fn stop(&mut self) {
        // 信箱一关，线程做完手上的事就退出
        self.tx = None;
        self.queued = None;
        self.busy = false;
        self.deadline = None;
    }
}

impl Hub {
    /// 给每个插件起一个线程，开始加载。`root` 见 [`Hub`]；None 时出错也不记
    pub fn start(plugins: &[&Plugin], root: Option<&Path>) -> Hub {
        let (tx, rx) = channel();
        let mut hub = Hub {
            slots: Vec::new(),
            tx,
            rx: Arc::new(Mutex::new(rx)),
            notify: Notify::default(),
            next_gen: 1,
            timeout: REPLY_TIMEOUT,
            root: root.map(Path::to_path_buf),
            widget_max_width: 48,
            widget_height: 48,
        };
        for plugin in plugins {
            hub.spawn(plugin);
        }
        hub
    }

    /// 再放一个插件进来（刚发现的，或者重新加载的）。已经在里面的那个先停掉
    pub fn add(&mut self, plugin: &Plugin) {
        self.remove(&plugin.id);
        self.spawn(plugin);
    }

    fn spawn(&mut self, plugin: &Plugin) {
        let replies = self.tx.clone();
        let Some(manifest) = &plugin.manifest else { return };
        let generation = self.next_gen;
        self.next_gen += 1;
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name(format!("plugin-{}", plugin.id))
            .spawn({
                let (id, dir, manifest, root, notify, max_width, height) = (
                    plugin.id.clone(),
                    plugin.dir.clone(),
                    manifest.clone(),
                    self.root.clone(),
                    self.notify.clone(),
                    self.widget_max_width,
                    self.widget_height,
                );
                let replies = replies.clone();
                move || lua::worker(id, dir, manifest, generation, root, notify, max_width, height, rx, replies)
            });
        let mut slot = Slot {
            id: plugin.id.clone(),
            generation,
            tx: spawned.is_ok().then_some(tx),
            loaded: false,
            busy: spawned.is_ok(),
            queued: None,
            deadline: None,
        };
        // 加载是第一个在途的请求：入口文件跑在插件自己的线程上，界面不等
        if slot.alive() {
            slot.deadline = Some(Instant::now() + self.timeout);
            if slot.tx.as_ref().is_some_and(|tx| tx.send(Request::Load).is_err()) {
                slot.stop();
            }
        } else {
            // 线程都没起来（系统不让再建线程了）：和出错一样对待，别让它悄悄失踪
            let detail = String::from("起不了插件的线程（系统线程数到上限了？）");
            self.record(&slot.id, &detail);
            tracing::warn!("plugin: {} {detail}", slot.id);
        }
        self.slots.push(slot);
    }

    /// 这个插件还接不接请求（加载完了，也没被停用）
    pub fn is_ready(&self, plugin: &str) -> bool {
        self.slots.iter().any(|s| s.id == plugin && s.loaded && s.alive())
    }

    /// 还在加载的插件有几个
    pub fn pending(&self) -> usize {
        self.slots.iter().filter(|s| s.alive() && !s.loaded).count()
    }

    /// 有几个请求在途（加载、查询、回车回调都算）。0 = 插件都闲着，到了的答复也都处理完了
    pub fn waiting(&self) -> usize {
        self.slots.iter().filter(|s| s.busy).count()
    }

    /// 这个插件在不在宿主里、还活着（加载完了没有另说）
    pub fn has(&self, plugin: &str) -> bool {
        self.slots.iter().any(|s| s.id == plugin && s.alive())
    }

    /// 宿主里现在有哪些插件（还在加载的也算；停掉的不算）
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.slots.iter().map(|s| s.id.as_str())
    }

    /// 「有新答复了」的信号灯，给界面的订阅用（见 [`Notify`]）：灯变了就调一次 [`Hub::drain`]
    pub fn notify(&self) -> Notify {
        self.notify.clone()
    }

    /// 等一个答复等多久（缺省 [`REPLY_TIMEOUT`]）
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Dock 小部件画布的可用区域。之后新加载的插件拿到新值；已经在跑的拿到
    /// 的是加载时的值（尺寸改了也不重启插件——画布裁剪兜着）
    pub fn set_widget_area(&mut self, max_width: u16, height: u16) {
        self.widget_max_width = max_width;
        self.widget_height = height;
    }

    /// 现有槽位收宽度用的上限（见 `widgets::Widgets::reconcile`）
    pub fn widget_max_width(&self) -> u16 {
        self.widget_max_width
    }

    /// 给一个插件派请求。它正忙就先攒着（只留最新的一条），不排队、不阻塞。
    /// 插件不在或者已经停用 → false，什么也不做
    pub fn send(&mut self, plugin: &str, request: Request) -> bool {
        let Some(slot) = self.slots.iter_mut().find(|s| s.id == plugin && s.alive()) else {
            return false;
        };
        if slot.busy {
            slot.queued = Some(request);
        } else {
            slot.dispatch(request, self.timeout);
        }
        true
    }

    /// 收答复：把到现在的答复都取出来，顺带看有没有插件过了期限。每次调用可能返回
    /// 零个或多个事件
    pub fn drain(&mut self, now: Instant) -> Vec<Event> {
        let mut replies = Vec::new();
        // 锁拿不到（攥着它的线程出了 panic）：答复还留在通道里，这一拍就不判超时——
        // 判了会把其实答了的插件当成「没有响应」停掉。答复取干净了才有资格说过期
        let received = match self.rx.lock() {
            Ok(rx) => {
                while let Ok(reply) = rx.try_recv() {
                    replies.push(reply);
                }
                true
            }
            Err(_) => {
                tracing::error!("plugin: 答复通道的锁坏了，这一拍收不到答复，也不判超时");
                false
            }
        };
        let mut events: Vec<Event> = replies.into_iter().filter_map(|reply| self.take(reply)).collect();
        if !received {
            return events;
        }
        let mut stalled = Vec::new();
        for slot in &mut self.slots {
            if slot.busy && slot.deadline.is_some_and(|d| now >= d) {
                slot.stop();
                let detail = format!("插件没有响应：{} 秒内没有答复（多半卡在某个阻塞调用上）", self.timeout.as_secs());
                events.push(Event::Failed { plugin: slot.id.clone(), detail: detail.clone() });
                stalled.push((slot.id.clone(), detail));
            }
        }
        for (id, detail) in stalled {
            self.record(&id, &detail);
        }
        // 停掉的插件不留记录：它的槽位留着也没用，迟到的答复照样没人认
        self.slots.retain(|s| s.alive());
        events
    }

    /// 一个答复归到它的插件上，变成事件；不是任何在用插件的答复（旧线程迟到的）→ None
    fn take(&mut self, reply: Reply) -> Option<Event> {
        let generation = match &reply {
            Reply::Loaded { generation, .. }
            | Reply::Results { generation, .. }
            | Reply::Activated { generation, .. }
            | Reply::Frame { generation, .. } => *generation,
        };
        let slot = self.slots.iter_mut().find(|s| s.id == reply.plugin() && s.generation == generation && s.alive())?;
        slot.busy = false;
        slot.deadline = None;
        let event = match reply {
            Reply::Loaded { plugin, result: Ok(()), .. } => {
                slot.loaded = true;
                Event::Loaded { plugin, result: Ok(()) }
            }
            Reply::Results { plugin, seq, results: Ok(results), .. } => Event::Results { plugin, seq, results },
            Reply::Activated { plugin, seq, after: Ok(after), .. } => Event::Activated { plugin, seq, after },
            Reply::Frame { plugin, frame: Ok(frame), .. } => Event::Frame { plugin, frame },
            // 出错的答复：插件停用，到这儿为止
            other => {
                let (plugin, detail) = match other {
                    Reply::Loaded { plugin, result: Err(detail), .. }
                    | Reply::Results { plugin, results: Err(detail), .. }
                    | Reply::Activated { plugin, after: Err(detail), .. }
                    | Reply::Frame { plugin, frame: Err(detail), .. } => (plugin, detail),
                    _ => unreachable!("成功的答复上面已经接走了"),
                };
                slot.stop();
                return Some(Event::Failed { plugin, detail });
            }
        };
        // 攒着的请求现在可以发了
        if let Some(request) = slot.queued.take() {
            slot.dispatch(request, self.timeout);
        }
        Some(event)
    }

    /// 不再用一个插件（它被关掉、卸载，或者要重新加载）：收走它的信箱，线程做完手上的事
    /// 就退出。这个插件的槽位整个拿掉——迟到的答复没有人认，丢掉
    pub fn remove(&mut self, plugin: &str) {
        self.slots.retain(|s| s.id != plugin);
    }

    fn record(&self, id: &str, detail: &str) {
        if let Some(root) = &self.root {
            record_failure(root, id, detail);
        }
    }

    /// 出错记录写到哪个插件目录（见 [`Hub`]）。已经在跑的插件线程不受影响：它们用的是
    /// 起线程那会儿的那一个
    pub fn set_root(&mut self, root: &Path) {
        self.root = Some(root.to_path_buf());
    }
}

impl Slot {
    fn dispatch(&mut self, request: Request, timeout: Duration) {
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(request).is_err());
        if sent {
            self.stop();
            return;
        }
        self.busy = true;
        self.deadline = Some(Instant::now() + timeout);
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        // 关掉所有信箱：线程收到 EOF 就退出（卡在阻塞调用上的那些除外，它们已经停用）
        for slot in &mut self.slots {
            slot.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 建一个临时插件目录，里面按给定的 (文件夹名, 清单内容) 放插件
    fn plugin_root(tag: &str, manifests: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("antdock-plugin-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (id, manifest) in manifests {
            let dir = root.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(MANIFEST), manifest).unwrap();
        }
        root
    }

    const CALC: &str = "name = \"计算器\"\nversion = \"0.1.0\"\nkind = \"launcher\"\n";
    const LAUNCHER_CALC: &str = "kind = \"launcher\"\n";

    #[test]
    fn a_manifest_gives_name_version_and_kind_with_defaults() {
        let root = plugin_root("manifest", &[]);
        let dir = root.join("calculator");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST), CALC).unwrap();
        let m = read_manifest("calculator", &dir).unwrap();
        assert_eq!(m.name, "计算器");
        assert_eq!(m.version, "0.1.0");
        assert_eq!(m.kind, Kind::Launcher);
        assert_eq!(m.entry, "main.lua");
        assert_eq!((m.keyword, m.icon), (None, None));
        // 名字没写就是目录名；版本没写就是空
        std::fs::write(dir.join(MANIFEST), "kind = \"dock\"\nentry = \"widget/init.lua\"\n").unwrap();
        let m = read_manifest("calculator", &dir).unwrap();
        assert_eq!((m.name.as_str(), m.version.as_str()), ("calculator", ""));
        assert_eq!((m.kind, m.entry.as_str()), (Kind::Dock, "widget/init.lua"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_broken_manifest_says_what_is_wrong() {
        let root = plugin_root("broken", &[]);
        let dir = root.join("bad");
        std::fs::create_dir_all(&dir).unwrap();
        // 写一份清单进去，再读出来，看它报什么
        let check = |text: &str| -> String {
            std::fs::write(dir.join(MANIFEST), text).unwrap();
            read_manifest("bad", &dir).err().unwrap()
        };
        assert!(check("kind = \"launcher\"\nname = 3\n").contains("name 应为一串文字"));
        assert!(check("").contains("缺少 kind"));
        assert!(check("kind = \"widget\"\n").contains("kind 不认识"));
        assert!(check("kind = 1\n").contains("kind 应为一串文字"));
        assert!(check("kind = \"launcher\"\nentry = \"../../etc/passwd\"\n").contains("entry 应是插件目录里的文件"));
        assert!(check("kind = \"launcher\"\nkeyword = \"two words\"\n").contains("keyword 中间不能有空格"));
        let _ = std::fs::remove_dir_all(&root);
        // 目录名不合法
        let dir = root.join("有 空格");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST), CALC).unwrap();
        assert!(read_manifest("有 空格", &dir).unwrap_err().contains("文件夹的名字"));
    }

    #[test]
    fn scan_lists_plugins_with_their_problems_and_skips_other_folders() {
        let root = plugin_root(
            "scan",
            &[("alpha", CALC), ("gamma", "kind = \"nope\"\n"), (".hidden", CALC), ("delta", "kind = \"launcher\"\nname = \"甲\"\n")],
        );
        // 没有 plugin.toml 的文件夹不是插件；以 . 开头的是内部用的（出错记录）
        std::fs::create_dir_all(root.join(".state")).unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("notes.txt"), "x").unwrap();
        let mut found = Vec::new();
        scan(&root, true, &mut found).unwrap();
        let ids: Vec<&str> = found.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["alpha", "delta", "gamma"]);
        assert!(found.iter().all(|p| p.builtin && p.dir == root.join(&p.id)));
        assert_eq!(found[1].name(), "甲");
        let broken = &found[2];
        assert_eq!((broken.manifest.is_none(), broken.error.as_deref()), (true, Some("plugin.toml 的 kind 不认识：\"nope\"（launcher / dock / switcher）")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_is_enabled_unless_listed_as_disabled() {
        let root = plugin_root("enabled", &[("a", CALC)]);
        let mut found = Vec::new();
        scan(&root, false, &mut found).unwrap();
        assert!(found[0].is_enabled(&[]));
        assert!(found[0].is_enabled(&[String::from("b")]));
        assert!(!found[0].is_enabled(&[String::from("a")]));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failure_records_round_trip_and_clear() {
        let root = plugin_root("failure", &[("a", CALC)]);
        assert_eq!(failure(&root, "a"), None);
        let detail = "main.lua:3: attempt to index a nil value\nstack traceback:\n\tmain.lua:3: in function <main.lua:1>";
        record_failure(&root, "a", detail);
        assert_eq!(failure(&root, "a").as_deref(), Some(detail));
        assert_eq!(failure(&root, "b"), None);
        // 新的记录盖掉旧的；清掉就没了
        record_failure(&root, "a", "later");
        assert_eq!(failure(&root, "a").as_deref(), Some("later"));
        clear_failure(&root, "a");
        assert_eq!(failure(&root, "a"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_keyword_plugin_owns_queries_that_start_with_its_keyword() {
        let root = plugin_root("route", &[("calc", LAUNCHER_CALC), ("web", "kind = \"launcher\"\nkeyword = \"g\"\n"), ("other", "kind = \"launcher\"\nkeyword = \"dd\"\n")]);
        let mut found = Vec::new();
        scan(&root, false, &mut found).unwrap();
        let plugins: Vec<&Plugin> = found.iter().collect();
        // 没命中关键词：没有关键词的插件都问全文
        assert_eq!(route(&plugins, "1+2"), [("calc", "1+2")]);
        // 第一个词是关键词：后面的部分归它独占，别的插件不问
        assert_eq!(route(&plugins, "g rust"), [("web", "rust")]);
        assert_eq!(route(&plugins, "  g   rust book  "), [("web", "rust book")]);
        assert_eq!(route(&plugins, "g"), [("web", "")]);
        assert_eq!(route(&plugins, "dd"), [("other", "")]);
        // 关键词只认整个词
        assert_eq!(route(&plugins, "google"), [("calc", "google")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn icons_tell_files_from_theme_names() {
        let dir = Path::new("/home/u/.config/antdock/plugins/x");
        assert_eq!(Icon::from_text("web-browser", dir), Icon::Theme(String::from("web-browser")));
        // 主题图标名里也常见点（org.kde.dolphin）：只有图片扩展名才算文件
        assert_eq!(Icon::from_text("org.kde.dolphin", dir), Icon::Theme(String::from("org.kde.dolphin")));
        assert_eq!(Icon::from_text("logo.PNG", dir), Icon::File(dir.join("logo.PNG")));
        assert_eq!(Icon::from_text("/tmp/a.svg", dir), Icon::File(PathBuf::from("/tmp/a.svg")));
    }
}
