# LineFacet Desktop

LineFacet 的桌面软电话（Windows / Linux，x64 / x86 / ARM64），用 **Rust** 从零编写，注册 SIP 分机后进行 PCMA/PCMU 语音通话、
**H.264 视频通话**、收发短信和录音，和安卓版、Linefacet 电脑版互通。对接 Linefacet 服务端 **V26.12.272900+**。

> 配套的安卓客户端见 LineFacet-Android。本仓库是独立的桌面端实现。

## 功能（0.10.0，与手机版一致）

- 登录：服务器地址、SIP 端口分开填写，记住密码（加密保存、自动登录），注册成功后才进入；首次使用先同意条款。
- 通话：语音 / H.264 视频、多方会议、保持、通话中拨号键、静音、录音（自动或手动，双方合成一个文件）、未接通原因与语音提示。
- 声音：与手机相同的 19 个来电铃声、14 个短信提示音、8 个等待音、钢琴拨号键音，联系人专属铃声和等待音。
- 短信：会话、多人群发、文件和彩色表情、未送达重发、搜索删除；骚扰拦截（号码、号段、关键词、隐藏号码、只接联系人、拦截记录）。
- 短信附件：图片、视频直接显示，点一下查看或播放，右键或按住弹出下载、另存为、收藏为表情；语音消息（分机之间）；回车键发送或换行可选。
- 群组短信（只限分机，服务端 V26.12.311200+ 管理）：文字、表情、图片、文件、语音，@成员和 @所有人，回复、撤回、查看已读，群主 / 管理员 / 禁言 / 全员禁言、群昵称、免打扰、转让、解散；离线消息自动补取。见 `docs/群组短信-客户端实现.md`。
- 远程语音留言、通话录音（WAV / MP3，分轨试听、导出）、拼音拨号查找、国际区号、联系人资料和头像、机构号码识别、在线更新、气泡引导、单实例、无边框窗口。
- 通话界面可收起（顶部通话条和声纹）、必应每日图片作通话背景、多选删除记录、存储空间与清理、日志导出、关闭窗口后保持在线、开机启动。
- 与手机相同的上报（设备信息、位置）和规则（定位关闭不能使用）；设置同步（提案见 `docs/server/设置同步.md`）；一个分机多台设备同时登录按服务端官方说明实现（对照见 `docs/多设备登录-客户端实现.md`）。

## 状态

从零构建中，分层推进，保证每一层可验证、不留内存/CPU 隐患：

- ✅ **引擎核心（`engine/`，纯 Rust、无系统依赖、23 项单元测试）**
  - `h264`：H.264 over RTP（RFC 6184）——单 NAL / FU-A 分片（包 ≤1300）/ SPS·PPS 用 STAP-A，去包重组成 Annex B，丢包丢残片。
  - `sdp`：H.264 的 SDP 协商——`m=video … 96`、`b=AS:1500`、`42e01f;packetization-mode=1`、`rtcp-fb nack pli / ccm fir`、独立 RTCP 端口、SDES 加密、`m=video 0` 降级；不限局域网（服务端中继）。
  - `sip`：SIP 消息编解码 + **HTTP-Digest 认证**（MD5，用 RFC 2617 向量验证）、随机 branch/tag 生成。
  - `rtp`：RTP 包编解码（跳过 CSRC/扩展）+ **有界抖动缓冲**（重排、丢旧包、满了跳头，长通话不涨内存）。
  - `srtp`：**SRTP/SRTCP，AES_CM_128_HMAC_SHA1_80**（RFC 3711）——密钥派生用 RFC 3711 B.3 向量验证，protect/unprotect 往返通过，鉴权失败即丢弃。
  - `call`：注册/呼叫状态机——REGISTER+Digest、INVITE/200/ACK、401/407 自动重试、BYE、MESSAGE(短信)、来电/挂断，事件→动作可单测。
  - `transport`：驱动器——把引擎输出路由到 UDP、向上抛呼叫事件、按时重注册（抽象 sink + 注入时间，可单测）。
