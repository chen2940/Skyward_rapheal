# Raphael Helium 双布局：WSL 构建环境

2026 年 12 月 7 日的本机记录，适用于 `0.5.2.raphael.test12`（Wi-Fi 预热与 Data 清除互斥改动）。普通 Raphael 构建见 [开发与迁移](raphael-development.md)。本次工作树有未提交改动；迁移时除了基线提交，还要保留工作树改动、新文件、`Cargo.lock` 和 `rust-toolchain.toml`。

## 工具链

- Windows 工作区是 `E:/k20`；在 WSL 中从 `/mnt/e/k20` 进入。发行版为 x86_64 Ubuntu 26.04.1 LTS / WSL2，本机 Linux 用户目录为 `/home/aya`。
- Rust / Cargo `1.100.0`，Rust 目标 `aarch64-linux-android`，`cargo-ndk 4.1.2`。Android NDK r29（`29.0.14206865`）位于 `$HOME/.cache/skyward-ndk/android-ndk-r29`。目标 ABI `arm64-v8a`、API 30，Recovery 禁用默认特性（含 `ab`）。
- 宿主需要 C 构建工具（`build-essential`、`pkg-config`）、Python 3、GNU coreutils、gzip、xz，以及 `fdtget`、`fdtoverlay`。可使用系统 `device-tree-compiler`；若复用本机解包的 `host-dtc`，必须同时配置 `PATH` 和 `LD_LIBRARY_PATH`，否则可能找不到 `libfdt.so.1`。
- 离线构建依赖 `$HOME/.cargo/registry` 和已安装的工具链。迁移后用 `rustup target list --installed`、`cargo ndk --version` 和 NDK 的 `source.properties` 核对版本。若缓存不完整，先联网补齐（例如 `cargo fetch --locked --target aarch64-linux-android --target x86_64-unknown-linux-gnu`）。

## 保留与迁移

`build` 指 `$HOME/.cache/skyward-build`，`kernel_cache` 指 `$HOME/.cache/skyward-raphael-kernel`。

| 路径 | 用途 |
| --- | --- |
| `build/helium-stock/recovery.img` | 国行 MIUI `V12.5.6.0.RFKCNXM` 的原厂 Recovery，作为双布局的原厂参考。 |
| `任务目标/twrp_d_3_By_Helium_Studio.img` | Helium Recovery 底包，不是原厂参考。 |
| `kernel_cache/helium-webview-build2/` | 保留 `artifacts/` 中的内核、DTB、DTBO，以及 `SHA256SUMS`、`SOURCE_COMMIT`、`COMPILER`、`kernel.config`。内核源提交为 `c50effadd8f6cfc012f1af15daf05967a90dbe91`。 |
| `build/helium-test140.4epmgO3F/` | 当前 `device.toml`、MiSans 字体、整个 `radio/`、`wpa_supplicant` 和 `wlan-licenses.txt`。名字像旧暂存，但目前仍在用。 |
| `build/raphael-media/` | `skyward-ffmpeg`、`skyward-ffprobe`、`ffmpeg-LGPL-2.1.txt`、`tinyalsa-LICENSE.txt`。 |
| `build/raphael-media-fw.dwoFCsSw/firmware/` | 解包后的 ADSP 和功放固件，保留目录结构及 `SHA256SUMS`。 |
| `target/raphael-dual-0.5.2-test11/` | 用 `skyward-pack cat` 从其 `recovery.img` 取 `system/bin/skyward-tinyplay`，一并保留哈希。 |
| `target/raphael-dual-0.5.2-test12/` | 当前成品 `recovery.img`、`SHA256SUMS`、`VERSION`。重建时输出到新目录。 |

## 离线构建与验包

在 WSL 的 Bash 中运行。迁移后替换路径；使用系统 DTC 时可以从 `PATH` 去掉 `host-dtc/usr/bin`，并省略 `LD_LIBRARY_PATH` 那行。

