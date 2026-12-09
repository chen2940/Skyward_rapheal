# Raphael WebView 接入测试

这是 `0.5.2.raphael.test23` 及更早的历史测试记录。`test24` 已从 Recovery 移除内置浏览器，以下步骤不能在新版本打开浏览器。新版本的插件入口见 [AERA 插件](aera-plugins.md)。

Skyward 的浏览器界面消费 WPE WebKit 渲染的 RGBA 帧，不读取页面正文或 `webview.wasm`。原生视口与 WebKit 共用触点坐标映射，屏幕边缘手势仍交给 Skyward。手指点击和滑动分别转成浏览器的鼠标与滚动事件；「键盘」按钮调出恢复环境的软键盘。

## Helium 5.4 联网试验

构建联网运行时前，安装 Meson、Ninja 和 `glib-compile-schemas`，并将 `SKYWARD_WPE_BWRAP_SOURCE` 指向上游 `bubblewrap-0.13.1.tar.xz`。构建会验证归档，并为 Linux 5.4 启用兼容路径。

`scripts/build-raphael-helium-kernel.sh` 使用固定的 Helium Raphael 5.4 提交和命名空间配置构建并校验内核及设备树。`scripts/build-raphael.sh --dual STOCK_RECOVERY --helium-kernel KERNEL_BUILD HELIUM_BASE OUTPUT` 只允许封装 `test` 版本。内核配置和设备树通过构建检查不代表真机已通过开机验收。

test137–139 不要刷入。实际设备的 `logfs` 显示引导加载器在解压内核后报 `DTB header can get corrupted due to runtime kernel size` 并退回 Fastboot。封装脚本根据 Raphael 实测布局预检 ARM64 内核运行占用、压缩 ramdisk 与 DTB 的空间；这个保守检查不能替代真机启动验收。

test140 移除了内嵌的内核头文件和可选的内置媒体运行时，并使用 LZMA 压缩 ramdisk。该组合已在动态布局的 Raphael 上从 Recovery 分区启动到 Skyward，确认 5.4 及所需命名空间、ADB 和 WLAN 后台预热。触屏、Wi-Fi 连接、标准布局及 WebKit 联网尚待验收。旧版 Skyward 不识别 LZMA 镜像，首次升级需用引导加载器 Fastboot 只写 Recovery 分区。

1. 启动测试 Recovery，先确认触屏、ADB、当前分区布局和 Wi-Fi 正常。连上 Wi-Fi 并取得 DNS。
2. 用 `ADB=/path/to/adb bash scripts/stage-raphael-webview-test.sh SERIAL BUILD/browser` 校验并部署可信本地构建。运行时只放在当前 Recovery 的 `/skyward/webview-online`，重启后需重新部署。从 `0.5.2.raphael.test23` 起，浏览器是工具页的内置入口，不再读取旧 `plugin.toml`。
3. 从工具页打开浏览器，先验收 HTTPS 页面，再验收图片、CSS、脚本、输入和导航。退出后检查会话清理。沙箱预检失败时停止联网测试，不使用离线模式访问公网。

部署脚本面向本地浏览器开发测试。另见 [AERA 签名插件离线入口](aera-plugins.md)；两套运行时互不替代。

修正运行时后，动态布局 test140 通过沙箱预检；WPE WebKit 自行加载 example.com 和 www.w3.org 的 HTTPS 页面并输出画面。标准布局与完整界面交互仍需验收。

## 离线探针构建与布置

用 `scripts/probe-raphael-webview-root.sh` 准备 ARM64 Debian sysroot。设定 `ANDROID_NDK_HOME` 后，执行 `bash scripts/build-raphael-webview-probe.sh SYSROOT OUTPUT`，获得 `launch`、`session` 和 `runtime.tar.gz`。如果设备上已有匹配的运行时，可使用 `SKYWARD_WPE_BUILD_ONLY=1`，只更新程序。

用受信任的本机构建产物，在测试 Recovery 中建立归属 `root:root`、权限为 `0700` 的 `/skyward/webview-test`。放入 `launch` 并命名为 `launch-session`（`0700`），将归档解包到 `root/`。更新时，将 `session` 放到 `root/usr/bin/skyward-webview-session`（`0755`）。按照下表准备引擎的私有可写目录和最小设备节点。不要把 Recovery 的 `/dev` 或内部存储绑定到运行时。

| 相对 `root/` 的路径 | 权限与用途 |
| --- | --- |
| `tmp`、`tmp/runtime`、`dev/shm` | `65534:65534`，`0700` |
| `dev/null`、`dev/zero`、`dev/urandom` | 字符设备 `1:3`、`1:5`、`1:9`，`0666` |
| `proc` | 空目录；启动器在私有挂载命名空间挂载只读 procfs |

从「工具软件」打开浏览器：蓝色标题、SVG 圆形、按钮和输入框应来自网页。按「Tap to test」应变绿；选择输入框并用「键盘」键入应变紫；上滑应滚动，返回工具页应结束会话。

## 验证边界

在 Raphael 真机以离线引擎会话验证了 CSS、JavaScript、SVG、点击、滚动和键入；原生 UI 单测验证了像素绘制、视口边界、触点映射和退出行为。Android ARM64 release 构建成功。完整 Recovery 镜像内的触屏回归还需另测。

固定网址联网探针 `crates/skyward-net/examples/webview_https_probe.rs` 使用 Recovery 的 DNS/HTTPS 实现，在真机成功获取 `https://example.com/` 的 577 字节 HTML 响应。将成功获取的测试响应布置到运行时的 `root/usr/share/skyward-webview-test.html` 后，WPE WebKit 以禁用页面脚本、网络隔离的方式渲染该 HTML，输出 360×640 RGBA 帧。此模式仅验证 HTTPS 获取及真实 WebKit 像素渲染的两段链路，并不支持引擎自主联网、网页子资源或任意网址导航。测试文件不存在时恢复内置交互页面。

离线会话使用私有网络命名空间、chroot 和低权限 UID/GID，不是对公网内容的安全承诺。不得用关闭 WPE 内置沙箱的测试启动器访问公网。5.4 联网版本需要单独验证引擎自主访问 HTTPS、子资源以及整机回归。
