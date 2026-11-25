# Redmi K20 Pro（`raphael` / `raphaels`）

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

### Android 11 `/data` 离线适配

针对国行 `V12.5.6.0.RFKCNXM`。从原厂 `system.img` 和 `vendor.img` 提取所需文件后，用下列命令验证 init 服务、程序文件和 VINTF 声明。不启动任何 Android 服务，不读取用户分区。

```sh
cargo run --locked -p skyward-pack -- legacy-qti-keys \
    --system /path/to/extracted/system --vendor /path/to/extracted/vendor
```

`--system` 指向含 `bin/` 和 `etc/` 的那一级，system-as-root 镜像中通常是解包根目录下的 `system/`。此底包识别出 `hwservicemanager`、`qseecomd`、`IQSEECom/default`、`IKeymasterDevice/default` 和 `IGatekeeper/default`。输出包含候选启动顺序、ARM64 ELF 请求的解释器和直接 `DT_NEEDED`，不表示依赖已装载或 HAL 已注册。

原厂五个 ELF 的 `PT_INTERP` 都是 `/system/bin/linker64`，不是现有 A/B `hwservicemanager` 兼容逻辑处理的 `/system/bin/bootstrap/linker64`。单槽运行时需要单独验证 linker、Bionic/VNDK 库和服务能否一起工作；不能直接复用 A/B 启动逻辑便视为完成。

已实现旧版 vold `stretching=nopassword` 和 `stretching=none` 两种密钥目录、旧版 Keystore v3 的受限 protector 读取、synthetic password v2/v3 派生，以及 Android 11 无锁屏记录的默认凭据派生。遇到其他密钥包装模式或不支持的 Keystore 标志时返回错误；不会把旧版 Keystore 文件当作已解开的密钥。

运行时仍拒绝 `ice,wrappedkey`，没有可用于解密的刷机产物。下一步是接通单槽 Recovery 的 HIDL Keymaster 4.0，核实原厂内核的包装密钥安装 ABI，再用只读 `/data` 在实机上依次验证 DE、无锁屏 CE 和 PIN CE。不以 TWRP 的预编译内核配置替代原厂内核证据。不修改 `boot` 或分区表。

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

命令成功只说明内核接受了波形，仍需确认马达有实际震感；失败时保留命令输出和 `adb shell dmesg`。已刷前一版配套 `boot.img` 的设备只需更新 `recovery`，不用重刷 `boot`。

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