```bash
set -euo pipefail
cd /mnt/e/k20
export CARGO_TARGET_DIR="$HOME/.cache/skyward-build"
export ANDROID_NDK_HOME="$HOME/.cache/skyward-ndk/android-ndk-r29"
export SKYWARD_BUILD_VERSION=0.5.2.raphael.test12
kernel_cache="$HOME/.cache/skyward-raphael-kernel"
export PATH="$HOME/.cargo/bin:$kernel_cache/host-dtc/usr/bin:$PATH"
export LD_LIBRARY_PATH="$kernel_cache/host-dtc/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
kernel="$kernel_cache/helium-webview-build2"
stock="$CARGO_TARGET_DIR/helium-stock/recovery.img"
helium="$PWD/任务目标/twrp_d_3_By_Helium_Studio.img"
inputs="$CARGO_TARGET_DIR/helium-test140.4epmgO3F"
media="$CARGO_TARGET_DIR/raphael-media"
firmware="$CARGO_TARGET_DIR/raphael-media-fw.dwoFCsSw/firmware"
previous="$PWD/target/raphael-dual-0.5.2-test11"

printf '%s  %s\n' \
  4f75a633c527229d5b71603429880a595bbdb1b90ebb2eb5f94f834dd0a2a90d "$stock" \
  4161f9f59b510d5dac34d1e21138e9f904aab0f9ad4b86664ff908ec8e84b8bf "$helium" \
  9c120f0a849bc0aa5048daae2a3c0f6eecd828b5b33fce682a9622833f5feea6 "$inputs/MiSans-Regular.ttf" \
  | sha256sum --strict -c -
bash scripts/check-raphael-helium-kernel.sh "$kernel"
(cd "$firmware" && sha256sum --strict -c SHA256SUMS)
(cd "$previous" && sha256sum --strict -c SHA256SUMS)

cargo ndk -t arm64-v8a --platform 30 build --locked --offline --release -p skyward --no-default-features
cargo build --locked --offline --release -p skyward-pack
pack="$CARGO_TARGET_DIR/release/skyward-pack"
mkdir -p target
out=$(mktemp -d "$PWD/target/raphael-dual-test12-rebuild.XXXXXXXX")
"$pack" cat "$previous/recovery.img" system/bin/skyward-tinyplay > "$out/skyward-tinyplay"
"$pack" recovery --stock "$helium" \
  --binary "$CARGO_TARGET_DIR/aarch64-linux-android/release/skyward" \
  --config "$inputs/device.toml" --font "$inputs/MiSans-Regular.ttf" \
  --mono resources/fonts/KirkMono-Regular.ttf --mono-license resources/fonts/KirkMono-OFL.txt \
  --raphael-stock-recovery "$stock" --raphael-radio-runtime "$inputs/radio" \
  --raphael-kernel-artifacts "$kernel/artifacts" --ramdisk-lzma \
  --wlan-supplicant "$inputs/wpa_supplicant" "$inputs/wlan-licenses.txt" \
  --media-decoder "$media/skyward-ffmpeg" "$media/ffmpeg-LGPL-2.1.txt" \
    "$out/skyward-tinyplay" "$media/tinyalsa-LICENSE.txt" "$media/skyward-ffprobe" \
  --raphael-media-firmware "$firmware" --out "$out/recovery.img"
python3 scripts/check-raphael-helium-image.py "$out/recovery.img"
"$pack" cat "$out/recovery.img" system/bin/recovery | cmp - "$CARGO_TARGET_DIR/aarch64-linux-android/release/skyward"
printf '%s\n' "$SKYWARD_BUILD_VERSION" > "$out/VERSION"
(cd "$out" && sha256sum recovery.img > SHA256SUMS && sha256sum --strict -c SHA256SUMS)
printf '输出目录：%s\n' "$out"
```

## 回归验证

```bash
cargo test --locked --offline -p skyward-ui --lib app::wipe:: -- --test-threads=1
(cd target/raphael-dual-0.5.2-test12 && sha256sum --strict -c SHA256SUMS)
python3 scripts/check-raphael-helium-image.py target/raphael-dual-0.5.2-test12/recovery.img
```

