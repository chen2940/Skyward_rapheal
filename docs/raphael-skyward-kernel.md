# Raphael 专用 Recovery 内核

内核与设备树以小米 `MiCode/Xiaomi_Kernel_OpenSource` 的 `raphael-p-oss` 提交 `663db50e195a8a54c8565ac4ab0c6d9ba7d80db0`（Linux 4.14.83）为底，配置基于 `raphael_user_defconfig`。从 SM8150 维护树按固定提交导入 BinderFS、Qualcomm WLAN、EROFS（含所需的 LZ4 部分解压实现）和 exFAT，再应用本仓库的编译和旧接口兼容补丁；不会用维护树替换小米基线。

## 构建

在 Linux 或 WSL 的 Linux 文件系统中构建。准备 GCC 8 AArch64 交叉工具链、宿主 GCC、GNU make、bison、flex、bc、OpenSSL 开发包，以及可用的 `dtc`、`fdtoverlay`、`fdtget`（已验证 DTC 1.7.2）。

```bash
git clone --depth 1 --branch raphael-p-oss https://github.com/MiCode/Xiaomi_Kernel_OpenSource.git "$HOME/raphael-p-oss"
git init "$HOME/skyward-raphael-donors"
git -C "$HOME/skyward-raphael-donors" fetch --no-tags --depth=1 \
  https://github.com/LineageOS/android_kernel_xiaomi_sm8150.git \
  9695abe891c892075e21993db5ecc239b2a89bb3:refs/skyward/raphael-android-wlan \
  fa00de56d5046b389aa5460d89b1517e28fe37eb:refs/skyward/raphael-filesystems
RAPHAEL_KERNEL_DONOR="$HOME/skyward-raphael-donors" \
CROSS_COMPILE=/path/to/gcc-8.5.0-nolibc/aarch64-linux/bin/aarch64-linux- \
  bash scripts/build-raphael-kernel.sh "$HOME/raphael-p-oss" "$HOME/skyward-raphael-kernel-build"
```

用 `DTC`、`FDTOVERLAY` 指定工具路径，必要时设置宿主库搜索路径。输出目录必须不存在。`--config-only` 只生成配置；`--check-config <.config>` 独立检查必需的内建选项；`--baseline` 刻意跳过驱动移植，仅用于对照，不能用于测试镜像流程。启动调查可以设置 `RAPHAEL_KERNEL_CLANG=/path/to/clang` 做编译器对照；此入口仍使用 GCC 工具链中的 GNU binutils，不代表 Clang 构建已经通过真机验收。

成功构建会输出 `Image.gz`、四个 SM8150 基础 DTB、Raphael overlay、配置、固定源码版本、导入路径及树对象哈希、产物 SHA-256。构建会用 `fdtoverlay` 对四份基础 DTB 分别试合并。裸 `Image.gz` 或 `.dtbo` 不是 Recovery 镜像。

## 封装测试镜像

```bash
cargo build --locked --release -p skyward-pack
bash scripts/package-raphael-kernel-test.sh "$HOME/skyward-raphael-kernel-build" \
  /path/to/test33/recovery.img /path/to/new/skyward-raphael-official-kernel-test.img
```

这个只换内核的入口只接受已固定 SHA-256 的 Skyward `test33`，并逐字节继承它的 ramdisk，由此隔离驱动与用户态问题。要同时构建新版用户态（包括 4.14 内核的只读 NTFS 回退），准备 Android NDK、`cargo-ndk` 和 `lz4`，使用：

```bash
SKYWARD_RAPHAEL_BUILD=test34 bash scripts/build-raphael.sh --dynamic \
  --official-kernel "$HOME/skyward-raphael-kernel-build" \
  /path/to/twrp_d_3_By_Helium_Studio.img /path/to/new/test34
```

两种镜像的内核、尾部 SM8150 v2 DTB、header v1 内嵌 DTBO 表及 AVB footer 都是新的，镜像占用完整 64 MiB Recovery 分区。它们不含 TWRP 内核或设备树，但 ramdisk 仍由现有 TWRP 衍生底包提供，不能作为独立 ramdisk 的正式发行版。

