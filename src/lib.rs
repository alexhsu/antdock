//! antdock 共享库：应用索引、配置文件、配色底座（Dock、启动器、切换器、设置面板共用），
//! 应用的启动，按序发送 layer 动作的通道，Hyprland 上查 layer 表面真实位置的工具，以及
//! KDE 上共用的两样东西：KWin 脚本的执行、面板进程的单实例。

pub mod apps;
pub mod config;
pub mod hyprlayer;
pub mod hyprwin;
pub mod instance;
pub mod kwinscript;
pub mod launch;
pub mod ordered;
pub mod style;
pub mod toggle;
