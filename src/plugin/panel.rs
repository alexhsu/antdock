//! 启动器那头的插件状态：哪些插件在跑、这一次查询问了谁、各自答了什么、面板上该列哪些行。
//! 不含任何界面类型——启动器只管把它画出来，所以这里可以直接单测。

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use super::{Answer, Event, Hub, Kind, Plugin, Request, Results, Row, Watch, owner, route};
use crate::apps::{self, DesktopApp};
use crate::config::Config;

/// 应用最多列这么多行（插件的结果另算）
const MAX_APPS: usize = 12;

/// 面板上的一行
#[derive(Debug, Clone)]
pub enum Item {
    /// 插件在输入框下面直接给出的答案，排在最前
    Answer { plugin: String, answer: Answer },
    /// 插件交回的一行
    Row { plugin: String, row: Row },
    /// 一个应用
    App(DesktopApp),
}

impl Item {
    /// 选中项记的是它：结果陆续到了，行的位置会变，记着它才对得上还是哪一行
    pub fn key(&self) -> ItemKey {
        match self {
            Item::Answer { plugin, .. } => ItemKey::Answer(plugin.clone()),
            Item::Row { plugin, row } => ItemKey::Row(plugin.clone(), row.id.clone()),
            Item::App(app) => ItemKey::App(app.id.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKey {
    Answer(String),
    Row(String, String),
    App(String),
}

/// 回车之后插件做的决定
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub plugin: String,
    /// 关掉面板
    pub close: bool,
}

/// 一个插件对当前这次查询的答复
struct Found {
    plugin: String,
    results: Results,
}

pub struct Panel {
    /// 发现的插件（包括关着的、出错的：要知道它们叫什么）
    found: Vec<Plugin>,
    hub: Hub,
    watch: Watch,
    /// 当前查询的编号：答复带着它回来，对不上的就是过时的
    seq: u64,
    query: String,
    /// 这次查询问了哪些插件、各问了什么（回车回调时原样带回去）
    asked: Vec<(String, String)>,
    /// 这次查询被哪个关键词插件包了：包了就只列它的结果，不列应用
    owner: Option<String>,
    results: Vec<Found>,
    /// 直接答案，和给出它的插件（几个插件都给答案时，名单里排在前面的优先）
    answer: Option<(String, Answer)>,
    /// 有一个回车在等插件说面板关不关
    activating: bool,
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel {
    /// 发现插件、把它们加载起来（加载本身跑在各自的线程上，这里不等）
    pub fn new() -> Panel {
        let mut panel = Panel::empty();
        panel.sync();
        panel
    }

    fn empty() -> Panel {
        Panel {
            found: Vec::new(),
            hub: Hub::start(&[], None),
            watch: Watch::default(),
            seq: 0,
            query: String::new(),
            asked: Vec::new(),
            owner: None,
            results: Vec::new(),
            answer: None,
            activating: false,
        }
    }

    /// 该跑的插件有没有变化（开关、插件文件、出错记录）：变了就对一遍。返回有没有动过
    pub fn sync(&mut self) -> bool {
        if !self.watch.poll() {
            return false;
        }
        let disabled = Config::load().plugins.disabled;
        self.reconcile(super::discover(), &disabled, &super::user_dir());
        true
    }

    /// 对一遍该跑的插件：新来的加载起来，不该跑的（关掉了、出错了、不是启动器插件、
    /// 被卸载了）停掉，它们的结果也从面板上撤下来
    pub fn reconcile(&mut self, found: Vec<Plugin>, disabled: &[String], root: &Path) {
        // 插件出错了，原因就记在这个目录下（和下面查出错记录的是同一个）
        self.hub.set_root(root);
        let keep: HashSet<String> =
            found.iter().filter(|p| usable(p, disabled, root)).map(|p| p.id.clone()).collect();
        self.found = found;
        let keep = |id: &str| keep.contains(id);
        // 不该跑的都停掉：关掉了、出错了，或者卸载了（名单里已经没有它，下面也不会再有人提它）
        let gone: Vec<String> = self.hub.ids().filter(|id| !keep(id)).map(str::to_string).collect();
        for id in gone {
            self.hub.remove(&id);
        }
        self.results.retain(|f| keep(f.plugin.as_str()));
        if self.answer.as_ref().is_some_and(|(p, _)| !keep(p)) {
            self.answer = None;
        }
        // 还没在宿主里的才加载；名单排在前面的先来
        let fresh: Vec<Plugin> =
            self.found.iter().filter(|p| keep(p.id.as_str()) && !self.hub.has(&p.id)).cloned().collect();
        for p in &fresh {
            self.hub.add(p);
        }
    }

    /// 发现的插件（设置面板列的那一份）
    pub fn found(&self) -> &[Plugin] {
        &self.found
    }

    /// 插件的显示名
    pub fn name_of<'a>(&'a self, id: &'a str) -> &'a str {
        self.found.iter().find(|p| p.id == id).map_or(id, Plugin::name)
    }

    /// 此刻在宿主里跑着的插件（开关开着、没出过错、没被卸载；加载完了没有另说），按名单里的顺序
    pub fn running(&self) -> Vec<&str> {
        self.found.iter().filter(|p| self.hub.has(&p.id)).map(|p| p.id.as_str()).collect()
    }

    /// 还在加载的插件有几个
    pub fn pending(&self) -> usize {
        self.hub.pending()
    }

    /// 有几个请求在途（见 [`Hub::waiting`]）
    pub fn waiting(&self) -> usize {
        self.hub.waiting()
    }

    /// 「有新答复了」的信号灯，给界面的订阅用（见 [`Notify`]）
    pub fn notify(&self) -> super::Notify {
        self.hub.notify()
    }

    /// 输入变了：问该问的插件，之前的结果清掉。旧查询的答复晚到也不要了
    pub fn ask(&mut self, query: &str) {
        self.seq += 1;
        self.query = query.to_string();
        self.results.clear();
        self.answer = None;
        self.activating = false;
        // 逐个字段借：名单只读，宿主要写（派请求）
        let live: Vec<&Plugin> = self.found.iter().filter(|p| self.hub.has(&p.id)).collect();
        self.owner = owner(&live, query).map(|p| p.id.clone());
        self.asked.clear();
        if query.trim().is_empty() {
            return;
        }
        self.asked = route(&live, query).into_iter().map(|(id, text)| (id.to_string(), text.to_string())).collect();
        let seq = self.seq;
        for (id, text) in &self.asked {
            self.hub.send(id, Request::Query { seq, text: text.clone() });
        }
    }

    /// 取插件的答复。返回回车之后插件做的决定（面板关不关），界面照着办
    pub fn drain(&mut self, now: Instant) -> Vec<Decision> {
        let mut decided = Vec::new();
        for event in self.hub.drain(now) {
            match event {
                Event::Results { plugin, seq, results } if seq == self.seq => self.show(plugin, results),
                Event::Activated { plugin, seq, after } if seq == self.seq => {
                    self.activating = false;
                    if let Some(results) = after.results {
                        self.show(plugin.clone(), results);
                    }
                    decided.push(Decision { plugin, close: after.close });
                }
                // 出错的插件已被停用（原因记在它的出错记录里）：它的结果撤下来
                Event::Failed { plugin, detail } => {
                    tracing::warn!("plugin: 插件 {plugin} 被停用：{detail}");
                    self.results.retain(|f| f.plugin != plugin);
                    if self.answer.as_ref().is_some_and(|(p, _)| *p == plugin) {
                        self.answer = None;
                    }
                }
                // 过时的答复、加载完成的通知：不用管
                _ => {}
            }
        }
        decided
    }

    /// 换上一个插件的答复
    fn show(&mut self, plugin: String, results: Results) {
        if let Some(answer) = results.answer.clone() {
            let better = self.answer.as_ref().is_none_or(|(current, _)| self.before(&plugin, current));
            if better {
                self.answer = Some((plugin.clone(), answer));
            }
        }
        match self.results.iter_mut().find(|f| f.plugin == plugin) {
            Some(found) => found.results = results,
            None => self.results.push(Found { plugin, results }),
        }
    }

    /// 插件 `a` 在名单里是不是排在 `b` 前面
    fn before(&self, a: &str, b: &str) -> bool {
        let position = |id: &str| self.found.iter().position(|p| p.id == id);
        match (position(a), position(b)) {
            (Some(x), Some(y)) => x < y,
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// 面板上此刻的行：答案、各插件的结果（按插件在名单里的顺序）、应用。
    /// 被关键词插件包了的查询只列那个插件的结果
    pub fn items(&self, apps: &[DesktopApp]) -> Vec<Item> {
        let mut items = Vec::new();
        if let Some((plugin, answer)) = &self.answer {
            items.push(Item::Answer { plugin: plugin.clone(), answer: answer.clone() });
        }
        let in_order: Vec<&Found> =
            self.found.iter().filter_map(|p| self.results.iter().find(|f| f.plugin == p.id)).collect();
        for found in in_order {
            items.extend(found.results.rows.iter().cloned().map(|row| Item::Row { plugin: found.plugin.clone(), row }));
        }
        if self.owner.is_none() {
            let q = self.query.to_lowercase();
            // 评分排序（见 apps::score）：分高在前，同分保持扫描顺序（字母序）；
            // sort 是稳定排序，直接排就行
            let mut hits: Vec<(u32, &DesktopApp)> =
                apps.iter().filter_map(|a| apps::score(a, &q).map(|s| (s, a))).collect();
            hits.sort_by(|a, b| b.0.cmp(&a.0));
            items.extend(hits.into_iter().take(MAX_APPS).map(|(_, a)| Item::App(a.clone())));
        }
        items
    }

    /// 在 `plugin` 的 `id` 这一行上按了回车（行没带命令的那种）：回调插件，答复来了
    /// [`Panel::drain`] 会交出来。插件已经不在了 → false
    pub fn activate(&mut self, plugin: &str, id: &str) -> bool {
        let text =
            self.asked.iter().find(|(p, _)| p == plugin).map_or(self.query.trim(), |(_, t)| t.as_str()).to_string();
        self.seq += 1;
        self.activating = self.hub.send(plugin, Request::Activate { seq: self.seq, id: id.to_string(), text });
        self.activating
    }

    pub fn is_activating(&self) -> bool {
        self.activating
    }
}

/// 这个插件该不该在启动器里跑
fn usable(p: &Plugin, disabled: &[String], root: &Path) -> bool {
    let Some(m) = &p.manifest else { return false };
    m.kind == Kind::Launcher && p.is_enabled(disabled) && super::failure(root, &p.id).is_none()
}

/// 选中项落在哪一行：记着的那一行还在就跟着它，不在（或者还没按过方向键）就留在 `selected`
/// 那个行号上
pub fn cursor(items: &[Item], selected: usize, key: Option<&ItemKey>) -> usize {
    key.and_then(|key| items.iter().position(|item| item.key() == *key))
        .unwrap_or_else(|| selected.min(items.len().saturating_sub(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::MANIFEST;
    use std::time::{Duration, Instant};

    const LAUNCHER: &str = "kind = \"launcher\"\n";

    fn scratch(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("antdock-panel-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// 放一个插件并发现它
    fn place(root: &Path, id: &str, manifest: &str, main: &str) -> Plugin {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST), manifest).unwrap();
        std::fs::write(dir.join("main.lua"), main).unwrap();
        let mut found = Vec::new();
        let _ = crate::plugin::scan(root, false, &mut found);
        found.into_iter().find(|p| p.id == id).expect("插件没被发现")
    }

    fn panel(root: &Path, plugins: Vec<Plugin>) -> Panel {
        let mut panel = Panel::empty();
        panel.reconcile(plugins, &[], root);
        panel
    }

    /// 等到 `done` 说够了：中间一直把插件的答复收进来
    fn settle(panel: &mut Panel, mut done: impl FnMut(&Panel) -> bool) {
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            panel.drain(Instant::now());
            if done(panel) || Instant::now() > limit {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn titles(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Item::Answer { answer, .. } => answer.text.clone(),
                Item::Row { row, .. } => row.title.clone(),
                Item::App(app) => app.id.clone(),
            })
            .collect()
    }

    fn app(id: &str) -> DesktopApp {
        let lower = id.to_lowercase();
        let (py_full, py_initial) = apps::pinyin_index(&lower);
        let (py_name, py_name_i) = apps::pinyin_index(&lower);
        DesktopApp {
            id: id.into(),
            name: id.into(),
            exec: String::new(),
            icon: None,
            lower,
            py_full,
            py_initial,
            py_name,
            py_name_i,
        }
    }

    /// 实机（需要 Linux 桌面）：真实应用列表上拼音查询的排序——「wenjianguanliqi」
    /// （文件管理器）只有 Dolphin 的名字整个命中；Ark（…管理工具）这类近似名不该挡在
    /// 前面。跑法：`cargo test --lib -- --ignored panel::`
    #[test]
    #[ignore]
    fn real_apps_rank_pinyin_hits_above_fuzzy() {
        let root = scratch("rank");
        let mut panel = panel(&root, vec![]);
        panel.ask("wenjianguanliqi");
        let apps = crate::apps::scan();
        let first_app = panel
            .items(&apps)
            .into_iter()
            .find_map(|i| match i {
                Item::App(a) => Some(a),
                _ => None,
            })
            .expect("没有应用行");
        assert_eq!(
            first_app.id,
            "org.kde.dolphin",
            "wenjianguanliqi 的第一个应用应是全拼命中的 Dolphin，got {}",
            first_app.id
        );
    }

    #[test]
    fn rows_come_as_answers_arrive_with_the_direct_answer_first_then_plugins_then_apps() {
        let root = scratch("order");
        let calc = place(&root, "calc", LAUNCHER, "return { query = function(t) return { answer = { text = '= 8', copy = '8' } } end }");
        let slow = place(&root, "slow", LAUNCHER, "local n = 0\nreturn { query = function(t) n = n + 1 if n == 1 then os.execute('sleep 0.25') end return { { title = 'slow ' .. t } } end }");
        let mut panel = panel(&root, vec![calc, slow]);
        let apps = [app("zebra"), app("firefox")];
        // 等两个插件都加载完
        settle(&mut panel, |p| p.hub.is_ready("calc") && p.hub.is_ready("slow"));
        panel.ask("fi");
        // 应用是现成的，立刻就在；插件的结果到了才出现
        assert_eq!(titles(&panel.items(&apps)), ["firefox"]);
        settle(&mut panel, |p| p.answer.is_some());
        assert_eq!(titles(&panel.items(&apps)), ["= 8", "firefox"]);
        settle(&mut panel, |p| p.results.len() == 2);
        assert_eq!(titles(&panel.items(&apps)), ["= 8", "slow fi", "firefox"]);
        // 查询换了：之前的结果清掉
        panel.ask("zeb");
        assert_eq!(titles(&panel.items(&apps)), ["zebra"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_late_reply_for_an_older_query_is_dropped() {
        let root = scratch("late");
        let slow = place(&root, "slow", LAUNCHER, "local first = true\nreturn { query = function(t)\n  if first then first = false os.execute('sleep 0.3') end\n  return { { title = 'answer to ' .. t } }\nend }");
        let mut panel = panel(&root, vec![slow]);
        settle(&mut panel, |p| p.hub.is_ready("slow"));
        panel.ask("old");
        // 它还在答第一问，用户已经改了主意
        std::thread::sleep(Duration::from_millis(50));
        panel.ask("new");
        settle(&mut panel, |p| !p.results.is_empty());
        // 等到「新」那一问也答完
        std::thread::sleep(Duration::from_millis(400));
        panel.drain(Instant::now());
        assert_eq!(titles(&panel.items(&[])), ["answer to new"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_keyword_plugin_owns_the_list_and_gets_only_the_rest_of_the_query() {
        let root = scratch("keyword");
        let web = place(&root, "web", "kind = \"launcher\"\nkeyword = \"g\"\n", "return { query = function(t) return { { id = 'r', title = 'search ' .. t } } end }");
        let calc = place(&root, "calc", LAUNCHER, "return { query = function(t) return { { title = 'calc ' .. t } } end }");
        let mut panel = panel(&root, vec![web, calc]);
        let apps = [app("gedit")];
        settle(&mut panel, |p| p.hub.is_ready("web") && p.hub.is_ready("calc"));
        // 第一个词是 g：归网页搜索独占，它只拿到后面的部分；应用和别的插件都不列
        panel.ask("  g rust book ");
        settle(&mut panel, |p| !p.results.is_empty());
        assert_eq!(panel.owner.as_deref(), Some("web"));
        assert_eq!(titles(&panel.items(&apps)), ["search rust book"]);
        assert_eq!(panel.asked, [("web".to_string(), "rust book".to_string())]);
        // 关键词只是单词的一部分时不算
        panel.ask("gedit");
        settle(&mut panel, |p| p.results.len() == 1 && p.results[0].plugin == "calc");
        assert_eq!(panel.owner, None);
        assert_eq!(titles(&panel.items(&apps)), ["calc gedit", "gedit"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn enter_on_a_plugin_row_goes_back_to_the_plugin_and_its_answer_can_keep_the_panel_open() {
        let root = scratch("activate");
        let toggle = place(
            &root,
            "toggle",
            LAUNCHER,
            "local n = 0\nreturn {\n  query = function() n = 0 return { { id = 'counter', title = '0' } } end,\n  activate = function(id, text) n = n + 1 return { close = n > 2, rows = { { id = id, title = tostring(n) } } } end,\n}",
        );
        let mut panel = panel(&root, vec![toggle]);
        settle(&mut panel, |p| p.hub.is_ready("toggle"));
        panel.ask("x");
        settle(&mut panel, |p| !p.results.is_empty());
        assert_eq!(titles(&panel.items(&[])), ["0"]);
        assert!(panel.activate("toggle", "counter"));
        assert!(panel.is_activating());
        let decided = {
            let mut got = Vec::new();
            let limit = Instant::now() + Duration::from_secs(10);
            while got.is_empty() && Instant::now() < limit {
                got.extend(panel.drain(Instant::now()));
                std::thread::sleep(Duration::from_millis(2));
            }
            got
        };
        assert!(!panel.is_activating());
        // 第 1 次：面板留着
        assert_eq!(decided, [Decision { plugin: String::from("toggle"), close: false }]);
        // 行换成了新的
        assert_eq!(titles(&panel.items(&[])), ["1"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_plugin_that_fails_disappears_from_the_list() {
        let root = scratch("fail");
        let bomb = place(&root, "bomb", LAUNCHER, "return { query = function(t) if t == 'boom' then error('炸了', 0) end return { { title = 'ok' } } end }");
        let mut panel = panel(&root, vec![bomb]);
        settle(&mut panel, |p| p.hub.is_ready("bomb"));
        panel.ask("fine");
        settle(&mut panel, |p| !p.results.is_empty());
        assert_eq!(titles(&panel.items(&[])), ["ok"]);
        panel.ask("boom");
        settle(&mut panel, |p| !p.hub.has("bomb"));
        assert!(panel.items(&[]).is_empty());
        assert!(crate::plugin::failure(&root, "bomb").as_deref().is_some_and(|d| d.contains("炸了")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reconcile_starts_and_stops_plugins_according_to_switches_and_failures() {
        let root = scratch("reconcile");
        let a = place(&root, "alpha", LAUNCHER, "return { query = function() return { { title = 'a' } } end }");
        let b = place(&root, "beta", LAUNCHER, "return { query = function() end }");
        let broken = place(&root, "broken", "kind = \"nope\"\n", "return { query = function() end }");
        let dock = place(&root, "widget", "kind = \"dock\"\n", "return { query = function() end }");
        let mut panel = Panel::empty();
        panel.reconcile(vec![a.clone(), b.clone(), broken, dock], &[], &root);
        // 清单有问题的、不是启动器插件的都不加载
        settle(&mut panel, |p| p.hub.is_ready("alpha") && p.hub.is_ready("beta"));
        assert!(!panel.hub.has("broken") && !panel.hub.has("widget"));
        assert_eq!(panel.found().len(), 4);
        assert_eq!(panel.name_of("alpha"), "alpha");
        // 关掉 beta：停掉
        let disabled = vec![String::from("beta")];
        panel.reconcile(vec![a.clone(), b.clone()], &disabled, &root);
        assert!(!panel.hub.has("beta") && panel.hub.has("alpha"));
        // alpha 上次出过错（出错记录在）：不再加载；记录清掉了就回来
        crate::plugin::record_failure(&root, "alpha", "boom");
        panel.reconcile(vec![a.clone(), b.clone()], &[], &root);
        assert!(!panel.hub.has("alpha"));
        crate::plugin::clear_failure(&root, "alpha");
        panel.reconcile(vec![a.clone(), b.clone()], &[], &root);
        assert!(panel.hub.has("alpha") && panel.hub.has("beta"));
        // 卸载了：停掉
        panel.reconcile(vec![b.clone()], &[], &root);
        assert!(!panel.hub.has("alpha") && panel.hub.has("beta"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_cursor_follows_the_selected_item_when_rows_arrive_or_leave() {
        let answer = |p: &str| Item::Answer { plugin: p.into(), answer: Answer { text: String::from("= 1"), copy: None } };
        let row = |p: &str, id: &str| Item::Row { plugin: p.into(), row: Row { id: id.into(), title: String::new(), subtitle: None, icon: None, command: None } };
        let app_row = |id: &str| Item::App(app(id));
        // 还没按过方向键：停在第 0 行，哪怕行的内容换了
        assert_eq!(cursor(&[app_row("a"), app_row("b")], 0, None), 0);
        assert_eq!(cursor(&[answer("calc"), app_row("a"), app_row("b")], 0, None), 0);
        // 按到第 2 行（b）之后答案插到了最前：选中项跟着 b 走
        let key = ItemKey::App(String::from("b"));
        assert_eq!(cursor(&[answer("calc"), app_row("a"), app_row("b")], 2, Some(&key)), 2);
        assert_eq!(cursor(&[app_row("x"), app_row("b"), app_row("a")], 2, Some(&key)), 1);
        // 选中的那行没了：留在原来的行号上，越界就退到最后一行
        assert_eq!(cursor(&[app_row("a")], 2, Some(&key)), 0);
        assert_eq!(cursor(&[], 2, Some(&key)), 0);
        // 同一个插件的两行靠 id 区分
        let key = ItemKey::Row(String::from("p"), String::from("2"));
        assert_eq!(cursor(&[row("p", "1"), row("p", "2")], 0, Some(&key)), 1);
    }
}
