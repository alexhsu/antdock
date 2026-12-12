//! 让 layer 动作按发出的先后到达合成器。
//!
//! iced 里 `Task::done(动作)` 的每个动作是一条独立的 future，交给执行器线程池并发跑，
//! **先后没有保证**：执行器一忙，几个就挤在同一刻完成，到达顺序是随机的。2026-12-12
//! 在 mjr 上的协议日志里，滑出动画的几步 margin 就这样乱序到达（-249、-203、-180、
//! -226……）。末值不是最后落地的话，dock 就停在半截或屏幕外——「收不回去」和「弹不出来」
//! 都是它。几个动作必须分先后的序列（先改锚点再归零 margin）同理。
//!
//! 这里给进程一条**唯一的长存流**：调用方把动作塞进通道，流按序转发。调用方塞动作是
//! 同步的（就在 `update` 里），所以塞的先后就是到达的先后。连着塞几个也没关系：
//! 后一个自然盖住前一个的效果。

use iced::futures::channel::mpsc;
use iced::Task;

/// 动作通道的发送端（可克隆）
pub struct ActionTx<Message> {
    tx: mpsc::UnboundedSender<Message>,
}

impl<Message> Clone for ActionTx<Message> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone() }
    }
}

impl<Message> ActionTx<Message> {
    /// 塞一个动作：按塞的先后送达
    pub fn send(&self, message: Message) {
        // 发不出去只有一种可能：转发流已经没了（进程在退出），丢掉就是
        let _ = self.tx.unbounded_send(message);
    }
}

/// 建一条动作通道：`(发送端, 转发流)`。转发流要在应用启动时作为初始任务交出去，
/// 之后一直活着
pub fn channel<Message: Send + 'static>() -> (ActionTx<Message>, Task<Message>) {
    let (tx, rx) = pipe();
    (tx, Task::stream(rx))
}

fn pipe<Message>() -> (ActionTx<Message>, mpsc::UnboundedReceiver<Message>) {
    let (tx, rx) = mpsc::unbounded();
    (ActionTx { tx }, rx)
}

#[cfg(test)]
mod tests {
    use super::pipe;
    use iced::futures::{executor, StreamExt};

    /// 塞的先后就是收到的先后，一条不丢
    #[test]
    fn actions_arrive_in_the_order_they_were_sent() {
        executor::block_on(async {
            let (tx, mut rx) = pipe();
            for step in [-249, -203, -180, -226, 4] {
                tx.send(step);
            }
            let got: Vec<i32> = (&mut rx).take(5).collect().await;
            assert_eq!(got, [-249, -203, -180, -226, 4]);
        });
    }
}
