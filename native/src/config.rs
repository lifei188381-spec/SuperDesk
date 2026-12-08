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
    /// 授权模式：locked = 只认名单里的控制端（新装默认，见 authz.rs）；auto = 自动（同账号控制端第一次连上来自动记进授权名单）。
    /// 空 = 还没定过：`load_at` 里新装的定成 locked，升级上来的老配置定成 auto（保持原来的行为），之后不再是空的
    #[serde(default)]
    pub auth_mode: String,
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
    /// 隐私：不在本机显示“谁在观看 / 控制这台电脑”的浮窗（默认显示）
    #[serde(default)]
    pub hide_indicator: bool,
    /// 组网：开着时本机有一块虚拟网卡，同账号下也开了组网的设备可以用虚拟 IP 互访（mesh.rs，协议第 9 节）。默认关
    #[serde(default)]
    pub net: bool,
    /// 远控期间让这台电脑静音（声音照样传给控制端），断开后恢复
    #[serde(default)]
    pub mute_local: bool,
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
    /// 设为 true：不向服务器上传诊断数据（日志、崩溃记录、环境信息）。本机的日志文件和内存里的记录不受影响
    #[serde(default)]
    pub no_telemetry: bool,
}

/// Windows 上作为服务运行（SYSTEM 账户）时，配置放在全机共享的 ProgramData 下
#[cfg(windows)]
pub fn system_path() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("SuperDesk").join("config.json")
}

/// 编译时内置的默认服务器和接入密钥（从首页下载的安装包装完即可上线，不用手填）
pub const DEFAULT_SERVER: &str = match option_env!("SUPERDESK_SERVER") {
    Some(s) => s,
    None => "",
};
pub const DEFAULT_KEY: &str = match option_env!("SUPERDESK_KEY") {
    Some(s) => s,
    None => "",
};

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
    // 授权名单（authz.rs）：模式写进配置，名单在配置文件旁边的 auth.json。界面在 Windows 上经 --apply 提权来改
    if let Some(v) = arg("--auth-mode").filter(|v| matches!(v.as_str(), "auto" | "locked")) {
        cfg.auth_mode = v;
    }
    if let Some(v) = arg("--auth-allow") {
        crate::authz::allow_at(p, &v);
    }
    // “公钥=view,control”：改名单里那个控制端的权限范围
    if let Some(v) = arg("--auth-scope") {
        crate::authz::set_scope_at(p, &v);
    }
    if let Some(v) = arg("--auth-remove") {
        crate::authz::remove_at(p, &v);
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
    if let Some(v) = arg("--tunnel-policy").filter(|v| matches!(v.as_str(), "on" | "off" | "ask" | "always" | "deny")) {
        cfg.tunnel_policy = v;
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
    if let Some(v) = arg("--indicator").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.hide_indicator = v == "off";
    }
    if let Some(v) = arg("--mute-local").filter(|v| matches!(v.as_str(), "on" | "off")) {
        cfg.mute_local = v == "on";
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
    // --access-pass 明文只在命令行里出现一次，落盘的是加盐哈希；给空串表示清掉固定密码
    if let Some(v) = arg("--access-pass") {
        cfg.set_access_pass(&v);
    }

    // 授权模式没定过：还没有设备码的是新装，默认锁定——服务器冒充不了控制端，新控制端凭配对码加入
    // （设备前的人在“设置 → 已授权的控制端”里生成，没人在跟前的机器用 `--pair-code`，或者装的时候带 `--auth-mode auto`）；
    // 已经有设备码的是升级上来的老设备，保持自动，免得升级后同账号的控制端突然连不上
    let fresh = cfg.id.len() != 9 || !cfg.id.bytes().all(|b| b.is_ascii_digit());
    if cfg.auth_mode != "locked" && cfg.auth_mode != "auto" {
        cfg.auth_mode = if fresh { "locked" } else { "auto" }.into();
        log::info!("授权模式定为{}", if fresh { "锁定（新装默认）" } else { "自动（升级上来的设备保持原样）" });
    }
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