标准布局旧版 ICE 的后续修复：`test13` 已能提交 v1 描述符，但真机读到的 DE 密钥文件格式字节不正确。`test14` 修正了 QTI UFS 的物理扇区编号，真机仍读到非法 UTF-8：旧版 ICE 文件内容密钥被标成普通密钥，而 QTI UFS 只接收硬件封装密钥，导致读请求走软件解密，未用上该修正。`test15` 将旧版 ICE 文件内容密钥按原字节交回硬件，不允许软件退路；文件名派生和 v1 描述符不变。新内核由 `scripts/build-raphael-helium-kernel.sh` 构建，`LEGACY_ICE.patch` 一并封存。重新打包时把上面的 `kernel` 换成 `$kernel_cache/helium-legacy-ice-test15`，版本换成 `0.5.2.raphael.test15`。真机先核对启动版本和 DE 密钥文件的格式标记，再确认 `/data` 保持挂载、原锁屏凭据可解锁、已有文件可读；无须格式化。

`test15` 真机已挂载 `/data` 和 `/sdcard`，但 MTP 新建文件和 Recovery 新建目录都返回 `EINVAL`。`test18` 修正 Helium v1 旧版 ICE 的加密策略继承：UFS 保留父目录的标志，SDHCI 保持原有行为，未知控制器仍拒绝。它不改已有文件的加密策略，也不改变 MTP 协议。启动 `test18` 后，用 MTP 上传一个新命名的小文件、复制回电脑并比较 SHA-256，再核对一个已有文件仍可读；不需要格式化。

已保存成品的 SHA-256 为 `3808ec0e87303eaca5c8ed34d8a04a40f0702f228bb759014e57098d7daaab45`。此前 9 项清除 UI 测试和 3 项在 ARM64 真机运行的无破坏工厂重置计划测试通过；全量 UI 有 421 项通过、1 项图案解锁焦点用例失败。`fastboot boot` 未成功进入新 Recovery，尚未完成 Wi-Fi 与实际 Data 清除的真机端到端验证；未刷分区，也未清除真机 Data。

标准 Raphael 布局可识别并只读挂载 `system`、`vendor`、`cust` 的 ext4、EROFS 或 F2FS。EROFS 通过刷入已有镜像使用，不提供格式化。允许格式化的 `system`、`cust`、`cache` 可选 ext4 或 F2FS；Data 在无 ROM 的暂存模式支持两者，安装 ROM 后只提供其 fstab 支持的格式。格式化会清除目标分区内容，与调整 GPT 布局是不同操作。

## test23：AERA 插件构建记录

复用上面的离线命令，将 `SKYWARD_BUILD_VERSION` 改为 `0.5.2.raphael.test23`，`kernel` 改为 `$kernel_cache/helium-legacy-ice-test18.KlXrursw`，`previous` 改为 `$PWD/target/raphael-dual-0.5.2-test22.tTbBDVl2`，输出到新目录。`raphael-media/` 中的 `skyward-ffmpeg` 必须保留 `image2pipe` 支持，用于音乐封面。离线 Cargo 缓存需包含 `ring`、`serde_json`、`liblzma` 及 `Cargo.lock` 中的传递依赖，目标侧静态编译 liblzma；不需要打包插件商店或另一个插件宿主程序。

本次产物 `target/raphael-dual-0.5.2-test23.2IXCUJPb/recovery.img` 为 64 MiB，SHA-256 `667707faaad46bbad09da73bae52830e9ee2ccc0e0536a7e9f264d2bd0fc34ba`。已校验 Helium 布局与包内 Recovery、FFmpeg、FFprobe 和 Tinyplay；未刷机。[AERA 插件用法与兼容范围](aera-plugins.md)另见使用说明。

