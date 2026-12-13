//! 把文字放进系统剪贴板。
//!
//! Wayland 的剪贴板要有一个活着的进程来提供内容，而 iced 这一套（iced_exwlshell）没有接
//! 数据设备协议，所以先借系统里的工具：wl-copy（Wayland 原生），没有就退到 XWayland 的
//! xclip / xsel。三个都没有就报错，由调用方把原因告诉用户。

use std::io::Write;
use std::process::{Command, Stdio};

/// 候选的工具，按先后试：(程序, 参数)
const TOOLS: &[(&str, &[&str])] =
    &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])];

pub fn copy(text: &str) -> Result<(), String> {
    let mut missing = Vec::new();
    for &(program, args) in TOOLS {
        let spawned = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(program);
                continue;
            }
            Err(e) => return Err(format!("起不了 {program}：{e}")),
        };
        // 这些工具读完标准输入就一直留着提供剪贴板内容（wl-copy 是 fork 出一个留在后台、自己先退；
        // xclip / xsel 自己留在前台），直到有别的东西来接手。它们退出前都是本进程的子进程，
        // 得有人收尾——不然常驻的启动器每复制一次就多一个僵尸进程
        let written = child.stdin.take().map_or(Err(String::from("拿不到它的标准输入")), |mut stdin| {
            stdin.write_all(text.as_bytes()).map_err(|e| e.to_string())
        });
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return match written {
            Ok(()) => Ok(()),
            Err(e) => Err(format!("{program} 没有收下内容：{e}")),
        };
    }
    Err(format!("系统里没有 {}，没法复制", missing.join(" / ")))
}
