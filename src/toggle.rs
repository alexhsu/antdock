//! 常驻面板的控制信号。
//!
//! launcher / switcher 是常驻进程（Dock 启动时拉起一次，弹出不再有每次拉起进程
//! 的 ~1s iced 初始化），Dock 收到快捷键后对它们发信号，面板自己决定做什么：
//!
//! - `SIGUSR1` → `b't'`：切换显示/隐藏（launcher 的呼出，Super/Meta+Tab 的开关）
//! - `SIGRTMIN+2` → `b'a'`：Alt+Tab 按下——隐藏则显示（初始指向焦点窗口的下一个），
//!   可见则指向循环的下一条
//! - `SIGRTMIN+3` → `b'c'`：Alt+Tab 松开——可见则激活指向的窗口并隐藏
//!
//! advance / commit 走实时信号：普通信号在待决时会被内核合并（同一次 Tick 排水里
//! 的两次连按可能只剩一次），实时信号逐个排队，按几次就到几次。SIGRTMIN、SIGRTMIN+1
//! 被 NPTL 内部占用，应用从 +2 起（signal(7)）。
//!
//! 信号是异步的，处理函数里只能做 async-signal-safe 的事：经典的 self-pipe 方案——
//! 处理函数往管道写一个字节，看门狗线程阻塞读管道，转成 mpsc 供 iced 订阅轮询。

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

/// 可放进 iced 订阅的接收端包装：`Subscription::run_with` 要求 data 实现 `Hash`，
/// 这里按 Arc 的指针地址判等（同一份接收端 = 同一个订阅）。每个字节 = 一条控制指令
#[derive(Clone)]
pub struct ToggleRx(pub Arc<Mutex<Receiver<u8>>>);

impl PartialEq for ToggleRx {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ToggleRx {}
impl std::hash::Hash for ToggleRx {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

/// advance / commit 用的实时信号：SIGRTMIN+2 / +3（NPTL 内部占掉 SIGRTMIN、+1，
/// 应用从 +2 起，signal(7)）。**发送端**每次直接算 SIGRTMIN()——信号编号是进程无关的
/// 常数，dock 进程没装过监听器也得能发；**接收端**的处理函数不能调可能不
/// async-signal-safe 的东西，所以装监听器时把编号定死进静态量给它读
const SIG_A_OFF: i32 = 2;
const SIG_C_OFF: i32 = 3;

static SIG_A: AtomicI32 = AtomicI32::new(-1);
static SIG_C: AtomicI32 = AtomicI32::new(-1);

/// 管道的写端，信号处理函数里用（处理函数不能捕获环境，只能走静态量）
static PIPE_W: AtomicI32 = AtomicI32::new(-1);

/// 信号 → 管道字节。拆成纯函数是为了能直接测
fn byte_for(sig: i32, sig_a: i32, sig_c: i32) -> u8 {
    if sig == libc::SIGUSR1 {
        b't'
    } else if sig == sig_a {
        b'a'
    } else if sig == sig_c {
        b'c'
    } else {
        // 没登记过的信号不该到这儿，退回开关语义
        b't'
    }
}

extern "C" fn on_signal(sig: i32) {
    let byte = byte_for(sig, SIG_A.load(Ordering::Relaxed), SIG_C.load(Ordering::Relaxed));
    let fd = PIPE_W.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [byte];
        // write(2) 是 async-signal-safe 的；一次信号一个字节，多来的信号在管道里排队
        unsafe {
            libc::write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

/// 安装信号处理并起看门狗线程，返回接收端（每个收到的字节 = 一条控制指令，顺序不乱）。
/// 必须在面板 main() 的最前面调用：装上之前来的信号按默认行为处理（除 SIGWINCH 类
/// 默认忽略的之外都会杀掉进程）
pub fn install_listener() -> Receiver<u8> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        // 管道建不出来（几乎不可能）：退化为永不触发的接收端，面板还能靠进程内
        // 其它途径工作，只是收不到呼出信号
        let (_tx, rx) = mpsc::channel();
        return rx;
    }
    PIPE_W.store(fds[1], Ordering::Relaxed);
    let sig_a = libc::SIGRTMIN() + SIG_A_OFF;
    let sig_c = libc::SIGRTMIN() + SIG_C_OFF;
    SIG_A.store(sig_a, Ordering::Relaxed);
    SIG_C.store(sig_c, Ordering::Relaxed);
    unsafe {
        libc::signal(libc::SIGUSR1, on_signal as libc::sighandler_t);
        libc::signal(sig_a, on_signal as libc::sighandler_t);
        libc::signal(sig_c, on_signal as libc::sighandler_t);
    }
    let (tx, rx) = mpsc::channel();
    let read_fd = fds[0];
    std::thread::Builder::new()
        .name("toggle-signal".into())
        .spawn(move || {
            let mut buf = [0u8; 64];
            loop {
                let n = unsafe { libc::read(read_fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                for byte in &buf[..n as usize] {
                    if tx.send(*byte).is_err() {
                        return;
                    }
                }
            }
        })
        .expect("toggle 信号线程启动失败");
    rx
}

/// 对常驻面板发的控制指令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelSig {
    /// 切换显示/隐藏（`SIGUSR1`）
    Toggle,
    /// Alt+Tab 按下：隐藏则显示，可见则指向循环的下一条（实时信号，不合并）
    Advance,
    /// Alt+Tab 松开：可见则激活指向的窗口并隐藏（实时信号，不合并）
    Commit,
}

/// 通知常驻面板做一件事。面板还没装处理函数（刚拉起的空档）时实时信号按默认行为
/// 杀进程——和旧版 SIGUSR1 同一个窗口期，靠「拉起之后才发」的使用约定避开
pub fn notify(pid: u32, sig: PanelSig) {
    // 编号是平台常数，发送端（dock）自己没装过监听器也算得出来；2026-12-11 的教训：
    // 曾从 SIG_A/SIG_C 静态量里读，而那两个量只在面板进程里初始化，dock 进程里
    // 永远是 -1，Advance/Commit 全被丢弃（防护挡住了 kill(-1) 广播，但信号发不出去）
    let raw = match sig {
        PanelSig::Toggle => libc::SIGUSR1,
        PanelSig::Advance => libc::SIGRTMIN() + SIG_A_OFF,
        PanelSig::Commit => libc::SIGRTMIN() + SIG_C_OFF,
    };
    unsafe {
        libc::kill(pid as libc::pid_t, raw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_mapping() {
        assert_eq!(byte_for(libc::SIGUSR1, 36, 37), b't');
        assert_eq!(byte_for(36, 36, 37), b'a');
        assert_eq!(byte_for(37, 36, 37), b'c');
    }
}
