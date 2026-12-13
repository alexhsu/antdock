//! 应用索引：扫描 .desktop 文件，解析本地化名称/Exec/图标，供 Dock 与搜索使用；
//! 以及没配置固定应用时，系统默认的文件管理器 / 终端 / 浏览器 / 邮件客户端是哪几个。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pinyin::{Pinyin, ToPinyin};

#[derive(Clone, Debug)]
pub struct DesktopApp {
    /// desktop 文件名（去扩展名），如 "firefox"
    pub id: String,
    /// 本地化显示名（优先 zh_CN → zh → 英文）
    pub name: String,
    /// 去掉字段码后的 Exec 命令行
    pub exec: String,
    /// 解析后的图标文件路径（PNG/SVG）
    pub icon: Option<PathBuf>,
    /// 小写名称/别名，供匹配
    pub lower: String,
    /// 全拼索引（小写）：中文字换成整段拼音、其余字符原样，
    /// "Dolphin 文件管理器" → "dolphinwenjianguanliqi"。扫描时建好（见 [`pinyin_blob`]）
    pub py_full: String,
    /// 拼音首字母索引（小写）：中文字换成首字母、其余原样，同上 → "dolphinwjglq"
    pub py_initial: String,
    /// 显示名（不含别名/注释）的全拼索引：名字里的拼音命中要比别名里的排得靠前，
    /// 「wenji」对 Dolphin（名字就是 …文件管理器）该压过 Ark（只是别名里有）
    pub py_name: String,
    /// 显示名的拼音首字母索引
    pub py_name_i: String,
}

/// 查找表里登记的一个应用：窗口的类名对上它之后，图标取它的 `Icon=`，
/// 「固定到 Dock」用的是它的 desktop 文件名
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowApp {
    /// desktop 文件名（去扩展名）
    pub id: String,
    /// `Icon=` 值（主题图标名或绝对路径）
    pub icon: String,
}

/// 窗口 → 应用的查找表（Dock 窗口列表、切换器共用）。
///
/// 合成器只报告窗口的类名，不给图标。这里拿类名去对 desktop 文件：先比文件名和
/// `StartupWMClass`（不分大小写），对上了就用该应用的 `Icon=`；都对不上再直接拿类名当
/// 主题图标名找一次（foot 这类没装 desktop 文件、但应用名就是图标名的）。都不行就是
/// 认不出来，调用方画首字母。
///
/// 建表只解析 desktop 文本、不查图标：图标等真有窗口对上了才解析（查到只要毫秒级，
/// 查不到得把所有主题扫一遍），结果连「找不到」一起缓存，view 每次重建都可以直接来问。
///
/// NoDisplay 的 desktop 文件也查得到：它们不进启动器，但常常就是给窗口对号用的
/// （antdock 自己的 antdock.desktop 是这样），只按 `StartupWMClass` 对，而且不抢可见应用的键
pub struct WinIcons {
    /// 小写的 desktop 文件名 / `StartupWMClass` → 该应用
    by_key: HashMap<String, WindowApp>,
    /// `Exec=` 里的绝对路径 → 该应用：窗口不报类名时（Hyprland 下原生 Wayland 的
    /// AppImage 常这样），拿 /proc/<pid>/cmdline 里的 AppImage 路径对回来
    by_exec: HashMap<String, WindowApp>,
    themes: Vec<String>,
    /// 图标解析结果，按小写的窗口类名缓存
    resolved: Mutex<HashMap<String, Option<PathBuf>>>,
}

impl WinIcons {
    /// 扫描 desktop 文件建表
    pub fn scan() -> Self {
        let entries: Vec<_> = desktop_files()
            .into_iter()
            .filter_map(|(id, path)| Some((id, desktop_entry(&path)?)))
            .collect();
        let (by_key, by_exec) = window_index(entries);
        Self::from_entries(by_key, by_exec, icon_themes())
    }

    fn from_entries(
        by_key: HashMap<String, WindowApp>,
        by_exec: HashMap<String, WindowApp>,
        themes: Vec<String>,
    ) -> Self {
        Self { by_key, by_exec, themes, resolved: Mutex::new(HashMap::new()) }
    }

    /// 窗口所属应用的图标文件；认不出来返回 None。
    ///
    /// `app_ids` 是合成器给的窗口类名，依次尝试（KDE 给 resourceClass 和 resourceName 两个）。
    pub fn icon(&self, app_ids: &[&str]) -> Option<PathBuf> {
        let ids = class_names(app_ids);
        // 先把各个名字都对一遍 desktop 文件，再退到「名字即图标名」：免得某个类名
        // 碰巧撞上主题里的无关图标，把另一个名字对上的正主盖掉
        for id in &ids {
            if let Some(app) = self.by_key.get(id) {
                if let Some(path) = self.resolve(id, &app.icon) {
                    return Some(path);
                }
            }
        }
        ids.iter().find_map(|id| self.resolve(id, id))
    }

    /// 窗口所属应用的 desktop 文件名；认不出来返回 None。
    ///
    /// 只认对上 desktop 文件的那一步——退到「名字即图标名」时对上的只是主题里的一个图标，
    /// 背后没有可以启动、可以固定的应用
    pub fn app_id(&self, app_ids: &[&str]) -> Option<&str> {
        class_names(app_ids).iter().find_map(|id| self.by_key.get(id)).map(|app| app.id.as_str())
    }

    /// 窗口进程的可执行路径 → 所属应用的 desktop 文件名；对不上返回 None。
    /// 路径区分大小写，按原文比对（Linux 的文件名是区分大小写的）
    pub fn app_by_exec(&self, path: &str) -> Option<&str> {
        self.by_exec.get(path).map(|app| app.id.as_str())
    }

    /// 按名字找一个图标（插件清单里的 `icon`、插件结果行里的 `icon = { name = … }`）：
    /// 绝对路径直接用那个文件，否则在各图标主题里找。找不到返回 None，结果连「找不到」一起缓存
    pub fn named(&self, name: &str) -> Option<PathBuf> {
        self.resolve(&format!("icon:{name}"), name)
    }

    /// 解析 `Icon=` 值（主题图标名或绝对路径），结果连「找不到」一起缓存
    fn resolve(&self, id: &str, icon_name: &str) -> Option<PathBuf> {
        if let Some(hit) = self.resolved.lock().ok()?.get(id).cloned() {
            return hit;
        }
        let found = find_icon(icon_name, &self.themes);
        if let Ok(mut cache) = self.resolved.lock() {
            cache.insert(id.to_string(), found.clone());
        }
        found
    }
}

/// 合成器给的窗口类名，统一成小写。带斜杠的不查：解析器会把以 / 开头的名字当成图片文件路径
fn class_names(app_ids: &[&str]) -> Vec<String> {
    app_ids
        .iter()
        .map(|id| id.to_lowercase())
        .filter(|id| !id.is_empty() && !id.contains('/'))
        .collect()
}

/// 查找主题图标用的基准尺寸（逻辑像素）。Dock 的应用/窗口图标显示 36、启动器显示 28、
/// 切换器显示 24，取大一档保证清晰
const ICON_SIZE: u16 = 64;

/// 标准目录下的顶层 .desktop 文件：(文件名去扩展名, 路径)，不递归子目录。
/// 用户目录排最前：同名 desktop 文件先出现的生效
fn desktop_files() -> Vec<(String, PathBuf)> {
    let mut dirs: Vec<PathBuf> = data_dirs().into_iter().map(|d| d.join("applications")).collect();
    if let Some(home) = data_home() {
        dirs.insert(0, home.join("applications"));
    }

    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            if !seen.insert(id.clone()) {
                continue;
            }
            files.push((id, path));
        }
    }
    files
}

/// 扫描标准目录下的顶层 .desktop 文件
pub fn scan() -> Vec<DesktopApp> {
    let themes = icon_themes();
    let mut apps = Vec::new();
    for (id, path) in desktop_files() {
        if let Some(app) = parse(&id, &path, &themes) {
            apps.push(app);
        }
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

/// 按 desktop 文件名找应用（不分大小写）
pub fn by_id<'a>(apps: &'a [DesktopApp], id: &str) -> Option<&'a DesktopApp> {
    let id = id.trim().to_lowercase();
    apps.iter().find(|app| app.id.to_lowercase() == id)
}

/// 按候选名字在应用列表里找一个装了的，探测系统默认应用时用。
///
/// 候选可以是 desktop 文件名（带不带 `.desktop` 都行），也可以是一行命令或程序名——系统
/// 登记的默认终端存的就是一行命令。先对文件名，对不上再拿程序名去对各家 `Exec=` 的程序名。
/// 默认程序是个不在列表里的条目时（`NoDisplay` 的辅助条目），见 [`role_candidates`]
pub fn find_app<'a>(apps: &'a [DesktopApp], candidate: &str) -> Option<&'a DesktopApp> {
    // desktop 文件名里没有空格，命令则只取程序那一段
    let name = candidate.split_whitespace().next()?;
    let name = name.strip_suffix(".desktop").unwrap_or(name);
    by_id(apps, name).or_else(|| {
        apps.iter()
            .find(|app| program_name(&app.exec) == program_name(name))
    })
}

