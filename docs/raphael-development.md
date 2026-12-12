# Redmi K20 Pro 开发与迁移

适配目标为 Redmi K20 Pro（`raphael` / `raphaels`），基线是国行 MIUI `V12.5.6.0.RFKCNXM`（Android 11，安全补丁 `2021-10-01`）。设备布局和历史排查记录见 [设备适配记录](raphael.md)。

当前 Helium 双布局实验镜像 `0.5.2.raphael.test12` 的本机路径、离线依赖及复现命令见 [WSL 构建环境](raphael-wsl-build.md)。该镜像的若干必需输入存放在 WSL 缓存目录中，不能把整个缓存当作编译输出删除。

## 迁移所需文件

| 文件 | 迁移方式 |
| --- | --- |
| 工作树、配置和脚本 | 从 GitHub 克隆 `chen2940/Skyward_rapheal`，检出准备迁移的提交。仓库自带 `Cargo.lock`、`rust-toolchain.toml`、设备配置和可变字体。 |
| 原厂国行底包中的 `images/boot.img` 和 `images/recovery.img` | 两张镜像放在同一目录，按下方 SHA-256 确认。旧工作区可从 `target/raphael-probe/stock/` 单独复制这两个文件。 |
| 真机测试镜像 | 需要对照设备行为时，保留 r9 和 r10 各自的 `recovery.img`、`SHA256SUMS`，以及已配套刷入的 `boot.img`。 |
| 个人备份和故障现场 | 另存 USB OTG 上的 `Skyward/backups/`、有用的真机日志、扩容前后 GPT 转储以及用于复现的扩容 ZIP、Flyme ZIP。设备数据备份和诊断文件应存放在受控的本地位置。 |
| 构建缓存 | 普通编译输出可重新生成。迁移或清理前，先从 `target/` 取出上表的留存文件；Helium 实验镜像还需要保留 [WSL 构建环境](raphael-wsl-build.md#保留与迁移) 中列出的缓存输入。 |

用以下 SHA-256 核对原厂输入。

```text
a7577d1df492027894a96c27c03331d0d8b73b20c518709f1fead0023c396ca6  boot.img
4f75a633c527229d5b71603429880a595bbdb1b90ebb2eb5f94f834dd0a2a90d  recovery.img
```

## 在新环境构建

使用 x86_64 Linux 或 Ubuntu WSL2。原环境使用 Android NDK r29（`29.0.14206865`）、`cargo-ndk 4.1.2` 和仓库指定的 Rust 工具链。[Android NDK 下载与版本说明](https://developer.android.com/ndk/downloads)

```bash
sudo apt-get update
sudo apt-get install -y git ca-certificates curl unzip xz-utils python3 build-essential bison flex pkg-config

git clone https://github.com/chen2940/Skyward_rapheal.git
cd Skyward_rapheal
rustup toolchain install
cargo install cargo-ndk --version 4.1.2 --locked
```

安装 Rustup 并确保 `cargo`、`rustup` 在 `PATH` 中。解压 Linux 版 NDK，再把示例中的三个绝对路径替换成新机器上的位置。WSL 下把发行版虚拟磁盘放到有空间的盘，并将仓库与 Cargo 构建缓存放在该发行版的 Linux 文件系统内。原厂输入和最终导出可以放在 Windows 盘符下。

```bash
export ANDROID_NDK_HOME="$HOME/opt/android-ndk-r29"
export CARGO_TARGET_DIR="$HOME/.cache/skyward-build"
stock_dir=/mnt/d/raphael/stock/images
out_dir=/mnt/d/raphael/out/skyward-raphael

bash scripts/build-raphael.sh "$stock_dir/recovery.img" "$out_dir"
(cd "$out_dir" && sha256sum -c SHA256SUMS)
```

`build-raphael.sh` 为静态、动态及双布局镜像统一关闭 Cargo 的默认 `ab` 特性。Raphael 不编译 A/B 启动槽操作、Virtual A/B 快照合并、A/B OTA 执行器或第二系统运行模块。其他设备仍可使用默认构建。Raphael 动态布局的 LP 元数据槽、主备副本及物理承载分区不属于 A/B 启动槽，仍由原有读写和校验路径管理。Skyward 本身的在线更新和正式发布流程见 [Raphael OTA 发布规范](raphael-ota.zh-CN.md)。

`0.5.2.raphael.test1` 基于上游 `v0.5.2`（`f1a8297f1a452ba323e48510a1a65bfd5af1552e`）选择性同步：WLAN 冷启动遇到驱动暂忙时限时重试，Windows 构建工具识别 Android 根路径，打包时继承来源镜像的 AVB 回滚索引（双布局版只采用原厂 MIUI Recovery，而不是第三方 ramdisk 底包）。保留 Raphael WLAN 独立预载、双布局和社区刷写策略；未同步其他机型配置、A/B 保留 Recovery 改动或横屏侧栏。

输出目录由脚本创建，包含 `boot.img`、`recovery.img` 和 `SHA256SUMS`。首次构建需下载 Cargo 依赖、小米官方 MiSans Regular、libnl 3.11.0 和 wpa_supplicant 2.11。脚本会校验字体和 WLAN 源归档的哈希。需要复用缓存时，可以迁移 `$CARGO_TARGET_DIR/raphael-font/MiSans-Regular.ttf` 和 `$CARGO_TARGET_DIR/raphael-wlan/sources/`。

```bash
for script in scripts/build-raphael*.sh crates/skyward/src/raphael_*.sh; do
  bash -n "$script" || exit 1
done
cargo test --locked -p skyward-ui -p skyward-block -p skyward-crypto \
  -p skyward-mtp -p skyward-backup -p skyward-install -- --test-threads=1
```

若测试在 `/mnt/<盘符>` 读取 `MiSansVF.ttf` 时出现 `os error 12`，先在 WSL 的 Linux 文件系统中用同一提交重跑。

## 扩容布局与真机交接

- **原厂布局。** `/data` 使用 Qualcomm ICE、fscrypt v1 和原厂 Keymaster 4.0/Gatekeeper。已初始化的物理 `userdata` 按原厂 ext4 选项以 `rw,inlinecrypt` 挂载。机主解锁后 `/sdcard` 出现，MTP 默认启动。
- **6 GiB 扩容布局。** 在本次实测布局中，物理 `system`（`sda31`）占用旧 ext4 `userdata` 的开头，物理 `userdata`（`sda32`）保存余下部分。Skyward 检查分区起点、大小和 ext4 几何，使用只读的两段 `dm-linear` 映射解密旧数据。`/system_root` 从 `vendor` 尾部的旧 MIUI ext4 切片只读挂载。Keymaster 和 WLAN 运行在各自的私有挂载命名空间中。
- **r9 真机基线。** 在国行 MIUI 扩容机验证了旧 `/data` 解锁、`/sdcard` 只读和 MTP 自动启动。挂载页完成挂载、卸载和再次挂载。挂载页的 `system` 关闭时，Wi-Fi 已扫描、连接 5 GHz 并取得 IPv4，切换挂载后仍保持连接。镜像 SHA-256 为 `b5c610bcecf5a7fc8b260906c7888298aca4867d4755882a48320442d0f324f2`。
- **r10 待验收。** 单槽位备份支持把解密后的 `Data` 和内部存储导出到 USB OTG。恢复只接收同机型单槽位的 Skyward 文件备份，校验归档后写入可写的 `userdata`。镜像已构建、通过 AVB 校验，Fastboot 报告刷写 `recovery` 成功。随后 `fastboot reboot recovery` 返回 Fastboot，`fastboot boot` 报告 `Load Error`。下一次先用音量上键和电源键进入 Recovery，读取版本和挂载表，再验证 USB OTG 导出和写回。镜像 SHA-256 为 `0f1249a14777eca34ca8f074d2d0572ea6a87c725573279fb752723f58c58385`。
- **恢复顺序。** 先从只读旧数据导出到 USB OTG，并完成备份校验。系统镜像写入扩容后的 `system` 时会覆盖旧 ext4 的开头。目标系统初始化独立的 `userdata` 后，重新进入 Skyward 解密，从 USB OTG 还原 `Data` 和内部存储。Flyme 环境的挂载、解密、WLAN 及上述完整流程仍待真机验证。单槽位 boot/system/EFS 分区镜像当前用于备份。
- **旧容量的动态刷机包。** 对带 `System/super_dummy.img` 旧容量模板及条件刷入脚本的包，扩容设备在安装前把现有 LP 表中的物理容量从 `3.5 / 1.5 GiB` 校正为 `6 / 5 GiB`。安装器仍按原包的操作列表分配逻辑分区。校正不改 GPT、现有逻辑区段、原 ZIP 或 Data；需要已有可读的动态分区表，不适用于静态布局转动态。
- **使用 CUST 的动态池。** EvolutionX、crDroid 等带三承载模板的 ZIP 使用 `3.5 / 1.5 / 1 GiB` 的 LP 池。在已验证的物理 `cust` 8 GiB 布局上仍只使用模板声明的前 1 GiB，不缩物理分区。安装可识别的双承载全量包（如 MIUI14、ColorOS16）时，Skyward 退出三承载池，恢复独立 `cust`。若旧逻辑区段实际用了 `cust`，先确认全量包在双承载池可分配，再清除已失效的旧 CUST 文件系统头并将 LP 表置为待安装。所有实际 ROM 刷写仍交给原脚本，切池不改 GPT 或 Data。ColorOS16 需要足够大的独立 `cust`；物理扩容、还原通过【分区管理】执行，需要格式化 Data。旧的手工切 GPT 的 `K20P扩容cust至8GB.zip` 不直接运行。

可用下面的只读检查核实当前设备、`system` 容量和挂载状态。`sda31/size` 以 512 字节扇区计数，本次 6 GiB 布局应为 `12582912`。

```bash
adb devices
adb shell getprop ro.product.device
adb shell cat /sys/class/block/sda31/size
adb shell cat /proc/self/mountinfo | awk '$5=="/system_root" || $5=="/data" || $5=="/sdcard"'
adb shell getprop sys.usb.config
adb shell sha256sum /dev/block/by-name/recovery
```

设备侧重点入口：

| 功能 | 源码 / 日志 |
| --- | --- |
| 扩容检测、原厂 Keymaster | [`raphael_keys.rs`](../crates/skyward/src/raphael_keys.rs)、[`raphael_keys.sh`](../crates/skyward/src/raphael_keys.sh)、`/skyward/run/raphael-keys.log` |
| 旧版 ICE 解密 | [`legacy_ice.rs`](../crates/skyward-crypto/src/legacy_ice.rs)、[`decrypt.rs`](../crates/skyward/src/decrypt.rs) |
| 静态分区挂载 | [`standalone.rs`](../crates/skyward/src/standalone.rs) |
| WLAN 固件与服务 | [`raphael_radio.sh`](../crates/skyward/src/raphael_radio.sh)、[`wlan.rs`](../crates/skyward/src/wlan.rs)、`/skyward/run/raphael-radio.log`、`/skyward/run/supplicant/wpa_supplicant.log` |
| OTG 文件备份和恢复 | [`backup.rs`](../crates/skyward/src/backup.rs)、[`app/backup.rs`](../crates/skyward-ui/src/app/backup.rs) |

## 腾出 Windows 磁盘空间

如果只需迁移 Skyward，从 GitHub 新克隆并重新构建即可。需要保留整套 WSL 环境时，可在 PowerShell 内用 `wsl -l -v` 核对发行版名，然后关闭 WSL。以下以 `Ubuntu` 和 `D:\WSL` 为例。

```powershell
wsl --shutdown
wsl --manage Ubuntu --move D:\WSL\Ubuntu
wsl -d Ubuntu -- df -h /
```

迁移到另一台电脑时，可先导出为 TAR，再到目标机器导入。目标机器应为导入后的文件系统预留空间。在新环境检查家目录、默认用户、项目与构建后，再按需要处理原发行版。[Microsoft WSL 命令文档](https://learn.microsoft.com/windows/wsl/basic-commands)

```powershell
# 在原电脑执行并将 TAR 转移到目标电脑
wsl --shutdown
wsl --export Ubuntu D:\WSL\ubuntu.tar
Get-FileHash -Algorithm SHA256 D:\WSL\ubuntu.tar

# 在目标电脑执行
wsl --import Ubuntu-Migrated D:\WSL\Ubuntu-Migrated D:\WSL\ubuntu.tar --version 2
wsl -d Ubuntu-Migrated -- sh -lc 'id; ls /home; df -h /'
```

项目本身占用较大的目录通常是 Windows 侧的 `target/` 和 WSL 的 Cargo 构建目录。清理前用 `git status --short` 检查工作树，确认新机器能拉取提交，并核对另存的原厂镜像和备份。
