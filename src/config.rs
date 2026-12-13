//! 配置文件：`~/.config/antdock/config.toml`（环境变量 `ANTDOCK_CONFIG` 可覆盖路径）。
//!
//! 三个进程共用：Dock 启动时读取，并轮询文件变化，把位置/尺寸变化转成 layer-shell
//! 动作即时重排（不重启进程）；启动器（runner）与切换器每次呼出时读取；设置面板
//! （`antdock-config`）负责修改与保存。尺寸单位均为逻辑像素。
//! 固定在 Dock 上的应用也记在这里（`[dock] pinned`），Dock 轮询到变化后即时换图标。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use iced::Padding;
use iced_exwlshell::reexport::{Anchor, LayerSize, Margin};

use crate::apps::{self, DesktopApp};
use crate::style::BTN;

/// 右端三颗图标按钮占的长度（3 × 40 + 2 × 4 间距）
const CONTROLS_LEN: f32 = 128.0;
/// 图标之间的间距
const GAP: f32 = 4.0;
/// 栏与栏（固定栏 / 分隔线 / 窗口栏 / 控制按钮）之间的间距
const ITEM_GAP: f32 = 8.0;
/// 一栏（固定栏 / 窗口栏）的长度：n 个图标 + n-1 个间距
fn section_len(n: usize) -> f32 {
    n as f32 * BTN + n.saturating_sub(1) as f32 * GAP
}

/// 居中显示时 dock 的内容长度（逻辑像素）：内边距 24 + 各栏 + 间距。
/// 没有固定栏时连分隔线一起省掉。`widgets` 是小部件区域的总长（各块宽度 +
/// 块间间距，见 `Dock::widgets_arg`）：它前面也有一道分隔线（两段行距 + 1px
/// 线），尾上那段行距就是原有的「窗口栏到控制按钮」那段
pub fn dock_content_length(pins: usize, wins: usize, widgets: f32) -> f32 {
    let mut len = 24.0 + CONTROLS_LEN + ITEM_GAP + section_len(wins);
    if pins > 0 {
        len += ITEM_GAP + 1.0 + ITEM_GAP + section_len(pins);
    }
    if widgets > 0.0 {
        len += ITEM_GAP + 1.0 + ITEM_GAP + widgets;
    }
    len
}

/// Dock 贴靠的屏幕边缘
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    /// 靠上/靠下 → 横向条
    pub fn is_horizontal(self) -> bool {
        matches!(self, Edge::Top | Edge::Bottom)
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "top" => Some(Edge::Top),
            "bottom" => Some(Edge::Bottom),
            "left" => Some(Edge::Left),
            "right" => Some(Edge::Right),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Edge::Top => "top",
            Edge::Bottom => "bottom",
            Edge::Left => "left",
            Edge::Right => "right",
        }
    }
}

/// 沿屏幕边缘的延伸方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// 占满屏幕宽度/高度
    Fill,
    /// 居中显示
    Center,
}

impl Align {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "fill" => Some(Align::Fill),
            "center" => Some(Align::Center),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Align::Fill => "fill",
            Align::Center => "center",
        }
    }
}

/// 面板（启动器/切换器）在竖直方向的位置
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VPos {
    Top,
    Center,
    Bottom,
}

impl VPos {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "top" => Some(VPos::Top),
            "center" => Some(VPos::Center),
            "bottom" => Some(VPos::Bottom),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            VPos::Top => "top",
            VPos::Center => "center",
            VPos::Bottom => "bottom",
        }
    }
}

/// 取值范围 (最小, 最大)。文件里的越界值会被夹进范围；LayerSize 不接受 0。
pub const THICKNESS_RANGE: (u32, u32) = (48, 160);
pub const CENTER_SIZE_RANGE: (u32, u32) = (320, 2000);
pub const PANEL_HEIGHT_RANGE: (u32, u32) = (160, 900);
pub const PANEL_WIDTH_RANGE: (u32, u32) = (360, 2200);

/// 固定在 Dock 上的应用（`[dock] pinned`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pins {
    /// 配置里没写：自动固定系统默认的文件管理器、终端、浏览器、邮件客户端，各一个
    Auto,
    /// 这些 desktop 文件名，按顺序；空列表 = 一个都不固定
    List(Vec<String>),
}

impl Pins {
    /// 实际固定的 desktop 文件名，按顺序。
    ///
    /// 自动模式是现算的（见 [`apps::default_pinned`]）：换了系统默认程序、装上了原来缺的
    /// 那一类，Dock 跟着变；一旦用户改过（名单模式）就以名单为准
    pub fn ids(&self, apps: &[DesktopApp]) -> Vec<String> {
        match self {
            Pins::Auto => apps::default_pinned(apps),
            Pins::List(ids) => ids.clone(),
        }
    }

    /// 把一个应用固定到名单末尾；已经固定着就不动。
    ///
    /// 自动模式下先把它此刻算出来的结果当成名单：从用户动过手起，列表就归用户管
    pub fn pin(&mut self, apps: &[DesktopApp], id: &str) {
        let mut ids = self.ids(apps);
        if !ids.iter().any(|pinned| pinned == id) {
            ids.push(id.to_string());
        }
        *self = Pins::List(ids);
    }

