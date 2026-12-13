//! 启动桌面应用：先派生进程，再让用户级的 systemd 把它挪进一个独一份的临时 scope。
//! 做法和 KDE 自己的启动器（KIO，按 scope 启动应用的模式）一致。
//!
//! 为什么不只派生：直接派生的应用和 antdock 同住一个 scope——portal 快捷键服务按单元名
//! 认应用，会把它当成 antdock；那个 scope 被停掉时它也跟着退出。
//!
//! 挪 scope 是尽力而为：systemd 不可达、单元名不被接受时，应用照常启动，只是留在 antdock
//! 所在的单元里（即原先的行为），不会因此启动失败。

use std::io;
use std::process::{Child, Command};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use zbus::proxy;
use zbus::{Array, OwnedObjectPath, OwnedVariant, Variant};

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait SystemdManager {
    /// `mode` 传 "fail"：同名单元已经存在时直接报错，不去动已有的那个
    fn start_transient_unit(
        &self,
        name: &str,
        mode: &str,
        properties: Vec<(String, OwnedVariant)>,
        aux: Vec<(String, Vec<(String, OwnedVariant)>)>,
    ) -> zbus::Result<OwnedObjectPath>;
}

/// 等 systemd 的时间上限（回包加上实际的挪动）；超时就不再等，应用照常留在原来的单元里
const START_TIMEOUT: Duration = Duration::from_millis(300);

/// 应用的 scope 名：`app-<desktop id>-<pid>.scope`。
/// portal 前端从 `app-` 开头的单元名里解析出应用 id，所以 desktop id 原样保留；
/// systemd 的单元名只接受字母、数字和 `. - _`，其余的字节写成 `\xxh`
pub fn scope_name(app_id: &str, pid: u32) -> String {
    let mut name = String::from("app-");
    for &byte in app_id.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_' => name.push(byte as char),
            _ => name.push_str(&format!("\\x{byte:02x}")),
        }
    }
    // 名字不能以 "-" 结尾，所以 id 为空时补一个占位
    if name.ends_with('-') {
        name.push_str("app");
    }
    name.push_str(&format!("-{pid}.scope"));
    name
}

/// 启动 `exec`（desktop 文件的 Exec 命令行），并尽量让它住进自己的 scope。
/// 只有应用本身没能启动才返回 Err；没挪进 scope 不算失败，原因写到 stderr。
/// 最多阻塞 `START_TIMEOUT`
pub fn spawn(app_id: &str, exec: &str) -> io::Result<Child> {
    let child = Command::new("sh").arg("-c").arg(exec).spawn()?;
    let pid = child.id();
    // 挪 scope 放到独立线程里做：那里没有异步运行时，可以临时建一个。在调用方所在的线程上
    // 建运行时，碰上调用方自己就在运行时里（iced 的界面线程）会直接 panic
    let target = app_id.to_string();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(move_into_scope(&target, pid));
    });
    let outcome = rx.recv_timeout(START_TIMEOUT + Duration::from_secs(1));
    match outcome {
        Ok(Ok(name)) => tracing::info!("launch: {app_id} 在 {name} 里运行"),
        Ok(Err(e)) => tracing::warn!("launch: {app_id} 没能放进自己的 scope，留在当前单元里：{e}"),
        Err(_) => tracing::warn!("launch: {app_id} 没能放进自己的 scope，留在当前单元里：等 systemd 超时"),
    }
    Ok(child)
}

/// 请用户级 systemd 新建一个 scope，并把 `pid` 挪进去。
///
/// systemd 的回包只表示请求收下了，挪动是随后才做的，所以这里等到 `/proc/<pid>/cgroup`
/// 真的变了才算成功。挪动之前应用已经在跑：`sh -c` 遇到单条命令会直接 exec 成应用本身，
/// 所以这段时间里只有这一个进程；Exec 里带多条命令时，先派生出来的子进程会留在原来的单元里
fn move_into_scope(app_id: &str, pid: u32) -> Result<String, String> {
    let name = scope_name(app_id, pid);
    let deadline = Instant::now() + START_TIMEOUT;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        tokio::time::timeout(START_TIMEOUT, async {
            let conn = zbus::connection::Builder::session().build().await.map_err(|e| e.to_string())?;
            let manager = SystemdManagerProxy::new(&conn).await.map_err(|e| e.to_string())?;
            let property = |value: Variant<'_>| OwnedVariant::try_from(value).map_err(|e| e.to_string());
            // PIDs 要的是 32 位数组（au）；用变体去装会变成 av，systemd 会拒收
            let properties = vec![
                ("PIDs".to_string(), property(Variant::Array(Array::from(vec![pid])))?),
                ("Slice".to_string(), property(Variant::from("app.slice"))?),
                ("Description".to_string(), property(Variant::from(app_id))?),
            ];
            manager
                .start_transient_unit(&name, "fail", properties, Vec::new())
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(())
        })
        .await
        .map_err(|_| "等 systemd 回包超时".to_string())?
    })?;

    let cgroup_file = format!("/proc/{pid}/cgroup");
    loop {
        match std::fs::read_to_string(&cgroup_file) {
            Err(_) => return Err("进程在挪进 scope 之前就退出了".into()),
            Ok(cgroup) if cgroup.contains(&name) => return Ok(name),
            Ok(_) => {}
        }
        if Instant::now() >= deadline {
            return Err(format!("systemd 没有把进程挪进 {name}"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(test)]
mod tests {
    use super::{scope_name, spawn};

    #[test]
    fn the_scope_is_named_after_the_desktop_file_and_the_process() {
        assert_eq!(scope_name("org.kde.dolphin", 4242), "app-org.kde.dolphin-4242.scope");
        assert_eq!(scope_name("firefox", 7), "app-firefox-7.scope");
    }

    #[test]
    fn bytes_that_systemd_does_not_allow_in_unit_names_are_escaped() {
        assert_eq!(scope_name("Clash Verge+", 7), r"app-Clash\x20Verge\x2b-7.scope");
        assert_eq!(
            scope_name("系统设置", 7),
            r"app-\xe7\xb3\xbb\xe7\xbb\x9f\xe8\xae\xbe\xe7\xbd\xae-7.scope"
        );
        // 没有 desktop id 时也不能拼出以 "-" 结尾的名字
        assert_eq!(scope_name("", 7), "app-app-7.scope");
    }

    /// 需要会话总线和用户级 systemd。挪进 app.slice 下的 scope 要求调用方自己也在
    /// 用户级 systemd 的子树里，所以要先 source 会话环境，再这样跑：
    /// `systemd-run --user --scope --quiet cargo test --offline --lib -- --ignored`
    #[test]
    #[ignore = "needs a session bus and a user systemd manager"]
    fn a_launched_process_ends_up_in_its_own_scope() {
        let mut child = spawn("antdock.launch-test", "sleep 60").expect("the command itself starts");
        let cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", child.id())).expect("cgroup");
        let _ = child.kill();
        let _ = child.wait();
        let own = scope_name("antdock.launch-test", child.id());
        assert!(cgroup.contains(&own), "the process is still in {cgroup}");
    }
}
