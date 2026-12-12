# 在 Skyward Recovery 中运行 AERA 插件

从 `0.5.2.raphael.test24` 起，Skyward 在「工具软件 → AERA 插件」扫描原有的 `/sdcard/Skyward/plugin` 目录。内置浏览器已移除，文件管理器也不再直接启动 `.aerap`。旧 `plugin.toml` 不再读取；不会迁移或删除旧插件和便签数据。媒体播放器不变。

1. 从 [AERA-Plugins](https://github.com/AERA-Plugins) 取得官方 ARM64 `.aerap`，直接放在 `/sdcard/Skyward/plugin`（不递归扫描子目录）。已校验的包是 AERA-SysInfo 0.1.3 和 AERA-Browser 1.5.6；Raphael 请用 `test26` 或更新的含隔离启动器的构建。
2. 在「设置 → 调试 → AERA 插件」打开「允许运行 AERA 插件」。默认只列出官方签名包；信任第三方包时才打开「允许非官方 AERA 插件」。授权会保存，关闭主开关也会关闭非官方权限。
3. 解锁并挂载内部存储，在「工具软件 → AERA 插件」点选插件直接启动，无需再次确认。非官方包会标注来源状态，更新包后可用右上角刷新按钮重新扫描。Browser 启动前仍需连接能获取 DNS 的 Wi-Fi；运行时仍会校验哈希并解包到 `/tmp`。

**root 权限不是沙箱。** 插件可以直接读写 Recovery 可访问的数据、设备和分区。签名只证明包的来源，不能保证插件的行为。Skyward 不会替插件执行 Host API 的备份、恢复或镜像共享等代理操作。

兼容性按包声明的协议与宿主能力判断，不按插件名称或 ID 筛选。符合通用 Host API 2 契约的 ARM64 `ui-runtime` 不需要为每个插件单独适配。Skyward 提供页面、按钮、状态、指标与页面内侧滑返回；顶部和实体返回键仍可退出插件。桌面画面、后台会话和文件选择等未实现的可选能力不会在握手中宣告。旧版专用 `app-runtime` 会标记「当前不支持」且不可启动。

### 字体主题扩展

插件列表可直接应用无执行入口、无权限声明的 `theme-extension` 字体包（单个 `font.ttf` 或 `font.otf`，不超过 32 MiB）。Skyward 记住选中的字体包，重启后先用默认字体，待 Data 解密且机主内部存储可读时，再校验并自动加载。移动、替换字体包或撤销所需的 AERA 权限时会使用默认字体；更新包后需重新选中。在插件列表选择「恢复默认字体」可清除保存的选择。

Recovery 界面缺字时仍由内置字体补齐，终端保留原等宽字体。AERA 浏览器新会话会在只读隔离环境内使用同一字体作为网页通用字体；网页显式指定的字体和等宽字体不受影响。不写入系统字体目录，也不会因此向浏览器开放 Data。

`python3 scripts/package-aera-misans.py` 使用仓库中的原始 `MiSansVF.ttf` 生成 `target/aera-plugins/MiSans-VF-1.0.0.aerap`。整个原文件原样封装，不裁减字形或可变轴。该包未签名，测试时需要打开「允许非官方 AERA 插件」。

SysInfo 使用 Host API 2 的握手、页面、按钮、指标分组、状态和退出。Browser 1.5.6 使用 [上游独立浏览器帧协议](https://github.com/AERA-Plugins/browser/blob/v1.5.6/source/protocol.hpp)，不走 API 2 的 root 会话，也不会在隔离失败时退回 root。浏览器以专用 UID/GID、只读运行时、私有挂载和 seccomp 启动，仅开放联网及渲染需要的 GPU 与分配器设备。支持页面、触控、地址栏、前进、后退、刷新、基本键盘及下文所述的受限下载；不开放音频、一般共享存储或持久浏览数据。RetroArch、Telegram 等其他专用包不受支持。

官方浏览器包声明 `download-storage` 后可下载普通 HTTP(S) 附件。从 `test35` 起，复用原有 `Skyward` 目录，完成文件保存到 `/sdcard/Skyward/Download`，同名文件追加编号，不覆盖原件；旧的小写目录及文件不会自动迁移或删除。浏览器只能写入本次会话的暂存目录，不能读取已有下载。关闭浏览器会中断未完成的下载并清理暂存目录。验证并挂载磁盘上的下载暂存目录后，启动器不再额外限制单文件为 256 MiB；下载仍受存储可用空间及文件系统上限约束，浏览器的 RAM 临时目录配额不变。

下载进度和结果显示在地址栏上方，与网页加载错误分行显示。排障用 `adb shell dmesg | Select-String 'AERA download'`，日志只记录下载编号和状态，不记录文件名或网址。若没有下载事件，检查链接是否为当前窗口的普通 HTTP(S) 附件；官方 1.5.6 会拒绝新窗口导航，宿主无法接管引擎没有发出的下载。

从 `test36` 起，点浏览器右上角「任务」打开加载管理器。网页区显示当前地址、加载进度和错误，可以停止网页加载；下载区按编号显示本次会话的任务，可以分别取消进行中的下载。管理器打开时不向网页发送触摸，也不绘制网页帧；返回键或再次点「任务」回到网页。会话异常结束时，未完成任务标记为中断，重试浏览器后开始新列表。已保存的文件不受影响。

Raphael 上用同一 APK 响应做了对照：经 302 跳转并带 `Content-Disposition: attachment` 时，官方 worker 发出下载事件；移除该响应头时，worker 只报告 `Frame load interrupted`。从电脑访问酷安 CDN 直链也观察到 `200 application/vnd.android.package-archive` 且没有附件头；真机收到的响应头未直接抓取。

`scripts/aera-browser-response-policy.patch` 是上游 `v1.5.6` 的通用源码补丁，不依赖站点、文件名后缀或查询参数。HTTP(S) 主框架的 `200` 响应，如果 WebKit 无法显示且 MIME 表示可下载资源（如 APK、压缩包、通用二进制或不受支持的媒体），交给现有 WebKit 下载器及加载管理器。仍保留默认附件处理；HTML 验证页、JSON/XML、WebKit 能显示的内容和子框架不走新增下载规则。主框架 `4xx/5xx` 显示状态码，不进入下载；`206` 部分响应也不走新增规则。

在 WSL 从 Skyward 根目录对单独的上游 `v1.5.6` checkout 验证（将 `browser_source` 改为实际目录）：

```bash
browser_source=/path/to/aera-browser
git -C "$browser_source" apply --check "$PWD/scripts/aera-browser-response-policy.patch"
git -C "$browser_source" apply "$PWD/scripts/aera-browser-response-policy.patch"
test_dir=$(mktemp -d)
g++ -std=c++17 -Wall -Wextra -Werror -pedantic -I"$browser_source/source" \
  scripts/test-aera-browser-response.cpp -o "$test_dir/response-test"
"$test_dir/response-test"
```

策略测试不替代 WPE 运行时验证。补丁没有进入已签名的 `.aerap`，也未随 `test36` 部署；上游构建并签名后，在 Raphael 验证经跳转的无附件头 APK、无附件头 ZIP、正常附件和 HTML 验证页，分别核对任务创建、取消、文件保存和页面加载。

### 构建与签名交接

1. 在 AERA 的 ARM64/musl 构建环境中应用并复验上述补丁。上游 `source/build-worker.sh` 要求带有 AERA 补丁的 WPE WebKit 2.52.6 源码和构建目录、musl sysroot、LLVM，以及 `/tmp/aera-webkit/` 下的编译器和 `pkg-config` 包装脚本。Skyward 本地缓存 `~/.cache/skyward-wpe-raphael/root` 是 ARM64/glibc，不是该 sysroot。
2. 运行 `bash source/build-worker.sh "$worker_out"`，在发布用的运行时目录中替换 `usr/bin/aera-browser-worker`，保留其余运行时和权限，再运行 `python3 source/pack.py "$staged_runtime" "$payload_out"`。`pack.py` 生成 `runtime.xz`、文件清单和哈希头，不生成已签名的插件。
3. 由发布者用新运行时重新生成 `plugin.json`，更新版本、压缩与展开大小、SHA-256 和文件数，再用当前受信任的 Ed25519 发布私钥签署最终清单字节。插件 ZIP 仅包含 `plugin.json`、十六进制签名 `plugin.json.sig` 和 `runtime.xz`。不可复用旧包签名，也不需要把私钥交给 Skyward。
4. 收到签名包后，在 Skyward 根目录验证验签、有效负载哈希和解包权限，再上机测试：

   ```bash
   SKYWARD_AERA_FIXTURE=/absolute/path/to/patched.aerap \
     cargo test --locked --offline -p skyward --no-default-features \
       official_package_fixture -- --ignored --test-threads=1
   ```

异常退出时，Skyward 先读取控制通道里的剩余消息，再显示网页进程终止、运行时错误或未报告原因的连接结束；内核日志只记录退出类别和状态。可点「重试浏览器」用已验证的官方包重新启动并打开上次地址，不恢复表单或验证状态，也不自动重试。旧会话回收后才可重试。

返回插件列表时，宿主先发送 Close，给 worker 350 毫秒正常退出；若仍未结束，启动器终止浏览器的整个 PID 命名空间。宿主确认 WebKit 子进程退出后才解除共享帧映射并删除 RAM 中的运行时。回收期间不启动下一次浏览器会话，也不直接重启 Recovery。浏览器退出不重置 Wi-Fi、显示控制器或其他由 Recovery 使用的硬件。

本地已用真实官方包校验签名、运行时哈希和解包，用合成测试校验帧协议，并在 WSL 用文件锁模拟子进程占用设备：正常关闭、worker 崩溃、强制退出后，启动器退出时锁均已释放。还未在 Raphael 验证 WebKit 首帧、HTTPS、KGSL/ION 句柄及重复启退。真机验证时可打开 HTTPS 页面，返回插件列表并重复数次，再核对浏览器 UID 进程和 GPU 句柄无残留；无需清除或调整分区。

`test25` 把多种启动失败都显示为「GPU 设备权限和隔离环境」。Raphael 实测 Recovery 使用 `umask 0077`，设备 `/dev/kgsl-3d0` 和 `/dev/ion` 存在，但原先的解包权限也被掩码收紧，低权限 worker 无法执行。`test26` 保留私有暂存根和只读 chroot，从签名记录恢复运行时的文件权限，启动失败会分别报告隔离建立、GPU 节点缺失、GPU 访问和运行时执行问题。

`test27` 将 Recovery 已有的 MiSans 单文件只读挂载到浏览器字体目录，供缺少中文字形的网页回退使用；不共享系统字体目录。网页默认放大到 125%，工具栏 `A−` 和 `A+` 可在 75% 至 200% 之间调整。点击地址框可编辑当前网址，点 `×` 清空，键盘「前往」提交。按返回先收起键盘，再按一次退出浏览器。

`test28` 复用宿主帧缓冲和工具栏缓存，网页帧按视口裁剪后直接绘制，不再为了网页帧重绘地址栏和按键，也不再把整个源帧先转换为 RGBA。刷新和回车改用 MiSans 能显示的文字。仍然复制完共享槽才 ACK；不改变隔离、GPU 同步和退出回收。尚待在 Raphael 用相同离线页面对比滚动和缩放手感。

TLS 排查：在运行 `test26` 的 Raphael 上，已观察到官方 1.5.6 的 WebKit 网络进程加载 `libgiognutls.so`、`libgnutls.so.30`，隔离运行时也可见 CA 包。仅凭这些不能确认握手成功。若 HTTPS 仍失败，请记录 Recovery 版本、网址和地址栏下方的原始报错，先区分 TLS 后端、证书验证与连接错误。不要关闭证书校验或改用 HTTP 规避问题。

`test29` 在稳定页面仅更新网页视口；工具栏、键盘状态或过场变化时仍完整合成，三个 DRM 缓冲分别补齐新画面后才走局部复制。GPU 同步、证书验证和退出回收策略不变。可连续滚动同一离线页几秒，再用 `adb shell dmesg | Select-String 'AERA frames'` 读取 Recovery 显示帧数及平均复制、合成、提交耗时；这些数据不是 GPU 内部渲染耗时。

### 网页兼容性复测

Raphael `test181` 为声明 `audio-output` 的官方签名浏览器提供扬声器输出。不向浏览器开放声卡设备；宿主按会话验证浏览器 UID 与 48 kHz 双声道 S16LE 音频格式，并通过内置播放器输出。排查可用 `adb shell dmesg | Select-String 'AERA audio:'`。

先用网页播放器手动播放局域网的无 DRM 720p/30 fps H.264 + AAC MP4，检查首帧、声音、同步和关闭浏览器后声音是否停止。官方 1.5.6 包内有 MP4、H.264 和 AAC 组件，但没有找到原生 HLS 解复用组件；网站通过 MSE 实现的 HLS 需要另测。此构建没有新增解码器、WebRTC、WebGL 或 DRM。

用同一台 Raphael 的 AERA Browser 打开 `https://html5test.com/`，记录失败项明细（尤其是 WebGL、WebRTC、媒体解码、MSE 和 EME），不要只记总分。官方 1.5.6 的运行时说明明确列出 WebGL、WebRTC 和加密媒体未启用；GPU 合成正常也不等于网页获得 WebGL。宿主不修改引擎能力、不伪装测试结果；支持这些功能需要上游签名的 WebKit 运行时提供实现，云游戏还应按具体平台验证串流、解码、音频和输入。

终末地繁中首页 `https://endfield.gryphline.com/zh-tw` 和一个 `web-static.hg-cdn.com` 静态资源从 WSL 可返回 HTTP 200，但这不证明 AERA 中脚本初始化成功。若真机仍失败，请记录是白屏、地址栏网络错误，还是网页进程退出；白屏与网络报错应分别排查，不根据桌面 HTTP 状态关闭 TLS 验证。

### Raphael 滚动卡顿

真机 DSI 面板报告 1080×2340、60 Hz，设备配置启用了同步 KMS。历史浏览器采样约 34–49 FPS；大多数帧已局部更新，平均共享帧复制约 1.2 ms、合成约 9–12 ms、送显约 8–15 ms。单帧 60 Hz 预算约 16.7 ms，现有数据已说明局部更新没能让宿主稳定达到面板刷新速率；也没有证据把所有卡顿都归因于 GPU。

合成和送显并非只有一次复制：上游 WebKit worker 把 1080×2100 的完整 SHM 帧复制到协议缓冲，再等宿主 ACK；宿主把选定视口逐像素缩放及转换到 RGBA，随后在送显时写入 DRM 缓冲，并在同一 UI 线程提交 KMS。统计中的 `present` 把 DRM 缓冲复制与提交等待混在一起。优先用固定手势滚动 `aera://start`，分开采样输入到宿主分发、WebKit 帧到达间隔、视口转换、DRM 写入和提交等待；同时记录帧间隔 P50/P95 与超出 16.7/33.3 ms 的比例。若宿主就已错过刷新周期，先优化像素路径；若 WebKit 供帧间隔不稳，再对照 Zink 的同步调试设置与 GPU 负载。切换 KMS 同步策略前要单独验证休眠、唤醒与显示回收，不把它和浏览器帧格式一起改。

2026 年 12 月 8 日，Windows `curl.exe` 对 `www.yhcres.com` 的两个 IPv4 地址均在 TLS 握手期间收到连接重置，对 `example.com` 则收到 HTTP 200。真机 `test28` 网络进程也已加载 GnuTLS。上述观测说明该域名的报错不只出现在 AERA，但未确定是服务端还是中间网络重置。测试浏览器通用 HTTPS 能力时请用 `example.com` 作对照。
