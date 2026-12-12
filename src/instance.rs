//! 进程单实例：同一个面板同时只存在一份，再呼出一次就是关掉已有的那份。
//!
//! 面板进程可能由不同的一方拉起（Dock 的按钮、系统设置里的命令快捷键），是谁拉起的不重要：
//! 面板自己判断是该显示，还是已有的一份在运行、把它关掉然后退出。
//! 设置面板（antdock-config）和窗口切换器（switcher）共用。

use std::path::{Path, PathBuf};

/// 登记单实例。返回 true 表示没有别的实例在运行，调用方接着显示面板；
/// false 表示已有的实例被关掉了，调用方应当直接退出
pub fn claim(name: &str) -> bool {
    let path = pidfile(name);
    if let Some(pid) = registered(&path) {
        if is_same_program(pid) {
            unsafe { libc::kill(pid, libc::SIGTERM); }
            return false;
        }
    }
    let _ = std::fs::write(path, std::process::id().to_string());
    true
}

/// pid 文件里登记的 pid；文件不存在或内容不是数字时返回 None
fn registered(path: &Path) -> Option<i32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// pid 指向的进程是不是本程序。
///
/// pid 会被系统复用：上一份实例退出后来不及删的 pid 文件，可能指到别的进程上，
/// 所以不能只看进程在不在，要比对可执行文件
fn is_same_program(pid: i32) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|other| other == exe)
}

/// pid 文件放在 $XDG_RUNTIME_DIR 下（仅本用户可写）；没设置时退到临时目录
fn pidfile(name: &str) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(format!("{name}.pid")))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("{name}.pid")))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::{claim, is_same_program, pidfile};

    const TEST_NAME: &str = "antdock-instance-test";
    /// 子进程要跑的那个测试。`--exact` 要全名：这里曾写成 `tests::helper_sleep`，子进程里
    /// 一个测试都没跑、起来就退出，整个测试全靠换映像那一线的巧合才通过（见 wait_for_new_exe）
    const CHILD_TEST: &str = "instance::tests::helper_sleep";
    /// 子进程开跑后在 stdout 上报的那一行
    const CHILD_READY: &str = "antdock-instance-test-child-ready";

    /// 子进程入口：只有带着环境变量启动时才真的睡，等主测试来关它
    #[test]
    fn helper_sleep() {
        if std::env::var_os("ANTDOCK_INSTANCE_TEST_CHILD").is_some() {
            println!("{CHILD_READY}");
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn only_the_same_executable_counts_as_an_existing_instance() {
        // 自己当然是同一个程序
        assert!(is_same_program(std::process::id() as i32));
        // pid 1 是系统的进程（或者读不到它的可执行文件），不是本程序
        assert!(!is_same_program(1));
    }

    /// 等到 /proc/<pid>/exe 能读、而且不再是 `old`（最多等几秒）。
    ///
    /// spawn 刚返回时子进程可能还在换映像的半路上：这一项要么还指着父进程的程序，要么
    /// 读不到（mjr 上实测 3000 次里 555 次仍是父程序、109 次读不到）。这时拿它去比
    /// 可执行文件得不到结论。程序里不受影响——claim 在 spawn 任何东西之前就调用了
    fn wait_for_new_exe(pid: u32, old: &Path) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
                if exe != old {
                    return;
                }
            }
            assert!(std::time::Instant::now() < deadline, "进程 {pid} 迟迟换不完映像");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn claim_closes_a_running_copy_of_the_same_program_and_nobody_else() {
        // 拿本测试程序的一个副本充当「已经在运行的那一份面板」
        let mut existing = Command::new(std::env::current_exe().unwrap())
            .args([CHILD_TEST, "--exact", "--nocapture"])
            .env("ANTDOCK_INSTANCE_TEST_CHILD", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // 等它报了「开跑」再往下（见 wait_for_new_exe）：没换完映像时 /proc/<pid>/exe 读不到，
        // 会被当成不相干的进程
        let mut lines = BufReader::new(existing.stdout.take().unwrap()).lines();
        let ready = lines.filter_map(Result::ok).find(|line| line.trim() == CHILD_READY);
        assert_eq!(ready.as_deref(), Some(CHILD_READY), "子进程没有开跑");
        std::fs::write(pidfile(TEST_NAME), existing.id().to_string()).unwrap();
        assert!(!claim(TEST_NAME), "已有实例在运行时不该再显示一份");
        let status = existing.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM), "已有的实例应被结束：{status}");

        // pid 被别的程序复用：不是本程序，不能关，照常显示
        let mut other = Command::new("sleep").arg("30").spawn().unwrap();
        wait_for_new_exe(other.id(), &std::env::current_exe().unwrap());
        std::fs::write(pidfile(TEST_NAME), other.id().to_string()).unwrap();
        assert!(claim(TEST_NAME), "pid 指向别的程序时不该当成已有实例");
        assert!(other.try_wait().unwrap().is_none(), "别的程序不能被误杀");
        other.kill().unwrap();
        let _ = other.wait();

        // 残留的 pid 文件：上一份实例早已退出，不该挡住新的
        let mut gone = Command::new("true").spawn().unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        std::fs::write(pidfile(TEST_NAME), gone_pid.to_string()).unwrap();
        assert!(claim(TEST_NAME), "残留的 pid 文件不该挡住新的实例");
        let _ = std::fs::remove_file(pidfile(TEST_NAME));
    }

    #[test]
    fn pidfile_name_follows_the_panel() {
        let path = std::env::temp_dir().join("antdock-config.pid");
        let actual = pidfile("antdock-config");
        assert_eq!(actual.file_name(), path.file_name());
    }
}
