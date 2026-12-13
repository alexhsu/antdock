//! antdock-plugin：不开面板就能看插件系统的命令行工具（调试插件、写插件时用）。
//!
//!   antdock-plugin list                   找到了哪些插件、开关状态、上次出错的原因
//!   antdock-plugin query <文字> [插件 id]   问启动器插件，把交回的结果打出来
//!   antdock-plugin run <文字>               和启动器走同一条路，打出面板上会出现的行
//!
//! query 不管开关和出错记录（要试的就是那个出错的插件），也不往出错记录里写。
//! run 和启动器一样读开关、读出错记录：出了错的插件一样被停用、记进出错记录（会写
//! 插件目录下的 `.state/`）。两个都不开面板、不连合成器。

use std::collections::HashSet;
use std::time::{Duration, Instant};

use antdock::config::Config;
use antdock::plugin::panel::Item;
use antdock::plugin::{self, Event, Hub, Kind, Plugin, Request};

const USAGE: &str = "用法：antdock-plugin list | antdock-plugin query <文字> [插件 id] | antdock-plugin run <文字>";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("list") => list(),
        Some("query") if args.len() >= 2 => query(&args[1], args.get(2)),
        Some("run") if args.len() >= 2 => run(&args[1]),
        Some(other) => {
            eprintln!("不认识的命令：{other}\n{USAGE}");
            2
        }
        None => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

fn list() -> i32 {
    let plugins = plugin::discover();
    let disabled = Config::load().plugins.disabled;
    let root = plugin::user_dir();
    println!("插件目录：{}", root.display());
    if let Some(dir) = plugin::builtin_dir() {
        println!("自带插件：{}", dir.display());
    }
    if plugins.is_empty() {
        println!("（没有找到插件）");
        return 0;
    }
    for p in &plugins {
        let Some(m) = &p.manifest else {
            println!("{:<14} {:<14} 用不了：{}", p.id, p.name(), p.error.as_deref().unwrap_or(""));
            continue;
        };
        let mut state = if p.is_enabled(&disabled) { String::from("开") } else { String::from("关") };
        if p.builtin {
            state.push_str("  自带");
        }
        if let Some(k) = &m.keyword {
            state.push_str(&format!("  关键词 {k}"));
        }
        if let Some(detail) = plugin::failure(&root, &p.id) {
            state.push_str(&format!("  上次出错：{}", detail.lines().next().unwrap_or("")));
        }
        println!("{:<14} {:<14} {:<8} {:<12} {}", p.id, p.name(), m.version, m.kind.label(), state);
    }
    0
}