/// 命令的程序名：第一个词去掉目录后的部分，不分大小写；空命令得到空串
fn program_name(exec: &str) -> String {
    exec.split_whitespace()
        .next()
        .map(|word| word.rsplit('/').next().unwrap_or(word).to_lowercase())
        .unwrap_or_default()
}

/// 没配置固定应用时，默认固定到 Dock 上的四类应用各自的候选（desktop 文件名或命令名）。
///
/// 系统登记的默认程序排在前面，常见软件名单在后兜底。候选按先后顺序到应用列表里找
/// （见 `find_app`），第一个装了的入选
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultCandidates {
    pub file_manager: Vec<String>,
    pub terminal: Vec<String>,
    pub browser: Vec<String>,
    pub mail: Vec<String>,
}

/// 常见软件名单（desktop 文件名或程序名）。系统没登记默认程序时按这个顺序找第一个装了的
const FILE_MANAGERS: &[&str] = &[
    "org.kde.dolphin",
    "org.gnome.Nautilus",
    "nemo",
    "thunar",
    "pcmanfm",
    "caja",
];
const BROWSERS: &[&str] = &[
    "firefox",
    "google-chrome",
    "chromium",
    "brave-browser",
    "microsoft-edge",
    "vivaldi-stable",
    "opera",
];
const MAIL_CLIENTS: &[&str] = &[
    "thunderbird",
    "org.gnome.Geary",
    "evolution",
    "org.kde.kmail2",
    "claws-mail",
];
/// 终端没有 MIME 类型可查，这份名单是找到终端的主要途径，所以放得全一些
const TERMINALS: &[&str] = &[
    "com.mitchellh.ghostty",
    "alacritty",
    "kitty",
    "wezterm",
    "foot",
    "org.kde.konsole",
    "org.gnome.Terminal",
    "org.gnome.Console",
    "xfce4-terminal",
    "xterm",
];

/// 没配置固定应用时的默认固定：系统的文件管理器、终端、浏览器、邮件客户端各一个，按这个顺序。
///
/// 文件管理器 / 浏览器 / 邮件客户端取系统给 `inode/directory`、`x-scheme-handler/http`、
/// `x-scheme-handler/mailto` 登记的默认程序，终端见 [`terminal_candidates`]。哪一类没装就
/// 少一个；同一应用占了两类只出现一次
pub fn default_pinned(apps: &[DesktopApp]) -> Vec<String> {
    pick_defaults(apps, &DefaultCandidates::read())
}

impl DefaultCandidates {
    /// 系统此刻的候选：读 `mimeapps.list`、`kdeglobals`、`$TERMINAL` 等
    pub fn read() -> Self {
        let desktops = current_desktops();
        let (config_home, config_dirs) = (config_home(), config_dirs());
        let mimeapps = mimeapps_files(
            &config_home,
            &config_dirs,
            data_home().as_deref(),
            &data_dirs(),
            &desktops,
        );
        let mime = |mime: &str| mime_default(&mimeapps, mime);
        let kdeglobals: Vec<PathBuf> = std::iter::once(config_home.join("kdeglobals"))
            .chain(config_dirs.into_iter().map(|dir| dir.join("kdeglobals")))
            .collect();
        let entries = desktop_files();
        Self {
            file_manager: role_candidates(mime("inode/directory"), FILE_MANAGERS, &entries),
            terminal: terminal_candidates(
                &desktops,
                std::env::var("TERMINAL").ok(),
                kde_terminal(&kdeglobals),
            ),
            browser: role_candidates(
                mime("x-scheme-handler/http").or_else(|| mime("text/html")),
                BROWSERS,
                &entries,
            ),
            mail: role_candidates(mime("x-scheme-handler/mailto"), MAIL_CLIENTS, &entries),
        }
    }
}

/// 每一类取第一个装了的应用；没装的跳过，同一应用只留第一次出现
fn pick_defaults(apps: &[DesktopApp], candidates: &DefaultCandidates) -> Vec<String> {
    let roles = [
        &candidates.file_manager,
        &candidates.terminal,
        &candidates.browser,
        &candidates.mail,
    ];
    let mut ids: Vec<String> = Vec::new();
    for role in roles {
        if let Some(app) = role.iter().find_map(|candidate| find_app(apps, candidate)) {
            if !ids.contains(&app.id) {
                ids.push(app.id.clone());
            }
        }
    }
    ids
}

/// 一类应用的候选：系统登记的默认程序在前，常见软件名单在后。
///
/// 默认程序如果是应用列表里没有的条目——KDE 给自定义的文件关联生成的 `userapp-*.desktop`
/// 就是（`NoDisplay=true`，名字里看不出是谁，真正启动的是别的程序）——再补上它自己的
/// `Exec=`：拿程序名就能回查到正主。`entries` 是全部 desktop 文件（见 [`desktop_files`]）
fn role_candidates(
    default: Option<String>,
    well_known: &[&str],
    entries: &[(String, PathBuf)],
) -> Vec<String> {
    let default = default
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .map(|id| std::iter::once(id.clone()).chain(entry_exec_in(entries, &id)))
        .into_iter()
        .flatten();
    default
        .chain(well_known.iter().map(|s| s.to_string()))
        .collect()
}

/// 按 desktop 文件名在 `entries` 里找到文件，读出它的 `Exec=`（原样，含字段码）
fn entry_exec_in(entries: &[(String, PathBuf)], id: &str) -> Option<String> {
    let wanted = id.trim();
    let wanted = wanted
        .strip_suffix(".desktop")
        .unwrap_or(wanted)
        .to_lowercase();
    let (_, path) = entries
        .iter()
        .find(|(file_id, _)| file_id.to_lowercase() == wanted)?;
    desktop_entry(path)?.remove("Exec")
}

/// 终端的候选：环境变量 `$TERMINAL`、KDE 的默认终端设置（见 [`kde_terminal`]）、当前桌面
/// 自带的终端，然后是常见终端名单。
///
/// KDE 会话里桌面自己的设置排最前——「在此打开终端」这类功能用的就是它；别的桌面环境下
/// `$TERMINAL` 是通行的约定，排最前
fn terminal_candidates(
    desktops: &[String],
    env_terminal: Option<String>,
    kde: Vec<String>,
) -> Vec<String> {
    let env: Vec<String> = env_terminal
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let (first, second) = if is_kde(desktops) {
        (kde, env)
    } else {
        (env, kde)
    };
    first
        .into_iter()
        .chain(second)
        .chain(desktop_terminals(desktops).into_iter().map(String::from))
        .chain(TERMINALS.iter().map(|s| s.to_string()))
        .collect()
}

/// KDE 的默认终端设置：`TerminalApplication`（一行命令）在前，老版本的 `TerminalService`
/// （desktop 文件名）在后。先读到的文件说了算：用户自己的 kdeglobals 里设过，就不再看系统默认
fn kde_terminal(kdeglobals: &[PathBuf]) -> Vec<String> {
    for file in kdeglobals {
        let found: Vec<String> = ["TerminalApplication", "TerminalService"]
            .into_iter()
            .filter_map(|key| ini_value(file, "General", key))
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// 当前桌面自带的终端（desktop 文件名），排在常见终端名单最前面
fn desktop_terminals(desktops: &[String]) -> Vec<&'static str> {
    let has = |name: &str| desktops.iter().any(|d| d.contains(name));
    if has("KDE") {
        vec!["org.kde.konsole"]
    } else if has("GNOME") {
        vec!["org.gnome.Console", "org.gnome.Terminal"]
    } else if has("XFCE") {
        vec!["xfce4-terminal"]
    } else {
        Vec::new()
    }
}

/// `$XDG_CURRENT_DESKTOP` 里的桌面名（冒号分隔），统一成大写；没设置时为空
fn current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .map(|v| {
            v.split(':')
                .filter(|d| !d.is_empty())
                .map(|d| d.to_uppercase())
                .collect()
        })
        .unwrap_or_default()
}

fn is_kde(desktops: &[String]) -> bool {
    desktops.iter().any(|d| d.contains("KDE"))
}

