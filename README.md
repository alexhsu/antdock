# antdock

Linux 桌面工具：macOS 风格的 Dock、PowerToys Run 式启动器、Contexts 式窗口切换器。
Rust + Wayland（iced 0.14 + iced_exwlshell，layer-shell 渲染），支持 KDE Plasma 与 Hyprland。

> 项目开发中，主要在 Hyprland 0.57 与 KDE Plasma 6.8（Wayland）上验证。

## 功能

### Dock（`antdock` 常驻进程）
- 贴边占满或居中浮动；固定应用栏 + 打开的窗口栏
- 固定应用：没配置时自动探测系统默认的文件管理器 / 终端 / 浏览器 / 邮件客户端；右键图标固定 / 取消固定，按住拖动排序
- 窗口按钮点击激活（可跨虚拟桌面）
- 自动隐藏：鼠标离开收起、碰到屏幕边滑出；不占独占区，窗口不因它重排
- 悬停提示气泡（长标签跑马灯滚动）、右端 搜索 / 设置 / 退出 按钮

### 启动器（Alt+Space）
- 输入即过滤，↑↓ 选择、回车启动；支持中文输入（fcitx5）
- 启动的每个应用住进自己的 systemd scope——重启或退出 antdock 不会连坐它们

### 窗口切换器
- Super+Tab：面板列出全部窗口，打字过滤、列表实时刷新、↑↓ 选择、回车 / 点击激活
- Alt+Tab：连按在窗口间循环，松键提交

### 设置面板（`antdock-config`）
- Dock / 启动器 / 切换器三个页签：位置、延伸方式、尺寸、自动隐藏等
- 改动即时生效：保存到 `~/.config/antdock/config.toml`，dock 轮询到变化后即时重排，不重启进程

## 快捷键与自启动

快捷键通过 xdg-desktop-portal 的 GlobalShortcuts 注册（首次使用会弹确认框，KDE 系统设置里显示为 antdock）：
Alt+Space 启动器、Super+Tab 切换器。

`start-dock.sh --install` 安装 portal 身份与应用图标，并写入 XDG 自启动（KDE 直接生效；Hyprland 不跑 XDG 自启动，需在配置里加一行 `start-dock.sh --autostart`）。

## 桌面支持

| | Hyprland（wlroots 系） | KDE Plasma Wayland |
|---|---|---|
| 窗口列表 / 激活 | zwlr-foreign-toplevel 协议 | KWin 脚本 + D-Bus |
| 不报类名的窗口（AppImage 等） | hyprctl + /proc 按进程认回 | resourceClass 直读 |

X11 与 GNOME 不在支持范围。

## 构建

运行目标是 Linux + Wayland（Windows 上只能编辑源码，无法编译）。

```sh
cargo build --release
cargo test
```

需要 Rust 1.85+（edition 2024）与 Wayland 客户端开发库（wayland、libxkbcommon 等；Arch/Manjaro 开箱可用）。

## 运行

```sh
./start-dock.sh              # 启动（放进 app-antdock-<pid>.scope，SSH 里也可以）
./start-dock.sh --install    # 安装 portal 身份、应用图标与自启动项
./start-dock.sh --autostart  # 登录自启动用（不等、不报告）
```

配置文件：`~/.config/antdock/config.toml`（环境变量 `ANTDOCK_CONFIG` 可覆盖路径）。

## 代码结构

| 路径 | 内容 |
| --- | --- |
| `src/lib.rs` | 共享库：应用索引（`apps`）、配置（`config`）、启动（`launch`）、KWin 脚本（`kwinscript`）、面板单实例（`instance`）、样式 tokens（`style`）等 |
| `src/main.rs` | Dock 进程（多窗口 layer 表面：dock 条、右键菜单、自动隐藏热区） |
| `src/bin/launcher.rs` | 启动器面板 |
| `src/bin/switcher/` | 窗口切换器（含 Alt+Tab 循环） |
| `src/bin/antdock-config.rs` | 设置面板 |
| `src/bin/actseq.rs` | 面板退出后再激活窗口（Hyprland 跨桌面激活） |
| `src/bin/kwinact.rs` | Dock 点击激活窗口（KDE） |
| `src/bin/poc_*.rs`、`margin_probe.rs` | PoC 与调试用参考程序 |

## 路线图

- Lua 插件系统（已规划）：Dock 小部件（时钟 / 天气 / 垃圾桶）、启动器输入框直接计算、切换器行为定制
- 启动器模糊匹配 + 拼音
