//! 被控端配置：设备码、设备私钥、服务器地址、接入密钥
use anyhow::{Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Config {
    /// 9 位设备码
    #[serde(default)]
    pub id: String,
    /// 设备私钥：服务端用它把设备码绑定到这台机器，防止别人冒充
    #[serde(default)]
    pub secret: String,
    /// 设备身份私钥（Ed25519 种子，base64url）。对应的公钥是这台设备在开放协议里的身份，见 identity.rs；只留在本机
    #[serde(default)]
    pub sk: String,
    /// 信令服务器，如 ws://your-server:8765
    #[serde(default)]
    pub server: String,
    /// 接入密钥
    #[serde(default)]
    pub key: String,
    /// 显示在设备列表里的名字
    #[serde(default)]
    pub name: String,
    /// 设为 true：不允许通过这台机器访问它所在的内网（关闭端口隧道）
    #[serde(default)]
    pub no_tunnel: bool,
    /// 端口隧道：on 开（默认；同账号直接用，其他人要本机同意）/ off 关。老取值 ask、always 都算开，deny 算关（见 perm.rs）
    #[serde(default)]
    pub tunnel_policy: String,
    /// 设为 true：不参与内网桥接（既不给别的机器当桥，也不借别人的桥）
    #[serde(default)]
    pub no_bridge: bool,
    /// 凭设备码访问的校验方式：temp 临时验证码（默认）/ fixed 固定密码 / both 两者都认 / off 不接受
    #[serde(default)]
    pub access_mode: String,
    /// 固定访问密码的哈希和盐（不存明文）
    #[serde(default)]
    pub access_hash: String,
    #[serde(default)]
    pub access_salt: String,
    /// 远程终端：on 开（默认；同账号直接用，其他人要本机同意）/ off 关。老取值 allow、ask 算开，deny 算关
    #[serde(default)]
    pub term_policy: String,
    /// 安全：有人远控连上来时先锁屏（控制方要输入这台电脑的登录密码才能进桌面）
    #[serde(default)]
    pub lock_on_connect: bool,
    /// 安全：最后一个远控断开后自动锁屏（免得有人走到电脑前直接看到桌面）
    #[serde(default)]
    pub lock_on_disconnect: bool,
    /// 隐私屏：on 开（默认；同账号直接用，其他人要本机同意）/ off 关。老取值 allow、ask 算开，deny 算关
    #[serde(default)]
    pub privacy_policy: String,
    /// 桌面壁纸给谁（wallpaper.rs）：空 / account = 只给同账号的控制端，all = 连进来的都给，off = 都不给
    #[serde(default)]
    pub wall_share: String,
    /// 隐私：不在本机显示“谁在观看 / 控制这台电脑”的浮窗（默认显示）
    #[serde(default)]
    pub hide_indicator: bool,
    /// 不接受“请求连接”（规范 3.5，ask.rs）：不知道密码的人发来请求、由本机的人在浮窗上点接受。默认接受；
    /// 设为 true 后一律回绝，对方只能输验证码 / 固定密码
    #[serde(default)]
    pub no_ask: bool,
    /// 组网：开着时本机有一块虚拟网卡，同账号下也开了组网的设备可以用虚拟 IP 互访（mesh.rs，协议第 9 节）。默认关
    #[serde(default)]
    pub net: bool,
    /// 组网开放网段（子网路由，协议 9.6）：本机把这些内网网段开放给组网里的其他设备，逗号分隔，如
    /// `192.168.3.0/24`。只能在本机设置（客户端、本机管理页、命令行 --net-subnets），服务器改不了。默认空 = 不开放
    #[serde(default)]
    pub net_subnets: String,
    /// 别的设备开放的网段里，本机接受的那些：`网段@设备码`，逗号分隔。默认空 = 一个都不用（要在本机逐条打开）
    #[serde(default)]
    pub net_routes: String,
    /// 自己加的打洞 / 中继服务器（协议第 5 节）：在会合服务下发的之外再用这些。写法见 `signaling::parse_ice_extra`：
    /// 多条用分号隔开，每条是 `stun:主机:端口` 或 `turn:主机:端口 用户名 口令`。本机当被控端、当控制端（隧道、文件、终端、远控窗口）都用
    #[serde(default)]
    pub ice_extra: String,
    /// 另外挂靠的服务方（协议第 7 节）：除了上面的 server，本机作为被控端同时在这些服务器上注册。写法见
    /// `signaling::normalize_servers_extra`：多条用分号隔开，每条是 `ws://主机:端口 接入密钥`
    #[serde(default)]
    pub servers_extra: String,
    /// 远控期间让这台电脑静音（声音照样传给控制端），断开后恢复
    #[serde(default)]
    pub mute_local: bool,
    /// 远控用虚拟屏时摘掉本机的物理屏（Windows，默认关）：远端只看到、只操作虚拟屏，本机屏幕熄掉不露画面；
    /// 本机有人动键鼠、会话结束时接回（见 vdisplay::blank）。被控端随用随读，不用重启
    #[serde(default)]
    pub blank_physical: bool,
    /// 隐私屏显示什么：text 提示文字（默认）/ black 纯黑 / theme:主题名 / image 自定义图片。由被控端决定，
    /// 只有同账号的控制端能远程改
    #[serde(default)]
    pub privacy_mode: String,
    /// 隐私屏开着时禁用本机键鼠（只对同账号的控制端生效；非同账号来访时一律不禁用）
    #[serde(default)]
    pub privacy_block: bool,
    /// 有人远控连上来就自动打开隐私屏（默认关）
    #[serde(default)]
    pub privacy_auto: bool,
    /// 隐私屏上的文字（“提示文字”“请勿打扰”用；空就用默认）
    #[serde(default)]
    pub privacy_text: String,
    /// 本机管理页（webui.rs）：lan 对内网开放（Linux 默认）/ local 只本机能开（其它不带界面的版本默认）/ off 不开
    #[serde(default)]
    pub webui: String,
    /// 管理页的管理密码（哈希和盐，不存明文）。从内网别的机器打开管理页时要它；没设就只有本机能进
    #[serde(default)]
    pub admin_hash: String,
    #[serde(default)]
    pub admin_salt: String,
    /// 设为 true：不向服务器上传诊断数据（日志、崩溃记录、环境信息）。本机的日志文件和内存里的记录不受影响
    #[serde(default)]
    pub no_telemetry: bool,
}

/// Windows 上作为服务运行（SYSTEM 账户）时，配置放在全机共享的 ProgramData 下
#[cfg(windows)]
pub fn system_path() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("SuperDesk").join("config.json")
}