/// `mimeapps.list` 的查找顺序（MIME 应用规范）：配置目录里的优先，其次是数据目录里的
/// （旧位置，仍有程序在往那写）；每个目录里桌面专属的 `<$desktop>-mimeapps.list` 优先于通用的
fn mimeapps_files(
    config_home: &Path,
    config_dirs: &[PathBuf],
    data_home: Option<&Path>,
    data_dirs: &[PathBuf],
    desktops: &[String],
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> =
        std::iter::once(config_home.to_path_buf()).chain(config_dirs.iter().cloned()).collect();
    if let Some(home) = data_home {
        dirs.push(home.join("applications"));
    }
    dirs.extend(data_dirs.iter().map(|dir| dir.join("applications")));

    let mut files = Vec::new();
    for dir in dirs {
        let desktop_prefixes = desktops.iter().map(|d| format!("{d}-"));
        let prefixes = desktop_prefixes.chain(std::iter::once(String::new()));
        for prefix in prefixes {
            let file = dir.join(format!("{prefix}mimeapps.list"));
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    files
}

/// `mimeapps.list` 里登记的某个 MIME 类型的默认程序（原样返回：desktop 文件名）。
/// 一个类型可以登记多个候选（分号分隔），取第一个；只看 `[Default Applications]` 段
fn mime_default(files: &[PathBuf], mime: &str) -> Option<String> {
    files.iter().find_map(|file| {
        let value = ini_value(file, "Default Applications", mime)?;
        value.split(';').map(str::trim).find(|id| !id.is_empty()).map(str::to_string)
    })
}

/// $XDG_CONFIG_DIRS（未设置时用规范里的默认值）
fn config_dirs() -> Vec<PathBuf> {
    match std::env::var("XDG_CONFIG_DIRS") {
        Ok(x) if !x.is_empty() => {
            x.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect()
        }
        _ => vec![PathBuf::from("/etc/xdg")],
    }
}

/// $XDG_DATA_HOME（未设置时用 ~/.local/share）
fn data_home() -> Option<PathBuf> {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(x) if !x.is_empty() => Some(PathBuf::from(x)),
        _ => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")),
    }
}

/// $XDG_DATA_DIRS（未设置时用规范里的默认值）
fn data_dirs() -> Vec<PathBuf> {
    match std::env::var("XDG_DATA_DIRS") {
        Ok(x) if !x.is_empty() => x.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect(),
        _ => vec![PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")],
    }
}

/// $XDG_CONFIG_HOME（未设置时用 ~/.config）
fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into())).join(".config"),
    }
}

/// 解析 desktop 文件的 `Icon=` 值：绝对路径直接用；主题图标名依次到各主题里找。
///
/// freedesktop-icons 默认只查 hicolor（外加 /usr/share/pixmaps），而桌面自带应用的
/// `Icon=`（如 utilities-terminal、preferences-system）只随桌面主题提供，不少第三方
/// 应用的图标也只在 Papirus 之类的主题包里才有——所以必须带上用户实际在用的主题。
fn find_icon(name: &str, themes: &[String]) -> Option<PathBuf> {
    if name.starts_with('/') {
        return absolute_icon(name);
    }
    themes.iter().find_map(|theme| {
        freedesktop_icons::lookup(name)
            .with_theme(theme)
            .with_size(ICON_SIZE)
            .find()
    })
}

/// `Icon=` 是绝对路径时直接用这个文件；没写扩展名就按 png / svg 补
fn absolute_icon(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(name);
    if path.is_file() {
        return Some(path);
    }
    if path.extension().is_none() {
        return ["png", "svg"]
            .iter()
            .map(|ext| PathBuf::from(format!("{name}.{ext}")))
            .find(|p| p.is_file());
    }
    None
}

/// 图标主题的尝试顺序，按 antdock 的深色面板来定：
/// 1. 用户当前主题的深色变体（装了的话），否则就是当前主题；
/// 2. 其余已安装主题按名字排序兜底。
fn icon_themes() -> Vec<String> {
    let installed = installed_icon_themes();
    let preferred = preferred_icon_theme()
        .and_then(|theme| dark_variant(&theme, &installed).or(Some(theme)));
    order_themes(preferred, installed)
}

fn order_themes(preferred: Option<String>, installed: Vec<String>) -> Vec<String> {
    let mut themes: Vec<String> = Vec::new();
    for theme in preferred.into_iter().chain(installed) {
        if !themes.contains(&theme) {
            themes.push(theme);
        }
    }
    themes
}

/// 主题的深色变体：breeze / Papirus 这类主题里，设备和首选项图标是单色线条，
/// 浅色变体画成深灰，压在 antdock 的深色底上看不清，要换成 `*-Dark`。
/// 按名字匹配：去掉分隔符和 "light" 后补上 "dark" 再比较，
/// 于是 breeze → breeze-dark、Papirus-Light → Papirus-Dark、Breeze_Light → breeze-dark。
fn dark_variant(theme: &str, installed: &[String]) -> Option<String> {
    let wanted = format!("{}dark", normalize_theme_name(theme).trim_end_matches("light"));
    installed.iter().find(|t| normalize_theme_name(t) == wanted).cloned()
}

fn normalize_theme_name(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase()
}

/// 用户当前使用的图标主题：KDE 的配置优先，其次 GTK 的。
/// KDE 没有显式配置时用它内置的默认主题 breeze。
fn preferred_icon_theme() -> Option<String> {
    let config = config_home();
    let kde = ini_value(&config.join("kdeglobals"), "Icons", "Theme")
        .or_else(|| ini_value(Path::new("/etc/xdg/kdeglobals"), "Icons", "Theme"))
        .or_else(|| is_kde(&current_desktops()).then(|| "breeze".to_string()));
    kde.or_else(|| {
        ini_value(&config.join("gtk-4.0/settings.ini"), "Settings", "gtk-icon-theme-name")
            .or_else(|| ini_value(&config.join("gtk-3.0/settings.ini"), "Settings", "gtk-icon-theme-name"))
    })
}

/// 已安装的图标主题（目录名，即 `with_theme` 接受的名字）。按图标主题规范的搜索路径：
/// $XDG_DATA_HOME/icons、$XDG_DATA_DIRS/icons、~/.icons；同名主题先出现的生效
fn installed_icon_themes() -> Vec<String> {
    let mut bases: Vec<PathBuf> = data_dirs().into_iter().map(|d| d.join("icons")).collect();
    if let Some(home) = data_home() {
        bases.insert(0, home.join("icons"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        bases.push(PathBuf::from(home).join(".icons"));
    }

    let mut themes: Vec<String> = Vec::new();
    for base in bases {
        let Ok(entries) = std::fs::read_dir(&base) else { continue };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().join("index.theme").is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        for name in names {
            if !themes.contains(&name) {
                themes.push(name);
            }
        }
    }
    themes
}

/// 读 INI 风格配置文件里 `key=value` 的值，只认 `[section]` 段内的键；空值视为没设置
fn ini_value(path: &Path, section: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line.trim_matches(['[', ']']) == section;
        } else if in_section {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == key && !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

/// 读 .desktop 文件 `[Desktop Entry]` 段的键值；同名键先出现的生效
fn desktop_entry(path: &Path) -> Option<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut section = String::new();
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').to_string();
            continue;
        }
        if section != "Desktop Entry" {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            kv.entry(k.trim().to_string()).or_insert_with(|| v.trim().to_string());
        }
    }
    Some(kv)
}

/// 算不算应用列表里的一员：Type=Application，且没有被 NoDisplay / Hidden 屏蔽
fn is_visible_app(kv: &BTreeMap<String, String>) -> bool {
    let get = |key: &str| kv.get(key).map(|s| s.as_str());
    get("Type") == Some("Application") && get("NoDisplay") != Some("true") && get("Hidden") != Some("true")
}

/// `StartupWMClass` 的小写形式：应用窗口报给合成器的类名，常与 desktop 文件名不一致
/// （org.kde.dolphin ↔ dolphin、google-chrome ↔ Google-chrome）。没写或为空返回 None
fn startup_class(kv: &BTreeMap<String, String>) -> Option<String> {
    kv.get("StartupWMClass").map(|s| s.to_lowercase()).filter(|s| !s.is_empty())
}

/// 从解析好的 desktop 文件（文件名, `[Desktop Entry]` 各键）建窗口查找表。
///
/// 可见应用先登记，然后才轮到 NoDisplay 的：它们不进启动器，但可以是给窗口对号用的——
/// antdock 自己的 antdock.desktop 就是，设置面板的窗口（类名 antdock-config）靠它的
/// `StartupWMClass` 才认得出来。隐藏的只拿 `StartupWMClass` 补还没人占的键，可见应用
/// 永远优先（VS Code 的 code-url-handler.desktop 也是 NoDisplay，同样声明了 code）
fn window_index<S: Into<String>>(
    entries: impl IntoIterator<Item = (S, BTreeMap<String, String>)>,
) -> (HashMap<String, WindowApp>, HashMap<String, WindowApp>) {
    let mut by_key = HashMap::new();
    let mut by_exec = HashMap::new();
    let mut hidden = Vec::new();
    for (id, kv) in entries {
        let id = id.into();
        if is_visible_app(&kv) {
            register(&mut by_key, &mut by_exec, &id, &kv);
        } else if is_window_only_app(&kv) {
            hidden.push((id, kv));
        }
    }
    for (id, kv) in hidden {
        register_class(&mut by_key, &id, &kv);
    }
    (by_key, by_exec)
}

/// 不进菜单、只给窗口对号用的应用：Type=Application 且 NoDisplay=true。
/// Hidden=true 的意思是「已被删除」，不算
fn is_window_only_app(kv: &BTreeMap<String, String>) -> bool {
    let get = |key: &str| kv.get(key).map(|s| s.as_str());
    get("Type") == Some("Application") && get("NoDisplay") == Some("true") && get("Hidden") != Some("true")
}

