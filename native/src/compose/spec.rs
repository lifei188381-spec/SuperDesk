//! 场景清单：主讲人在会议页面上摆的图层，经服务器转过来（docs/compositor.md 第 2 节）。
//! 校验规则和服务器的 comp-layers 一致（server/meet.js），这里再校一遍：清单来自网络，不能指望对端
use serde_json::Value;

/// 最多几个图层（和服务器一致）
pub const MAX_LAYERS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 本机摄像头
    Cam,
    /// 主讲人上传的图片（PNG / JPEG，经 img 事件传过来，按编号引用）
    Img,
}

/// 一个图层。位置、大小都是画布的比例：x、y 是左上角（分别按画布宽、高算），w 按画布宽算；
/// 高由内容决定：摄像头 16:9（圆形 1:1），图片按它自己的宽高比
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: String,
    pub kind: Kind,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    /// 摄像头小窗是圆的
    pub round: bool,
    /// 图片编号（kind = Img 时）
    pub img: String,
    /// 摄像头去掉人像背景（kind = Cam 时，这台电脑支持才生效）
    pub matte: bool,
}

/// 编号：1～40 个字母、数字、下划线、减号（和服务器的 /^[\w-]{1,40}$/ 一致）
pub fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn num(v: &Value, lo: f64, hi: f64) -> f64 {
    match v.as_f64() {
        Some(f) if f.is_finite() => f.clamp(lo, hi),
        _ => lo,
    }
}

/// 解析一份清单。不合规的图层丢掉，超出个数的截掉；摄像头只留第一个。数组里的顺序就是叠放顺序（后面的盖在上面）
pub fn parse(v: &Value) -> Vec<Layer> {
    let Some(list) = v.as_array() else { return Vec::new() };
    let mut out: Vec<Layer> = Vec::new();
    for l in list.iter().take(MAX_LAYERS) {
        let id = l["id"].as_str().unwrap_or_default();
        if !valid_id(id) || out.iter().any(|o| o.id == id) {
            continue;
        }
        let kind = if l["kind"] == "cam" { Kind::Cam } else { Kind::Img };
        let img = l["img"].as_str().filter(|s| valid_id(s)).unwrap_or_default().to_string();
        if kind == Kind::Img && img.is_empty() {
            continue;
        }
        if kind == Kind::Cam && out.iter().any(|o| o.kind == Kind::Cam) {
            continue;
        }
        out.push(Layer {
            id: id.to_string(),
            kind,
            x: num(&l["x"], 0.0, 1.0),
            y: num(&l["y"], 0.0, 1.0),
            w: num(&l["w"], 0.02, 1.0),
            round: l["round"] == true,
            img: if kind == Kind::Img { img } else { String::new() },
            matte: kind == Kind::Cam && l["matte"] == true,
        });
    }
    out
}

/// 图层在画布上的像素位置（可能超出画布，画的时候再裁）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    /// 和画布 (0, 0, cw, ch) 相交的部分；完全在外面时返回 None
    pub fn clip(&self, cw: u32, ch: u32) -> Option<Rect> {
        let x0 = self.x.max(0);
        let y0 = self.y.max(0);
        let x1 = (self.x as i64 + self.w as i64).min(cw as i64);
        let y1 = (self.y as i64 + self.h as i64).min(ch as i64);
        if x1 <= x0 as i64 || y1 <= y0 as i64 {
            return None;
        }
        Some(Rect { x: x0, y: y0, w: (x1 - x0 as i64) as u32, h: (y1 - y0 as i64) as u32 })
    }
}

/// 按画布大小算图层的像素位置。aspect：内容的宽 / 高（图片自己的；摄像头传 None 按 16:9 或圆形 1:1）
pub fn place(l: &Layer, cw: u32, ch: u32, aspect: Option<f64>) -> Rect {
    let w = l.w * cw as f64;
    let h = match l.kind {
        Kind::Cam if l.round => w,
        Kind::Cam => w * 9.0 / 16.0,
        Kind::Img if l.round => w,
        Kind::Img => w / aspect.filter(|a| a.is_finite() && *a > 0.0).unwrap_or(1.0),
    };
    Rect {
        x: (l.x * cw as f64).round() as i32,
        y: (l.y * ch as f64).round() as i32,
        w: (w.round() as u32).max(2),
        h: (h.round() as u32).max(2),
    }
}