    /// 取消固定一个应用；本来就没固定就不动。自动模式同样先固化成名单再动
    pub fn unpin(&mut self, apps: &[DesktopApp], id: &str) {
        let mut ids = self.ids(apps);
        ids.retain(|pinned| pinned != id);
        *self = Pins::List(ids);
    }

    /// 把名单排成 `order` 的顺序——`order` 是 Dock 上此刻显示着的那些应用的新顺序（拖动排序
    /// 松手时给的）。名单里没显示的（没装的）跟着原来排在它前面那个显示着的应用走，排在最
    /// 前面的还留在最前面。`order` 和显示着的那些对不上就不动。自动模式同样先固化成名单再排
    pub fn reorder(&mut self, apps: &[DesktopApp], order: &[String]) {
        let current = self.ids(apps);
        let is_shown = |id: &str| apps::by_id(apps, id).is_some();
        // 对得上 = 显示着的恰好就是 order 里那几个，各出现一次
        let mut shown_now: Vec<&str> = current.iter().map(String::as_str).filter(|id| is_shown(id)).collect();
        let mut given: Vec<&str> = order.iter().map(String::as_str).collect();
        shown_now.sort_unstable();
        given.sort_unstable();
        if given != shown_now {
            return;
        }
        // 没显示的按「跟在哪个显示着的应用后面」分组；键是 None 的是排在最前面那些
        let mut hidden: HashMap<Option<&str>, Vec<&str>> = HashMap::new();
        let mut prev: Option<&str> = None;
        for id in current.iter().map(String::as_str) {
            if is_shown(id) {
                prev = Some(id);
            } else {
                hidden.entry(prev).or_default().push(id);
            }
        }
        let mut list: Vec<String> = hidden
            .remove(&None)
            .unwrap_or_default()
            .into_iter()
            .map(str::to_string)
            .collect();
        for id in order {
            list.push(id.clone());
            list.extend(hidden.remove(&Some(id.as_str())).unwrap_or_default().into_iter().map(str::to_string));
        }
        *self = Pins::List(list);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockConfig {
    /// 贴靠的屏幕边缘
    pub edge: Edge,
    /// 沿边缘占满还是居中
    pub align: Align,
    /// 条的粗细：横向 Dock 的高度 / 竖向 Dock 的宽度
    pub thickness: u32,
    /// 居中显示时的最大长度：内容少时条会更短（长度跟内容走）
    pub center_size: u32,
    /// 自动隐藏：鼠标离开一小会儿就收起，碰到屏幕边再滑出来
    pub auto_hide: bool,
    /// 固定在 Dock 上的应用
    pub pins: Pins,
}

impl Default for DockConfig {
    fn default() -> Self {
        DockConfig {
            edge: Edge::Bottom,
            align: Align::Fill,
            thickness: 72,
            center_size: 800,
            auto_hide: false,
            pins: Pins::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelConfig {
    /// 竖直方向的位置
    pub pos: VPos,
    /// 占满屏幕宽度还是居中
    pub align: Align,
    /// 面板高度
    pub height: u32,
    /// 居中显示时的宽度
    pub center_width: u32,
    /// Alt+Tab 松开后的提交等待（毫秒）：portal 只有「组合键松开了」的事件，按住修饰键
    /// 连按时每一下都会发一次松开，等一小段没有新按键才认作真正的松手。只有 switcher 用
    pub commit_delay_ms: u32,
}

impl Default for PanelConfig {
    fn default() -> Self {
        PanelConfig {
            pos: VPos::Top,
            align: Align::Fill,
            height: 340,
            center_width: 720,
            // 400ms：快速点按的裁决窗口——面板就绪后等这么久没动静才提交。不能太短：
            // 按住慢挑时「ALT 按着」的修饰键状态事件实测会迟到 300ms+，窗口太短会把
            // 慢手势误判成快速点按（面板闪没）
            commit_delay_ms: 400,
        }
    }
}

/// 插件（`[plugins]`）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PluginsConfig {
    /// 用户关掉的插件（插件文件夹的名字）；没在这里的就是开着的
    pub disabled: Vec<String>,
}

impl PluginsConfig {
    /// 这个插件有没有被关掉
    pub fn is_disabled(&self, id: &str) -> bool {
        self.disabled.iter().any(|d| d == id)
    }

    /// 打开 / 关闭一个插件
    pub fn set_disabled(&mut self, id: &str, disabled: bool) {
        self.disabled.retain(|d| d != id);
        if disabled {
            self.disabled.push(id.to_string());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub dock: DockConfig,
    /// 启动器
    pub runner: PanelConfig,
    pub switcher: PanelConfig,
    pub plugins: PluginsConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            dock: DockConfig::default(),
            runner: PanelConfig::default(),
            // 切换器要列窗口，默认高一些
            switcher: PanelConfig { height: 360, ..PanelConfig::default() },
            plugins: PluginsConfig::default(),
        }
    }
}

fn clamp(v: i64, range: (u32, u32)) -> u32 {
    (v.max(0) as u32).clamp(range.0, range.1)
}

/// 取 `root[section][key]`；任一层级缺失或类型不符都返回 None
fn field<'a>(root: &'a toml::Value, section: &str, key: &str) -> Option<&'a toml::Value> {
    root.get(section)?.get(key)
}

fn enum_field<T>(root: &toml::Value, section: &str, key: &str, parse: fn(&str) -> Option<T>) -> Option<T> {
    field(root, section, key)?.as_str().and_then(parse)
}

fn int_field(root: &toml::Value, section: &str, key: &str) -> Option<i64> {
    field(root, section, key)?.as_integer()
}

impl Config {
    pub fn path() -> PathBuf {
        if let Some(p) = std::env::var_os("ANTDOCK_CONFIG") {
            return PathBuf::from(p);
        }
        if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
            if !dir.is_empty() {
                return PathBuf::from(dir).join("antdock").join("config.toml");
            }
        }
        let home = std::env::var_os("HOME").unwrap_or_else(|| ".".into());
        PathBuf::from(home).join(".config").join("antdock").join("config.toml")
    }

    /// 读取配置文件；文件不存在返回默认值
    pub fn load() -> Config {
        Config::load_from(&Config::path())
    }

    pub fn load_from(path: &Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => {
                tracing::warn!("antdock: 无法读取配置文件 {}：{e}，本次使用默认值", path.display());
                Config::default()
            }
        }
    }

