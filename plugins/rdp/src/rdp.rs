//! RDP 这一头：连接、登录（含网络级身份验证）、把服务器发来的画面更新解出来、把键鼠送过去。
//! 基于 IronRDP 的同步接口。
use anyhow::{anyhow, Context as _, Result};
use ironrdp::connector::{self, ConnectionResult, Credentials};
use ironrdp::input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp::pdu::gcc::KeyboardType;
use ironrdp::pdu::geometry::InclusiveRectangle;
use ironrdp::pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use std::net::TcpStream;
use std::time::Duration;

type Tls = tls::Stream;
type Framed = ironrdp_blocking::Framed<Tls>;

/// 登录用的身份验证只走 NTLM（账号密码），用不到域控的网络请求；真被要求走 Kerberos 时明确报错
struct NoNetwork;
impl sspi::network_client::NetworkClient for NoNetwork {
    fn send(&self, _request: &sspi::generator::NetworkRequest) -> sspi::Result<Vec<u8>> {
        Err(sspi::Error::new(sspi::ErrorKind::NoAuthenticatingAuthority, "这个插件不支持经域控（Kerberos）登录"))
    }
}

pub struct Login {
    pub user: String,
    pub pass: String,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
}

fn config(l: &Login) -> connector::Config {
    connector::Config {
        credentials: Credentials::UsernamePassword { username: l.user.clone(), password: l.pass.clone() },
        domain: l.domain.clone().filter(|d| !d.is_empty()),
        enable_tls: true,
        enable_credssp: true,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize { width: l.width, height: l.height },
        bitmap: None,
        client_build: 0,
        client_name: "SuperDesk".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(not(any(windows, target_os = "macos")))]
        platform: MajorPlatformType::UNIX,
        // 鼠标指针由本端画进画面里（软件渲染），页面上不用另外处理各种指针形状
        enable_server_pointer: true,
        pointer_software_rendering: true,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    }
}

/// 建立连接并完成登录。失败时返回给人看的原因。
/// 握手最开始那一步如果被对方立刻断开，多半是隧道还没连通（刚开始建立，或对方设备正在重启）：隔 2 秒再试，最多试 3 次
pub fn connect(target: &str, login: &Login) -> Result<Session> {
    let mut last = None;
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(2));
        }
        match connect_once(target, login) {
            // 经代理的那种不用重试：地址写错了，再试多少次都一样
            Err(e) if format!("{e:#}").starts_with(EARLY) && !format!("{e:#}").contains("代理软件") => last = Some(e),
            other => return other,
        }
    }
    Err(last.unwrap())
}

const EARLY: &str = "连接刚建立就被断开了";

/// 往插件自己目录下的 last.log 记一行（带时间）。排查连接问题用：目标地址、走到哪一步、底层错误原文。不记密码
pub fn note(line: &str) {
    use std::io::Write as _;
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) else { return };
    let path = dir.join("last.log");
    // 超过 200K 就从头再记
    if std::fs::metadata(&path).map(|m| m.len() > 200_000).unwrap_or(false) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{t} {line}");
    }
}

fn connect_once(target: &str, login: &Login) -> Result<Session> {
    let r = connect_inner(target, login);
    match &r {
        Ok(s) => note(&format!("connect {target} user={:?} size={}x{} -> OK 画面 {}x{}", login.user, login.width, login.height, s.image.width(), s.image.height())),
        Err(e) => note(&format!("connect {target} user={:?} domain={:?} size={}x{} -> FAIL {e:#}", login.user, login.domain, login.width, login.height)),
    }
    r
}

