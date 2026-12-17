# 会议共享的合成器（编码前合成图层）

客户端共享屏幕时，主讲人在会议页上摆的摄像头小窗、图片（协议见 [protocol.md](protocol.md) 10.6），以前是**真的显示在那台电脑的屏幕上**（Mac 一个透明置顶窗口，Windows 每层一个分层窗口），靠采集把它们拍进去。现在改成类似 OBS 的做法：**屏幕采到的每一帧，在送进编码器之前把图层叠上去**，推出去的就是合好的画面，本机屏幕上什么都不多。

为什么换：

- 透明窗口会挡住主讲人自己的操作（鼠标穿透也挡视线），共享应用窗口时还得把图层进程的窗口特意放进白名单；
- 窗口的位置、缩放、多显示器、全屏应用、Mission Control、窗口层级都会出意外；
- 摄像头去背景（只留人）在透明窗口上做不好：要逐像素透明，Windows 的分层窗口每帧整块重传，很费；
- 合成放在编码前，以后加文字、换布局、录制都在同一个地方。

代码在 `native/src/compose/`（可移植部分），各平台接入在 `native/src/video/mac_vt.rs`、`native/src/video/win_mf.rs`。

## 1. 场景清单（图层格式）

沿用 10.6 的格式，服务器只做校验和转交，不存：

```json
{ "ev": "layers", "layers": [
  { "id": "a1b2", "kind": "cam", "x": 0.78, "y": 0.7, "w": 0.2, "round": false, "matte": true },
  { "id": "c3d4", "kind": "img", "x": 0.02, "y": 0.03, "w": 0.15, "img": "logo1" }
] }
```

- `x`、`y`、`w` 是相对共享画面的比例（左上角、宽度）；高度按内容算：摄像头 `w × 9/16`（圆形时等于宽，按画面像素算成正圆），图片按图片自己的宽高比。
- 清单的顺序就是叠放次序，后面的盖在前面的上面。最多 8 层，摄像头最多一层（多出来的只认第一层），编号重复的只认第一个。
- `round` 只对摄像头有效：圆形。方形的摄像头小窗也有一点圆角（宽度的 3.5%，至少 4 像素）。
- `matte` 只对摄像头有效：去背景，只留人。客户端握手时报了 `matte: 1`，服务器才把它转成 `true`。
- 图片另走 `{ev: 'img', id, data}`（PNG / JPEG 的 base64），客户端解码一次、缓存，图层里用 `img` 引用。
- 文字图层：格式里预留 `kind: 'text'`，**这一版没做**（服务器会把不认识的 `kind` 当成图片，没有对应图片就丢掉）。

解析在 `compose/spec.rs`（`parse`、`place`、`radius`），和服务器、页面的算法一致。

## 2. 合成流程

```
页面摆图层 ──comp-layers──▶ 服务器 ──layers──▶ 客户端 meet.rs
                                                │ Compositor::set_layers / set_image
摄像头（AVFoundation / Media Foundation）──帧──▶ │ Compositor::cam_frame（可带人像遮罩）
                                                ▼
                                   Compositor::scene(画面宽, 高)
                                   = 一组“贴片”（预乘 alpha 的 BGRA 小块）
                                                │
屏幕采集（SCK / DXGI / WGC）──BGRA 帧──▶ 拷一份 ──▶ raster::blend（只碰贴片覆盖的地方）──▶ 编码器
```

关键点：