    /// 解析配置文本。整个文件不是合法 TOML → 全部默认值（打印提示）；
    /// 单个字段取值未知/类型不对 → 只有该字段保持默认，其余照常生效。
    pub fn parse(text: &str) -> Config {
        let mut cfg = Config::default();
        let root: toml::Value = match toml::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("antdock: 配置文件不是合法 TOML，本次使用默认值：{e}");
                return cfg;
            }
        };

        let d = &mut cfg.dock;
        if let Some(v) = enum_field(&root, "dock", "position", Edge::parse) {
            d.edge = v;
        }
        if let Some(v) = enum_field(&root, "dock", "alignment", Align::parse) {
            d.align = v;
        }
        if let Some(v) = int_field(&root, "dock", "thickness") {
            d.thickness = clamp(v, THICKNESS_RANGE);
        }
        if let Some(v) = int_field(&root, "dock", "center_size") {
            d.center_size = clamp(v, CENTER_SIZE_RANGE);
        }
        if let Some(v) = field(&root, "dock", "auto_hide").and_then(toml::Value::as_bool) {
            d.auto_hide = v;
        }
        d.pins = pins_field(&root);

        apply_panel(&mut cfg.runner, &root, "runner");
        apply_panel(&mut cfg.switcher, &root, "switcher");
        cfg.plugins = PluginsConfig::parse(&root);
        cfg
    }

    /// 序列化为带说明注释的 TOML
    pub fn to_toml(&self) -> String {
        let d = &self.dock;
        let plugin_dir = crate::plugin::user_dir();
        let pins = match &d.pins {
            // 自动选择不落盘：写进文件就成了按名单维护，系统默认程序再变也不跟了
            Pins::Auto => String::new(),
            Pins::List(ids) => format!("pinned = {}\n", toml_array(ids)),
        };
        format!(
            "# antdock 配置（TOML）。可手动编辑，保存后 Dock 会自动应用。\n\
             # position：dock 取 top / bottom / left / right，面板取 top / center / bottom。\n\
             # alignment：fill = 占满屏幕，center = 居中显示。尺寸单位：逻辑像素。\n\n\
             [dock]\n\
             position = \"{dock_edge}\"\n\
             alignment = \"{dock_align}\"\n\
             thickness = {dock_thickness}\n\
             center_size = {dock_center}\n\
             # auto_hide：true = 自动隐藏——鼠标离开 Dock 一小会儿就收起，碰到屏幕边再滑出来。\n\
             auto_hide = {dock_auto_hide}\n\
             # pinned：固定在 Dock 上的应用，填 desktop 文件名（不含 .desktop），顺序就是 Dock 上的顺序。\n\
             # 不写这一项 = 自动固定系统默认的文件管理器 / 终端 / 浏览器 / 邮件客户端；pinned = [] = 一个都不固定。\n\
             {pins}\n\
             [runner]\n\
             position = \"{runner_pos}\"\n\
             alignment = \"{runner_align}\"\n\
             height = {runner_height}\n\
             center_width = {runner_width}\n\n\
             [switcher]\n\
             position = \"{switcher_pos}\"\n\
             alignment = \"{switcher_align}\"\n\
             height = {switcher_height}\n\
             center_width = {switcher_width}\n\
             # commit_delay_ms：Alt+Tab 快速点按（松手比切换器面板建出来还快）时，\n\
             # 面板就绪后等多久没动静就自动切换。按住 Alt 慢慢挑不受它影响——那种情况\n\
             # 一直等到 Alt 松开才切。\n\
             commit_delay_ms = {switcher_commit_delay}\n\n\
             [plugins]\n\
             # disabled：关掉的插件，填插件文件夹的名字。不写 = 插件目录里的插件全都开着。\n\
             # 插件放在 {plugin_dir}，格式见项目 README。\n\
             {plugins_disabled}",
            plugin_dir = plugin_dir.display(),
            plugins_disabled = if self.plugins.disabled.is_empty() {
                String::from("# disabled = [\"example\"]\n")
            } else {
                format!("disabled = {}\n", toml_array(&self.plugins.disabled))
            },
            dock_edge = d.edge.as_str(),
            dock_align = d.align.as_str(),
            dock_thickness = d.thickness,
            dock_center = d.center_size,
            dock_auto_hide = d.auto_hide,
            runner_pos = self.runner.pos.as_str(),
            runner_align = self.runner.align.as_str(),
            runner_height = self.runner.height,
            runner_width = self.runner.center_width,
            switcher_pos = self.switcher.pos.as_str(),
            switcher_align = self.switcher.align.as_str(),
            switcher_height = self.switcher.height,
            switcher_width = self.switcher.center_width,
            switcher_commit_delay = self.switcher.commit_delay_ms,
        )
    }

    /// 保存到配置文件
    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Config::path())
    }

    /// 写入指定路径：先写临时文件再 rename，读取方不会看到半截内容
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("无法创建配置目录 {}：{e}", dir.display()))?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, self.to_toml())
            .map_err(|e| format!("无法写入 {}：{e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("无法保存 {}：{e}", path.display()))
    }
}