fn connect_inner(target: &str, login: &Login) -> Result<Session> {
    let addr = {
        use std::net::ToSocketAddrs as _;
        target.to_socket_addrs().context("目标地址不对")?.next().ok_or_else(|| anyhow!("目标地址解析不出来"))?
    };
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).context("连不上目标（隧道没通，或对方没开远程桌面）")?;
    note(&format!("tcp 已连上 {addr}，本端 {:?}", tcp.local_addr().ok()));
    // 本端地址是 198.18.x / 198.19.x：这条连接被本机的代理软件接走了，说明目标不是局域网里的地址
    let via_proxy = matches!(tcp.local_addr().map(|a| a.ip()), Ok(std::net::IpAddr::V4(v)) if v.octets()[0] == 198 && (v.octets()[1] == 18 || v.octets()[1] == 19));
    let looks_typo = matches!(addr.ip(), std::net::IpAddr::V4(v) if v.octets()[0] == 192 && v.octets()[1] != 168 && (160..=176).contains(&v.octets()[1]));
    tcp.set_nodelay(true).ok();
    // 握手阶段给足时间；进入画面阶段后再改成很短的超时，好和页面那一头轮流处理
    tcp.set_read_timeout(Some(Duration::from_secs(20))).ok();
    let client_addr = tcp.local_addr()?;
    let host = target.rsplit_once(':').map(|x| x.0).unwrap_or(target).to_string();

    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let mut conn = connector::ClientConnector::new(config(login), client_addr);
    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut conn).map_err(|e| {
        let raw = format!("{e:?}");
        note(&format!("connect_begin 失败原文: {raw}"));
        let low = raw.to_lowercase();
        // 还没来得及交换任何内容就读不到数据了：不是远程桌面协议层面的问题
        if low.contains("read frame") || low.contains("unexpectedeof") || low.contains("unexpected end") || low.contains("reset") || low.contains("broken pipe") {
            if via_proxy {
                anyhow!(
                    "{EARLY}：连的是 {addr}，这个地址不在本机的局域网里，连接被本机的代理软件接走后没有连通。请检查地址有没有写错{}。",
                    if looks_typo { format!("——是不是想写 192.168.{}.{}？", match addr.ip() { std::net::IpAddr::V4(v) => v.octets()[2], _ => 0 }, match addr.ip() { std::net::IpAddr::V4(v) => v.octets()[3], _ => 0 }) } else { String::new() }
                )
            } else {
                anyhow!("{EARLY}：连的是 {addr}。可能的原因：地址或端口写错了、这个端口上不是远程桌面服务；走隧道的话，可能是隧道没有连通（对方设备离线、正在重启，或对方还没同意隧道请求）。（{}）", short(&raw))
            }
        } else if low.contains("timed out") || low.contains("timeout") || low.contains("wouldblock") {
            anyhow!("等了 20 秒对方都没有回应：隧道可能没有连通，或对方的远程桌面服务没有开。（{}）", short(&raw))
        } else {
            anyhow!("和远程桌面握手失败：对方的远程桌面设置可能和本插件不兼容。（{}）", short(&raw))
        }
    })?;
    let tcp = framed.into_inner_no_leftover();
    let (tls, server_key) = tls_upgrade(tcp, &host).context("建立加密连接失败")?;
    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut conn);
    let mut framed = ironrdp_blocking::Framed::new(tls);
    let mut net = NoNetwork;
    let result = ironrdp_blocking::connect_finalize(upgraded, conn, &mut framed, &mut net, host.into(), server_key, None)
        .map_err(|e| {
            note(&format!("connect_finalize 失败原文: {e:?}"));
            anyhow!("{}", explain(&format!("{e:?}")))
        })?;
    Session::new(result, framed)
}