- **贴片**（`compose/raster.rs` 的 `Tile`）：每层先按目标尺寸缩放、裁切（摄像头按“铺满”裁中间）、乘上圆角和人像遮罩的 alpha、预乘，得到一块和小窗一样大的 BGRA。贴片按“图层内容 + 位置 + 尺寸”缓存：图片层只要不动就不重算；摄像头层每来一帧重算一次。
- **叠加**：`dst = 贴片 + dst × (255 − α) / 255`，逐像素整数运算，只遍历贴片覆盖的那几块，和画面大小无关。1080p 画面上一个 20% 宽的摄像头小窗约 38 万像素，CPU 上不到一毫秒。
- **版本号**：图层、图片、摄像头帧任何一个变了，`Compositor::version()` 加一。屏幕没出新画面时（静止桌面），采集那边按版本号判断要不要拿最近一幅原始画面重新叠一次，所以摄像头在动、主讲人挪小窗时，静止的屏幕上也能看到。
- **线程**：合成器是 `Arc<Compositor>`，网络线程（收图层）、摄像头回调线程（送帧）、采集编码线程（取 `scene`）共用，内部一把锁，取 `scene` 时只拷贝贴片的 `Arc`，不在锁里做像素运算之外的事。会议的视频线程启动时 `compose::set_for_thread`，采集流水线建的时候 `compose::for_thread()` 取到它（和 `displays.rs` 的做法一样，不改远控那边的接口）。远控共享不受影响：那些线程上取到的是 `None`。

## 3. 去背景（人像分割）

- **Mac**：系统 Vision 的 `VNGeneratePersonSegmentationRequest`（macOS 12 起），质量档“均衡”，输出 8 位遮罩；用 `VNSequenceRequestHandler` 跨帧复用。在摄像头回调的串行队列上做，失败的帧就不去背景（日志只报一次）。
- **Windows**：**这一版没做**。候选是 MediaPipe Selfie Segmentation（模型小、CPU 上快）或 RVM（边缘更好但要 GPU），要带模型文件和推理库（ONNX Runtime / DirectML），装包会变大，选哪个由你定。没做之前 Windows 客户端握手不报 `matte`，页面上就不出现去背景开关。
- **Linux**：不支持会议共享，不涉及。
- **边缘和闪烁**（`compose/matte.rs` 的 `Smoother`，各平台共用）：
  1. 盒式模糊羽化边缘，半径约为遮罩长边的 1/160（至少 1 像素）；
  2. 和上一帧做指数平滑（新帧占一半），压住边缘逐帧跳动；
  3. 再用 smoothstep（0.25～0.75）把半透明带收窄，头发边缘不至于一圈灰雾。
  遮罩和摄像头画面分辨率不同（Vision 的遮罩一般比画面小），合成时按摄像头画面的裁切同样缩放。

## 4. 各平台怎么接

### 4.1 Mac（`video/mac_vt.rs`、`compose/cam_mac.rs`）

- 会议线程上有合成器时，ScreenCaptureKit 改要 **BGRA**（原来非真彩时要 420v），色彩空间设 sRGB，编码会话写 BT.709 色彩标注（和真彩那条路一样）。VideoToolbox 自己把 BGRA 转 4:2:0。
- 每一帧：SCK 给的缓冲区是它自己池子里的，不能往上画，所以先从自己的 `CVPixelBufferPool` 拿一块，逐行拷过去，叠贴片，`CVBufferPropagateAttachments` 带上色彩标注，再送编码器。没有图层时不拷、原样送。
- 屏幕静止时：`VtPipeline::next` 在没有压着的新画面、离上一帧超过帧间隔时，如果合成器版本变了，就拿最近一幅原始画面重新叠一次送出去（最多等 33 毫秒醒一次，所以图层的变化很快能看到）。图层全去掉时编一帧干净的画面，免得最后一幅带图层的画面留在对端。
- 摄像头：`AVCaptureSession` + `AVCaptureVideoDataOutput`（BGRA、1280×720 预设、丢迟到的帧），回调在自己的串行队列上，限到约 15 帧（会议推流就是 15 帧）。开摄像头前检查程序包是否声明了 `NSCameraUsageDescription`（没声明系统会直接杀进程，报 `unsupported`）和系统授权状态（拒绝过报 `denied`）。