fn apply_panel(p: &mut PanelConfig, root: &toml::Value, section: &str) {
    if let Some(v) = enum_field(root, section, "position", VPos::parse) {
        p.pos = v;
    }
    if let Some(v) = enum_field(root, section, "alignment", Align::parse) {
        p.align = v;
    }
    if let Some(v) = int_field(root, section, "height") {
        p.height = clamp(v, PANEL_HEIGHT_RANGE);
    }
    if let Some(v) = int_field(root, section, "center_width") {
        p.center_width = clamp(v, PANEL_WIDTH_RANGE);
    }
    if let Some(v) = int_field(root, section, "commit_delay_ms") {
        // 0 也不拦：就是不防抖（松开立刻提交，连按会被误切换）
        p.commit_delay_ms = clamp(v, (0, 2000));
    }
}

/// `[plugins] disabled`：字符串数组。整个字段不是数组、或者里面混了不是字符串的项 →
/// 当作没写（全都开着）；空串和重复的项丢掉
impl PluginsConfig {
    fn parse(root: &toml::Value) -> PluginsConfig {
        let Some(toml::Value::Array(items)) = field(root, "plugins", "disabled") else {
            return PluginsConfig::default();
        };
        let mut ids: Vec<String> = Vec::new();
        for item in items {
            let toml::Value::String(id) = item else {
                return PluginsConfig::default();
            };
            let id = id.trim();
            if !id.is_empty() && !ids.iter().any(|known| known == id) {
                ids.push(id.to_string());
            }
        }
        PluginsConfig { disabled: ids }
    }
}

/// `[dock] pinned`：字符串数组。整个字段不是数组、或者里面混了不是字符串的项 → 这一项
/// 当作没写（自动选择）；空串和重复的项丢掉
fn pins_field(root: &toml::Value) -> Pins {
    let Some(toml::Value::Array(items)) = field(root, "dock", "pinned") else {
        return Pins::Auto;
    };
    let mut ids: Vec<String> = Vec::new();
    for item in items {
        let toml::Value::String(id) = item else {
            return Pins::Auto;
        };
        let id = id.trim();
        if !id.is_empty() && !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    }
    Pins::List(ids)
}

/// 字符串数组的 TOML 写法：`["a", "b"]`
fn toml_array(items: &[String]) -> String {
    let items: Vec<String> = items.iter().map(|item| toml_string(item)).collect();
    format!("[{}]", items.join(", "))
}

/// TOML 基本字符串：转义反斜杠、引号和控制字符
fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 配置文件监视：调用方周期性 `poll()`，文件内容变了才返回新配置
#[derive(Debug, Default)]
pub struct Watch {
    last: Option<String>,
}

impl Watch {
    pub fn poll(&mut self) -> Option<Config> {
        let raw = std::fs::read_to_string(Config::path()).unwrap_or_default();
        if self.last.as_deref() == Some(raw.as_str()) {
            return None;
        }
        let cfg = Config::parse(&raw);
        self.last = Some(raw);
        Some(cfg)
    }
}

/// Dock 表面的 layer 几何：(anchor, size, exclusive_zone)。
///
/// 居中显示时同样保留独占区：合成器只为 Dock 实际占据的那一块让位，窗口不会被盖住。
/// 居中时整条离屏幕边 [`DOCK_FLOAT_GAP`] 浮起来（见 `main` 的 margin），独占区把这
/// 条缝也算上，窗口才不会滑到 Dock 底下。
pub const DOCK_FLOAT_GAP: i32 = 4;

/// Dock 表面朝屏幕内侧多出的一条透明带（逻辑像素）：悬停气泡画在这条带里，
/// 才不会压到图标上（iced 的气泡只能画在表面范围内）。宽度够容纳 15 个字符的
/// 文字（15 × 12px = 180）外加左右各 8px 的内边距，更长的标签在气泡里跑马灯滚动。
///
/// 带不占独占区，窗口可以伸到带下面；带里的点击会穿透回窗口——Dock 启动后
/// 会把输入区域设成只有条本身（见 `main` 的 `Message::SetInputRegion`），
/// 所以带并不吞点击
pub const TOOLTIP_WIDTH: u32 = 196;