/// 把库里的报错翻成人话（最常见的就是账号密码不对）
fn explain(raw: &str) -> String {
    let low = raw.to_lowercase();
    // Windows 在拒绝登录时会给一个状态码，按它说出具体原因
    for (code, why) in [
        ("c000006d", "账号或密码不对"), ("c000006a", "密码不对"), ("c0000064", "没有这个账号"), ("c0000234", "这个账号已被锁定（输错次数太多）"),
        ("c0000072", "这个账号已被禁用"), ("c0000071", "密码已过期，需要先在那台电脑上改密码"), ("c0000224", "需要先在那台电脑上修改密码"),
        ("c000006e", "账号受限：空密码的账号不能远程登录，或有登录限制"), ("c000015b", "这个账号没有被允许远程登录（不在“远程桌面用户”里）"), ("c000006f", "当前时间段不允许这个账号登录"),
    ] {
        if low.contains(code) {
            return format!("登录被拒绝：{why}");
        }
    }
    // 老一点的 Windows 在账号密码不对时不回具体原因，而是在核对的那一步直接发一个“内部错误”把连接断掉
    if low.contains("read frame") || low.contains("internal error") || low.contains("unexpected end of file") || low.contains("connection reset") || low.contains("10054") {
        return format!("登录没有成功：对方在核对账号密码时断开了连接。老版本的 Windows 在账号或密码不对时就是这个表现，请先检查用户名和密码（用户名可以试试写成“电脑名\\用户名”）。（{}）", short(raw));
    }
    if low.contains("logon") || low.contains("credssp") || low.contains("ntlm") || low.contains("sspi") || low.contains("access denied") || low.contains("accessdenied") {
        format!("登录被拒绝：账号或密码不对，或这个账号不允许远程登录（{}）", short(raw))
    } else if low.contains("negotiation") || low.contains("security") {
        format!("对方的远程桌面安全设置和本插件不兼容（{}）", short(raw))
    } else {
        format!("登录失败（{}）", short(raw))
    }
}
fn short(s: &str) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() > 160 { s.chars().take(160).collect::<String>() + "…" } else { s }
}

fn tls_upgrade(stream: TcpStream, host: &str) -> Result<(Tls, Vec<u8>)> {
    let (tls, cert) = tls::upgrade(stream, host)?;
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(&cert)?;
    let key = cert.tbs_certificate.subject_public_key_info.subject_public_key.as_bytes().ok_or_else(|| anyhow!("证书公钥格式不对"))?.to_owned();
    Ok((tls, key))
}

/// 加密用系统自带的实现，不用纯 Rust 的 rustls：老一点的 Windows（Win7、Server 2008 R2 等）只支持 TLS 1.0
/// 或旧的加密套件，rustls 一概不认，握手时对方会直接断开。
///
/// macOS 上直接用 Secure Transport，并且关掉“单字节拆分”：在 TLS 1.0 下它默认把每段数据的第一个字节单独拆成
/// 一条记录（防 BEAST 攻击），而老 Windows 的登录验证（CredSSP）处理不了被拆开的数据，会回一个 internal error 断开。
/// 证书不做校验：远程桌面的证书绝大多数是机器自签的，系统自带的客户端也只是提示一下。
#[cfg(target_os = "macos")]
mod tls {
    use anyhow::{anyhow, Result};
    use security_framework::secure_transport::{HandshakeError, SslConnectionType, SslContext, SslProtocol, SslProtocolSide, SslStream};
    use std::net::TcpStream;
    pub type Stream = SslStream<TcpStream>;

    pub fn upgrade(tcp: TcpStream, _host: &str) -> Result<(Stream, Vec<u8>)> {
        let mut ctx = SslContext::new(SslProtocolSide::CLIENT, SslConnectionType::STREAM)?;
        ctx.set_protocol_version_min(SslProtocol::TLS1)?;
        ctx.set_send_one_byte_record(false)?;
        // 到“该校验服务器证书了”这一步先停下来，由我们决定继续（也就是不校验）
        ctx.set_break_on_server_auth(true)?;
        let mut r = ctx.handshake(tcp);
        let stream = loop {
            match r {
                Ok(s) => break s,
                Err(HandshakeError::Interrupted(mid)) => r = mid.handshake(),
                Err(HandshakeError::Failure(e)) => return Err(anyhow!("{e}")),
            }
        };
        super::note(&format!("TLS 握手完成，协议 {:?}", stream.context().negotiated_protocol_version().ok()));
        #[allow(deprecated)]
        let cert = stream.context().peer_trust2()?.and_then(|t| t.certificate_at_index(0)).ok_or_else(|| anyhow!("对方没有给出证书"))?.to_der();
        Ok((stream, cert))
    }
    pub fn sock(s: &Stream) -> &TcpStream {
        s.get_ref()
    }
}

#[cfg(not(target_os = "macos"))]
mod tls {
    use anyhow::{anyhow, Context as _, Result};
    use std::net::TcpStream;
    pub type Stream = native_tls::TlsStream<TcpStream>;