## 真机验收

### 启动门槛：未通过

在解锁的 Raphael 上使用 `fastboot boot` 临时启动，未刷写分区。引导加载器接受以下镜像并不等于 Recovery 已经启动；以 ADB 上线后的 `uname -r` 和运行模式为准。

| 临时启动组合 | 实测结果 |
| --- | --- |
| 原始 `test33` | 进入 Recovery，ADB 报告原 `4.14.336-NachoNeko` 内核。 |
| `test33` 内核 + 官方 DTB / DTBO + `test33` ramdisk | 进入 Recovery，证明这组官方设备树可被引导加载器和已知可用内核使用。 |
| 专用 4.14.83 内核 + `test33` DTB / DTBO + `test33` ramdisk | 未进入候选 Recovery，随后 ADB 报告进入 Android。 |
| 专用 4.14.83 内核 + 官方设备树 + `test33` ramdisk | 未进入候选 Recovery；只在测试镜像追加 `nokaslr` 后仍未启动。 |
| 未导入 EROFS/BinderFS/WLAN/exFAT 的官方基线 + 官方设备树 + `test33` ramdisk | 同样未进入候选 Recovery，说明启动故障不是引入这四项功能的必要结果。 |

这些对照将故障范围缩小到官方内核构建或其与 Recovery 环境的兼容性，但没有给出具体崩溃位置。当前设备已回到 `test33`，读取 `/dev/block/bootdevice/by-name/recovery` 的 SHA-256 与原镜像一致。`test34` 不作为修复版刷入；需先获得可验证的新内核启动，再执行下列验收。

后续使用仅包含一个静态 `/init` 的 gzip ramdisk：进入 `/init` 后立即请求返回 Fastboot。`test33` 内核能触发这一标记；自编译内核的 gzip 与 `UNCOMPRESSED_IMG` 两种封装都未触发。原厂 `4.14.180` 内核在同一临时启动实验中也未触发，因此不能把原始格式当成修复，或仅据此断定具体崩溃阶段。重压缩正式 ramdisk 的 LZMA 对照也未启动；`test33` 内核未启用 LZMA ramdisk 解压，不能用它校验该格式。所有实验均未刷写现有 Recovery。

| 功能 | 必须验证 |
| --- | --- |
| 启动与输入 | 冷启动、显示与触控变体、物理按键、休眠唤醒及振动。 |
| `system` / `vendor` | 在 3.5 GiB 与扩容分区布局上确认物理/逻辑分区识别、ext4 和实际 ROM 的 EROFS 只读挂载。 |
| `data` | 验证用户现用 ROM 的 Data 与内部存储，覆盖 F2FS 和旧版 Qualcomm ICE，不格式化用户数据。目前官方基线的 `dm-default-key` 是 1.0，仍缺少新式 Android `dm-default-key` 2.1、`blk-crypto` 和新式 fscrypt 接口；不能仅凭 `CONFIG_DM_DEFAULT_KEY=y` 声称支持新式解密。 |
| WLAN / USB | Wi-Fi 冷启动、扫描、连接和传输；ADB、MTP、sideload、fastbootd，以及 FAT32/exFAT/NTFS OTG。新版用户态优先使用 `ntfs3`，在专用 4.14 内核上通过原生 `ntfs` 只读回退，不启用 `NTFS_RW`。 |
| 刷机与备份 | 两种布局各自验证 ZIP/IMG；从空备份目录发起 `system`/`vendor` 备份、校验清单、回读和恢复。 |

暂时保留 `test33` 作为回退。主机编译成功、设备树可合并以及 AVB 布局正确，都不能替代真机测试。首次验收先确认能进入 bootloader 并临时启动镜像（如果设备支持），不写 `boot`、`dtbo` 或 `userdata`，也不主动写入 `recovery`。