/// Dock 表面的 layer 几何。`pins` / `wins` 是固定栏和窗口栏的图标数：
/// 居中显示时长度跟着内容走（上限 `center_size`，超过的部分滚动），
/// 占满显示时长度照旧占满整条边
pub fn dock_layer(d: &DockConfig, pins: usize, wins: usize, widgets: f32) -> (Anchor, LayerSize, i32) {
    let edge = match d.edge {
        Edge::Top => Anchor::Top,
        Edge::Bottom => Anchor::Bottom,
        Edge::Left => Anchor::Left,
        Edge::Right => Anchor::Right,
    };
    let zone = d.thickness as i32 + if d.align == Align::Center { DOCK_FLOAT_GAP } else { 0 };
    // 表面 = 条 + 朝内侧的气泡带；条本身贴着屏幕边
    let depth = d.thickness + TOOLTIP_WIDTH;
    let length = if d.align == Align::Center {
        dock_content_length(pins, wins, widgets).min(d.center_size as f32).round() as u32
    } else {
        d.center_size
    };
    match (d.edge.is_horizontal(), d.align) {
        (true, Align::Fill) => {
            (edge | Anchor::Left | Anchor::Right, LayerSize::fill_width(depth), zone)
        }
        (true, Align::Center) => (edge, LayerSize::px(length, depth), zone),
        (false, Align::Fill) => (
            edge | Anchor::Top | Anchor::Bottom,
            LayerSize::fill_height(depth),
            zone,
        ),
        (false, Align::Center) => (edge, LayerSize::px(depth, length), zone),
    }
}

/// 启动器/切换器面板的 layer 几何：(anchor, size)
pub fn panel_layer(p: &PanelConfig) -> (Anchor, LayerSize) {
    let vertical = match p.pos {
        VPos::Top => Anchor::Top,
        // 不贴上下边 → 合成器在竖直方向居中
        VPos::Center => Anchor::empty(),
        VPos::Bottom => Anchor::Bottom,
    };
    match p.align {
        Align::Fill => (vertical | Anchor::Left | Anchor::Right, LayerSize::fill_width(p.height)),
        Align::Center => (vertical, LayerSize::px(p.center_width, p.height)),
    }
}

/// 圆角面板的投影带宽度（逻辑像素）：表面比面板大出的那一圈。iced 的投影只能画在
/// 表面范围内，贴边占满时把带留在面板朝屏幕的一侧，居中时四边都留
const SHADOW_BAND: u32 = 56;

/// 启动器/切换器的表面几何：(anchor, size)。表面比 [`panel_layer`] 的面板大一圈
/// [`SHADOW_BAND`]，投影画在这圈透明的带里（面板本身照旧，见 [`panel_view_padding`]）
pub fn panel_surface(p: &PanelConfig) -> (Anchor, LayerSize) {
    let (anchor, _) = panel_layer(p);
    let size = match (p.align, p.pos) {
        // 贴边占满：宽度照旧，只有长度方向多一条投影带（贴上边往下长，贴下边往上长）
        (Align::Fill, VPos::Center) => LayerSize::fill_width(p.height + 2 * SHADOW_BAND),
        (Align::Fill, _) => LayerSize::fill_width(p.height + SHADOW_BAND),
        // 居中：贴上/下边的那侧不留（面板贴着那侧），四边留带的只有屏幕居中
        (_, VPos::Center) => LayerSize::px(p.center_width + 2 * SHADOW_BAND, p.height + 2 * SHADOW_BAND),
        (_, _) => LayerSize::px(p.center_width, p.height + SHADOW_BAND),
    };
    (anchor, size)
}

/// 面板在 [`panel_surface`] 的表面里摆在哪：把 [`SHADOW_BAND`] 那圈让出来
pub fn panel_view_padding(p: &PanelConfig) -> Padding {
    let band = SHADOW_BAND as f32;
    match (p.align, p.pos) {
        (Align::Fill, VPos::Top) => Padding { top: 0.0, bottom: band, left: 0.0, right: 0.0 },
        (Align::Fill, VPos::Bottom) => Padding { top: band, bottom: 0.0, left: 0.0, right: 0.0 },
        (Align::Fill, VPos::Center) => Padding { top: band, bottom: band, left: 0.0, right: 0.0 },
        (_, VPos::Top) => Padding { top: 0.0, bottom: band, left: band, right: band },
        (_, VPos::Bottom) => Padding { top: band, bottom: 0.0, left: band, right: band },
        (_, VPos::Center) => Padding { top: band, bottom: band, left: band, right: band },
    }
}