    pub fn upgrade(tcp: TcpStream, host: &str) -> Result<(Stream, Vec<u8>)> {
        let connector = native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .min_protocol_version(Some(native_tls::Protocol::Tlsv10))
            .use_sni(false)
            .build()
            .context("初始化加密组件失败")?;
        let tls = connector.connect(host, tcp).map_err(|e| match e {
            native_tls::HandshakeError::Failure(e) => anyhow!("{e}"),
            native_tls::HandshakeError::WouldBlock(_) => anyhow!("握手超时"),
        })?;
        let cert = tls.peer_certificate()?.ok_or_else(|| anyhow!("对方没有给出证书"))?.to_der()?;
        Ok((tls, cert))
    }
    pub fn sock(s: &Stream) -> &TcpStream {
        s.get_ref()
    }
}

/// 页面那一头发来的键鼠动作
pub enum Input {
    Move(u16, u16),
    Button(u8, bool),
    Wheel(i16, bool),
    Key(u8, bool, bool),
    ReleaseAll,
}

pub enum Event {
    /// 画面上这一块变了
    Dirty(InclusiveRectangle),
    /// 服务器重新协商后画面尺寸变了
    Resized(u16, u16),
    /// 对方结束了会话
    Closed(String),
}

pub struct Session {
    framed: Framed,
    stage: ActiveStage,
    pub image: DecodedImage,
    input: Database,
    /// 收到的数据条数、其中解不了被跳过的条数、连续解不了的条数
    seen: u64,
    bad: u64,
    bad_streak: u32,
    /// 画过多少块
    pub painted: u64,
    /// 服务器要求“停用后重新协商”时用它重走一遍能力协商
    factory: connector::connection_activation::ConnectionActivationFactory,
}

/// 老一点的 Windows 会把好几条更新拼在同一个包里发（一个 MCS 数据包里连着多个 Share Control PDU），
/// 而解码库只认“一包一条”。这里把这种包拆开，每条重新套上包头，变成库认识的样子。
/// 不是这种情况（或者格式看不懂）就返回 None，原样交给库处理
fn split_packed(frame: &[u8]) -> Option<Vec<Vec<u8>>> {
    // TPKT(4) + X224 数据头(02 f0 80) + MCS SendDataIndication(68) + 发起者(2) + 通道(2) + 标志(1) + 长度(1 或 2)
    if frame.len() < 16 || frame[0] != 3 || frame[4..7] != [0x02, 0xf0, 0x80] || frame[7] != 0x68 {
        return None;
    }
    let (len, off) = if frame[13] & 0x80 != 0 { ((usize::from(frame[13] & 0x7f) << 8) | usize::from(frame[14]), 15) } else { (usize::from(frame[13]), 14) };
    let data = frame.get(off..off + len)?;
    let mut parts = Vec::new();
    let mut pos = 0;
    while pos + 6 <= data.len() {
        let total = usize::from(u16::from_le_bytes([data[pos], data[pos + 1]]));
        if total < 6 || pos + total > data.len() {
            return None;
        }
        parts.push(&data[pos..pos + total]);
        pos += total;
    }
    if parts.len() < 2 || pos != data.len() {
        return None;
    }
    Some(
        parts
            .into_iter()
            .map(|p| {
                let mut out = Vec::with_capacity(p.len() + 16);
                out.extend_from_slice(&[3, 0, 0, 0, 0x02, 0xf0, 0x80, 0x68]);
                out.extend_from_slice(&frame[8..13]); // 发起者、通道、标志照抄
                if p.len() < 0x80 {
                    out.push(p.len() as u8);
                } else {
                    out.push(0x80 | (p.len() >> 8) as u8);
                    out.push(p.len() as u8);
                }
                out.extend_from_slice(p);
                let n = out.len() as u16;
                out[2..4].copy_from_slice(&n.to_be_bytes());
                out
            })
            .collect(),
    )
}

fn hex(b: &[u8], n: usize) -> String {
    b.iter().take(n).map(|x| format!("{x:02x}")).collect()
}

