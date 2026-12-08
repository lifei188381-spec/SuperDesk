//! Linux 版的键鼠注入：空实现。Linux 版只做服务器被控（远程终端、文件、端口隧道），
//! 不采集画面也不注入键鼠；接口和 input.rs 保持一致，会话那边不用分平台写。
use serde_json::Value;

pub enum Job {
    Event(Value),
    GetClipboard(tokio::sync::oneshot::Sender<String>),
    /// 会话结束：松开所有按住的键和鼠标键（这里没有东西可松）
    ReleaseAll,
}

#[derive(Clone)]
pub struct Input;

impl Input {
    pub fn start(_sel: crate::displays::Selection) -> Self {
        Self
    }
    pub fn send(&self, job: Job) {
        match job {
            // 有人在等剪贴板内容：回个空的，别让它一直等
            Job::GetClipboard(tx) => {
                let _ = tx.send(String::new());
            }
            Job::Event(_) | Job::ReleaseAll => {}
        }
    }
}