- ✅ **无头客户端（`app`，默认构建，纯 std，可在本机编译运行）**：真实 UDP 传输 + 命令行,能对真实服务端完成注册、拨号、来电、短信的**信令**(媒体未接)。用环境变量配置,`cargo run -p linefacet-desktop` 即可跑。
- ✅ **`gui` 特性(eframe/egui + cpal + nokhwa + openh264,已在装好系统库的环境里编译通过)**：登录→注册→拨号/来电/通话/短信界面(事件驱动重绘,空闲 CPU≈0);**语音通话**(cpal 采集/播放 + G.711 + 8kHz 重采样 + RTP + 有界抖动缓冲);**视频通话**(nokhwa 摄像头 → openh264 H.264 编码 → RTP,收到的流解码后在界面显示,右上角本机预览)。用 `--features gui` 构建。
- ✅ **SRTP 加密**(SDES,登录勾选"加密"即用;SDP 走 RTP/SAVP + a=crypto,音视频密钥贯穿到媒体层,protect/unprotect 用 RFC 3711 向量验证过的实现)。
- ✅ **RTCP PLI/FIR 关键帧**:接通即发关键帧;收到对方 PLI/FIR → 强制 IDR;丢包 → 回发 PLI(SRTCP 下加密)。
- ✅ **通话录音**:登录勾选后,每通电话把两路音频分别写成 `recordings/<时间>/send.wav`、`recv.wav`(8kHz 单声道)。
- ✅ **文件短信 + emoji(对接服务端 V26.12.273000)**:注册时从 `X-LineFacet-Files` 发现文件服务;`GET /v1/numbers/{号码}` 判断对方是否分机——**只有分机才显示 emoji / 发文件按钮,外线号码只发文字**;发文件走 HTTP Digest 上传(`POST /v1/files`)+ SIP MESSAGE(`application/vnd.linefacet.file+json`),收到可下载;文件上传即在服务端留审计副本(界面已标注)。内置 emoji 面板(普通 Unicode 文本)。
- ✅ **收藏图片当表情包**:长按/点“收藏为表情”保存收到的图片(本地存原图),在表情条点一下即可发给当前会话——服务端副本还在就复用 id,已失效(gone)则自动重传;右键可移除。
- ✅ **收到的图片内联预览**:在“收到的文件”里直接显示缩略图(`/v1/files/{id}/preview` → egui 贴图,后台拉取)。
- ✅ **发送前压缩图片和视频**:图片缩放到长边 1600px 并重新编码 JPEG(`image` crate);视频在**系统装有 `ffmpeg`** 时转码为 H.264/AAC(长边≤1280、CRF 28),没有 ffmpeg 则按原文件发送。
- ✅ **通话中升级视频 / 切回语音 / 接受对方加视频**(re-INVITE):通话界面“🎥 切换到视频”“🔈 切回语音”按钮;引擎在同一对话内重协商(加/撤 `m=video`),对端中途撤视频会自动停流,**对端中途加视频会在本地视频端口上接受并进入视频**。
- ✅ **音频输入/输出设备选择**:拨号界面可选麦克风和扬声器(`cpal` 枚举,空=系统默认),可刷新设备列表。
- ✅ **三种界面语言（简体中文 / 繁體中文 / English）**：界面顶部可切换语言，支持“跟随系统”（按系统区域自动）或手动指定，选择会记住（`settings/lang`）。繁体用短语词表 + 简→繁逐字兜底，英文用词典，覆盖登录、拨号、来电、通话、短信、设置、日志等全部界面文案与引擎状态/通话提示，服务端错误明细、通话结束原因和控制台调试输出也随语言切换。
- ✅ **视频通话中关闭/开启摄像头**:“🚫 关闭摄像头”停止本机摄像头(nokhwa `stop_stream`,摄像头灯灭、不再发送画面),仍能看到对方;再点“📷 开启摄像头”恢复(自动补关键帧)。与“切回语音”不同——关摄像头仍在视频通话里。
- ✅ **多方会议（服务端 V26.12.300600+，只限分机）**：服务端混音、拼宫格，客户端仍只有一路通话。拨号区输入多个分机发起语音/视频会议（INVITE 到 `1202*1203`，带 `X-LineFacet-Conference: 1`）；通话中加人（两人分机通话会先 BYE，约 1 秒后呼叫“对方*新成员”）；成员列表 MESSAGE 回 200 后显示，不进短信；主持人静音/移出/结束会议；掉线后「回到会议」。外线号码不能参加。
- ✅ **客户端最低版本（服务端 V26.12.292000+）**：每次 REGISTER 带 `X-Device-Info: os=…; app=<版本>`；`403` + `X-LineFacet-Upgrade` 时显示更新提示并停止自动重新注册。
- ✅ **界面与手机版一致**（0.8.0）：同样的蓝紫渐变顶栏、圆角卡片、气泡导航（拨号 / 通话 / 短信 / 联系人 / 设置 / 更多），图标取自手机版；拨号键盘、通话记录、短信会话与聊天气泡、联系人、全屏通话界面（来电 / 呼叫中 / 通话中 / 会议成员）。自动加载系统中文字体（微软雅黑 / Noto CJK / 文泉驿 / 苹方），Windows 不再弹黑色控制台窗口。通话记录、短信、联系人、账号（不含密码）保存在用户数据目录（Windows `%APPDATA%\LineFacet`，Linux `~/.local/share/linefacet`），下载到「下载/LineFacet」。来电响铃。
- 🚧 后续打磨(需专门组件,暂未做):**回声消除**(需 WebRTC/Speex 等原生 DSP 库,会破坏纯 Rust 跨平台编译)、**视频码率自适应**(需 RTCP RR 丢包反馈 + 运行时改码率)。

