# Redmi K20 Pro 功能适配清单

范围：`raphael` / `raphaels`，国行 MIUI `V12.5.6.0.RFKCNXM`（Android 11），Skyward `0.5.1` 本地适配。功能对照使用 [HeliumStudio TWRP 设备树 `f631352`](https://github.com/HeliumStudio-Dev/twrp_device_xiaomi_raphael/tree/f63135272edf360a4fca6d043902d2fe531fc1c9) 和 [Skyward 中文功能说明](../README.zh-CN.md)。TWRP 的构建选项和 fstab 是适配参考，不等于在当前两台机型和所有 ROM 上完成过实测。

**布局约束：** 保留原厂 GPT、独立 `boot` 和 `recovery`。原厂 `system`、`vendor`、`cache` 是独立分区，没有 A/B 槽或物理 `super`。TWRP 的统一设备树还描述了基于 `system` / `vendor` 的 retrofit 动态分区；它与 r3 的原厂静态布局是两条支持路径，不能视为同一套镜像目标或相互写入。

**状态口径：** “已接入”表示已编译、打包或静态核对，不表示实机通过；“待适配”表示尚没有可验收的设备路径。现有闪屏反馈来自 Android 9 底包，重启后消失；不能用它判定 Android 11 表现。Android 9/10、定制 ROM 和 retrofit 另列测试组合。

## TWRP 基础功能

| 功能 | r5 状态 | 缺口 / 验收条件 |
| --- | --- | --- |
| 独立 Recovery、显示、触摸、亮度、息屏/唤醒 | **已接入，待实机复验** | 沿用原厂内核和 DTBO；两款机型分别测冷启动、从系统重启进入、滑动和唤醒。核对 Android 9 闪屏与 Android 11 是否是同一问题。 |
| 马达 | **已接入，待实机** | 原厂 `qti-haptics` 波形 0 已打包；测点按、强度滑块和息屏反馈。 |
| ADB shell / push / pull、ADB sideload、MTP | **部分接入** | ADB 与 USB 传输代码在镜像中，需测枚举、重连和收发；MTP 内部存储依赖 `/data`。Sideload 通道和真正执行刷机是两件事，单槽安装器仍待适配。 |
| USB OTG | **有通用路径，待实机** | 先测 FAT32，分别核实 exFAT、ext4、F2FS 和具体 U 盘供电；TWRP 的 `ntfs-3g` 不等于 Skyward 的内核 `ntfs3`，r3 未达到 NTFS 对等。 |
| `/data` 解密、读取内部存储 | **阻塞** | 旧版密钥格式有离线实现；原厂 `ice,wrappedkey` 仍受运行时保护拒绝。需接通 HIDL Keymaster 4.0、QSEE/Gatekeeper 和内核包装密钥安装；只读验证 DE、无锁屏/PIN/密码/图案 CE，再开放写入能力。 |
| 分区挂载、清除、格式化 | **Only-A 只读挂载已接入，待实机** | r4 挂载页按原厂 fstab 管理 `/system_root`、`/vendor`、`/cache` 和可选 `/cust`，不覆盖 Recovery 自己的 `/system`。`/data`、`/metadata`、保留内部存储的恢复出厂、完整格式化和 ext4/F2FS 修复另行验收。 |
| ZIP、IMG、sparse、原厂非 A/B OTA | **待适配** | ZIP `update-binary` 和分区镜像代码仍要求当前槽位，部分镜像目标还要求 `_a`、`_b`。需要按静态分区白名单适配本地/OTG/sideload 三个入口，并单独验证传统 OTA、签名、设备断言和失败恢复。不能把电脑的 bootloader fastboot 当作 Recovery 内刷写已支持。 |
| 系统/数据/内部存储/启动/EFS 备份还原 | **原厂分区备份与校验已接入，待实机** | 从“备份”页导出启动、系统及可选 EFS 分区镜像到 USB OTG。分区写回、数据和内部存储备份另行适配。 |
| 文件管理、终端、日志、重启 | **OTG 日志导出已接入，待实机** | 文件管理内部存储仍受解密阻塞。核对日志导出、系统/Recovery/bootloader/EDL 入口。bootloader fastboot 与 Recovery 内 fastbootd 分开验收，现有退出 fastbootd 的路径依赖 A/B。 |
| TWRP 自动化与其他布局 | **未适配** | 未实现 OpenRecoveryScript 或 TWRP 备份格式兼容。TWRP 的 FBEv2/F2FS 压缩及 retrofit 动态分区覆盖需单独建立兼容矩阵；不自动转分区。 |

## Skyward 特色功能

| 功能 | r5 状态 | 缺口 / 验收条件 |
| --- | --- | --- |
| 多语言、深浅主题、拼音首字母搜索、MiSans、关于本机 | **已打包，待实机** | 官方 MiSans 可变字体从配套 `boot` 的填充区只读校验加载，失败回退镜像内官方 Regular；设备型号、系统版本、电池健康/循环次数不按界面存在即认定可读。 |
| WLAN、系统在线更新、Skyward 自更新 | **WLAN 已接入；在线更新未贯通** | 首测开放/WPA2 网络，当前不启用 WPA3。系统更新缺本机配置和非 A/B 安装链；Skyward 自更新也需自己的发布来源、独立 `recovery` 安装与回滚验证。 |
| 识别安装包与镜像、脚本工具、保留 Recovery | **通用实现已有；单槽执行待适配** | 包分类、sparse 解析和 `7za`、`zstd`、`resetprop` 有通用代码；AVB 工具、断电恢复、OTA 后保留独立 Recovery 同样需单槽测试。`super`/逻辑分区操作仅在适用的 retrofit 布局上设计。 |
| 系统请求、救援、无系统时恢复 | **部分接入** | BCB 请求有解析；按单槽验证 `--wipe_data`、`--wipe_cache`、`--sideload` 和 OTA。无系统时应能从 ADB/OTG 恢复原厂静态分区且不依赖 `/data`；不能把 A/B 的 `super` 恢复流程直接复制过来。 |
| 高级修复、分区状态与设备详情 | **部分接入** | 日志与终端可复用；分区管理、文件系统修复和系统详情应有单槽路径，故障诊断按原厂和 retrofit 两种布局分别验证。 |
| 双系统、切换槽位 | **现有实现不可用** | 上游双系统要求两套 `recovery` / `boot` / `init_boot`；原厂机没有这些槽位。双系统仍是目标，但需另做不改 GPT 的单槽启动方案与恢复设计；原厂不存在的物理槽位切换不伪造。 |

## r5 救援入口

- **备份 → USB OTG**。启动组包含 `boot`、`recovery`、`dtbo`、`vbmeta`，系统组包含 `system`、`vendor`。EFS 组包含 `modemst1`、`modemst2`、`fsg`、`fsc`、`persist`，默认不选。运行时先检查原厂静态布局与挂载状态，再以只读方式读取白名单内的物理分区。`Skyward/backups/` 下每个镜像分片上限 1 GiB，可选 LZ4，写完逐项回读校验 SHA-256。`backup.toml` 最后写入，槽位标记为 `only-a`。对照 [OrangeFox 备份指南](https://wiki.orangefox.tech/guides/backups)。
- **高级 → 日志 → USB OTG**。`Skyward/logs/` 下可保存 Recovery 日志、已有的安装日志和内核日志。`/data` 锁定时也可导出，另有临时目录供 ADB 提取。对照 [OrangeFox 问题反馈指南](https://wiki.orangefox.tech/guides/report)。
- 实机从 FAT32 U 盘起测，验收 `/data` 锁定时的日志导出、启动组备份、系统组跨分片、压缩校验、空间不足、主动取消、拔盘后的错误反馈和重插。确认 `backup.toml` 仅在完整备份后出现，备份详情页显示还原暂不可用。

## 推进顺序

1. **P0：** 并行补单槽只读分区模型和原厂解密。先能准确识别布局、匹配原厂 fstab、只读打开备份/数据；未知布局保持拒绝写入。
2. **P1：** 做出不依赖 `/data` 的救援路径：ADB/OTG 收包、静态分区白名单、镜像校验、备份还原、挂载/清除。真机先做只读验收，再逐项验证有回滚方案的写入。
3. **P2：** 接通 WLAN、MTP、两类在线更新、系统请求和高级修复；另起单槽双系统可行性验证，不让实验性方案阻塞基础 Recovery。