/// 把这样一个应用的 `StartupWMClass` 登记进窗口查找表。没写 `Icon=` 的不登记（画不出图标），
/// 没写 `StartupWMClass` 的没有键可登；键已经被占了就不动
fn register_class(by_key: &mut HashMap<String, WindowApp>, id: &str, kv: &BTreeMap<String, String>) {
    let Some(icon) = kv.get("Icon").filter(|n| !n.is_empty()) else { return };
    let Some(class) = startup_class(kv) else { return };
    by_key.entry(class).or_insert_with(|| WindowApp { id: id.to_string(), icon: icon.clone() });
}

/// `Exec=` 里的可执行文件路径（窗口进程 cmdline 要拿来比对的那个）：带引号先去引号
/// （路径里有空格时整个字段都包在引号里），再去字段码取第一段；只认绝对路径——
/// 相对路径对不上 /proc 里的绝对路径
fn exec_path(exec: Option<&str>) -> Option<String> {
    let exec = exec?.trim();
    // 带引号：到下一个引号为止（引号里的空格不是分隔符）；不带引号：去字段码取第一段
    let stripped;
    let first = match exec.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => {
            stripped = strip_field_codes(exec);
            stripped.split_whitespace().next()?
        }
    };
    let path = first.trim();
    if path.starts_with('/') { Some(path.to_string()) } else { None }
}

/// 把一个应用登记进窗口查找表：文件名和 `StartupWMClass` 各是一个键，`Exec=` 里的
/// 绝对路径也是一个。同一个键被多个应用声明时（google-chrome.desktop 与
/// com.google.Chrome.desktop），先出现的生效。
///
/// AppImageLauncher 生成的 desktop 文件常常没有 `StartupWMClass`：窗口类名多半就是
/// `Name`（比如 pido），文件名则是 appimage-<名字带版本号>.desktop——这种文件补上
/// `Name` 和去掉前缀的文件名两个键，AppImage 的窗口才对得上号
fn register(
    by_key: &mut HashMap<String, WindowApp>,
    by_exec: &mut HashMap<String, WindowApp>,
    id: &str,
    kv: &BTreeMap<String, String>,
) {
    let Some(icon) = kv.get("Icon").filter(|n| !n.is_empty()) else { return };
    let app = WindowApp { id: id.to_string(), icon: icon.clone() };
    if let Some(path) = exec_path(kv.get("Exec").map(String::as_str)) {
        by_exec.entry(path).or_insert_with(|| app.clone());
    }
    let mut keys = vec![id.to_lowercase()];
    if let Some(class) = startup_class(kv) {
        keys.push(class);
    } else {
        // 窗口类名多半和应用名一致
        if let Some(name) = kv.get("Name").map(|s| s.to_lowercase()).filter(|s| !s.is_empty()) {
            keys.push(name);
        }
        // 文件名去掉 appimage- 前缀再登记一份：类名带版本号时对得上
        if let Some(stripped) = id.strip_prefix("appimage-").map(str::to_lowercase) {
            keys.push(stripped);
        }
    }
    for key in keys {
        by_key.entry(key).or_insert_with(|| app.clone());
    }
}

fn parse(id: &str, path: &Path, themes: &[String]) -> Option<DesktopApp> {
    let kv = desktop_entry(path)?;
    if !is_visible_app(&kv) {
        return None;
    }
    let exec = kv.get("Exec")?.clone();
    let name = localized_name(&kv);
    let mut lower = name.to_lowercase();
    for key in ["GenericName", "GenericName[zh_CN]", "Comment"] {
        if let Some(v) = kv.get(key) {
            lower.push(' ');
            lower.push_str(&v.to_lowercase());
        }
    }
    let icon = kv.get("Icon").and_then(|n| find_icon(n, themes));
    let (py_full, py_initial) = pinyin_index(&lower);
    let name_lower = name.to_lowercase();
    let (py_name, py_name_i) = pinyin_index(&name_lower);
    Some(DesktopApp {
        id: id.to_string(),
        name,
        exec: strip_field_codes(&exec),
        icon,
        lower,
        py_full,
        py_initial,
        py_name,
        py_name_i,
    })
}

/// 拼音索引（扫描与测试夹具共用）：返回 (全拼, 首字母)，内容见 [`pinyin_blob`]
pub fn pinyin_index(lower: &str) -> (String, String) {
    (pinyin_blob(lower, Pinyin::plain), pinyin_blob(lower, Pinyin::first_letter))
}

/// 拼音索引：中文字按 `style` 换成拼音（整段或首字母），其余字符原样保留。
/// `lower` 已经小写、拼音表本身也是小写，索引不用再降一次。
///
/// 多音字只取表里的默认读音（本表没有词级消歧：重庆给出 zq 而不是 cq）——
/// 真有应用撞上了再考虑接 heteronym 全读音
fn pinyin_blob(text: &str, style: fn(Pinyin) -> &'static str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch.to_pinyin() {
            Some(py) => out.push_str(style(py)),
            None => out.push(ch),
        }
    }
    out
}

/// 本地化名称：zh_CN → zh → 英文 Name
fn localized_name(kv: &BTreeMap<String, String>) -> String {
    for key in ["Name[zh_CN]", "Name[zh]", "Name[zh_Hans]", "Name"] {
        if let Some(v) = kv.get(key) {
            if !v.is_empty() {
                return v.clone();
            }
        }
    }
    id_fallback()
}

fn id_fallback() -> String {
    String::from("(未命名)")
}

/// 去掉 Exec 字段码（%f %F %u %U %d %D %n %N %i %c %k %v %m）
fn strip_field_codes(exec: &str) -> String {
    exec.split_whitespace()
        .filter(|tok| !(tok.starts_with('%') && tok.len() <= 2))
        .collect::<Vec<_>>()
        .join(" ")
}

// 搜索评分（M2 模糊匹配 + 拼音）。None = 没命中；分数越大排得越前，同一档里
// 调用方保持 scan 的字母序（外加一个最多 4 分的命中位置加分，见 `pos_bonus`）。
// 拼音索引扫描时就建好（见 [`pinyin_blob`]），这里只是字符串查找——每个键入对
// 全部应用跑一遍也在微秒级。各档互斥：命中最靠前的那档就返回；相邻档的基数
// 至少差 8、加分最多 4 分，加分不会跨档。
mod scores {
    /// 等于显示名（"firefox"）
    pub const EXACT: u32 = 120;
    /// 显示名以查询开头（"fire" 对 Firefox）
    pub const PREFIX: u32 = 105;
    /// 显示名（小写）里的子串（"文件" 对 Dolphin 文件管理器）
    pub const SUB_NAME: u32 = 90;
    /// 别名/注释里的子串（`lower` 含 GenericName / Comment）
    pub const SUB: u32 = 78;
    /// 显示名的全拼里命中（"wenji" 对 Dolphin 文件管理器）
    pub const PY_NAME: u32 = 66;
    /// 显示名的拼音首字母里命中（"wjglq"）
    pub const PY_NAME_I: u32 = 58;
    /// 全部文字（含别名/注释）的全拼里命中（"wenji" 对 Ark 的别名 压缩文件管理器）
    pub const PY: u32 = 48;
    /// 全部文字的拼音首字母里命中
    pub const PY_I: u32 = 40;
    /// 显示名的子序列模糊命中（"ffx" 对 firefox）
    pub const FUZZY: u32 = 30;
    /// 全拼上的子序列模糊命中（"wjq" 对 文件管理器：跳着跳也对得上。
    /// 首字母本来就是全拼的子序列，单独的「首字母模糊」档永远排不上，不留）
    pub const FUZZY_PY: u32 = 18;
}

/// 同档内的命中位置加分：越早出现越高，最多 4 分（各档基数至少差 8 分，
/// 这点加分跨不了档）
fn pos_bonus(pos_chars: usize) -> u32 {
    4u32.saturating_sub(pos_chars as u32)
}

/// `contains` 命中在 `text` 的第几个字符处，换算成带加分的分值
fn contains_score(text: &str, query: &str, base: u32) -> Option<u32> {
    text.find(query)
        .map(|byte| base + pos_bonus(text[..byte].chars().count()))
}

/// 搜索一个应用：命中给分（越大越靠前），没命中 None。`query_lower` 必须已小写。
/// 空查询全部给 0 分（列全表、按字母序）
pub fn score(app: &DesktopApp, query_lower: &str) -> Option<u32> {
    use scores::*;
    if query_lower.is_empty() {
        return Some(0);
    }
    let name_lower = app.name.to_lowercase();
    if name_lower == query_lower {
        return Some(EXACT);
    }
    if name_lower.starts_with(query_lower) {
        return Some(PREFIX);
    }
    contains_score(&name_lower, query_lower, SUB_NAME)
        .or_else(|| contains_score(&app.lower, query_lower, SUB))
        .or_else(|| contains_score(&app.py_name, query_lower, PY_NAME))
        .or_else(|| contains_score(&app.py_name_i, query_lower, PY_NAME_I))
        .or_else(|| contains_score(&app.py_full, query_lower, PY))
        .or_else(|| contains_score(&app.py_initial, query_lower, PY_I))
        .or_else(|| {
            let q: Vec<char> = query_lower.chars().collect();
            if is_subsequence(&name_lower, &q) {
                Some(FUZZY)
            } else if is_subsequence(&app.py_full, &q) {
                Some(FUZZY_PY)
            } else {
                None
            }
        })
}