impl Session {
    fn new(r: ConnectionResult, framed: Framed) -> Result<Self> {
        let image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, r.desktop_size.width, r.desktop_size.height);
        let factory = r.activation_factory.clone();
        let stage = ActiveStageBuilder {
            static_channels: r.static_channels,
            user_channel_id: r.user_channel_id,
            io_channel_id: r.io_channel_id,
            message_channel_id: r.message_channel_id,
            share_id: r.share_id,
            compression_type: r.compression_type,
            enable_server_pointer: r.enable_server_pointer,
            pointer_software_rendering: r.pointer_software_rendering,
        }
        .build();
        // 画面阶段：读超时设得很短，没数据就马上回去看页面那边有没有键鼠要送
        tls::sock(framed.get_inner().0).set_read_timeout(Some(Duration::from_millis(4))).ok();
        Ok(Self { framed, stage, image, input: Database::new(), seen: 0, bad: 0, bad_streak: 0, painted: 0, factory })
    }

    fn handle(&mut self, outs: Vec<ActiveStageOutput>, events: &mut Vec<Event>) -> Result<()> {
        for o in outs {
            match o {
                ActiveStageOutput::ResponseFrame(f) => self.framed.write_all(&f).context("发送失败")?,
                ActiveStageOutput::GraphicsUpdate(r) => {
                    self.painted += 1;
                    // 第一块画面到了记一笔：这才算真的“出画面”
                    if self.painted == 1 {
                        note(&format!("第一块画面到了：({},{})-({},{})，此前共收到 {} 条数据、跳过 {} 条", r.left, r.top, r.right, r.bottom, self.seen, self.bad));
                    }
                    events.push(Event::Dirty(r));
                }
                ActiveStageOutput::Terminate(reason) => events.push(Event::Closed(format!("{reason}"))),
                ActiveStageOutput::DeactivateAll => self.reactivate(events)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// 服务器发了“全部停用”：它要重新协商一遍能力（老版本的 Windows 在登录完成后常这么做，比如要换分辨率或色深）。
    /// 不配合的话服务器会一直等，画面就停在第一帧。这里按协议把协商重走一遍，再把画面处理器换成新的
    fn reactivate(&mut self, events: &mut Vec<Event>) -> Result<()> {
        use ironrdp::connector::connection_activation::ConnectionActivationState;
        note("服务器要求重新协商（Deactivate All），开始重走能力协商");
        tls::sock(self.framed.get_inner().0).set_read_timeout(Some(Duration::from_secs(15))).ok();
        let mut seq = self.factory.create();
        let mut buf = ironrdp::core::WriteBuf::new();
        let done = loop {
            // 推进一步：这一步需要服务器的数据就先读一条，然后把该回的内容发回去
            use ironrdp::connector::Sequence as _;
            buf.clear();
            let fail = |stage: &str, e: String| {
                note(&format!("重新协商失败（{stage}）原文: {e}"));
                anyhow!("和远程桌面重新协商失败（{stage}）")
            };
            let written = match seq.next_pdu_hint() {
                Some(hint) => {
                    let pdu = self.framed.read_by_hint(hint).map_err(|e| fail("读取", format!("{e:?}")))?;
                    note(&format!("  协商中收到 len={} head={}", pdu.len(), hex(&pdu, 28)));
                    seq.step(&pdu, &mut buf).map_err(|e| fail("处理", format!("{e:?}")))?
                }
                None => seq.step_no_input(&mut buf).map_err(|e| fail("处理", format!("{e:?}")))?,
            };
            if let Some(n) = written.size() {
                self.framed.write_all(&buf[..n]).map_err(|e| fail("发送", format!("{e:?}")))?;
            }
            if let ConnectionActivationState::Finalized { desktop_size, share_id, enable_server_pointer, pointer_software_rendering } = seq.connection_activation_state() {
                break (desktop_size, share_id, enable_server_pointer, pointer_software_rendering);
            }
        };
        tls::sock(self.framed.get_inner().0).set_read_timeout(Some(Duration::from_millis(4))).ok();
        let (size, share_id, server_pointer, soft_pointer) = done;
        note(&format!("重新协商完成：画面 {}x{}", size.width, size.height));
        self.stage.set_fastpath_processor(
            ironrdp::session::fast_path::ProcessorBuilder {
                io_channel_id: self.factory.io_channel_id(),
                user_channel_id: self.factory.user_channel_id(),
                share_id,
                enable_server_pointer: server_pointer,
                pointer_software_rendering: soft_pointer,
                bulk_decompressor: None,
            }
            .build(),
        );
        self.stage.set_share_id(share_id);
        self.stage.set_enable_server_pointer(server_pointer);
        if size.width != self.image.width() || size.height != self.image.height() {
            self.image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, size.width, size.height);
            events.push(Event::Resized(size.width, size.height));
        }
        Ok(())
    }

    /// 读服务器发来的数据，直到暂时没有了（或攒够一批）。返回这段时间里画面哪些地方变了
    pub fn pump(&mut self, events: &mut Vec<Event>) -> Result<()> {
        for _ in 0..64 {
            let (action, payload) = match self.framed.read_pdu() {
                Ok(x) => x,
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(()),
                Err(e) => return Err(anyhow!("连接断开：{e}")),
            };
            self.seen += 1;
            // 前 30 条数据各记一行（类型、长度、开头几个字节），出问题时能看出卡在哪一种消息上
            if self.seen <= 30 {
                note(&format!("pdu #{} {:?} len={} head={}", self.seen, action, payload.len(), hex(&payload, 24)));
            }
            // 一个包里拼了多条更新的，拆开逐条处理
            if let Some(parts) = split_packed(&payload) {
                if self.seen <= 30 {
                    note(&format!("  这个包里拼了 {} 条，拆开处理", parts.len()));
                }
                for part in parts {
                    match self.stage.process(&mut self.image, action, &part) {
                        Ok(outs) => {
                            self.bad_streak = 0;
                            self.handle(outs, events)?;
                        }
                        Err(e) => {
                            self.bad += 1;
                            if self.bad <= 40 {
                                note(&format!("跳过解不了的数据（拆包后）#{} len={} head={} 原因: {e:?}", self.seen, part.len(), hex(&part, 48)));
                            }
                        }
                    }
                }
                continue;
            }
            match self.stage.process(&mut self.image, action, &payload) {
                Ok(outs) => {
                    self.bad_streak = 0;
                    self.handle(outs, events)?;
                }
                // 单条消息解不了不结束会话：老版本的 Windows 会发一些这个库不认识的控制消息（和画面无关），跳过即可。
                // 连续 200 条都解不了才认为真的出了问题
                Err(e) => {
                    self.bad += 1;
                    self.bad_streak += 1;
                    if self.bad <= 40 {
                        note(&format!("跳过解不了的数据 #{} {:?} len={} head={} 原因: {e:?}", self.seen, action, payload.len(), hex(&payload, 48)));
                    }
                    if self.bad_streak >= 200 {
                        return Err(anyhow!("连续 200 条数据都无法处理，对方的远程桌面可能和本插件不兼容（最后一条：{e}）"));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn send(&mut self, inputs: Vec<Input>, events: &mut Vec<Event>) -> Result<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        let mut fast = Vec::new();
        for i in inputs {
            match i {
                Input::Move(x, y) => fast.extend(self.input.apply([Operation::MouseMove(MousePosition { x, y })])),
                Input::Button(b, down) => {
                    if let Some(b) = MouseButton::from_web_button(b) {
                        fast.extend(self.input.apply([if down { Operation::MouseButtonPressed(b) } else { Operation::MouseButtonReleased(b) }]));
                    }
                }
                Input::Wheel(units, vertical) => fast.extend(self.input.apply([Operation::WheelRotations(WheelRotations { is_vertical: vertical, rotation_units: units })])),
                Input::Key(code, ext, down) => {
                    let sc = Scancode::from_u8(ext, code);
                    fast.extend(self.input.apply([if down { Operation::KeyPressed(sc) } else { Operation::KeyReleased(sc) }]));
                }
                Input::ReleaseAll => fast.extend(self.input.release_all()),
            }
        }
        let outs = self.stage.process_fastpath_input(&mut self.image, &fast).map_err(|e| anyhow!("发送键鼠出错：{e}"))?;
        self.handle(outs, events)
    }

    pub fn shutdown(&mut self) {
        if let Ok(outs) = self.stage.graceful_shutdown() {
            let mut ev = Vec::new();
            let _ = self.handle(outs, &mut ev);
        }
    }

    /// 取出画面上一块区域的像素（RGBA，不透明），给页面画
    pub fn pixels(&self, r: &InclusiveRectangle) -> (u16, u16, u16, u16, Vec<u8>) {
        let (iw, ih) = (self.image.width(), self.image.height());
        let (x0, y0) = (r.left.min(iw.saturating_sub(1)), r.top.min(ih.saturating_sub(1)));
        let (x1, y1) = (r.right.min(iw.saturating_sub(1)), r.bottom.min(ih.saturating_sub(1)));
        let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
        let stride = self.image.stride();
        let data = self.image.data();
        let mut out = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
        for y in y0..=y1 {
            let s = usize::from(y) * stride + usize::from(x0) * 4;
            out.extend_from_slice(&data[s..s + usize::from(w) * 4]);
        }
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        (x0, y0, w, h, out)
    }
}

#[cfg(test)]
mod tests {
    use super::split_packed;

    /// 按日志里见到的格式造一个包：包头和实测的第一条数据一样，里面连着放 3 条 Share Control PDU
    fn packed(parts: &[Vec<u8>]) -> Vec<u8> {
        let data: Vec<u8> = parts.concat();
        let mut f = vec![3, 0, 0, 0, 0x02, 0xf0, 0x80, 0x68, 0x00, 0x01, 0x03, 0xeb, 0x70];
        if data.len() < 0x80 {
            f.push(data.len() as u8);
        } else {
            f.push(0x80 | (data.len() >> 8) as u8);
            f.push(data.len() as u8);
        }
        f.extend_from_slice(&data);
        let n = f.len() as u16;
        f[2..4].copy_from_slice(&n.to_be_bytes());
        f
    }
    fn pdu(total: usize, fill: u8) -> Vec<u8> {
        let mut p = vec![fill; total];
        p[0..2].copy_from_slice(&(total as u16).to_le_bytes());
        p[2..4].copy_from_slice(&[0x17, 0x00]);
        p
    }

    #[test]
    fn splits_and_rewraps() {
        // 22 字节 + 93 字节 + 300 字节（最后一条超过 127，长度要用两个字节表示）
        let parts = vec![pdu(22, 1), pdu(93, 2), pdu(300, 3)];
        let out = split_packed(&packed(&parts)).expect("应当拆开");
        assert_eq!(out.len(), 3);
        for (o, p) in out.iter().zip(&parts) {
            // 每条都是一个完整的、只含一条 PDU 的包：TPKT 长度对得上，包头照抄，内容原样
            assert_eq!(usize::from(u16::from_be_bytes([o[2], o[3]])), o.len());
            assert_eq!(&o[..13], &[3, 0, o[2], o[3], 0x02, 0xf0, 0x80, 0x68, 0x00, 0x01, 0x03, 0xeb, 0x70]);
            assert!(o.ends_with(p));
            // 拆出来的每条不会再被当成“拼包”
            assert!(split_packed(o).is_none());
        }
        // 长度字段：小于 128 一个字节，否则两个字节
        assert_eq!(out[0][13], 22);
        assert_eq!(&out[2][13..15], &[0x81, 0x2c]);
    }

    #[test]
    fn leaves_normal_frames_alone() {
        // 只有一条的正常包不动
        assert!(split_packed(&packed(&[pdu(200, 7)])).is_none());
        // 长度对不上的（数据被截断、里面的长度是乱的）不动，交给解码库照常报错
        let mut bad = packed(&[pdu(22, 1), pdu(40, 2)]);
        bad.truncate(bad.len() - 5);
        assert!(split_packed(&bad).is_none());
        // 快速通道的包（不是 03 开头）不动
        assert!(split_packed(&[0x00, 0x10, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]).is_none());
    }
}