/// 编译时内置的默认服务器和接入密钥：通用包两样都不内置（服务器地址在安装时从安装包文件名或命令行来，
/// 接入密钥大多数服务器不要）；自己编私有包时可以用环境变量内置
pub const DEFAULT_SERVER: &str = match option_env!("SUPERDESK_SERVER") {
    Some(s) => s,
    None => "",
};
pub const DEFAULT_KEY: &str = match option_env!("SUPERDESK_KEY") {
    Some(s) => s,
    None => "",
};

/// 从安装包文件名里取服务器地址：`SuperDesk-0.12.96-win-x64-at-desk.example.com-8765.exe` → `ws://desk.example.com:8765`，
/// 末尾带 `-tls` 的是 `wss://`。浏览器重复下载时加的“ (1)”之类尾巴不影响。认不出就是 None
pub fn server_from_name(name: &str) -> Option<String> {
    let rest = &name[name.find("-at-")? + 4..];
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-')).unwrap_or(rest.len());
    let mut s = rest[..end].trim_end_matches('.');
    for ext in [".exe", ".dmg", ".zip"] {
        s = s.strip_suffix(ext).unwrap_or(s);
    }
    let (s, tls) = match s.strip_suffix("-tls") {
        Some(x) => (x, true),
        None => (s, false),
    };
    let (host, port) = s.rsplit_once('-')?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    let ok = !host.is_empty() && host.len() <= 253 && !host.starts_with(['.', '-']) && !host.ends_with(['.', '-']) && !host.contains("..");
    ok.then(|| format!("{}://{host}:{port}", if tls { "wss" } else { "ws" }))
}