fn query(text: &str, only: Option<&String>) -> i32 {
    let found = plugin::discover();
    let launcher: Vec<&Plugin> =
        found.iter().filter(|p| p.manifest.as_ref().is_some_and(|m| m.kind == Kind::Launcher)).collect();
    if launcher.is_empty() {
        println!("没有启动器插件");
        return 0;
    }
    let asked: Vec<(&str, &str)> = match only {
        Some(id) => match launcher.iter().find(|p| p.id == *id) {
            Some(p) => vec![(p.id.as_str(), text)],
            None => {
                eprintln!("没有叫 {id} 的启动器插件");
                return 2;
            }
        },
        None => plugin::route(&launcher, text),
    };
    let asked_ids: HashSet<&str> = asked.iter().map(|(id, _)| *id).collect();

    // 全部加载（加载出错的一并报出来），但只问该问的
    let mut hub = Hub::start(&launcher, None);
    for (id, text) in &asked {
        hub.send(id, Request::Query { seq: 1, text: text.to_string() });
    }
    let deadline = Instant::now() + plugin::REPLY_TIMEOUT + Duration::from_secs(2);
    // 有过答复的插件（加载成功 / 出错），和被问的里面已经答了的
    let mut seen = HashSet::new();
    let mut answered = HashSet::new();
    let mut failed = 0;
    while (seen.len() < launcher.len() || answered.len() < asked_ids.len()) && Instant::now() < deadline {
        for event in hub.drain(Instant::now()) {
            seen.insert(match &event {
                Event::Loaded { plugin, .. }
                | Event::Results { plugin, .. }
                | Event::Activated { plugin, .. }
                | Event::Frame { plugin, .. }
                | Event::Failed { plugin, .. } => plugin.clone(),
            });
            match event {
                Event::Loaded { plugin, result: Ok(()) } => {
                    // 这次的查询没问它：报一声就完了
                    if !asked_ids.contains(plugin.as_str()) {
                        println!("{plugin} {}: 已加载", name_of(&launcher, &plugin));
                    }
                }
                Event::Loaded { plugin, result: Err(detail) } => {
                    failed += 1;
                    answered.insert(plugin.clone());
                    println!("✗ {plugin} {}: 加载失败：{detail}", name_of(&launcher, &plugin));
                }
                Event::Failed { plugin, detail } => {
                    failed += 1;
                    answered.insert(plugin.clone());
                    println!("✗ {plugin} {}：{detail}", name_of(&launcher, &plugin));
                }
                Event::Results { plugin, results, .. } => {
                    answered.insert(plugin.clone());
                    let asked_many = asked_ids.len() > 1;
                    println!("{} {}{}", plugin, name_of(&launcher, &plugin), if asked_many { "：" } else { "" });
                    show(&plugin, &results);
                }
                Event::Activated { .. } => {}
                // 小部件的画面：调试工具只管启动器查询，不需要它
                Event::Frame { .. } => {}
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for p in &launcher {
        if seen.insert(p.id.clone()) {
            failed += 1;
            println!("✗ {} {}: 超时，没有答复", p.id, p.name());
        }
    }
    if failed == 0 {
        0
    } else {
        1
    }
}

/// 和启动器走同一条路：读配置里的开关和出错记录，该跑的插件加载起来、问它们，把面板上
/// 会出现的行按顺序打出来（应用不列：这里没有应用索引）。出了错的插件和启动器一样被停用、
/// 记进出错记录——所以这个命令会写插件目录下的 `.state/`
fn run(text: &str) -> i32 {
    let mut panel = plugin::panel::Panel::new();
    // 等加载（加载在各插件自己的线程上）
    let limit = Instant::now() + plugin::REPLY_TIMEOUT + Duration::from_secs(2);
    while panel.pending() > 0 && Instant::now() < limit {
        panel.drain(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    let running: Vec<String> = panel.running().iter().map(|id| panel.name_of(id).to_string()).collect();
    let running = if running.is_empty() { String::from("（没有）") } else { running.join("、") };
    println!("在跑的插件：{running}");
    panel.ask(text);
    // 等答复：插件都闲下来了就是答完了
    let deadline = Instant::now() + plugin::REPLY_TIMEOUT + Duration::from_secs(1);
    while panel.waiting() > 0 && Instant::now() < deadline {
        for decision in panel.drain(Instant::now()) {
            let stays = if decision.close { "关掉面板" } else { "面板留着" };
            println!("   {} 说：{stays}", panel.name_of(&decision.plugin));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let items = panel.items(&[]);
    if items.is_empty() {
        println!("（面板上没有插件给的行）");
    }
    for (i, item) in items.iter().enumerate() {
        match item {
            Item::Answer { plugin, answer } => {
                let copy = answer.copy.as_deref().map_or(String::new(), |c| format!("    （回车复制 {c}）"));
                println!("   {}. 答案  {}{copy}    ← {}", i + 1, answer.text, panel.name_of(plugin));
            }
            Item::Row { plugin, row } => {
                let subtitle = row.subtitle.as_deref().map_or(String::new(), |s| format!("  —  {s}"));
                println!("   {}. {}{subtitle}    ← {}", i + 1, row.title, panel.name_of(plugin));
            }
            Item::App(_) => println!("   {}. 应用", i + 1),
        }
    }
    0
}

/// 插件的显示名（找得到的话）
fn name_of<'a>(launcher: &[&'a Plugin], id: &'a str) -> &'a str {
    launcher.iter().find(|p| p.id == id).map_or(id, |p| p.name())
}

fn show(plugin: &str, results: &antdock::plugin::Results) {
    if let Some(answer) = &results.answer {
        println!("   答案  {}{}", answer.text, answer.copy.as_deref().map_or(String::new(), |c| format!("    （回车复制 {c}）")));
    }
    for row in &results.rows {
        println!("   {}  {}", row.id, row.title);
        if let Some(subtitle) = &row.subtitle {
            println!("        {subtitle}");
        }
        match &row.icon {
            Some(antdock::plugin::Icon::Text(t)) => println!("        图标：文字「{t}」"),
            Some(antdock::plugin::Icon::Theme(n)) => println!("        图标：主题图标 {n}"),
            Some(antdock::plugin::Icon::File(p)) => println!("        图标：文件 {}", p.display()),
            None => {}
        }
        if let Some(command) = &row.command {
            println!("        回车执行：{command}");
        } else {
            println!("        回车：回调 {plugin} 的 activate");
        }
    }
    if results.answer.is_none() && results.rows.is_empty() {
        println!("   （没有结果）");
    }
}
