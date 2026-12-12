#!/bin/bash
# antdock 启动器：把 Dock 放进带身份的 systemd scope 里运行。
#
# 身份：portal 快捷键服务靠进程所在的单元名解析应用（app-antdock-<数字>.scope → antdock），
# 再要求已安装同名的 antdock.desktop。所以 Dock 不能直接执行，必须经这里启动。
#
# 用法：
#   start-dock.sh              启动（SSH 里也可以），等几秒后报告状态
#   start-dock.sh --autostart  登录自启动用：不等、不报告，输出都在 antdock.log
#   start-dock.sh --install    装进当前用户：portal 身份（antdock.desktop）、XDG 自启动项、应用图标。
#                              KDE 会跑 XDG 自启动项；Hyprland 不跑，要在 hyprland.lua 里
#                              加一行 hl.exec_cmd("<本脚本路径> --autostart")
set -u

DIR=$(cd "$(dirname "$(readlink -f "$0")")" && pwd)
# release 优先：debug 二进制一个 600 多 MB，辅助进程（launcher/switcher）每次呼出
# 都要重新加载，弹出明显偏慢；没构建过 release 就退回 debug
BIN="$DIR/target/release/antdock"
[ -x "$BIN" ] || BIN="$DIR/target/debug/antdock"
LOG="$DIR/antdock.log"
# 每次启动都用一个新名字：旧 scope 里可能还留着从启动器、Dock 启动的应用。
# portal 只认 app-antdock-<数字> 这一段，数字不影响身份
UNIT="app-antdock-$$.scope"
# Dock 连接桌面要用的会话变量。HYPRLAND_INSTANCE_SIGNATURE：Dock 里会 spawn hyprctl
# 补认不报类名的窗口（见 hyprwin），hyprctl 靠它找到合成器
VARS='^(XDG_CURRENT_DESKTOP|KDE_FULL_SESSION|WAYLAND_DISPLAY|XDG_RUNTIME_DIR|DBUS_SESSION_BUS_ADDRESS|HYPRLAND_INSTANCE_SIGNATURE)='

# 输出 Dock 需要的「变量=值」行。在桌面里执行（包括登录自启动）时自己就带着会话环境，直接用；
# SSH 里没有，从会话进程（KDE: plasmashell / Hyprland: hyprpaper）的环境里取
session_env() {
  local env p pid
  env=/proc/$$/environ
  if [ -z "${WAYLAND_DISPLAY:-}" ]; then
    env=""
    for p in plasmashell hyprpaper; do
      for pid in $(pgrep -u "$(id -u)" -x "$p"); do
        if tr '\0' '\n' < "/proc/$pid/environ" | grep -q '^WAYLAND_DISPLAY='; then
          env=/proc/$pid/environ
          break 2
        fi
      done
    done
  fi
  [ -n "$env" ] && tr '\0' '\n' < "$env" | grep -E "$VARS" | grep -v '=$'
}

# 应用图标的名字：desktop 文件里的 Icon=、图标主题里的文件名都用它
ICON=antdock

# 拷一个图标文件。源文件不存在、或和目标内容一样时什么都不做（返回 1）——内容没变就不动它，
# 免得每次 --install 都让正在运行的程序重读图标
copy_icon() {
  [ -f "$1" ] || return 1
  [ -f "$2" ] && cmp -s "$1" "$2" && return 1
  mkdir -p "$(dirname "$2")"
  cp "$1" "$2"
}

