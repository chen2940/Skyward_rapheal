# Redmi K20 Pro（`raphael` / `raphaels`）

开发环境、迁移清单和 r9/r10 真机进度见 [开发与迁移](raphael-development.md)。

适配基于国行 MIUI `V12.5.6.0.RFKCNXM`（Android 11）。普通版和尊享版使用同一对测试镜像，镜像内部代号为 `raphael`。

| 镜像 | 原厂分区容量 | 内容 |
| --- | ---: | --- |
| `boot.img` | 128 MiB | 原厂的 Android 启动镜像、AVB 元数据和尾标。完整 MiSans 可变字体写入 vbmeta 之后的全零填充区。 |
| `recovery.img` | 64 MiB | Skyward 程序、原厂 recovery 内核及内嵌 DTBO，以及回退用的小米官方 MiSans Regular。 |

原厂 `partition.xml` 已定义这两个分区。刷机使用原有 GPT 与分区大小。Skyward 只读 `boot` 的字体，核对 SHA-256 后加载。刷回原厂 `boot.img`、系统更新覆盖字体区域，或读取校验失败时，Skyward 回退到打包在 `recovery.img` 中的官方 Regular 单字重。两份字体都使用官网提供的原始文件。[MiSans 官方下载与协议](https://hyperos.mi.com/font/download)

两款机型的完整真机验证仍待完成。首轮检查 Android 正常启动、recovery 首页、可变字体、触摸和 ADB。原厂布局为单槽，双系统需要的 A/B 布局不可用。

## 共用镜像的依据

- 尊享版早期有独立的 `raphaels` MIUI 10 固件。到 `V11.0.2.0.QFKCNXM`，两款机型的发布记录指向同一个 `miui_RAPHAEL_V11.0.2.0.QFKCNXM_e5247b38b7_10.0.zip`。从小米 CDN 读取该包后，确认 `META-INF/com/android/metadata` 写的是 `pre-device=raphael`，且安装脚本要求 `ro.product.device=raphael`。[早期固件档案](https://github.com/XiaomiFirmwareUpdater/miui-updates-tracker/blob/master/rss/raphaels.xml) · [普通版发布记录](https://xmfirmwareupdater.com/miui/raphael/stable/V11.0.2.0.QFKCNXM/) · [尊享版发布记录](https://mirom.ezbox.idv.tw/en/phone/raphaels/) · [小米 OTA 原包](https://cdnorg.d.miui.com/V11.0.2.0.QFKCNXM/miui_RAPHAEL_V11.0.2.0.QFKCNXM_e5247b38b7_10.0.zip)
- KaleidoscopeOS 的发布说明同时列出普通版、尊享版及国行底包 `V12.5.6.0.RFKCNXM`，为两个机型采用这版底包提供了交叉验证。[KaleidoscopeOS 发布说明](https://t.me/marisakernel/239)
- TeamWin 设备页列出的维护者为 Helium-Studio，列出的代号为 `raphael/raphaelin`，设备树链接指向 TeamWin 仓库。Helium-Studio 自己的 `android-12.1-unified` 分支统一了传统分区和动态分区的支持。维护树的 boot header v1、4096 字节页和 64 MiB recovery 与本地底包一致，预编译内核和 DTBO 与本地底包各自不同。Skyward 成品的内核和内嵌 DTBO 已分别与国行底包做过逐字节比较。[TeamWin 设备页](https://twrp.me/xiaomi/xiaomimi9tpro.html) · [TeamWin 设备树](https://github.com/TeamWin/android_device_xiaomi_raphael) · [Helium-Studio 的统一分区提交](https://github.com/HeliumStudio-Dev/twrp_device_xiaomi_raphael/commit/184a8b96e35fe19c26a5919c5b66287823a408c7) · [维护树构建配置](https://github.com/HeliumStudio-Dev/twrp_device_xiaomi_raphael/blob/f63135272edf360a4fca6d043902d2fe531fc1c9/BoardConfig.mk)

## 在 Ubuntu 或 WSL 重建

准备仓库指定的 Rust、Android NDK r29 和 cargo-ndk 4.1.2，并设置 `ANDROID_NDK_HOME`。`STOCK_RECOVERY_IMG` 所在目录应同时有同版国行原厂 `boot.img`。输出目录由脚本创建，内含 `boot.img`、`recovery.img` 和 `SHA256SUMS`。

```sh
sudo apt-get install curl unzip xz-utils python3 build-essential bison flex pkg-config
bash scripts/build-raphael.sh /path/to/stock/images/recovery.img /path/to/new-output-directory
```

## 第二版 recovery

如果上一版的配套 `boot.img` 已刷入，只需在 bootloader fastboot 中刷第二版 `recovery.img`。先复测触摸、滑动、息屏和唤醒，再用开放网络或 WPA2-Personal 检查 WLAN 扫描和连接。WPA2/WPA3 混合模式走 WPA2。WLAN 启动日志位于 `/skyward/run/supplicant/wpa_supplicant.log`，驱动和显示错误可用 `adb shell dmesg` 抓取。

原厂 `/data` 使用 `fileencryption=ice,wrappedkey` 和 HIDL Keymaster 4.0。此版本会识别该配置并给出明确提示。实际解密需要实现对应的密钥服务和旧版 Qualcomm 文件加密流程。

### 国行 Android 11 真机排查

在尊享版 `V12.5.6.0.RFKCNXM`、原厂 `4.14.180-perf` 内核上，`qca_cld3_wlan.ko` 能加载并注册 `/dev/wlan`，但不会仅凭模块加载就创建 `wlan0`。原厂 Wi-Fi HAL 使用 `/dev/wlan` 控制驱动，设备配置已接上此步骤。用 ADB 写入 `ON`（带末尾 NUL）时，内核打印 `Wifi Turning On from UI`，约 20 秒后 `Timed-out!!`，没有 `wlan0`。在同次启动中临时带起 modem 并尝试 `qrtr-ns`、`pd-mapper` 也未解决超时；这些操作未加入 Recovery 启动流程。当前故障发生在 `wpa_supplicant` 启动之前，仍需验证 ICNSS/WLFW 的固件握手，不能把模块加载成功视为 WLAN 可用。

复测通过 `/dev/subsys_modem` 持有 modem 引用，sysfs 显示 `ONLINE`，`qrtr-lookup` 可见远端诊断和服务定位服务，但没有 WLAN 固件服务（服务号 69）。加入原厂 `tftp_server` 的隔离复测仍没有服务 69 或 `wlan0`。固件分区上存在 `image/wlanmdsp.mbn`；这不证明 modem 已载入它。`cnss-daemon` 在没有 `/dev/binder` 的环境下退出，仍需在完整的原厂服务依赖下验证。

更新后的 Skyward 二进制提供 `legacy-keys`（用名为 `skyward` 的二进制或其临时链接执行）。它只读取 fstab、检查 `/dev/qseecom` 和查询 HIDL 注册，不启动服务、不挂载或读取 `/data`：

```sh
adb shell 'ln -sf /system/bin/recovery /tmp/skyward && /tmp/skyward legacy-keys'
```

实测原厂内核可挂载 `binder` 文件系统并提供 `hwbinder`。当前 Recovery 未挂载它。用 `ro,noload` 打开原厂 `system` 后，可在临时环境中用其展开的 Runtime APEX 的 `linker64` 运行 `hwservicemanager`，并通过 `legacy-keys` 查询目录。未启动的 QSEECom、Keymaster 和 Gatekeeper 均显示未注册。接下来先接通 HIDL 服务，再验证包装密钥的安装 ABI；在这两步完成前，Recovery 继续拒绝挂载 legacy ICE `/data`。

### Android 11 `/data` 离线适配

针对国行 `V12.5.6.0.RFKCNXM`。从原厂 `system.img` 和 `vendor.img` 提取所需文件后，用下列命令验证 init 服务、程序文件和 VINTF 声明。不启动任何 Android 服务，不读取用户分区。

```sh
cargo run --locked -p skyward-pack -- legacy-qti-keys \
    --system /path/to/extracted/system --vendor /path/to/extracted/vendor
```

`--system` 指向含 `bin/` 和 `etc/` 的那一级，system-as-root 镜像中通常是解包根目录下的 `system/`。此底包识别出 `hwservicemanager`、`qseecomd`、`IQSEECom/default`、`IKeymasterDevice/default` 和 `IGatekeeper/default`。输出包含候选启动顺序、ARM64 ELF 请求的解释器和直接 `DT_NEEDED`，不表示依赖已装载或 HAL 已注册。

原厂五个 ELF 的 `PT_INTERP` 都是 `/system/bin/linker64`，不是现有 A/B `hwservicemanager` 兼容逻辑处理的 `/system/bin/bootstrap/linker64`。单槽运行时需要单独验证 linker、Bionic/VNDK 库和服务能否一起工作；不能直接复用 A/B 启动逻辑便视为完成。

已实现旧版 vold `stretching=nopassword` 和 `stretching=none` 两种密钥目录、旧版 Keystore v3 的受限 protector 读取、synthetic password v2/v3 派生，以及 Android 11 无锁屏记录的默认凭据派生。遇到其他密钥包装模式或不支持的 Keystore 标志时返回错误；不会把旧版 Keystore 文件当作已解开的密钥。

Skyward 的解密页已接入 `ice,wrappedkey`。它读取安装的 MIUI 版本和补丁属性，在独立挂载命名空间中运行原厂 QSEECom、Keymaster 4.0 和 Gatekeeper 1.0。QSEE listener 使用 `ssd` 的只读映射。日常解密按原厂 ext4 选项以 `rw,inlinecrypt` 挂载 userdata，保留 ext4 日志回放。机主解锁前，文件传输开关置灰，USB 仅提供 ADB。解锁后自动开启 MTP，通过 `/sdcard` 收发文件。可在设置中手动关闭。只读密钥检查仍使用 `ro,noload,inlinecrypt`。Keymaster 升级后的密钥保留在内存中。

在国行 `V12.5.6.0.RFKCNXM` 尊享版上，用原厂补丁月份临时启动时，已验证真实共享密钥的 descriptor 和 `system_de/0` 的设备加密密钥。手机现有的专用 Recovery 启动路径中，Keymaster 对同一共享密钥要求升级，升级返回 `-38`。`ro.boot.vbmeta.size` 在两种启动路径下分别为 `5568` 和 `512`。原厂 Recovery 和 TWRP 都在 AVB 描述符中记录完整的 `com.android.build.boot.security_patch`，Skyward 旧打包器省略了这个属性。Raphael 的打包脚本现在从原厂镜像保留 `com.android.build.boot.os_version=11` 和 `com.android.build.boot.security_patch=2021-10-01`。这些属性能否解决专用 Recovery 启动的 `-38` 还需上机验证。

用户数据解锁参照 TWRP vold 的 synthetic password 流程。Skyward 读取 Android 11 的旧版 Keystore protector，要求 Gatekeeper 校验用户在 Recovery 界面输入的锁屏凭据，再把 TEE 签发的认证令牌交给 Keymaster。临时启动的测试镜像已通过真实锁屏验证，`/sdcard` 成功挂载到 `/data/media/0`，应用数据目录也已解锁。[TWRP vold 的用户解锁实现](https://github.com/TeamWin/android_system_vold/blob/a164ba05c5fef288059774a776b2e6e1119957cf/Decrypt.cpp)

### 当前诊断镜像状态

在国行 `V12.5.6.0.RFKCNXM` 尊享版上，先按原厂 `ipa_fws.rc` 写入 `/dev/ipa`，再启动 modem 和 CNSS 服务，Recovery 可以创建 `wlan0`。打包的 supplicant 完成了两轮启动、扫描和关闭，分别返回 14 个和 12 个网络，关闭后释放了 WLAN 模块和临时 loop 设备。通过 Recovery 正常界面入口扫描得到了 19 个网络。连接后，supplicant 报告关联完成，Skyward 通过 DHCP 配置了 IPv4 地址和默认路由。

`raphael-V12.5.6-avb-decrypt-test` 提供配对的 `boot.img`、`recovery.img` 和 `SHA256SUMS`。两张镜像均已通过 SHA-256 校验。新 Recovery 的内核、ramdisk 和 DTBO 与完成解密验证的构建一致。真机临时启动时已同时验证内部存储和 `wlan0` 的 IPv4 默认路由。专用 Recovery 启动仍待验收。

### TWRP 3.7.1_12-1 解密对照

本地 `twrp-3.7.1_12-1-raphael.img` 的内核与 TeamWin 设备树预编译文件一致，版本为 `4.14.336-NachoNeko-20240617-1525`。原厂内核为 `4.14.180-perf-gb24d1131198a`。两者的配置均启用了 fscrypt inline crypto 和 Qualcomm UFS ICE。设备树使用 `ice,wrappedkey`、`inlinecrypt` 和 `TW_USE_FSCRYPT_POLICY := 1`。真实分区的实际策略与包装密钥 ABI 待验证。[Raphael 设备树](https://github.com/TeamWin/android_device_xiaomi_raphael/tree/f73534deafcc547fdd820836677a390a669cbc94)

TWRP ramdisk 的 init 在 `prepdecrypt` 和 `hwservicemanager` 就绪后启动 `qseecomd`。它等到 QSEE listener 注册才启动 Keymaster 4.0 和 Gatekeeper 1.0。init 还为 `/dev/qseecom` 和 `/dev/ion` 设置了访问权限。TWRP 自带 `qseecomd` 与本机原厂 `/vendor/bin/qseecomd` 的 SHA-256 一致。两个镜像里的 Keymaster 和 Gatekeeper 服务程序的 SHA-256 各自不同。Skyward 的原厂服务计划现将 `vendor.sys.listeners.registered` 作为 `qseecomd` 的就绪条件。本轮真机 `legacy-keys` 检查到 `/dev/qseecom`、`/dev/ion` 和 `/dev/block/bootdevice/by-name/ssd` 均存在，都是 `root:root` 和 `0600`，当前缺少 `hwbinder`，listener 属性未设置。[TeamWin Qualcomm init](https://github.com/TeamWin/android_device_qcom_twrp-common/tree/98506f7919102378c8d52ee7d6a94a867f1b4c55)

TWRP 的 vold 先把持久存储密钥转为临时包装密钥，再取临时密钥的前半段做两次 SHA-512，并以前 8 字节作为 fscrypt v1 descriptor。Skyward 通过原厂 Keymaster 4.0 的 `exportKey` 获取临时包装密钥，再通过 `FS_IOC_ADD_ENCRYPTION_KEY` 安装。真机原厂内核已接受临时测试密钥和真实 DE 密钥。[TWRP vold 的 Keymaster 客户端](https://github.com/TeamWin/android_system_vold/blob/a164ba05c5fef288059774a776b2e6e1119957cf/Keymaster.cpp) · [TWRP vold 的 fscrypt 密钥安装](https://github.com/TeamWin/android_system_vold/blob/a164ba05c5fef288059774a776b2e6e1119957cf/KeyUtil.cpp)

### 闪屏测试记录

网友在 `raphael` 的 Android 9 底包上遇到闪屏和触摸后短暂黑屏，重启后现象消失。具体 MIUI 版本、Skyward 镜像版本及重启路径待补充。国行 Android 11 基线 `V12.5.6.0.RFKCNXM` 的显示表现仍待单独验证。

复测时记录底包版本和 `recovery.img` 的 SHA-256，分别检查关机后直接进 recovery、从系统重启进 recovery，以及在 recovery 中再次重启后的触摸表现。若能复现，在重启前保存 `adb shell dmesg`，以便核对黑屏时是否出现显示提交错误。

### 第三版 recovery：震动反馈

国行 Android 11 原厂 recovery 内核内置 `qti-haptics`，DTBO 在 `qcom,haptics@c000` 下定义了预设波形。Skyward 通过名为 `qti-haptics` 的 evdev 节点播放波形 0；触摸反馈随设置调节强度，息屏反馈使用固定强度。无需启动 Android Vibrator HAL，也不读取新机型使用的共振频率节点。若马达节点缺失或播放失败，界面保持可用。

实机先检查按钮反馈、强度滑块和电源键息屏，再通过 ADB 单独检验驱动。`recovery` 以原名运行时会启动界面，因此用名为 `skyward` 的临时链接调用诊断命令：

```sh
adb shell 'ln -sf /system/bin/recovery /tmp/skyward && /tmp/skyward haptic --position 1'
adb shell /tmp/skyward haptic --ticks
```

国行 `V12.5.6.0.RFKCNXM` 尊享版真机已确认驱动注册为 `qti-haptics`（本次是 `/dev/input/event1`）。满档播放预设波形 0 时，内核报告 26 ms，`hap_play_irq` 计数增加 1。这证明驱动走到了播放中断，不等于确认实际震感。

更新后的二进制支持 `haptic --pulse-ms 300 --position 1`，无需启动 Android 振动 HAL。它只对 legacy `qti-haptics` 发送一次限时 `FF_CONSTANT` 脉冲，不修改触控波形或分区。在已通过 ADB 放入新版二进制的测试机上可以直接复测：

```sh
adb shell /tmp/skyward-haptic-check/skyward haptic --pulse-ms 300 --position 1
```

如果长脉冲有震感而触控没有，重点复测触控震动开关和预设波形；如果长脉冲也没有震感，再对照原厂 MIUI 是否能震动。已刷前一版配套 `boot.img` 的设备只需更新 `recovery`，不用重刷 `boot`。

尊享版已由用户确认单独播放 300 ms 脉冲有正常震感；触控预设波形仍需独立确认。

### 第四版 recovery：原厂 Only-A 挂载页

以[ TeamWin 的 raphael 挂载定义](https://github.com/TeamWin/android_device_xiaomi_raphael/blob/android-12.1/recovery/root/system/etc/twrp.flags)为参考，从原厂 Recovery ramdisk 的 `/system/etc/recovery.fstab` 读取独立 `system`、`vendor`、`cache` 和可选 `cust`。系统分区挂在 `/system_root`，不覆盖 Recovery 自用的 `/system`。新建挂载使用 `ro,noload`，不回放 ext4 日志；`/vendor` 和不属于本页的既有挂载不由界面卸载。本页不挂载 `/data` 或 `/metadata`，也不写入 `boot`、`recovery` 或 GPT。

若发现槽位、不同分区布局、非法 fstab 目标或 retrofit 的 LP 几何头，挂载页会拒绝操作。下一次实测先在“挂载”页接通 `system`，通过 `adb shell ls /system_root/system` 确认 Android 内容，并确认 `/system/bin/recovery` 仍可访问；最后从界面卸载。`/data` 仍需解密运行时，本版没有取消旧版 ICE 保护。

## 真机验证与恢复

确认 bootloader 已解锁，系统使用上述国行底包，并保留该底包的原厂 `boot.img` 和 `recovery.img`。在 bootloader fastboot 下核对代号和容量。

```powershell
fastboot getvar product
fastboot getvar partition-size:boot
fastboot getvar partition-size:recovery
```

预期代号为 `raphael` 或 `raphaels`，`boot` 为 `0x8000000`，`recovery` 为 `0x4000000`。可以先尝试 `fastboot boot` 加载 `recovery.img` 并检查 Regular 回退。为验证双镜像，回到 bootloader fastboot 后分别刷入两张镜像。

```powershell
$pair = 'D:\raphael\out\raphael-V12.5.6.0.RFKCNXM-split'
fastboot flash boot "$pair\boot.img"
fastboot flash recovery "$pair\recovery.img"
fastboot reboot recovery
```

在 recovery 中检查界面与可变字重。可用 `adb shell ls -l /skyward/run/MiSansVF.ttf` 检查加载到内存文件系统的可变字体，用 `adb shell dmesg` 查看字体读取或回退日志。随后重启并检查 Android 正常启动。

从 bootloader fastboot 恢复原厂镜像。

```powershell
$stock = 'D:\raphael\raphael_images_V12.5.6.0.RFKCNXM_20211025.0000.00_11.0_cn\images'
fastboot flash boot "$stock\boot.img"
fastboot flash recovery "$stock\recovery.img"
fastboot reboot
```