/// 常驻面板「收起」状态的几何：(锚点, margin)。展示状态的几何见 [`panel_surface`]
/// （margin 归零）。收起 = 整个表面（含投影带）推离屏幕，展示/收起只改锚挪 margin，
/// 不销毁表面——销毁重建一次要 ~400ms 的 GL 初始化，Alt+Tab 按住循环等不起。
///
/// **居中布局（无锚点）的 margin 合成器不理会**（2026-12-11 实测：margin 发了表面
/// 还在屏幕中央），收起时改锚到左侧再推。`None` = 收不起来的布局（Fill+Center 上下
/// 左右全锚死，改锚推离都不行）→ 调用方退回销毁/重建的老路
pub fn panel_hidden_anchor_margin(p: &PanelConfig) -> Option<(Anchor, Margin)> {
    let band = SHADOW_BAND as i32;
    // 推离余量：除了表面自己的高/宽，再多推一截，保证宽屏也完全离屏
    const SLACK: i32 = 4096;
    let zero = Margin::default();
    let len = p.height as i32 + band;
    let visible_anchor = panel_layer(p).0;
    match (p.align, p.pos) {
        (Align::Fill, VPos::Center) => None,
        // 居中布局：改锚到左侧，往左推
        (_, VPos::Center) => Some((Anchor::Left, Margin { left: -SLACK, ..zero })),
        // 贴上/下边的布局锚点不变，竖直方向推出去
        (Align::Fill, VPos::Top) | (_, VPos::Top) => {
            Some((visible_anchor, Margin { top: -(len + SLACK), ..zero }))
        }
        (Align::Fill, VPos::Bottom) | (_, VPos::Bottom) => {
            Some((visible_anchor, Margin { bottom: -(len + SLACK), ..zero }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_gives_defaults() {
        assert_eq!(Config::parse(""), Config::default());
        assert_eq!(Config::parse("").switcher.height, 360);
        assert_eq!(Config::parse("").runner.height, 340);
    }

    #[test]
    fn parses_all_sections() {
        let cfg = Config::parse(
            r#"
# 注释
[dock]
position = "left"
alignment = "center"
thickness = 88
center_size = 600
auto_hide = true

[runner]
position = "center"
alignment = "center"
height = 500
center_width = 900

[switcher]
position = "bottom"
"#,
        );
        assert_eq!(
            cfg.dock,
            DockConfig {
                edge: Edge::Left,
                align: Align::Center,
                thickness: 88,
                center_size: 600,
                auto_hide: true,
                pins: Pins::Auto,
            }
        );
        assert_eq!(cfg.runner.pos, VPos::Center);
        assert_eq!(cfg.runner.align, Align::Center);
        assert_eq!(cfg.runner.height, 500);
        assert_eq!(cfg.runner.center_width, 900);
        // switcher 只写了 position，其余保持默认
        assert_eq!(cfg.switcher, PanelConfig { pos: VPos::Bottom, height: 360, ..PanelConfig::default() });
    }

    #[test]
    fn bad_values_keep_defaults_per_field() {
        let cfg = Config::parse(
            r#"
[dock]
position = "side"
alignment = 3
thickness = "72"
center_size = 5
extra = "未知字段"
pinned = ["firefox", 3]

[switcher]
position = "bottom"
height = -20
"#,
        );
        assert_eq!(
            cfg.dock,
            DockConfig { center_size: CENTER_SIZE_RANGE.0, ..DockConfig::default() }
        );
        // pinned 写坏了不影响其它字段，只是这一项回到自动
        assert_eq!(cfg.dock.pins, Pins::Auto);
        assert_eq!(cfg.switcher.pos, VPos::Bottom);
        assert_eq!(cfg.switcher.height, PANEL_HEIGHT_RANGE.0);
        // 没写的 runner 段保持默认
        assert_eq!(cfg.runner, PanelConfig::default());
    }

    #[test]
    fn invalid_toml_gives_defaults() {
        assert_eq!(Config::parse("[dock\nposition = "), Config::default());
    }

    /// 表面比面板大一圈投影带；带在哪一侧由贴靠的位置决定，投影才画得出来
    #[test]
    fn panel_surface_leaves_a_band_for_the_shadow_where_the_panel_is_flush() {
        let panel = |pos: VPos, align: Align| PanelConfig { pos, align, ..PanelConfig::default() };
        // 靠上占满：只有下面多 56（上面贴着屏幕边）
        let (_, size) = panel_surface(&panel(VPos::Top, Align::Fill));
        assert_eq!(size, LayerSize::fill_width(340 + 56));
        assert_eq!(panel_view_padding(&panel(VPos::Top, Align::Fill)), Padding { top: 0.0, bottom: 56.0, left: 0.0, right: 0.0 });
        // 靠下占满：只有上面多 56
        assert_eq!(
            panel_surface(&panel(VPos::Bottom, Align::Fill)).1,
            LayerSize::fill_width(340 + 56)
        );
        assert_eq!(panel_view_padding(&panel(VPos::Bottom, Align::Fill)).top, 56.0);
        // 屏幕居中：四边各留 56，面板还在正中
        assert_eq!(
            panel_surface(&panel(VPos::Center, Align::Fill)).1,
            LayerSize::fill_width(340 + 112)
        );
        assert_eq!(
            panel_view_padding(&panel(VPos::Center, Align::Fill)),
            Padding { top: 56.0, bottom: 56.0, left: 0.0, right: 0.0 }
        );
        // 居中宽度：左右也各留 56
        assert_eq!(
            panel_surface(&panel(VPos::Center, Align::Center)).1,
            LayerSize::px(720 + 112, 340 + 112)
        );
        let (_, size) = panel_surface(&panel(VPos::Top, Align::Center));
        assert_eq!(size, LayerSize::px(720, 340 + 56));
        assert_eq!(panel_view_padding(&panel(VPos::Top, Align::Center)).left, 56.0);
        assert_eq!(panel_view_padding(&panel(VPos::Top, Align::Center)).bottom, 56.0);
        assert_eq!(panel_view_padding(&panel(VPos::Top, Align::Center)).top, 0.0);
    }

    #[test]
    fn pins_are_auto_unless_a_string_array_is_given() {
        let pins = |text: &str| Config::parse(text).dock.pins;
        assert_eq!(pins(""), Pins::Auto);
        // 写成空列表 = 明确一个都不固定，和没写不是一回事
        assert_eq!(pins("[dock]\npinned = []\n"), Pins::List(Vec::new()));
        // 空白项、重复项丢掉
        assert_eq!(
            pins("[dock]\npinned = [\"org.kde.dolphin\", \" google-chrome \", \"google-chrome\", \"  \"]\n"),
            Pins::List(vec!["org.kde.dolphin".to_string(), "google-chrome".to_string()])
        );
        // 不是字符串数组 → 这一项当作没写
        assert_eq!(pins("[dock]\npinned = \"firefox\"\n"), Pins::Auto);
        assert_eq!(pins("[dock]\npinned = [\"firefox\", 3]\n"), Pins::Auto);
        assert_eq!(pins("[dock]\npinned = 3\n"), Pins::Auto);
        // pinned 不在 [dock] 段里 → 不算
        assert_eq!(pins("[runner]\npinned = [\"firefox\"]\n"), Pins::Auto);
    }

    #[test]
    fn toml_roundtrip_keeps_the_three_pin_states() {
        // 自动：不写进文件（只留说明注释），读回来还是自动
        let auto = Config::parse("[dock]\nposition = \"top\"\n");
        assert_eq!(auto.to_toml().lines().any(|line| line.starts_with("pinned = ")), false);
        assert_eq!(Config::parse(&auto.to_toml()), auto);

        // 空列表
        let empty = Config::parse("[dock]\npinned = []\n");
        assert_eq!(Config::parse(&empty.to_toml()), empty);

        // 名单里的引号、反斜杠、控制字符都要能原样读回来
        let odd = vec![r#"a"b\c"#.to_string(), "中文".to_string(), "x\ty".to_string()];
        let list = Config::parse(&format!("[dock]\npinned = {}\n", toml_array(&odd)));
        assert_eq!(list.dock.pins, Pins::List(odd));
        assert_eq!(Config::parse(&list.to_toml()), list);
    }

    #[test]
    fn list_pins_resolve_to_themselves_and_auto_to_what_is_installed() {
        // 名单模式原样给出，哪怕这些应用根本没装（隐藏、跳过是 Dock 的事）
        let ids = vec!["org.kde.dolphin".to_string()];
        assert_eq!(Pins::List(ids.clone()).ids(&[]), ids);
        // 自动模式要靠已装的应用算：一个都没装 → 一个都没有
        assert_eq!(Pins::Auto.ids(&[]), Vec::<String>::new());
    }

    #[test]
    fn pin_and_unpin_turn_auto_into_a_list_and_keep_the_order() {
        let list = |ids: &[&str]| Pins::List(ids.iter().map(|s| s.to_string()).collect());
        // 一个应用都没装时自动模式算出来是空的，所以结果只取决于这两个操作
        let mut pins = Pins::Auto;
        pins.pin(&[], "firefox");
        pins.pin(&[], "dolphin");
        assert_eq!(pins, list(&["firefox", "dolphin"]));
        // 已经固定着：不动，也不改顺序
        pins.pin(&[], "firefox");
        assert_eq!(pins, list(&["firefox", "dolphin"]));
        // 取消中间那个：其余的顺序不变
        pins.unpin(&[], "firefox");
        assert_eq!(pins, list(&["dolphin"]));
        // 取消一个没固定的：不变
        pins.unpin(&[], "thunderbird");
        assert_eq!(pins, list(&["dolphin"]));
        // 自动模式下取消固定，同样固化成名单（空的就是空名单，不会又变回自动）
        let mut pins = Pins::Auto;
        pins.unpin(&[], "firefox");
        assert_eq!(pins, Pins::List(Vec::new()));
    }

    #[test]
    fn reorder_follows_the_shown_apps_and_keeps_unshown_ones_behind_their_predecessor() {
        let app = |id: &str| {
            let lower = id.to_lowercase();
            let (py_full, py_initial) = apps::pinyin_index(&lower);
            let (py_name, py_name_i) = apps::pinyin_index(&lower);
            DesktopApp {
                id: id.to_string(),
                name: id.to_string(),
                exec: String::new(),
                icon: None,
                lower,
                py_full,
                py_initial,
                py_name,
                py_name_i,
            }
        };
        let apps = [app("a"), app("b"), app("c")];
        let ids = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let list = |names: &[&str]| Pins::List(ids(names));
        // x、y、z 没装，不显示：x 排在最前面，y 跟在 a 后面，z 跟在 c 后面
        let mut pins = list(&["x", "a", "y", "b", "c", "z"]);
        pins.reorder(&apps, &ids(&["c", "a", "b"]));
        assert_eq!(pins, list(&["x", "c", "z", "a", "y", "b"]));
        // 再排一次：没显示的还是跟着原来排在它前面那个
        pins.reorder(&apps, &ids(&["c", "b", "a"]));
        assert_eq!(pins, list(&["x", "c", "z", "b", "a", "y"]));
        // order 和显示着的对不上（少一个、多一个没装的、重复一个）：不动
        let before = pins.clone();
        pins.reorder(&apps, &ids(&["a", "b"]));
        pins.reorder(&apps, &ids(&["a", "b", "c", "x"]));
        pins.reorder(&apps, &ids(&["a", "b", "b"]));
        assert_eq!(pins, before);
        // 自动模式：一个应用都没装时算出来是空的，排完就是空名单
        let mut pins = Pins::Auto;
        pins.reorder(&[], &[]);
        assert_eq!(pins, Pins::List(Vec::new()));
    }

    #[test]
    fn toml_roundtrip() {
        let cfg = Config::parse(
            r#"
[dock]
position = "right"
alignment = "center"
thickness = 120
center_size = 640
auto_hide = true
[runner]
position = "bottom"
alignment = "center"
height = 420
center_width = 1000
[switcher]
position = "center"
alignment = "fill"
height = 300
center_width = 500
"#,
        );
        assert_eq!(Config::parse(&cfg.to_toml()), cfg);
        // 没写 auto_hide → 默认关闭，落盘后仍是关闭
        let plain = Config::parse("[dock]\nposition = \"top\"\n");
        assert!(!plain.dock.auto_hide);
        assert_eq!(Config::parse(&plain.to_toml()), plain);
    }

    #[test]
    fn save_to_then_load_from_roundtrips() {
        let dir = std::env::temp_dir().join(format!("antdock-config-test-{}", std::process::id()));
        // 目标目录不存在：save_to 应负责创建
        let path = dir.join("nested").join("config.toml");
        let cfg = Config::parse("[dock]\nposition = \"top\"\n[runner]\nheight = 500\n");
        cfg.save_to(&path).expect("save_to");
        assert_eq!(Config::load_from(&path), cfg);
        // 临时文件不应残留
        let files: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, vec![std::ffi::OsString::from("config.toml")]);
        // 文件不存在 → 默认值，不算错误
        assert_eq!(Config::load_from(&dir.join("missing.toml")), Config::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dock_layer_follows_edge_align_and_content() {
        let fill = |edge| DockConfig { edge, ..DockConfig::default() };
        let (left, right) = (Anchor::Left, Anchor::Right);
        let (top, bottom) = (Anchor::Top, Anchor::Bottom);
        // 表面比条厚：多出的一条是朝屏幕内侧的气泡带
        assert_eq!(
            dock_layer(&fill(Edge::Bottom), 2, 3, 0.0),
            (bottom | left | right, LayerSize::fill_width(72 + TOOLTIP_WIDTH), 72)
        );
        assert_eq!(
            dock_layer(&fill(Edge::Left), 2, 3, 0.0),
            (left | top | bottom, LayerSize::fill_height(72 + TOOLTIP_WIDTH), 72)
        );

        // 居中显示浮起来（离边 4px），独占区把这条缝也算上；长度跟着内容走：
        // 24 内边距 + 控制按钮 128 + 间距 8 + 窗口栏，再叠加固定栏（8 + 分隔线 1 + 8）
        let centered = |edge| DockConfig { edge, align: Align::Center, ..DockConfig::default() };
        // 小部件区域（120 + 分隔线）也计入长度
        let len = dock_content_length(5, 3, 0.0).round() as u32;
        assert_eq!(
            dock_content_length(5, 3, 120.0),
            dock_content_length(5, 3, 0.0) + 8.0 + 1.0 + 8.0 + 120.0,
            "小部件区域 = 行距 + 分隔线 + 行距 + 块宽"
        );
        assert_eq!(
            dock_layer(&centered(Edge::Top), 5, 3, 0.0),
            (top, LayerSize::px(len, 72 + TOOLTIP_WIDTH), 72 + DOCK_FLOAT_GAP)
        );
        assert_eq!(
            dock_layer(&centered(Edge::Left), 5, 3, 0.0),
            (left, LayerSize::px(72 + TOOLTIP_WIDTH, len), 72 + DOCK_FLOAT_GAP)
        );
        assert!(len < 800, "5 个固定 + 3 个窗口的内容长度不该触到 800 的上限：{len}");

        // 内容超过居中长度上限：长度封顶，多出的靠滚动；占满模式长度照旧与数量无关
        let mut many = centered(Edge::Top);
        many.center_size = 400;
        assert_eq!(dock_layer(&many, 5, 3, 0.0).1, LayerSize::px(400, 72 + TOOLTIP_WIDTH));
        assert_eq!(
            dock_layer(&fill(Edge::Bottom), 30, 30, 0.0).1,
            LayerSize::fill_width(72 + TOOLTIP_WIDTH)
        );
    }

    #[test]
    fn panel_layer_covers_positions() {
        let fill = |pos| PanelConfig { pos, ..PanelConfig::default() };
        let (left, right) = (Anchor::Left, Anchor::Right);
        assert_eq!(panel_layer(&fill(VPos::Top)), (Anchor::Top | left | right, LayerSize::fill_width(340)));
        assert_eq!(panel_layer(&fill(VPos::Bottom)), (Anchor::Bottom | left | right, LayerSize::fill_width(340)));
        assert_eq!(panel_layer(&fill(VPos::Center)), (left | right, LayerSize::fill_width(340)));

        let centered = |pos| PanelConfig { pos, align: Align::Center, ..PanelConfig::default() };
        assert_eq!(panel_layer(&centered(VPos::Top)), (Anchor::Top, LayerSize::px(720, 340)));
        assert_eq!(panel_layer(&centered(VPos::Center)), (Anchor::empty(), LayerSize::px(720, 340)));
        assert_eq!(panel_layer(&centered(VPos::Bottom)), (Anchor::Bottom, LayerSize::px(720, 340)));
    }
}