/// 布尔版搜索（要不要命中）：还有没有别的调用方要用「只判中不中」
pub fn matches(app: &DesktopApp, query_lower: &str) -> bool {
    score(app, query_lower).is_some()
}

/// 子序列：`q` 的字符按顺序都在 `text` 里出现（可以跳着跳）
fn is_subsequence(text: &str, q: &[char]) -> bool {
    let mut chars = text.chars();
    q.iter().all(|&c| chars.any(|t| t == c))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本测试专用的临时目录（随测试进程唯一，用完由各测试自行删除）
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("antdock-apps-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ini_value_only_reads_keys_inside_the_requested_section() {
        let dir = temp_dir("ini");
        let path = dir.join("kdeglobals");
        std::fs::write(
            &path,
            "[General]\nColorScheme=BreezeDark\n\n[Icons]\nTheme = breeze-dark \nName=Icons\n[Gtk]\nTheme=gtk-theme\n",
        )
        .unwrap();
        assert_eq!(ini_value(&path, "Icons", "Theme").as_deref(), Some("breeze-dark"));
        // 同名的键出现在别的段里时不能串台
        assert_eq!(ini_value(&path, "Gtk", "Theme").as_deref(), Some("gtk-theme"));
        assert_eq!(ini_value(&path, "General", "Theme"), None);
        assert_eq!(ini_value(&path, "Icons", "Missing"), None);
        assert_eq!(ini_value(&dir.join("no-such-file"), "Icons", "Theme"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn absolute_icon_paths_are_used_as_is() {
        let dir = temp_dir("abs");
        let png = dir.join("logo.png");
        std::fs::write(&png, b"not-really-a-png").unwrap();
        let as_str = |p: &Path| p.to_str().unwrap().to_string();

        assert_eq!(absolute_icon(&as_str(&png)), Some(png.clone()));
        // 没写扩展名 → 补 .png / .svg
        assert_eq!(absolute_icon(&as_str(&dir.join("logo"))), Some(png.clone()));
        // 文件不存在就当没有图标，不能把路径原样交出去
        assert_eq!(absolute_icon(&as_str(&dir.join("missing"))), None);
        assert_eq!(absolute_icon(&as_str(&dir.join("missing.svg"))), None);
        assert_eq!(find_icon(&as_str(&dir.join("missing.png")), &[]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferred_icon_theme_goes_first_and_duplicates_are_dropped() {
        assert_eq!(
            order_themes(Some("breeze".into()), vec!["Adwaita".into(), "breeze".into(), "hicolor".into()]),
            vec!["breeze", "Adwaita", "hicolor"]
        );
        // 配置的主题即使没装也排在最前：查找库对未知主题会自行退回 hicolor
        assert_eq!(order_themes(Some("Nope".into()), vec!["hicolor".into()]), vec!["Nope", "hicolor"]);
        assert_eq!(order_themes(None, vec!["hicolor".into(), "hicolor".into()]), vec!["hicolor"]);
    }

    #[test]
    fn dark_variant_is_found_by_normalized_name() {
        let installed = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            dark_variant("breeze", &installed(&["Adwaita", "breeze", "breeze-dark"])).as_deref(),
            Some("breeze-dark")
        );
        assert_eq!(
            dark_variant("Papirus-Light", &installed(&["Papirus-Dark", "Papirus"])).as_deref(),
            Some("Papirus-Dark")
        );
        assert_eq!(dark_variant("Breeze_Light", &installed(&["breeze-dark"])).as_deref(), Some("breeze-dark"));
        // 已经是深色变体、或者没装对应的深色变体 → 不改
        assert_eq!(dark_variant("breeze-dark", &installed(&["breeze-dark", "breeze"])), None);
        assert_eq!(dark_variant("Adwaita", &installed(&["Adwaita", "Papirus-Dark"])), None);
    }

    #[test]
    fn desktop_entry_reads_only_the_desktop_entry_section_and_skips_hidden_apps() {
        let dir = temp_dir("entry");
        let path = dir.join("app.desktop");
        std::fs::write(
            &path,
            "[Desktop Entry]\nType=Application\nName=App\nIcon = app-icon \n# Icon=commented\n\
             StartupWMClass=App\n\n[Desktop Action foo]\nIcon=other\n\n[Other]\nType=Link\n",
        )
        .unwrap();
        let kv = desktop_entry(&path).unwrap();
        assert_eq!(kv.get("Icon").map(String::as_str), Some("app-icon"));
        assert_eq!(startup_class(&kv).as_deref(), Some("app"));
        assert!(is_visible_app(&kv));
        assert_eq!(desktop_entry(&dir.join("missing.desktop")), None);

        let hidden = dir.join("hidden.desktop");
        std::fs::write(&hidden, "[Desktop Entry]\nType=Application\nNoDisplay=true\nStartupWMClass=\n").unwrap();
        let link = dir.join("link.desktop");
        std::fs::write(&link, "[Desktop Entry]\nType=Link\nStartupWMClass=weblink\n").unwrap();
        assert!(!is_visible_app(&desktop_entry(&hidden).unwrap()));
        assert!(!is_visible_app(&desktop_entry(&link).unwrap()));
        // 没写 StartupWMClass、或写了个空值 → None
        assert_eq!(startup_class(&desktop_entry(&hidden).unwrap()), None);
        assert_eq!(startup_class(&desktop_entry(&link).unwrap()).as_deref(), Some("weblink"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registered_keys_prefer_the_first_app_that_claims_a_class() {
        let entry = |icon: &str, class: &str| {
            BTreeMap::from([
                ("Icon".to_string(), icon.to_string()),
                ("StartupWMClass".to_string(), class.to_string()),
            ])
        };
        let mut by_key = HashMap::new();
        let mut by_exec = HashMap::new();
        register(&mut by_key, &mut by_exec, "Clash Verge", &entry("clash-verge", "clash-verge"));
        register(&mut by_key, &mut by_exec, "google-chrome", &entry("google-chrome", "Google-chrome"));
        register(&mut by_key, &mut by_exec, "com.google.Chrome", &entry("chrome", "google-chrome"));
        register(&mut by_key, &mut by_exec, "noicon", &entry("", "noicon-class"));

        // 文件名与 StartupWMClass 各是一个键，都不分大小写；登记的是应用（图标 + 文件名）
        let icon = |key: &str| by_key.get(key).map(|app| app.icon.as_str());
        assert_eq!(icon("clash verge"), Some("clash-verge"));
        assert_eq!(icon("clash-verge"), Some("clash-verge"));
        assert_eq!(by_key.get("clash verge").map(|app| app.id.as_str()), Some("Clash Verge"));
        // google-chrome 这个键先被 google-chrome.desktop 占了
        assert_eq!(icon("google-chrome"), Some("google-chrome"));
        assert_eq!(icon("com.google.chrome"), Some("chrome"));
        // 没写 Icon= 的应用不登记
        assert_eq!(by_key.get("noicon-class"), None);
        assert_eq!(by_key.get("noicon"), None);
    }

    /// 测试用的一份 desktop 条目：应用，图标和 `StartupWMClass` 如参数
    fn desktop_kv(icon: &str, class: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("Type".to_string(), "Application".to_string()),
            ("Icon".to_string(), icon.to_string()),
            ("StartupWMClass".to_string(), class.to_string()),
        ])
    }

    /// NoDisplay 的 desktop 文件不进启动器，但可以是给窗口对号用的：antdock 自己的 antdock.desktop
    /// 就是——文件名是 antdock，设置面板的窗口类名却是 antdock-config。可见应用先登记，隐藏的
    /// 只补空位：VS Code 的 code-url-handler.desktop 也是 NoDisplay，同样声明了 code
    #[test]
    fn hidden_apps_only_fill_vacant_window_classes() {
        let mut url_handler = desktop_kv("code", "code");
        url_handler.insert("NoDisplay".to_string(), "true".into());
        let mut own = desktop_kv("antdock", "antdock-config");
        own.insert("NoDisplay".to_string(), "true".into());
        let (by_key, by_exec) = window_index([
            ("code-url-handler", url_handler),
            ("code", desktop_kv("code", "code")),
            ("antdock", own),
        ]);

        let app = |key: &str| by_key.get(key).map(|app| app.id.as_str());
        // 排在前面的隐藏文件也抢不了可见应用的键
        assert_eq!(app("code"), Some("code"));
        // 没人认的类名：对上隐藏的应用，图标取它的 Icon=
        assert_eq!(app("antdock-config"), Some("antdock"));
        assert_eq!(by_key["antdock-config"].icon, "antdock");
        // 隐藏的只按 StartupWMClass 对：文件名不当键，Exec= 也不进路径表
        assert_eq!(app("code-url-handler"), None);
        assert_eq!(app("antdock"), None);
        assert!(by_exec.is_empty());
    }

    /// 这些 desktop 文件不登记：Hidden=true（已被删除，哪怕同时是 NoDisplay）、只 Hidden 不
    /// NoDisplay、没写 StartupWMClass、没写 Icon=。两个隐藏的应用声明同一个类名时先出现的生效
    #[test]
    fn hidden_apps_need_a_class_and_an_icon() {
        let no_display = |icon: &str, class: &str| {
            let mut kv = desktop_kv(icon, class);
            kv.insert("NoDisplay".to_string(), "true".into());
            kv
        };
        let mut deleted = no_display("gone", "gone-class");
        deleted.insert("Hidden".to_string(), "true".into());
        let mut masked = desktop_kv("masked", "masked-class");
        masked.insert("Hidden".to_string(), "true".into());
        let (by_key, by_exec) = window_index([
            ("gone", deleted),
            ("masked", masked),
            ("no-class", no_display("no-class", "")),
            ("no-icon", no_display("", "no-icon-class")),
            ("first", no_display("first-icon", "shared-class")),
            ("second", no_display("second-icon", "shared-class")),
        ]);

        assert_eq!(by_key.keys().collect::<Vec<_>>(), ["shared-class"]);
        assert_eq!(by_key["shared-class"].id, "first");
        assert_eq!(by_key["shared-class"].icon, "first-icon");
        assert!(by_exec.is_empty());
    }

    /// 真机检查（默认不跑）：`start-dock.sh --install` 装完之后
    /// `cargo test --lib -- --ignored apps::`。设置面板的窗口类名要能对回 antdock.desktop
    /// （NoDisplay，靠 StartupWMClass），图标解析到装进 hicolor 主题的那一份
    #[test]
    #[ignore = "needs start-dock.sh --install to have run on this machine"]
    fn installed_own_icon_is_found_for_the_settings_window() {
        let icons = WinIcons::scan();
        assert_eq!(
            icons.app_id(&["antdock-config"]),
            Some("antdock"),
            "antdock-config 这个类名没有对上 antdock.desktop：还没 --install？"
        );
        let path = icons.icon(&["antdock-config"]).expect("找不到 antdock 的图标：没装进图标主题？");
        assert!(path.ends_with("apps/antdock.png") || path.ends_with("apps/antdock.svg"), "{path:?}");
    }

    /// 不装任何图标主题的查找表：这里只验证 desktop 文件匹配，`Icon=` 用绝对路径指到的临时文件。
    /// 和 `scan` 一样走 `register`，所以 `StartupWMClass` 的键指回的是 desktop 文件名。
    /// 每项是（desktop 文件名, 图标, `StartupWMClass`）
    fn win_icons(entries: &[(&str, &Path, Option<&str>)]) -> WinIcons {
        let mut by_key = HashMap::new();
        let mut by_exec = HashMap::new();
        for (id, icon, class) in entries {
            let mut kv = BTreeMap::from([("Icon".to_string(), icon.to_string_lossy().to_string())]);
            if let Some(class) = class {
                let _ = kv.insert("StartupWMClass".to_string(), class.to_string());
            }
            register(&mut by_key, &mut by_exec, id, &kv);
        }
        WinIcons::from_entries(by_key, by_exec, Vec::new())
    }

    /// AppImageLauncher 的 desktop 文件没有 StartupWMClass：窗口类名（多半就是 Name）
    /// 和去掉 appimage- 前缀的文件名都要能对上，图标从 Icon= 的绝对路径解析。
    /// 类名整个是空的（Hyprland 下原生 Wayland 的 AppImage 这样）时，窗口进程的
    /// cmdline——就是 .AppImage 文件本身——要能按 `Exec=` 里的路径对回来
    #[test]
    fn appimage_windows_match_their_desktop_file_by_name() {
        let dir = temp_dir("winicons-appimage");
        let pido = dir.join("pido.png");
        std::fs::write(&pido, b"not-really-a-png").unwrap();
        let image = dir.join("pido-0.5.0-linux-x64.AppImage");
        let mut by_key = HashMap::new();
        let mut by_exec = HashMap::new();
        let kv = BTreeMap::from([
            ("Name".to_string(), "pido".to_string()),
            ("Icon".to_string(), pido.to_string_lossy().to_string()),
            ("Exec".to_string(), format!("\"{}\"", image.to_string_lossy())),
        ]);
        register(&mut by_key, &mut by_exec, "appimage-pido-0.5.0-linux-x64", &kv);
        let icons = WinIcons::from_entries(by_key, by_exec, Vec::new());

        // 窗口类名就是应用名：图标和应用都对得上（应用能拿去固定）
        assert_eq!(icons.icon(&["pido"]), Some(pido.clone()));
        assert_eq!(icons.app_id(&["pido"]), Some("appimage-pido-0.5.0-linux-x64"));
        // 类名带版本号也对得上
        assert_eq!(
            icons.app_id(&["pido-0.5.0-linux-x64"]),
            Some("appimage-pido-0.5.0-linux-x64")
        );
        // 类名是空的：窗口进程的可执行路径就是 AppImage 文件，按 Exec= 对回 desktop 文件
        assert_eq!(
            icons.app_by_exec(image.to_str().unwrap()),
            Some("appimage-pido-0.5.0-linux-x64")
        );
        // 不相干的类名 / 路径：认不出来
        assert_eq!(icons.app_id(&["xmessage"]), None);
        assert_eq!(icons.app_by_exec("/usr/bin/xmessage"), None);
    }

    /// `Exec=` 里的可执行文件路径：去引号、去字段码，只认绝对路径
    #[test]
    fn exec_path_takes_the_first_absolute_token() {
        // 引号里的空格不是分隔符；字段码只能写在引号外面
        assert_eq!(
            exec_path(Some("\"/opt/my App/bin/tool\" %U")),
            Some(String::from("/opt/my App/bin/tool"))
        );
        assert_eq!(
            exec_path(Some("/usr/bin/firefox %u")),
            Some(String::from("/usr/bin/firefox"))
        );
        // 相对路径 / 没写 Exec：对不上 /proc 里的绝对路径，不登记
        assert_eq!(exec_path(Some("tool %u")), None);
        assert_eq!(exec_path(Some("")), None);
        assert_eq!(exec_path(None), None);
    }

    #[test]
    fn window_app_id_only_accepts_a_match_against_a_desktop_file() {
        let dir = temp_dir("winicons-app");
        let firefox = dir.join("firefox.png");
        std::fs::write(&firefox, b"not-really-a-png").unwrap();
        let icons = win_icons(&[
            // Dolphin：文件名是 org.kde.dolphin，窗口类名是 dolphin（StartupWMClass）
            ("org.kde.dolphin", &dir.join("dolphin.png"), Some("dolphin")),
            ("firefox", &firefox, None),
            ("zellij", &dir.join("missing.png"), None),
        ]);
        let app_id = |classes: &[&str]| icons.app_id(classes);

        // 各个类名依次试，不分大小写；结果是能拿去固定的 desktop 文件名，不是窗口类名
        assert_eq!(app_id(&["dolphin"]), Some("org.kde.dolphin"));
        assert_eq!(app_id(&["Dolphin", "org.kde.dolphin"]), Some("org.kde.dolphin"));
        assert_eq!(app_id(&["xmessage", "firefox"]), Some("firefox"));
        // 对不上 desktop 文件就没有应用可固定
        assert_eq!(app_id(&["no-such-app"]), None);
        assert_eq!(app_id(&[""]), None);
        assert_eq!(app_id(&[]), None);
        assert_eq!(app_id(&["/etc/passwd"]), None);
        // 图标文件不存在：画不出图标，但应用照样认得出来，照样能固定
        assert_eq!(icons.icon(&["zellij"]), None);
        assert_eq!(app_id(&["zellij"]), Some("zellij"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_icons_match_by_desktop_file_name_then_startup_class() {
        let dir = temp_dir("winicons");
        let dolphin = dir.join("dolphin.svg");
        let firefox = dir.join("firefox.png");
        std::fs::write(&dolphin, b"not-really-an-svg").unwrap();
        std::fs::write(&firefox, b"not-really-a-png").unwrap();
        let icons = win_icons(&[
            ("org.kde.dolphin", &dolphin, Some("dolphin")),
            ("firefox", &firefox, None),
            ("zellij", &dir.join("missing.png"), None),
        ]);

        // 类名与 desktop 文件名一致
        assert_eq!(icons.icon(&["firefox"]).as_deref(), Some(firefox.as_path()));
        // 文件名对不上（org.kde.dolphin），靠 StartupWMClass；不分大小写
        assert_eq!(icons.icon(&["Dolphin"]).as_deref(), Some(dolphin.as_path()));
        assert_eq!(icons.icon(&["org.kde.dolphin"]).as_deref(), Some(dolphin.as_path()));
        // desktop 文件对上了但图标文件不存在 → 认不出来
        assert_eq!(icons.icon(&["zellij"]), None);
        // 没有 desktop 文件、主题里也没有同名图标 → 认不出来
        assert_eq!(icons.icon(&["no-such-app"]), None);
        assert_eq!(icons.icon(&[""]), None);
        assert_eq!(icons.icon(&[]), None);
        // 带斜杠的类名不拿去查，哪怕真有这么个文件
        assert_eq!(icons.icon(&["/etc/passwd"]), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_icons_try_each_reported_class_in_order() {
        let dir = temp_dir("winicons-order");
        let firefox = dir.join("firefox.png");
        let other = dir.join("other.png");
        std::fs::write(&firefox, b"not-really-a-png").unwrap();
        std::fs::write(&other, b"not-really-a-png").unwrap();
        let icons = win_icons(&[
            ("firefox", &firefox, None),
            ("navigator", &dir.join("gone.png"), None),
            ("dolphin", &other, None),
        ]);

        // Firefox 走 X11 时类名是 Navigator、实例名才是 firefox：第一个名字对不上就看第二个
        assert_eq!(icons.icon(&["Navigator", "firefox"]).as_deref(), Some(firefox.as_path()));
        // 都对得上 → 先出现的名字生效
        assert_eq!(icons.icon(&["firefox", "dolphin"]).as_deref(), Some(firefox.as_path()));
        assert_eq!(icons.icon(&["", "dolphin"]).as_deref(), Some(other.as_path()));
        assert_eq!(icons.icon(&["no-such-app", "dolphin"]).as_deref(), Some(other.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 测试用的应用条目：名字同文件名，无图标；拼音索引按真的扫出来那样建
    fn app(id: &str, exec: &str) -> DesktopApp {
        app_named(id, id, exec)
    }

    /// 自定显示名和别名（进 `lower`）的应用条目
    fn app_named(name: &str, lower: &str, exec: &str) -> DesktopApp {
        let lower = lower.to_lowercase();
        let (py_full, py_initial) = pinyin_index(&lower);
        let (py_name, py_name_i) = pinyin_index(&name.to_lowercase());
        DesktopApp {
            id: name.to_string(),
            name: name.to_string(),
            exec: exec.to_string(),
            icon: None,
            py_full,
            py_initial,
            py_name,
            py_name_i,
            lower,
        }
    }

    fn cands(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn find_app_matches_desktop_file_name_then_exec_program() {
        let apps = [
            app("org.kde.dolphin", "dolphin %u"),
            app("com.mitchellh.ghostty", "ghostty --gtk-single-instance=true"),
            app("org.mozilla.Thunderbird", "/usr/lib/thunderbird/thunderbird %u"),
            app("google-chrome", "/usr/bin/google-chrome-stable %U"),
        ];
        let found = |candidate: &str| find_app(&apps, candidate).map(|a| a.id.as_str());

        // desktop 文件名：带不带 .desktop、大小写都行
        assert_eq!(found("org.kde.dolphin"), Some("org.kde.dolphin"));
        assert_eq!(found("org.kde.Dolphin.desktop"), Some("org.kde.dolphin"));
        // 一行命令：只拿程序名去对 Exec= 的程序名
        assert_eq!(
            found("/usr/bin/ghostty --gtk-single-instance=true"),
            Some("com.mitchellh.ghostty")
        );
        assert_eq!(found("google-chrome-stable"), Some("google-chrome"));
        // 隐藏的 userapp-*.desktop 光看名字认不出是谁（名字里没有程序名）→ 要靠 role_candidates
        // 补上它的 Exec= 才找得到，见下一个测试
        assert_eq!(found("userapp-Thunderbird-TAN3N3.desktop"), None);
        assert_eq!(found("firefox"), None);
        assert_eq!(found("  "), None);
        assert!(find_app(&[], "firefox").is_none());
    }

    #[test]
    fn role_candidates_add_a_hidden_default_entrys_exec() {
        let dir = temp_dir("hidden");
        let files = vec![
            (
                "userapp-Thunderbird-TAN3N3".to_string(),
                dir.join("userapp-Thunderbird-TAN3N3.desktop"),
            ),
            ("firefox".to_string(), dir.join("firefox.desktop")),
        ];
        std::fs::write(
            &files[0].1,
            "[Desktop Entry]\nType=Application\nNoDisplay=true\nExec=/usr/lib/thunderbird/thunderbird %u\n",
        )
        .unwrap();

        assert_eq!(
            entry_exec_in(&files, "userapp-Thunderbird-TAN3N3.desktop").as_deref(),
            Some("/usr/lib/thunderbird/thunderbird %u")
        );
        // 条目的文件不存在、或者压根没有这个条目 → 没有
        assert_eq!(entry_exec_in(&files, "firefox"), None);
        assert_eq!(entry_exec_in(&files, "no-such-app"), None);

        // 默认程序是这样的条目：候选里紧跟它自己的 Exec=，然后才是常见软件名单
        let default = Some("userapp-Thunderbird-TAN3N3.desktop".into());
        assert_eq!(
            role_candidates(default, &["thunderbird"], &files),
            [
                "userapp-Thunderbird-TAN3N3.desktop",
                "/usr/lib/thunderbird/thunderbird %u",
                "thunderbird"
            ]
        );
        // 系统没登记默认程序（或者登记了个空的）→ 只有常见软件名单
        assert_eq!(
            role_candidates(None, &["firefox", "google-chrome"], &files),
            ["firefox", "google-chrome"]
        );
        assert_eq!(role_candidates(Some("  ".into()), &["firefox"], &files), ["firefox"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_pinned_takes_the_first_installed_app_of_each_role() {
        let apps = [
            app("org.kde.dolphin", "dolphin %u"),
            app("Alacritty", "alacritty"),
            app("google-chrome", "/usr/bin/google-chrome-stable %U"),
            app("org.mozilla.Thunderbird", "/usr/lib/thunderbird/thunderbird %u"),
            app("org.kde.konsole", "konsole"),
        ];
        let candidates = DefaultCandidates {
            // 没装的候选跳过
            file_manager: cands(&["org.gnome.Nautilus", "org.kde.dolphin"]),
            terminal: cands(&["kitty", "alacritty", "org.kde.konsole"]),
            browser: cands(&["firefox", "google-chrome"]),
            // 默认程序是隐藏条目：名字认不出，靠补进来的 Exec= 找到正主
            mail: cands(&[
                "userapp-Thunderbird-TAN3N3.desktop",
                "/usr/lib/thunderbird/thunderbird %u",
            ]),
        };
        assert_eq!(
            pick_defaults(&apps, &candidates),
            ["org.kde.dolphin", "Alacritty", "google-chrome", "org.mozilla.Thunderbird"]
        );

        // 哪一类都没装 → 少一个；同一个应用占了两类 → 只出现一次
        let only_chrome = [app("google-chrome", "google-chrome %U")];
        let candidates = DefaultCandidates {
            file_manager: cands(&["dolphin", "google-chrome"]),
            terminal: cands(&["kitty"]),
            browser: cands(&["google-chrome"]),
            mail: cands(&["thunderbird"]),
        };
        assert_eq!(pick_defaults(&only_chrome, &candidates), ["google-chrome"]);
    }

    #[test]
    fn mime_default_reads_config_files_in_order() {
        let dir = temp_dir("mime");
        let user = dir.join("mimeapps.list");
        std::fs::write(
            &user,
            "[Added Associations]\ninode/directory=dolphin.desktop\n\n\
             [Default Applications]\nx-scheme-handler/http=firefox.desktop;\n\
             x-scheme-handler/mailto=a.desktop;b.desktop\n",
        )
        .unwrap();
        let kde = dir.join("kde-mimeapps.list");
        std::fs::write(
            &kde,
            "[Default Applications]\nx-scheme-handler/http=google-chrome.desktop\n",
        )
        .unwrap();

        // 桌面专属的文件在前：它登记了的类型就不再看后面的
        let http = "x-scheme-handler/http";
        assert_eq!(
            mime_default(&[kde.clone(), user.clone()], http).as_deref(),
            Some("google-chrome.desktop")
        );
        assert_eq!(
            mime_default(&[user.clone(), kde.clone()], http).as_deref(),
            Some("firefox.desktop")
        );
        // 前面的文件没登记 → 往后找；不存在的文件跳过；登记了多个候选 → 取第一个
        let mailto = "x-scheme-handler/mailto";
        assert_eq!(
            mime_default(&[dir.join("no-such-file"), user.clone()], mailto).as_deref(),
            Some("a.desktop")
        );
        // 只认 [Default Applications] 段：[Added Associations] 里的是关联，不是默认程序
        assert_eq!(mime_default(&[user], "inode/directory"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mimeapps_files_put_config_dirs_and_desktop_specific_files_first() {
        let p = |s: &str| PathBuf::from(s);
        let (cfg_home, data_home) = (p("/cfg/home"), p("/data/home"));
        let desktops = cands(&["KDE", "HYPRLAND"]);
        assert_eq!(
            mimeapps_files(
                &cfg_home,
                &[p("/cfg/etc")],
                Some(data_home.as_path()),
                &[p("/data/usr")],
                &desktops,
            ),
            vec![
                p("/cfg/home/KDE-mimeapps.list"),
                p("/cfg/home/HYPRLAND-mimeapps.list"),
                p("/cfg/home/mimeapps.list"),
                p("/cfg/etc/KDE-mimeapps.list"),
                p("/cfg/etc/HYPRLAND-mimeapps.list"),
                p("/cfg/etc/mimeapps.list"),
                p("/data/home/applications/KDE-mimeapps.list"),
                p("/data/home/applications/HYPRLAND-mimeapps.list"),
                p("/data/home/applications/mimeapps.list"),
                p("/data/usr/applications/KDE-mimeapps.list"),
                p("/data/usr/applications/HYPRLAND-mimeapps.list"),
                p("/data/usr/applications/mimeapps.list"),
            ]
        );
    }

    #[test]
    fn terminal_candidates_follow_each_desktops_own_convention() {
        fn strs(v: &[String]) -> Vec<&str> {
            v.iter().map(String::as_str).collect()
        }
        let kde = cands(&["/usr/bin/ghostty --gtk-single-instance=true"]);
        let env = Some("alacritty".to_string());

        // KDE 会话：桌面设置排最前，然后是 $TERMINAL 和桌面自带的终端
        let in_kde = terminal_candidates(&["KDE".to_string()], env.clone(), kde.clone());
        assert_eq!(
            strs(&in_kde[..3]),
            ["/usr/bin/ghostty --gtk-single-instance=true", "alacritty", "org.kde.konsole"]
        );

        // 别的桌面：$TERMINAL 是通行约定，排最前；没有自带的终端就接常见名单
        let elsewhere = terminal_candidates(&["Hyprland".to_string()], env.clone(), kde.clone());
        assert_eq!(
            strs(&elsewhere[..3]),
            ["alacritty", "/usr/bin/ghostty --gtk-single-instance=true", TERMINALS[0]]
        );

        // 空白不算设置；GNOME 自带的排在常见名单前
        assert_eq!(terminal_candidates(&[], Some("  ".to_string()), Vec::new()), cands(TERMINALS));
        let gnome = terminal_candidates(&["GNOME".to_string()], None, Vec::new());
        assert_eq!(strs(&gnome[..2]), ["org.gnome.Console", "org.gnome.Terminal"]);
    }

    #[test]
    fn kde_terminal_lets_the_first_file_that_mentions_a_terminal_decide() {
        let dir = temp_dir("kde-terminal");
        let user = dir.join("kdeglobals");
        std::fs::write(
            &user,
            "[General]\nTerminalService=com.mitchellh.ghostty.desktop\n",
        )
        .unwrap();
        let system = dir.join("system-kdeglobals");
        std::fs::write(
            &system,
            "[General]\nTerminalApplication=konsole\nTerminalService=org.kde.konsole.desktop\n",
        )
        .unwrap();

        // 用户设过（老版本只写 TerminalService）→ 只认用户的，系统默认的命令盖不过它
        assert_eq!(
            kde_terminal(&[user.clone(), system.clone()]),
            cands(&["com.mitchellh.ghostty.desktop"])
        );
        // 用户没设 → 看系统默认；同一个文件里 TerminalApplication 在 TerminalService 前
        assert_eq!(kde_terminal(&[system.clone()]), cands(&["konsole", "org.kde.konsole.desktop"]));
        // 都没提终端 → 没有候选
        let bare = dir.join("bare");
        std::fs::write(&bare, "[General]\nColorScheme=BreezeDark\n").unwrap();
        assert_eq!(kde_terminal(&[bare, dir.join("missing")]), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 空查询、子串：老行为原样保留（M1 就有的用法）；名字里的子串比别名里的高档
    #[test]
    fn empty_query_lists_all_and_substring_still_hits() {
        let firefox = app_named("Firefox", "Firefox 火狐浏览器", "firefox %u");
        assert_eq!(score(&firefox, ""), Some(0));
        assert_eq!(score(&firefox, "火狐"), Some(scores::SUB));
        assert_eq!(score(&firefox, "浏览器"), Some(scores::SUB));
        assert!(matches(&firefox, "fire"));
        assert_eq!(score(&firefox, "chrome"), None);
        // 名字里的子串走 SUB_NAME，压过别名里的（"olph" 在名字 "Dolphin" 中间）
        let dolphin = app_named("Dolphin 文件管理器", "Dolphin 文件管理器", "dolphin %u");
        assert_eq!(score(&dolphin, "olph"), Some(scores::SUB_NAME + pos_bonus(1)));
    }

    /// 拼音：全拼、首字母都命中；CJK 直接输入照旧走子串。
    /// 夹具的显示名带上中文，跟真实桌面一致（Dolphin 的 Name[zh_CN] 就是 …文件管理器）
    #[test]
    fn pinyin_full_and_initials_match() {
        let dolphin = app_named("Dolphin 文件管理器", "Dolphin 文件管理器", "dolphin %u");
        // 全拼（名字里）：py_name = "dolphinwenjianguanliqi"，"wenjian" 从第 7 个字符起
        assert_eq!(score(&dolphin, "wenjian"), Some(scores::PY_NAME));
        assert_eq!(score(&dolphin, "wenjianguanliqi"), Some(scores::PY_NAME));
        // 首字母（名字里）：py_name_i = "dolphin wjglq"（空格原样保留），命中位置深，没加分
        assert_eq!(score(&dolphin, "wjglq"), Some(scores::PY_NAME_I));
        // 拼音不能盖过更近的直接命中
        let kate = app_named("Kate", "Kate 文本编辑器", "kate %u");
        assert_eq!(score(&kate, "kate"), Some(scores::EXACT));
        // 纯拉丁应用没有拼音档：不会因为 py 索引多出怪命中
        let ghostty = app_named("Ghostty", "Ghostty", "ghostty");
        assert_eq!(score(&ghostty, "wjl"), None);
    }

    /// 名字里的拼音命中压过只在别名/注释里的：实测抓到的缺陷——「wenji」对
    /// Dolphin（名字就是 …文件管理器）和 Ark（别名 压缩文件管理器）都命中全拼，
    /// 不分档的话字母序会让 Ark 排到前面
    #[test]
    fn name_pinyin_beats_alias_pinyin() {
        let dolphin = app_named("Dolphin 文件管理器", "Dolphin 文件管理器", "dolphin %u");
        let ark = app_named("Ark", "Ark 压缩文件管理器", "ark %u");
        let sd = score(&dolphin, "wenji").unwrap();
        let sa = score(&ark, "wenji").unwrap();
        assert_eq!(sd, scores::PY_NAME);
        assert_eq!(sa, scores::PY);
        assert!(sd > sa);
    }

    /// 模糊：拉丁名和全拼上的子序列都算，跳着跳也行（首字母查询 "wgq" 走全拼的
    /// 子序列命中）
    #[test]
    fn fuzzy_subsequence_matches_skipping_chars() {
        let firefox = app_named("Firefox", "Firefox 火狐浏览器", "firefox %u");
        assert_eq!(score(&firefox, "ffx"), Some(scores::FUZZY));
        let dolphin = app_named("Dolphin 文件管理器", "Dolphin 文件管理器", "dolphin %u");
        assert_eq!(score(&dolphin, "wgq"), Some(scores::FUZZY_PY));
        assert_eq!(score(&dolphin, "wjq"), Some(scores::FUZZY_PY));
        // 顺序不对就不是：把字母倒过来
        assert_eq!(score(&dolphin, "qgw"), None);
    }

    /// 排序：分高在前；同分按 scan 顺序（调用方 sort 是稳定排序）。
    /// "wenji" 对 文件管理器是全拼子串（60），对 文本编辑器只有模糊全拼（25）
    #[test]
    fn better_match_ranks_first() {
        let mut apps = vec![
            app_named("Kate 文本编辑器", "Kate 文本编辑器", "kate %u"),
            app_named("Dolphin 文件管理器", "Dolphin 文件管理器", "dolphin %u"),
        ];
        // apps::scan 出来的列表按名字排过序，这里模拟它的字母序（Dolphin 在前）
        apps.sort_by(|a, b| a.name.cmp(&b.name));
        let ranked: Vec<&DesktopApp> = apps
            .iter()
            .filter(|a| score(a, "wenji").is_some())
            .collect();
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].name, "Dolphin 文件管理器");
        assert_eq!(ranked[1].name, "Kate 文本编辑器");
    }

    /// 实机（需要 Linux 桌面）：扫描出来的应用带拼音索引，中文应用能用首字母找到。
    /// 跑法：`cargo test --lib -- --ignored apps::`
    #[test]
    #[ignore]
    fn scan_builds_pinyin_and_initials_find_zh_apps() {
        let apps = scan();
        assert!(apps.iter().all(|a| {
            !a.py_full.is_empty() && !a.py_initial.is_empty() && !a.py_name.is_empty() && !a.py_name_i.is_empty()
        }));
        // mjr 上有中文本地化名的应用：索引里真的有拼音
        assert!(apps.iter().any(|a| a.py_full != a.lower), "没有应用带中文拼音索引？");
        // Dolphin（GenericName[zh_CN] = 文件管理器）用首字母找得到
        let dolphin = by_id(&apps, "org.kde.dolphin").expect("mjr 上应该装了 Dolphin");
        assert!(
            matches(dolphin, "wjglq"),
            "dolphin py_initial = {:?} / lower = {:?}",
            dolphin.py_initial,
            dolphin.lower
        );
    }
}