`0.5.2.raphael.test24` 沿用相同内核和媒体依赖，从 `test23.2IXCUJPb` 的镜像复用 Tinyplay。新版移除内置浏览器，从工具页扫描 `/sdcard/Skyward/plugin` 并在选择后单独确认 root 运行。产物 `target/raphael-dual-0.5.2-test24.Se52BSUf/recovery.img` 为 64 MiB，SHA-256 `a783529d2fb7492e653ccae85e5f29868e5032db6d67b3cbc6d424f6dd4f8a80`，已校验 Helium 布局与包内二进制，未刷机。

## test25：AERA Browser 隔离启动器

沿用 `test24` 的内核 `helium-legacy-ice-test18.KlXrursw`、设备配置和媒体依赖；从 `test24.Se52BSUf` 复用 Tinyplay。设 `SKYWARD_BUILD_VERSION=0.5.2.raphael.test25`，在离线构建命令中增加：

```bash
bash scripts/build-aera-browser-jail.sh target/aera-browser-jail
```

打包时增加 `--aera-browser-jail target/aera-browser-jail/skyward-aera-browser-jail`。使用 `scripts/build-raphael.sh` 时由 `SKYWARD_RAPHAEL_AERA_BROWSER=1` 开启。脚本使用 NDK r29 静态链接，去除调试符号以满足 Helium 的运行区大小限制。离线复现需在输出目录缓存固定上游提交的 `jail_policy.hpp`，SHA-256 为 `0fd0810119458730be6613b6ea4e29e5a199e89bedde5e66fc3d9118f48cbebc`；没有缓存时脚本下载并校验。镜像只带启动器，WebKit、Mesa、证书等运行时由官方 `.aerap` 提供。

打包完须跑 `scripts/check-raphael-helium-image.py`，并用 `skyward-pack cat` 比对 `system/bin/recovery`、`system/bin/skyward-aera-browser-jail` 与媒体二进制。用支持 PID namespace 的 WSL Ubuntu 在具备 namespace 权限的环境运行如下测试，覆盖正常退出、worker 崩溃和超时回收：

```bash
test_dir=$(mktemp -d)
g++ -std=c++17 -O2 -Wall -Wextra -Werror -Itarget/aera-browser-jail \
  scripts/test-aera-browser-supervisor.cpp -o "$test_dir/test"
timeout 10 "$test_dir/test"
```

通过校验的成品：`target/raphael-dual-0.5.2-test25-final.cpoSycvV/recovery.img`（64 MiB），SHA-256 `63abe575ca46d9dd12ed4b77ac3a8ddc0c0af3d8a4bb17b895553f2c31a6bb77`。已比对 Recovery、隔离启动器、FFmpeg、FFprobe 和 Tinyplay；未刷机。不要使用没有 `SHA256SUMS` 的中间产物。

`test26` 沿用同一套内核、媒体和打包依赖，重编 Recovery 及隔离启动器，修复 `umask 0077` 收紧浏览器运行时权限的问题。从 `test25-final.cpoSycvV` 复用 Tinyplay。通过校验的成品为 `target/raphael-dual-0.5.2-test26.ViGzeG2G/recovery.img`（64 MiB），SHA-256 `e6447275316eeb2cb582fb3383d991a52719928d8fe4027649ddb28d75d5d85d`。已用真机相同的掩码验证官方浏览器包解包，并复测退出回收；未在真机启动此镜像。

`test27` 沿用 `test26` 依赖，并从 `test26.ViGzeG2G` 复用 Tinyplay。隔离启动器只读挂载镜像内已有的 `skyward/MiSansVF.ttf`，无额外字体依赖。通过校验的成品为 `target/raphael-dual-0.5.2-test27.Ut4BcorE/recovery.img`（64 MiB），SHA-256 `ac9a2c30c48a7cda1115e3e2a2c8b794ab9d4e111e8ee3aa9de5b61dac7bdad9`。已比对镜像内 Recovery、隔离启动器、字体和媒体二进制；未刷机。