# 把应用图标装进当前用户的 hicolor 主题：design/gen/icon.py 生成的文件在 design/icon/，
# 各尺寸的 PNG 放进 <尺寸>x<尺寸>/apps，矢量图放进 scalable/apps（1024 不装：hicolor 没这一档）。
# 不往用户目录里写 index.theme：目录表以系统那份为准，这里一有 index.theme 就把它整个盖掉了
install_icon() {
  local src="$DIR/design/icon" theme="$HOME/.local/share/icons/hicolor" size changed=0
  if [ ! -f "$src/$ICON.svg" ]; then
    echo "警告：没有 $src/$ICON.svg，图标没有安装（任务栏、系统设置里会显示成占位图）" >&2
    return
  fi
  copy_icon "$src/$ICON.svg" "$theme/scalable/apps/$ICON.svg" && changed=1
  for size in 16 22 24 32 48 64 128 256 512; do
    copy_icon "$src/$ICON-$size.png" "$theme/${size}x${size}/apps/$ICON.png" && changed=1
  done
  # 有文件变了就动一下主题目录的修改时间：拿着旧图标的程序（GTK 的 icon-theme.cache 等）据此重读
  [ "$changed" = 1 ] && touch "$theme"
  ICON_DIR=$theme
}

install() {
  local apps="$HOME/.local/share/applications" autostart="$HOME/.config/autostart"
  mkdir -p "$apps" "$autostart"
  # 文件名就是应用 id（portal 从 scope 名 app-antdock-<数字> 解析出 antdock），不能改；
  # 系统设置里显示的名字取自 Name。
  # StartupWMClass 是设置面板的窗口类名：和文件名对不上，任务栏靠它把窗口对回这个 desktop
  # 文件取图标，antdock 自己的窗口查找表也认它（见 apps::WinIcons）
  cat > "$apps/antdock.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=antdock
Comment=Dock、启动器与窗口切换器
Exec="$DIR/start-dock.sh"
TryExec=$DIR/start-dock.sh
Icon=$ICON
NoDisplay=true
StartupWMClass=antdock-config
EOF
  cat > "$autostart/antdock.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=antdock
Comment=Dock、启动器与窗口切换器
Exec="$DIR/start-dock.sh" --autostart
TryExec=$DIR/start-dock.sh
Icon=$ICON
EOF
  if command -v desktop-file-validate >/dev/null; then
    desktop-file-validate "$apps/antdock.desktop" "$autostart/antdock.desktop"
  fi
  ICON_DIR=""
  install_icon
  command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1
  # 让自启动生成器现在就生成对应的单元（下次登录也会生成）
  systemctl --user daemon-reload
  local done="$apps/antdock.desktop、$autostart/antdock.desktop"
  [ -n "$ICON_DIR" ] && done="$done、图标 → $ICON_DIR"
  echo "已安装：$done"
}

case "${1:-}" in
  --install) install; exit $? ;;
  --autostart) quiet=1 ;;
  "") quiet=0 ;;
  *) echo "用法：$0 [--autostart | --install]" >&2; exit 2 ;;
esac

mapfile -t ENVARGS < <(session_env)
if [ "${#ENVARGS[@]}" -eq 0 ]; then
  echo "错误：找不到会话环境（WAYLAND_DISPLAY），合成器未运行？" >&2
  exit 1
fi

# 只结束 antdock 自己的进程（Dock 和它的辅助进程），不停旧的 scope：从启动器、Dock 启动的
# 应用也住在那个 scope 里，停掉 scope 会把它们一起关掉。旧 scope 等里面的进程都退出后自己消失。
# release / debug 两个目录都按路径清：换构建档位后，旧档位的 dock 和辅助进程也得杀掉
BIN_RE=${BIN//./\\.}
DIR_RE=${DIR//./\\.}
OWN="^(${BIN_RE}|${DIR_RE}/target/(release|debug)/(antdock|launcher|switcher|actseq|antdock-config))( |\$)"
pkill -TERM -f "$OWN" 2>/dev/null
for _ in 1 2 3 4 5 6 7 8 9 10; do pgrep -f "$OWN" >/dev/null || break; sleep 0.1; done
pkill -KILL -f "$OWN" 2>/dev/null

systemd-run --user --scope -u "$UNIT" env "${ENVARGS[@]}" "$BIN" > "$LOG" 2>&1 &
[ "$quiet" = 1 ] && exit 0

sleep 4
if systemctl --user is-active "$UNIT" >/dev/null; then
  echo "antdock 运行中"; grep "后端 =" "$LOG" | tail -1
else
  echo "启动失败："; tail -6 "$LOG"
fi
