//! 短码配对的密码学部分：CPace（ristretto255 上的 PAKE），和网页端 web/pair.js 逐字节一致（协议 docs/protocol.md 第 3.4 节）。
//! 只依赖外部 crate、不碰本程序的其他模块，方便单独拿出来和别的实现核对。
//!
//! 一轮：控制端发 {sid, ctl, y=Yc}；设备算 G = map(SHA-512("sd1-pair-g\n码\n设备码\nsid\nctl"))，
//! 随机 y，回 Yd = y·G 和确认码；双方的共享点 K = y·Yc = yc·Yd。
//! ISK = SHA-512("sd1-pair-k\nsid\nctl\ndev\n" || Yc || Yd || K)，确认码 = HMAC-SHA256(ISK, "sd1-pair-dev" / "sd1-pair-ctl")。
use base64::Engine;
use curve25519_dalek::ristretto::{CompressedRistretto, RistrettoPoint};
use curve25519_dalek::scalar::Scalar;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha512};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// 码只认数字：输入里的空格、短横线都去掉
pub fn norm_code(c: &str) -> String {
    c.chars().filter(|c| c.is_ascii_digit()).collect()
}

fn generator(code: &str, device: &str, sid: &str, ctl: &str) -> RistrettoPoint {
    let h: [u8; 64] = Sha512::digest(format!("sd1-pair-g\n{code}\n{device}\n{sid}\n{ctl}").as_bytes()).into();
    RistrettoPoint::from_uniform_bytes(&h)
}

fn confirm(sid: &str, ctl: &str, dev: &str, yc: &[u8; 32], yd: &[u8; 32], k: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let mut h = Sha512::new();
    h.update(format!("sd1-pair-k\n{sid}\n{ctl}\n{dev}\n").as_bytes());
    h.update(yc);
    h.update(yd);
    h.update(k);
    let isk = h.finalize();
    let mac = |label: &[u8]| -> [u8; 32] {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&isk).expect("HMAC 接受任意长度的键");
        m.update(label);
        m.finalize().into_bytes().into()
    };
    (mac(b"sd1-pair-dev"), mac(b"sd1-pair-ctl"))
}

/// 设备一侧算出的东西：回给控制端的点和确认码，以及等着对方回的确认码
pub struct Responded {
    pub y: String,
    pub mac: String,
    pub expect: [u8; 32],
}

/// 设备一侧：收到控制端的第 1 步（sid、ctl、y），算自己的点和确认码。对方的点不合法返回 None。
/// `y` 是这一轮的随机标量（`scalar_from_wide` 生成）
pub fn respond(device: &str, code: &str, dev_pub: &str, sid: &str, ctl: &str, yc_b64: &str, y: &Scalar) -> Option<Responded> {
    let yc: [u8; 32] = B64.decode(yc_b64).ok()?.try_into().ok()?;
    if yc == [0u8; 32] {
        return None;
    }
    let pc = CompressedRistretto(yc).decompress()?;
    let yd = (generator(&norm_code(code), device, sid, ctl) * y).compress().to_bytes();
    let k = (pc * y).compress().to_bytes();
    if k == [0u8; 32] {
        return None;
    }
    let (d, c) = confirm(sid, ctl, dev_pub, &yc, &yd, &k);
    Some(Responded { y: B64.encode(yd), mac: B64.encode(d), expect: c })
}

/// 核对控制端回的确认码（逐字节比较不提前退出）
pub fn check_mac(expect: &[u8; 32], got_b64: &str) -> bool {
    let Ok(got) = B64.decode(got_b64) else { return false };
    got.len() == 32 && got.iter().zip(expect.iter()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
}

/// 64 个随机字节归约成标量
pub fn scalar_from_wide(b: &[u8; 64]) -> Scalar {
    Scalar::from_bytes_mod_order_wide(b)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // 对照样例由 web/pair.js 生成（server/test/pair.test.js 里有同一组），两边必须逐字节一致
    #[test]
    fn matches_web() {
        let v = crate::pake::tests::VECTOR;
        let mut yb = [0u8; 32];
        yb[..v.yd_scalar.len()].copy_from_slice(v.yd_scalar);
        let r = respond(v.device, v.code, v.dev, v.sid, v.ctl, v.yc, &Scalar::from_bytes_mod_order(yb)).unwrap();
        assert_eq!(r.y, v.yd);
        assert_eq!(r.mac, v.mac_dev);
        assert!(check_mac(&r.expect, v.mac_ctl));
        assert!(!check_mac(&r.expect, v.mac_dev));
        // 码不对：确认码对不上
        let w = respond(v.device, "654321", v.dev, v.sid, v.ctl, v.yc, &Scalar::from_bytes_mod_order(yb)).unwrap();
        assert_ne!(w.mac, v.mac_dev);
        assert!(respond(v.device, v.code, v.dev, v.sid, v.ctl, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", &Scalar::ONE).is_none());
    }

    pub struct Vector {
        pub device: &'static str,
        pub code: &'static str,
        pub sid: &'static str,
        pub ctl: &'static str,
        pub dev: &'static str,
        pub yc: &'static str,
        pub yd_scalar: &'static [u8],
        pub yd: &'static str,
        pub mac_dev: &'static str,
        pub mac_ctl: &'static str,
    }
    pub const VECTOR: Vector = Vector {
        device: "123456789",
        code: "123 456",
        sid: "AAECAwQFBgcICQoLDA0ODw",
        ctl: "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC",
        dev: "DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD",
        yc: "qDJf1o15jOa6pSczdIgPNZF1mt1w5WG7I4g2KRzQghw",
        yd_scalar: &[0x2a, 0x17, 0x99, 0x03],
        yd: "Inz_2zkZsUYVtjsbNvyyO95PR8KONS3XxWpQ_Ff6EzM",
        mac_dev: "LxdXHvHtVTL44FwDgsCXnR7Rhsaj2svx_UbQlnMTpEU",
        mac_ctl: "FKM37I1iWaoIXnj5u_Da2xiv8mG54-o4kFsqiTPrVEQ",
    };
}