`test28` 继续使用 `test27` 的内核、字体及构建依赖，离线重编 Recovery 与隔离启动器，从 `test27.Ut4BcorE` 复用 Tinyplay。设 `SKYWARD_BUILD_VERSION=0.5.2.raphael.test28`。通过校验的成品为 `target/raphael-dual-0.5.2-test28-final.PZja7klO/recovery.img`（64 MiB），SHA-256 `5145f0160607dc4125f82a2863586d0b25282130cc5fef231f903e72c95b05ae`。已校验 Helium 布局并逐字节比对 Recovery、隔离启动器、字体、FFmpeg、FFprobe 和 Tinyplay。浏览器绘制、字体、帧协议、官方包验证和退出回收回归通过；全量 UI 测试 427 项通过，1 项原有图案解锁焦点测试失败。未刷机。

`test29` 复用 `test28` 的内核、启动器、字体及媒体依赖，从 `test28-final.PZja7klO` 提取 Tinyplay。设 `SKYWARD_BUILD_VERSION=0.5.2.raphael.test29`。镜像为 `target/raphael-dual-0.5.2-test29.Ilyqb2kc/recovery.img`（64 MiB），SHA-256 `50ac557fdf73a7149aad80fd86a4731f754b4a3e12e30fc5d6fac5eec41bd3d4`。Helium 布局和包内 Recovery、隔离启动器、字体及媒体二进制已校验。局部绘制、DRM 缓冲轮换和浏览器帧协议与回收测试通过；全量 UI 428 项通过，1 项原有图案解锁焦点测试失败。未刷机。

`test30` 重编 Recovery，直接从 `test29.Ilyqb2kc` 提取隔离启动器和 Tinyplay，其余打包依赖不变。设 `SKYWARD_BUILD_VERSION=0.5.2.raphael.test30`。镜像为 `target/raphael-dual-0.5.2-test30.6GsClRYB/recovery.img`（64 MiB），SHA-256 `fa123b0066a83bc838f89b7e399eb07cbcaf6b26534f7634bd74c958a151fb44`。镜像布局和包内 Recovery、隔离启动器、字体及媒体二进制已校验。浏览器定向测试 10 项通过；全量 UI 429 项通过，仍有同一项图案解锁焦点测试失败。未刷机；真机复现后用 `adb shell dmesg` 查 `AERA Browser:` 退出类别。

`test31` 将浏览器专用 UID 的 `RLIMIT_NPROC` 从 96 提高到 256，用于对照 `test30` 真机上抓到的 WebKit `clone()` 返回 `EAGAIN`。重编 Recovery（`SKYWARD_BUILD_VERSION=0.5.2.raphael.test31`）与隔离启动器，沿用同一个已校验的 `jail_policy.hpp`，从 `test30.6GsClRYB` 提取 Tinyplay；官方插件、GPU、内存配置不变。镜像为 `target/raphael-dual-0.5.2-test31.1byU7M58/recovery.img`（64 MiB），SHA-256 `5193c69fbe3be942cee9a3d2530185a92eab96f035186d4cf763b799b9300f16`。Helium 布局与包内二进制比对、启动器正常关闭和异常回收测试通过。未刷机；复测时先核对浏览器 `/proc/<pid>/limits` 的 `Max processes` 为 256，再走相同站点流程，记录实际线程峰值和是否仍有 `EAGAIN` 或退出。

`test32` 调整浏览器布局：标题换成紧凑顶栏，地址栏放到底部，默认网页缩放为 90%。从 `test31.1byU7M58` 复用 Tinyplay 和 256 线程上限的隔离启动器。设 `SKYWARD_BUILD_VERSION=0.5.2.raphael.test32`。镜像为 `target/raphael-dual-0.5.2-test32.9IRTuIxC/recovery.img`（64 MiB），SHA-256 `07dc5730cf38fbbdf6462a48b2292b41140c75f13bca66dcce640845d2b4fc7c`。镜像布局与包内二进制比对通过，浏览器定向测试 12 项通过；全量 UI 431 项通过，仍有同一项图案解锁焦点测试失败。未刷机。