#[cfg(test)]
mod name_tests {
    use super::server_from_name as f;
    #[test]
    fn server_in_file_name() {
        assert_eq!(f("SuperDesk-0.12.96-win-x64-at-desk.example.com-8765.exe").as_deref(), Some("ws://desk.example.com:8765"));
        assert_eq!(f("SuperDesk-0.12.96-win7-x86-at-192.168.1.10-8765 (1).exe").as_deref(), Some("ws://192.168.1.10:8765"));
        assert_eq!(f("SuperDesk-0.12.96-win-x64-at-my-desk.example.com-443-tls.exe").as_deref(), Some("wss://my-desk.example.com:443"));
        assert_eq!(f("SuperDesk-0.12.96-win-x64.exe"), None);
        assert_eq!(f("SuperDesk.exe"), None);
        assert_eq!(f("x-at-host.exe"), None);
        assert_eq!(f("x-at--8765.exe"), None);
        assert_eq!(f("x-at-a..b-8765.exe"), None);
    }
}

/// 界面读配置用：Windows 上装了服务就读全机共享的那份，否则读当前用户的
pub fn effective_path() -> PathBuf {
    #[cfg(windows)]
    if system_path().exists() {
        return system_path();
    }
    path()
}

/// 只读不写：给界面显示用
pub fn read() -> Config {
    let mut cfg: Config = std::fs::read(effective_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    cfg.fill_defaults();
    cfg
}

pub fn path() -> PathBuf {
    #[cfg(windows)]
    if crate::winutil::is_system() {
        return system_path();
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("SuperDesk Agent")
        .join("config.json")
}

fn new_id() -> String {
    rand::random_range(100_000_000u32..1_000_000_000u32).to_string()
}

fn new_secret() -> String {
    let bytes: [u8; 24] = rand::random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

impl Config {
    pub fn save(&self) -> Result<()> {
        self.save_to(&path())
    }

    fn fill_defaults(&mut self) {
        if self.server.is_empty() {
            self.server = DEFAULT_SERVER.into();
        }
        // 通用安装包：服务器发包时把自己的地址写在文件名里（…-at-主机-端口[-tls].exe），第一次运行从这里取
        if self.server.is_empty() {
            if let Some(s) = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).and_then(|n| server_from_name(&n)) {
                self.server = s;
            }
        }
        if self.key.is_empty() {
            self.key = DEFAULT_KEY.into();
        }
        if self.name.is_empty() {
            self.name = hostname::get()
                .ok()
                .and_then(|h| h.into_string().ok())
                .map(|h| h.trim_end_matches(".local").to_string())
                .unwrap_or_else(|| "未命名".into());
        }
    }

    pub fn save_to(&self, p: &std::path::Path) -> Result<()> {
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, serde_json::to_vec_pretty(self)?).with_context(|| format!("写入配置失败 {}", p.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn set_access_pass(&mut self, pass: &str) {
        if pass.is_empty() {
            self.access_hash.clear();
            self.access_salt.clear();
        } else {
            self.access_salt = new_secret();
            self.access_hash = crate::access::hash(&self.access_salt, pass);
        }
    }

    pub fn set_admin_pass(&mut self, pass: &str) {
        if pass.is_empty() {
            self.admin_hash.clear();
            self.admin_salt.clear();
        } else {
            self.admin_salt = new_secret();
            self.admin_hash = crate::access::hash(&self.admin_salt, pass);
        }
    }

    /// 设备码被占用时换一套新的身份
    pub fn reset_identity(&mut self) -> Result<()> {
        self.id = new_id();
        self.secret = new_secret();
        self.sk = crate::identity::new_key();
        self.save()
    }
}

/// 读取配置，补齐缺省值；命令行 `--server` `--key` `--name` 会写回配置文件
pub fn load() -> Result<Config> {
    load_at(&path())
}

pub fn load_at(p: &std::path::Path) -> Result<Config> {
    let mut cfg: Config = std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if let Some(v) = arg("--server") {
        cfg.server = v;
    }
    if let Some(v) = arg("--key") {
        cfg.key = v;
    }
    if let Some(v) = arg("--name") {
        cfg.name = v;
    }
    if let Some(v) = arg("--net").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.net = v == "on";
    }
    // --net-subnets "192.168.3.0/24,10.8.0.0/16"：开放给组网的网段；给空串表示不开放。写法不对的整条不生效
    if let Some(v) = arg("--net-subnets") {
        if let Ok(v) = crate::mesh::parse_subnets(&v, None) {
            cfg.net_subnets = crate::mesh::join_subnets(&v);
        }
    }
    // --net-routes "192.168.3.0/24@设备码,…"：别人开放的网段里本机接受的；给空串表示都不用
    if let Some(v) = arg("--net-routes") {
        cfg.net_routes = crate::mesh::join_accept(&crate::mesh::parse_accept(&v));
    }
    if let Some(v) = arg("--tunnel-policy").filter(|v| matches!(v.as_str(), "on" | "off" | "ask" | "always" | "deny")) {
        cfg.tunnel_policy = v;
    }

    // --ice-extra "stun:a:3478;turn:b:3478 用户 口令"：自己加的打洞 / 中继服务器；给空串表示清掉。写法不对的整条命令不生效
    if let Some(v) = arg("--ice-extra") {
        if let Ok(norm) = crate::signaling::normalize_ice_extra(&v) {
            cfg.ice_extra = norm;
        }
    }
    // --servers-extra "ws://a:8765 密钥;wss://b 密钥"：另外挂靠的服务方；给空串表示清掉
    if let Some(v) = arg("--servers-extra") {
        if let Ok(norm) = crate::signaling::normalize_servers_extra(&v) {
            cfg.servers_extra = norm;
        }
    }
    if let Some(v) = arg("--term-policy").filter(|v| matches!(v.as_str(), "on" | "off" | "allow" | "ask" | "deny")) {
        cfg.term_policy = v;
    }
    if let Some(v) = arg("--privacy-policy").filter(|v| matches!(v.as_str(), "on" | "off" | "allow" | "ask" | "deny")) {
        cfg.privacy_policy = v;
    }
    if let Some(v) = arg("--privacy-mode").filter(|v| crate::overlay::privacy_mode(v) == v.as_str()) {
        cfg.privacy_mode = v;
    }
    if let Some(v) = arg("--privacy-block").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.privacy_block = v == "on";
    }
    if let Some(v) = arg("--privacy-auto").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.privacy_auto = v == "on";
    }
    if let Some(v) = arg("--privacy-text") {
        cfg.privacy_text = v.chars().take(40).collect();
    }
    if let Some(v) = arg("--wall-share").filter(|v| matches!(v.as_str(), "account" | "all" | "off")) {
        cfg.wall_share = v;
    }
    if let Some(v) = arg("--indicator").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.hide_indicator = v == "off";
    }
    if let Some(v) = arg("--ask").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.no_ask = v == "off";
    }
    if let Some(v) = arg("--mute-local").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.mute_local = v == "on";
    }
    if let Some(v) = arg("--blank-physical").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.blank_physical = v == "on";
    }
    if let Some(v) = arg("--lock-connect").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.lock_on_connect = v == "on";
    }
    if let Some(v) = arg("--lock-disconnect").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.lock_on_disconnect = v == "on";
    }
    if let Some(v) = arg("--access-mode").filter(|v| matches!(v.as_str(), "temp" | "fixed" | "both" | "off")) {
        cfg.access_mode = v;
    }
    if let Some(v) = arg("--webui").filter(|v| matches!(v.as_str(), "lan" | "local" | "off")) {
        cfg.webui = v;
    }
    // --admin-pass：管理页的管理密码，同样只存加盐哈希；给空串表示清掉（清掉后只有本机能进管理页）
    if let Some(v) = arg("--admin-pass") {
        cfg.set_admin_pass(&v);
    }
    // --access-pass 明文只在命令行里出现一次，落盘的是加盐哈希；给空串表示清掉固定密码
    if let Some(v) = arg("--access-pass") {
        cfg.set_access_pass(&v);
    }

    let fresh = cfg.id.len() != 9 || !cfg.id.bytes().all(|b| b.is_ascii_digit());
    if fresh {
        cfg.id = new_id();
    }
    if cfg.secret.len() < 20 {
        cfg.secret = new_secret();
    }
    if !crate::identity::valid_key(&cfg.sk) {
        cfg.sk = crate::identity::new_key();
    }
    cfg.fill_defaults();
    cfg.save_to(p)?;
    Ok(cfg)
}
