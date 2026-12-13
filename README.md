# antdock

Linux 桌面工具：macOS 风格的 Dock、PowerToys Run 式启动器、Contexts 式窗口切换器。
Rust + Wayland（iced 0.14 + iced_exwlshell，layer-shell 渲染），支持 KDE Plasma 与 Hyprland。

> 项目开发中，主要在 Hyprland 0.57 与 KDE Plasma 6.8（Wayland）上验证。

## 功能

### Dock（`antdock` 常驻进程）
- 贴边占满或居中浮动；固定应用栏 + 打开的窗口栏
- Lua 小部件：插件画在窗口栏旁边（自带的时钟），见[插件](#插件)
- 固定应用：没配置时自动探测系统默认的文件管理器 / 终端 / 浏览器 / 邮件客户端；右键图标固定 / 取消固定，按住拖动排序
- 窗口按钮点击激活（可跨虚拟桌面）
- 自动隐藏：鼠标离开收起、碰到屏幕边滑出；不占独占区，窗口不因它重排
- 悬停提示气泡（长标签跑马灯滚动）、右端 搜索 / 设置 / 退出 按钮

### 启动器（Alt+Space）
- 输入即过滤：子串、模糊（`ffx` 找 Firefox）、拼音全拼 / 首字母（`wenjian` / `wjglq` 找 文件管理器）
  都能命中，按匹配程度排序，↑↓ 选择、回车启动；支持中文输入（fcitx5）
- 启动的每个应用住进自己的 systemd scope——重启或退出 antdock 不会连坐它们
- Lua 插件可以直接在输入框下面给答案（输入 `2+3*4` 出 `= 14`，回车复制）或添结果行（见[插件](#插件)）

### 窗口切换器
- Super+Tab：面板列出全部窗口，打字过滤、列表实时刷新、↑↓ 选择、回车 / 点击激活
- Alt+Tab：连按在窗口间循环，松键提交

### 设置面板（`antdock-config`）
- Dock / 启动器 / 切换器 / 插件四个页签：位置、延伸方式、尺寸、自动隐藏，插件的开关与出错详情
- 改动即时生效：保存到 `~/.config/antdock/config.toml`，dock 轮询到变化后即时重排，不重启进程

## 插件

插件是 Lua 5.5 脚本（Lua 内嵌在 antdock 里，不依赖系统装的 lua），一个插件是插件目录里的一个文件夹：

```
~/.config/antdock/plugins/<id>/
├── plugin.toml    清单
└── main.lua       入口
```

`plugin.toml`：

```toml
name = "计算器"        # 显示名（缺省用文件夹名）
version = "0.1.0"
kind = "launcher"      # launcher（启动器）/ dock / switcher
keyword = "g"          # 可选（启动器）：写了就只接「g …」这样的查询
icon = "web-browser"   # 可选：主题图标名，或相对插件目录的图片路径
entry = "main.lua"     # 可选，缺省 main.lua
width = 72             # 可选（dock）：小部件占多宽，逻辑像素，16–480，缺省 96
timer = 1000           # 可选（dock）：多少毫秒重画一次，0 = 只在点击后重画
```

入口文件 `return` 一张表。启动器插件给 `query`（必填）和 `activate`（可选）：

```lua
local M = {}

-- 输入框每变一次就问一次；不是自己该管的输入就什么都不返回
function M.query(text)
  return {
    -- 输入框下面直接给出的答案：回车把 copy 复制到剪贴板
    answer = { text = "= 3", copy = "3" },
    -- 结果行
    rows = {
      { id = "ddg", title = "用 DuckDuckGo 搜索", subtitle = text, icon = { name = "web-browser" },
        command = "xdg-open 'https://duckduckgo.com/?q=…'" },
    },
  }
end

-- 用户在 id 这一行按了回车（行没带 command 时才会调用）
-- 返回 nil（关掉面板）/ false（面板留着）/ { close = bool, rows = …, answer = … }
function M.activate(id, text) end

return M
```

- `query` 可以只返回一个行的数组，也可以什么都不返回。
- 每一行：`id`、`title`（必填）、`subtitle`、`command`（带了回车就执行它），
  `icon` 是 `"主题图标名"`、`{ text = "字" }`、`{ name = "主题图标名" }` 或 `{ path = "图片" }`。
- 写了 `keyword` 的插件独占「关键词 + 空白 + 其余输入」这样的查询，`text` 是其余那部分；没写的插件每次拿到完整输入。
- 插件可以阻塞（联网、读文件）：每个插件独占一个线程，卡住的只是它自己。

### Dock 小部件（`kind = "dock"`）

小部件住在 dock 条上（窗口栏和右端按钮之间），一块小部件一块画布，尺寸是
`antdock.width` × `antdock.height`（清单的 `width` × dock 条内容区的高度——厚度减去
上下内边距 24），坐标从左上角起。
入口表给 `draw`（必填）和 `tick` / `click`（可选）：

```lua
local M = {}

-- 到重画周期（timer）就先跑 tick 再取 draw；没有 tick 就纯重画
function M.tick() end

-- 每次都调用，交回一张原语数组；也接受单张原语表
function M.draw()
  local t = os.date("*t")
  return {
    { k = "ring", x = antdock.width / 2, y = antdock.height / 2, r = 24, width = 2.5, color = "#e8eaed" },
    { k = "line", x1 = antdock.width / 2, y1 = antdock.height / 2,
      x2 = antdock.width / 2, y2 = antdock.height / 2 - 15, width = 2.5, color = "#e8eaed" },
    { k = "text", x = 4, y = 4, text = os.date("%H:%M"), size = 13, color = "#e8eaed" },
  }
end

-- 在小部件上按了一下左键（x, y 是小部件里的坐标），跑完照例取 draw
function M.click(x, y) end

return M
```

原语的 `k`：`rect`（`x y w h color radius`）、`circle` / `ring`（圆心 `x y r`）、
`line`（`x1 y1 x2 y2`）、`arc`（`a1 a2`，角度从 +x 轴起顺时针，单位度）、
`text`（`text size`）；描边类的粗细是 `width`（缺省 2）。颜色 `"#RRGGBB"` / `"#RRGGBBAA"`。
原语个数上限和启动器的结果行一样（50 条），超了丢掉不算错。

自带的示例在仓库的 `plugins/`（计算器、网页搜索、时钟）；用户目录里有同名文件夹时以用户目录为准。

**信任模型**和 Hyprland 的配置一致：插件不声明任何东西，Lua 标准库（含 `io`、`os`）全都可用——
插件就是你自己的代码，只装信得过的。宿主只留几道**防失控**的闸，管的是别让插件把 antdock 拖垮：

- 每次回调有指令预算（死循环、失控的递归跑到就被中断，协程里也一样），内存有上限；
- 5 秒内没有答复（多半卡在某个阻塞调用上）的插件被停用；
- 不加载原生模块、不收预编译的字节码、没有 `debug` 库——前两样能让虚拟机崩掉，而虚拟机一崩整个进程就没了；
  `os.exit` 改成报错。

**出错的插件**（加载失败，或哪次回调报了错）被停用，原因记在插件目录的 `.state/<id>.json`。
设置面板的「插件」页把它显示成「开关关着 + 一行红字」，点开能看完整的报错和调用栈；重新打开开关就是再试一次。
开关写在配置文件的 `[plugins] disabled = [...]` 里，改了即时生效，不用重启。

不开面板也能调试（`cargo build --release` 之后，工具在 `target/release/antdock-plugin`）：

```sh
antdock-plugin list              # 找到了哪些插件、开关状态、上次出错的原因
antdock-plugin query "1+2"       # 直接问启动器插件，打出它们交回的东西（不管开关和出错记录）
antdock-plugin run "1+2"         # 和启动器走同一条路，打出面板上会出现的行（会记出错记录）
```

> 目前启动器插件和 Dock 小部件会运行；`kind = "switcher"`（改切换器行为）还没有宿主，先不让它加载。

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

需要 Rust 1.85+（edition 2024）、C 编译器（内嵌的 Lua 要编译）与 Wayland 客户端开发库（wayland、libxkbcommon 等；Arch/Manjaro 开箱可用）。

## 运行

```sh
./start-dock.sh              # 启动（放进 app-antdock-<pid>.scope，SSH 里也可以）
./start-dock.sh --install    # 安装 portal 身份、应用图标与自启动项
./start-dock.sh --autostart  # 登录自启动用（不等、不报告）
```

配置文件：`~/.config/antdock/config.toml`（环境变量 `ANTDOCK_CONFIG` 可覆盖路径）。

日志默认 info 级（都在 `antdock.log`）；排查问题时用 `RUST_LOG` 调大，如
`RUST_LOG=trace ./start-dock.sh`（`antdock=debug` 只调本项目、`kwin` 轮询这类高频细节在 debug/trace 级）。

## 代码结构

| 路径 | 内容 |
| --- | --- |
| `src/lib.rs` | 共享库：应用索引（`apps`）、配置（`config`）、启动（`launch`）、插件系统（`plugin`）、剪贴板（`clipboard`）、KWin 脚本（`kwinscript`）、面板单实例（`instance`）、样式 tokens（`style`）等 |
| `src/plugin/` | 插件系统：发现与清单、Lua 引擎与防失控的闸（`lua`）、每插件一线程的宿主（`Hub`）、启动器那头的状态（`panel`）、小部件的绘制语言（`widget`） |
| `src/widgets.rs` | Dock 这头的小部件宿主：槽位、重画周期、画到 iced canvas |
| `plugins/` | 自带的示例插件（计算器、网页搜索、时钟） |
| `src/main.rs` | Dock 进程（多窗口 layer 表面：dock 条、右键菜单、自动隐藏热区） |
| `src/bin/launcher.rs` | 启动器面板 |
| `src/bin/switcher/` | 窗口切换器（含 Alt+Tab 循环） |
| `src/bin/antdock-config.rs` | 设置面板 |
| `src/bin/antdock-plugin.rs` | 命令行工具：不开面板查看、调试插件 |
| `src/bin/actseq.rs` | 面板退出后再激活窗口（Hyprland 跨桌面激活） |
| `src/bin/kwinact.rs` | Dock 点击激活窗口（KDE） |
| `src/bin/poc_*.rs`、`margin_probe.rs` | PoC 与调试用参考程序 |

## 路线图

- Lua 插件系统：运行时、启动器插件与 Dock 小部件已可用；切换器行为的宿主还没做
- 小部件的拖文件进垃圾桶要 Wayland 拖放（iced 栈还没有 data-device 支持）