/// 圆角半径（像素）：圆形图层是宽的一半，方形摄像头按宽的 3.5%、至少 4 像素；普通图片不切圆角
pub fn radius(l: &Layer, r: &Rect) -> f32 {
    if l.round {
        return r.w as f32 / 2.0;
    }
    match l.kind {
        Kind::Cam => (r.w as f32 * 0.035).max(4.0),
        Kind::Img => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_clamps_and_filters() {
        let v = json!([
            { "id": "a", "kind": "cam", "x": -1, "y": 2, "w": 5, "round": true, "matte": true },
            { "id": "b", "kind": "cam", "x": 0.1, "y": 0.1, "w": 0.2 },
            { "id": "c", "kind": "img", "x": 0.5, "y": 0.5, "w": 0.001, "img": "p1" },
            { "id": "d", "kind": "img", "x": 0.5, "y": 0.5, "w": 0.3 },
            { "id": "bad id", "kind": "img", "img": "p1" },
            { "id": "c", "kind": "img", "img": "p2" },
            { "id": "e", "kind": "weird", "x": "x", "w": null, "img": "p3" },
        ]);
        let l = parse(&v);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0], Layer { id: "a".into(), kind: Kind::Cam, x: 0.0, y: 1.0, w: 1.0, round: true, img: String::new(), matte: true });
        assert_eq!(l[1].id, "c");
        assert_eq!(l[1].w, 0.02);
        // 不认识的类型按图片算（和服务器一致），没给的数字取下限
        assert_eq!(l[2].kind, Kind::Img);
        assert_eq!((l[2].x, l[2].w), (0.0, 0.02));
        assert!(parse(&json!({})).is_empty());
    }

    #[test]
    fn parse_limits_count() {
        let v: Vec<Value> = (0..20).map(|i| json!({ "id": format!("l{i}"), "kind": "img", "img": "p", "w": 0.1 })).collect();
        assert_eq!(parse(&Value::Array(v)).len(), MAX_LAYERS);
    }

    #[test]
    fn matte_and_round_only_on_cam() {
        let l = parse(&json!([{ "id": "i", "kind": "img", "img": "p", "round": true, "matte": true }]));
        assert!(l[0].round && !l[0].matte);
    }

    #[test]
    fn place_and_clip() {
        let cam = Layer { id: "c".into(), kind: Kind::Cam, x: 0.75, y: 0.9, w: 0.25, round: false, img: String::new(), matte: false };
        let r = place(&cam, 1920, 1080, None);
        assert_eq!(r, Rect { x: 1440, y: 972, w: 480, h: 270 });
        // 下边超出画布：裁掉
        assert_eq!(r.clip(1920, 1080), Some(Rect { x: 1440, y: 972, w: 480, h: 108 }));
        let round = Layer { round: true, ..cam.clone() };
        assert_eq!(place(&round, 1920, 1080, None).h, 480);
        let img = Layer { kind: Kind::Img, img: "p".into(), ..cam.clone() };
        assert_eq!(place(&img, 1920, 1080, Some(2.0)).h, 240);
        assert_eq!(Rect { x: 2000, y: 0, w: 10, h: 10 }.clip(1920, 1080), None);
        assert_eq!(Rect { x: -5, y: -5, w: 10, h: 10 }.clip(1920, 1080), Some(Rect { x: 0, y: 0, w: 5, h: 5 }));
        assert_eq!(radius(&cam, &r), 16.8);
        assert_eq!(radius(&round, &Rect { x: 0, y: 0, w: 100, h: 100 }), 50.0);
    }
}