**GPU 版（以后）**：现在是 CPU 拷贝 + 叠加，1080p 一帧拷贝 8 MB 约 1～2 毫秒，会议 15 帧够用。以后要 4K、60 帧、多层大图时，把这一步换成 Metal：屏幕的 IOSurface 和贴片都作纹理，一个渲染通道画到池子里的 IOSurface 上，省掉拷贝。接口（`Compositor::scene` 出贴片）不用变。

### 4.2 Windows（`video/win_mf.rs`、`cam_win.rs`）

- 有合成器时**强制走读回路径**：不走显卡直通（`win_nv` / Media Foundation 的 GPU 输入），由 `open_gpu` 直接退回。这样采到的帧都在内存里：
  - DXGI 桌面复制（`DdaSub`）：在原来“涂黑非共享应用区域”之后、转 NV12 之前叠贴片；记下最近一幅干净画面，屏幕没变化但合成器版本变了时（每个帧间隔检查一次）拿它重新叠、重新编；
  - WGC（窗口采集后备）：映射的暂存纹理拷一份再叠。WGC 只在屏幕有变化时出帧，**这条后备路上屏幕静止时图层不会更新**（已知限制，WGC 只在桌面复制用不了时才走）。
- 摄像头沿用 `cam_win.rs`（Media Foundation 读 BGRA），帧直接交给合成器。
- 读回比显卡直通多花一点 CPU（1080p 一帧几毫秒），会议只有 15 帧，可以接受。

**GPU 版（以后）**：D3D11 里把贴片做成纹理，在桌面复制拿到的纹理上画一个带 alpha 混合的四边形，再走原来的显卡转 NV12 和硬件编码，就能恢复直通。

### 4.3 共享应用（只拍几个应用的窗口）

- Mac：图层不再是窗口，不用再把图层进程放进 SCK 的白名单。
- Windows：`sharepick.rs` 原来把图层子进程的 pid 加进“要保留的窗口”，现在只在用旧做法（下一节）时才加。

## 5. 迁移和后备

- **默认用合成器**。客户端握手报 `compose: 1`（服务器、页面据此知道图层不在本机屏幕上）。
- 旧的透明窗口做法**保留一个版本作后备**：设环境变量 `SUPERDESK_MEET_LAYERS=window` 再启动客户端，就完全走旧路（`overlay.rs`、`overlay_mac.rs`、`overlay_win.rs` 都没动），握手不报 `compose`、`matte`。下个版本确认合成器稳定后再删旧代码。
- 老客户端照常能用：它们只报 `layers: 1`，服务器、页面行为和以前一样。
- 老页面配新客户端：页面不认识 `matte`，不显示去背景开关，其余照常。

## 6. 这一版的默认选择（可以改）

| 选择 | 默认 | 说明 |
|---|---|---|
| 图层怎么出现 | 编码前合成 | 本机屏幕上看不到，主讲人在会议窗口的预览里看 |
| 旧透明窗口 | 保留一个版本 | `SUPERDESK_MEET_LAYERS=window` 切回去 |
| 摄像头镜像 | 不镜像 | 推出去的是别人看到的方向（文字是正的） |
| 摄像头分辨率 / 帧率 | 1280×720 预设、约 15 帧 | Mac；Windows 沿用 `cam_win.rs` 原来的设置 |
| 去背景 | 只有 Mac，主讲人在小窗上点开关才开 | 默认关；Windows 待定模型 |
| 人像分割质量 | 均衡 | Vision 的三档里的中间档 |
| 文字图层 | 没做，格式预留 | |
| 合成方式 | CPU | Metal / D3D11 留作以后的性能升级 |

## 7. 测试

- 可移植部分（`compose/spec.rs`、`raster.rs`、`matte.rs`、`image.rs`、`mod.rs`）有单元测试：`cd native && cargo test --no-default-features compose`。
- Mac、Windows 上要实机测，清单见 [compositor-test.md](compositor-test.md)。
