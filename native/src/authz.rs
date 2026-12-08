//! 权限范围（协议 docs/protocol.md 第 3.5 节）。授权名单、自动 / 锁定模式、短码配对已经去掉：
//! 谁要连这台设备都要先报上验证码 / 固定密码（access.rs），核对过的就是全部权限。
//! 范围这套写法留着：会话按它放行各条通道，以后要给某种连接只开一部分权限时还用得上。
use serde_json::{json, Value};

/// 权限范围（docs/protocol.md 第 3.5 节）。存盘和上线都写成名字数组，比如 ["view","control"]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Scope(u8);
impl Scope {
    /// 看画面、听声音
    pub const VIEW: u8 = 1;
    /// 键鼠、触控、手柄、剪贴板，以及改对方的显示和安全设置、生成配对码
    pub const CONTROL: u8 = 2;
    pub const TERM: u8 = 4;
    pub const FILE: u8 = 8;
    pub const TUNNEL: u8 = 16;
    /// 组网：对方（也是一台设备）可以和本机建虚拟局域网链路（mesh.rs，协议第 9 节）
    pub const NET: u8 = 32;
    pub const ALL: Scope = Scope(63);
    const NAMES: [(&'static str, u8); 6] = [("view", 1), ("control", 2), ("term", 4), ("file", 8), ("tunnel", 16), ("net", 32)];

    #[cfg(test)]
    /// 能键鼠就一定能看画面
    fn norm(b: u8) -> Scope {
        let b = b & 63;
        Scope(if b & Self::CONTROL != 0 { b | Self::VIEW } else { b })
    }
    #[cfg(test)]
    /// 名字数组 → 范围；不认识的名字忽略（以后新增的范围，老设备当没给）。不是数组（没写）算全部
    pub fn from_json(v: &Value) -> Scope {
        match v.as_array() {
            None => Self::ALL,
            Some(a) => Self::norm(a.iter().filter_map(|x| x.as_str()).filter_map(|n| Self::NAMES.iter().find(|e| e.0 == n).map(|e| e.1)).fold(0, |b, x| b | x)),
        }
    }
    #[cfg(test)]
    /// "view,control" 这样的写法（命令行 --auth-scope 用）
    pub fn parse(s: &str) -> Scope {
        Self::from_json(&Value::Array(s.split(',').map(|x| json!(x.trim())).collect()))
    }
    pub fn to_json(self) -> Value {
        json!(Self::NAMES.iter().filter(|e| self.0 & e.1 != 0).map(|e| e.0).collect::<Vec<_>>())
    }
    pub fn has(self, bit: u8) -> bool {
        self.0 & bit == bit
    }
    #[cfg(test)]
    /// 交集：签发给别人的范围不能超过自己的
    pub fn and(self, o: Scope) -> Scope {
        Self::norm(self.0 & o.0)
    }
    pub fn is_all(self) -> bool {
        self == Self::ALL
    }
    /// 给人看的名字
    pub fn label(bit: u8) -> &'static str {
        match bit {
            Self::VIEW => "看画面",
            Self::CONTROL => "键鼠控制",
            Self::TERM => "远程终端",
            Self::FILE => "文件传输",
            Self::NET => "组网",
            _ => "端口隧道",
        }
    }
}

pub(crate) fn valid_pub(k: &str) -> bool {
    k.len() == 43 && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes() {
        assert_eq!(Scope::from_json(&Value::Null), Scope::ALL);
        assert_eq!(Scope::from_json(&json!(["control", "bogus"])).to_json(), json!(["view", "control"])); // 能控制就能看
        assert_eq!(Scope::parse("view, file"), Scope(Scope::VIEW | Scope::FILE));
        assert_eq!(Scope::ALL.and(Scope::parse("view")).to_json(), json!(["view"]));
        assert!(!Scope::parse("view,control,term,file,tunnel").has(Scope::NET));
        assert!(Scope::parse("view,control,term,file,tunnel,net").is_all());
    }
}