> 无头模式(可直接连你的服务端联调信令)：
> ```bash
> export LINEFACET_USER=1001 LINEFACET_PASS=... LINEFACET_DOMAIN=NexusLink LINEFACET_SERVER=192.168.1.9:5060
> cargo run -p linefacet-desktop        # 然后输入 dial 1002 / sms 1002 你好 / answer / hangup / quit
> ```

## 为什么这样选型

- **Rust**：无 GC、所有权模型避免悬垂与多数泄漏；引擎只用**有界缓冲**（抖动缓冲、队列都设上限），长时间通话不会内存暴涨。
- **eframe/egui**：纯 Rust、单可执行文件，默认按需重绘，空闲不占 CPU；不内置浏览器内核，体积和内存都比 Electron 小。
- **openh264**：Cisco 的 Constrained Baseline 实现，正好对上服务端要求的 `42e01f`。

## 构建

```bash
cargo test -p linefacet-engine     # 引擎单元测试
cargo build --release --bin linefacet
```

Linux 需要 GUI/音频/摄像头系统库（见 `.github/workflows/build.yml` 的安装列表）。

## 发布新版本（GitHub Actions）

和安卓版一样手动发布：仓库 **Actions → 编译与发布 LineFacet Desktop → Run workflow**，填写：

- **版本号**：三段数字，例如 `0.6.0`，必须比已发布的最新版新。编译前写入 `Cargo.toml`，所以程序窗口标题、登录页右上角、`.deb`/`.rpm` 的版本都是这个号；工作流会核对程序里确实写入了它。
- **更新内容**：换行输入 `\n`，显示在 Release 说明里。
- **操作**：`编译并发布`（创建 Release，标签就是版本号）或 `仅编译`（产物作为工作流附件保留 3 天）。

只发布**安装包**，没有免安装的便携版：

| 平台 | x64 | x86（32 位） | ARM64 |
|---|---|---|---|
| Windows 10/11 安装向导 | `windows-x64-setup.exe` | `windows-x86-setup.exe` | `windows-arm64-setup.exe` |
| Debian/Ubuntu/Deepin/UOS/麒麟 | `amd64.deb` | `i386.deb` | `arm64.deb` |
| RHEL/Fedora/openEuler/麒麟 | `x86_64.rpm` | `i686.rpm` | `aarch64.rpm` |

- **Windows 安装向导**（Inno Setup，`packaging/windows/linefacet.iss`）：和应用同一套蓝紫配色的欢迎图与角标，简体 / 繁體 / English 按系统语言自动选择；可选「只为我安装」（无需管理员）或「为所有用户安装」；开始菜单与可选的桌面快捷方式、可选的防火墙放行；装完可直接打开；首次启动用安装时选的语言；卸载时询问是否一并删除设置与记录（默认保留）；升级覆盖安装即可。程序图标和版本号写进 exe（`app/build.rs`）。
- **Linux 安装包**：装到 `/usr/bin/linefacet`，带应用菜单项（中英文名称）、16–512 px 图标和 AppStream 信息（软件中心可显示）；推荐安装中文字体包，避免中文显示成方块。
- 安装包的图片由 `tools/gen_installer_art.py` 从应用图标生成。
- **ARM64 在 GitHub 的原生 ARM 机器上编译**（`ubuntu-22.04-arm`、`windows-11-arm`），不靠交叉编译。
- Windows ARM 用 wgpu（Direct3D 12）绘制界面：很多 ARM 电脑默认只有 OpenGL 1.1，用 OpenGL 会打不开窗口。
- 32 位 Linux 在 x64 机器上编译，只安装 i386 版开发库并让 pkg-config 指向它们；openh264 用纯 C 版本（它的 32 位汇编无法链接进 PIE 程序），视频编码会比 x64 稍慢。
- 为兼容较老 glibc（**银河麒麟 / 统信 UOS / Deepin**），Linux 在 22.04 上构建。
- 每次发布附 **`SHA256SUMS.txt`**，校验：`sha256sum -c SHA256SUMS.txt`。

## 许可

GPL-3.0-only，作者 戴戴的Linux (StephenJose-Dai)。
