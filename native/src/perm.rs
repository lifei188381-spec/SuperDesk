//! 隐私屏、远程终端、端口隧道的统一权限。每项只有“开 / 关”：
//! - 开：同账号（这台设备的所有者、管理员）直接用，不询问；非同账号（凭验证码、访问密码、分组来访）必须本机点同意；
//! - 关：谁都不能用。
//! 是不是同账号以服务器的说法为准（会话里的 guest 标记），不信控制端自己报的。
//! 配置沿用老字段（privacy_policy / term_policy / tunnel_policy）：老的取值按“deny = 关，其余 = 开”换算，
//! 以前设过“每次询问”“免同意”的，现在都算“开”。
use crate::config::Config;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Gate {
    Allow,
    Ask,
    Deny,
}

/// 配置里的取值是不是“开”
pub fn is_on(v: &str) -> bool {
    !matches!(v, "deny" | "off")
}

pub fn gate(on: bool, guest: bool) -> Gate {
    match (on, guest) {
        (false, _) => Gate::Deny,
        (true, true) => Gate::Ask,
        (true, false) => Gate::Allow,
    }
}

pub fn privacy_on(c: &Config) -> bool {
    is_on(&c.privacy_policy)
}
pub fn term_on(c: &Config) -> bool {
    is_on(&c.term_policy)
}
pub fn tunnel_on(c: &Config) -> bool {
    is_on(&c.tunnel_policy) && !c.no_tunnel
}

/// 界面、配置里统一用的写法
pub fn word(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 取值换算() {
        for v in ["", "allow", "ask", "always", "on"] {
            assert!(is_on(v), "{v}");
        }
        assert!(!is_on("deny"));
        assert!(!is_on("off"));
    }

    #[test]
    fn 同账号免问_其他人必问_关了都不行() {
        assert_eq!(gate(true, false), Gate::Allow);
        assert_eq!(gate(true, true), Gate::Ask);
        assert_eq!(gate(false, false), Gate::Deny);
        assert_eq!(gate(false, true), Gate::Deny);
    }
}