`test33` 接入官方 AERA Browser 下载事件和会话暂存，保留 256 线程上限。重编 Recovery（`SKYWARD_BUILD_VERSION=0.5.2.raphael.test33`）和隔离启动器，复用 `test32.9IRTuIxC` 的 Tinyplay 及原有内核、媒体和打包依赖。镜像为 `target/raphael-dual-0.5.2-test33.rmaM60sB/recovery.img`（64 MiB），SHA-256 `14aad2a079a3f58db777eac88947f28576e3f3c1c7b315c7eef8c2150218cfd7`。Helium 布局及包内 Recovery、启动器、Tinyplay、FFmpeg、FFprobe 比对通过；AERA 宿主 13 项、官方签名包 2 项、浏览器 UI 7 项测试通过。未刷机。真机先下载一个小附件两次，检查 `/sdcard/skyward/Download` 的文件内容和同名编号，再关闭浏览器检查是否清理暂存目录。

`test34` 修复 `test33` 的 AERA 浏览器启动错误 79。Raphael 真机上，用进入私有挂载命名空间之前打开的下载目录 FD 执行 bind mount 会返回 `EINVAL`；改为进入后重新打开，并与旧 FD 核对设备号、inode、所有者和权限。探针在同一台真机证实旧方式失败、新方式可挂载，并以 UID 99090 写入暂存区；挂载保留 `nosuid,nodev,noexec`。启动器还会通过已有控制通道回报初始化失败步骤和 errno。镜像为 `target/raphael-dual-0.5.2-test34.UH2ouUZt/recovery.img`（64 MiB），SHA-256 `661db049aec4b64a6daee075f9c49ba7ebb38c3042af1356dcad53cdcb0932b6`。布局及包内 Recovery、启动器和媒体二进制校验通过；浏览器宿主 7 项、启动器 3 种退出回收测试通过。未刷入完整镜像。

`test35` 改用 `/sdcard/Skyward/Download`，下载状态与页面错误分开显示，日志只记下载编号和状态。镜像为 `target/raphael-dual-0.5.2-test35.5r9GGEtR/recovery.img`（64 MiB），SHA-256 为 `a61d04a6c5b50cf01458cc54983fd4e7eadc5bdc1a778a274020ebec76693096`。镜像布局及包内二进制校验通过，浏览器宿主和 UI 共 16 项测试通过；未刷入真机验证网站下载。

`test36` 加入浏览器加载管理器。沿用 `test35` 的启动器、Tinyplay、`helium-legacy-ice-test18.KlXrursw` 内核和原有插件包；按前述离线命令重新交叉编译 Recovery（`SKYWARD_BUILD_VERSION=0.5.2.raphael.test36`），打包时加上 `--aera-browser-jail`。输出为 `target/raphael-dual-0.5.2-test36.VaUFUH6V/recovery.img`（64 MiB），SHA-256 为 `70290101b6e8ad9b09498ac9c017185710e6c51ed594ebe33a2d7d0fde72db01`。镜像布局及包内 Recovery、启动器、Tinyplay、FFmpeg 和 FFprobe 校验通过；浏览器宿主和 UI 共 18 项定向测试通过。全量 UI 为 434 通过、1 失败，失败项是图案解锁首触点命中 `ToggleDataMount`。未刷入真机；独立的上游 APK 响应补丁未包含在镜像中。

## 清理边界

无构建进程运行时，可清理 `build` 下的 `debug/`、`release/`、`aarch64-linux-android/`、`tmp/`，以及独立的 `$HOME/.cache/skyward-check-target`。只清理确认不再引用的旧暂存、测试 fixture 和构建日志；不要整删 `build`、内核目录或仓库 `target/`。ROM、真机备份与现场日志不属于临时文件。

本次用 `df -B1 /` 核对，WSL 内部释放约 25.3 GiB。已运行 `fstrim`，但 C 盘的 Ubuntu `ext4.vhdx` 文件仍约 47.1 GiB，未回收对应的 Windows 空间。要回收这部分空间，先保存并退出 Ubuntu 会话，再由 Windows 管理员离线压缩实际的 Ubuntu VHDX；不要直接删除虚拟磁盘，也不必停掉不相关的发行版。
