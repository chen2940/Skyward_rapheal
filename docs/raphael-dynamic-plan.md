# K20 Pro 动态分区版 Skyward

设备为 `raphael`，采用单槽 retrofit。LP 元数据位于物理 `system` 的槽 0，逻辑分区由物理 `system` 和 `vendor` 共同承载。Recovery 底包使用 Helium Studio 的 `twrp_d_3_By_Helium_Studio.img`。实机从 Recovery 写入单独的 `recovery` 分区，并核对完整分区的 SHA-256。

## 实机验收

2026 年 11 月 29 日在 Redmi K20 Pro 上完成以下测试。r17 实测时使用了临时版本号 `0.5.2`，重启后回读完整 Recovery 分区的 SHA-256 为 `7a0e973e22afd7606e04c683e5e0f971ccb0c2835a38dca57988de16eebc4de3`。

| 项目 | 结果 | 本地证据（位于 `target/tmp/`） |
| --- | --- | --- |
| 显示与关于本机 | 保持 KMS 扫描输出，Recovery 正常显示并能唤醒。读取五个逻辑分区的系统属性，显示 `OS4.0.0.16.XPCCNXM`。 | `r16-home-after-advanced-small.png` |
| 解密 | r16 的 F2FS 检查返回 0。物理 userdata 读写挂载，已解锁用户的内部存储和备份索引可读。 | `r16-home-after-advanced-small.png` |
| HyperOS 刷机包 | r10 从安装页识别并执行原始 5.2 GB `Raphael_HyperOS4.0.0.16_V2.5_KameYuki.zip`。脚本退出 0，五个逻辑分区重新只读挂载，boot 整分区与 dtbo 镜像范围的摘要一致。重启 Android 17 后 `sys.boot_completed=1`。ROM 自带 backuptool 对 EROFS 的 ext4 挂载失败，附加组件迁移未验收。 | `r10-hyperos-install-script.log`、`r10-post-rom-partitions.txt`、`r10-hyperos-boot.txt` |
| 脚本包 | r4 执行 Zundamon 内核 ZIP，随后重建 LP 映射。r13 通过 `adb sideload` 执行测试 `update-binary`，退出 0，读回 `/tmp` 标记。刷写脚本前会释放本 Recovery 的逻辑映射，完成后重建。已识别的静态块 OTA 与 A/B payload 会被拒绝。r16 将动态布局检查接入系统请求的安装、sideload 和 rescue 入口。 | `r13-sideload-and-wlan.txt` |
| Magisk 与模块 | 在 K20 Pro 的 Recovery 中通过 Skyward 安装器执行 Magisk 31.1 和测试模块。Magisk 通过私有挂载命名空间访问只读逻辑 system，成功修补 boot 副本。测试模块通过 Magisk 的安装入口在临时 userdata 中写入标记，并已回读确认。真实 boot 的 SHA-256 前后一致。当前 ROM 使用 KernelSU，实际切换至 Magisk 后的 Android 启动和双扬声器模块运行仍待验收。 | `magisk-v31.1/integrated.log` |
| 镜像刷写与挂载 | r8 通过 UI 原样回写物理 recovery，r12 通过 UI 原样回写 16 KiB 逻辑 odm 并回读 SHA-256，随后重新只读挂载。五个系统逻辑分区为 EROFS，metadata 实测只读挂载。 | `r8-flash-result-small.png`、`r10-post-rom-partitions.txt` |
| 内部存储与 OTG 备份 | r5 完成内部存储启动组和系统组备份及校验，r4 完成 OTG 备份。系统组备份包含物理 `system`、`vendor` 和 LP 元数据。13 个文件另存到电脑的 `target/tmp/raphael-r8-roll-back/20261129-142105`。 | `r5-backup-small.png`、`raphael-r8-roll-back/20261129-142105/backup.toml` |
| Only-A 文件恢复 | r16 从内部存储的合成备份恢复单个文件，回读 SHA-256 和 `1023:1023:660` 一致。恢复范围为 userdata 和内部媒体文件。 | `r16-restore-result-small.png`、`r16-restore-verification.txt` |
| 清除和切换文件系统 | r12 将实机 cache 从 ext4 切换到 F2FS，再挂载读写。单独清除 cache 后，测试文件消失且 recovery 日志摘要一致。切回 ext4 后再次挂载读写。Data 未清除或重新格式化。 | `r12-cache-wipe-verification.txt`、`r12-cache-ext4-verification.txt` |
| Wi-Fi | r16 在 ICNSS 固件就绪后单次写入控制命令，`wlan0` 注册并完成扫描、WPA2 关联、DHCP 和外网探测。刷包前需要停止 WLAN 服务，因为其私有挂载命名空间持有 vendor 映射。 | `r16-wlan-status.txt`、`r16-connected-small.png` |
| Recovery 在线更新 | r16 通过 HTTPS 请求 `chen2940/Skyward_rapheal` 的 `/releases/latest`，收到 404。r17 使用更新程序的解包、布局校验和写入函数，在实机拒绝了模拟的 `super` 布局，从本地 ZIP 写入并完整回读 `recovery`。重启后显示、解密、五个逻辑映射和 WLAN 默认路由通过。test19 连上 WLAN 后，匿名查询私有仓库依然收到 404。需给 Recovery 提供可读的发布渠道，才能验收更新界面的发现、HTTPS 下载和刷写。 | `r16-skyward-release.txt`、`r17-ota-device-write.txt`、`r17-ota-after-reboot.txt`、`r17-post-boot-small.png` |

排查期间，旧截图工具曾误删一张用户截图，已按原字节、所有者和时间恢复。早期 WLAN 临时探测的挂载传播曾覆盖 Recovery 主 `/dev`，重启后恢复。正式 WLAN 进程在递归私有挂载命名空间中运行。

## r1、test19 和 r2 回归

- 本仓库发布的 `0.5.1.raphael.r1` ZIP 通过 GitHub 资产摘要和 `SHA256SUMS` 双重校验。从 Recovery 写入后，完整回读与镜像的 SHA-256 同为 `5985729c437948351c223e11867f16b434d90173b4ed402fac26e26f4e057ad4`。重启后界面显示 `OS4.0.0.16.XPCCNXM`，用户存储解密成功。证据为 `r1-flash.txt`、`r1-after-flash-small.png` 和 `r1-unlocked-small.png`。
- `0.5.1.raphael.test19` 已从 Recovery 写入并重启。完整回读 SHA-256 为 `ad27fc2602c7b39fb3649c2e97b0de45d5c578e85b0e3bde4d5e325e553b0515`。五个逻辑映射存在，F2FS userdata 已解密，`wlan0` 获得默认路由并通过互联网探测。证据为 `test19-flash.txt` 和 `test19-boot-verification.txt`。

- 本仓库发布的 `0.5.1.raphael.r2` 包含 Magisk 兼容修复。GitHub Actions 运行 `46252586107` 通过主机和 Android Clippy 检查及工作区测试，发布运行 `46252772673` 成功上传刷机包。ZIP SHA-256 为 `5bef1ac0e366eb4c64a4804dee6a228605eca3037ae22ad1278833606639ac00`。写入和重启后，64 MiB Recovery 分区 SHA-256 均为 `2cee2ea9fda0f91a6833c5cc46a4ef6f8ab4657060ffb154bdddcebb198d64bd`。实机确认显示、Data 解密、五个逻辑分区以及 WLAN 互联网连通。匿名查询私有 GitHub Release 返回 404。证据为 `r2-flash.txt` 和 `r2-final-verification.txt`。

## 在本仓库构建和发布更新

动态版的构建和发布由 `chen2940/Skyward_rapheal` 中的 **Raphael dynamic Recovery** 工作流负责。它检出触发运行的分支或标签，使用该提交的代码和 `devices/local/raphael-dynamic.toml` 构建。Release 发布作业与手机查询使用同一仓库。

1. 本仓库从 `raphael-build-inputs` 私有草稿 Release 读取 Helium Studio 底包。Actions 变量 `RAPHAEL_DYNAMIC_BASE_ASSET_ID` 指定该资产。自托管下载地址也可通过 `RAPHAEL_DYNAMIC_BASE_URL` 配置。原始镜像的 SHA-256 为 `4161f9f59b510d5dac34d1e21138e9f904aab0f9ad4b86664ff908ec8e84b8bf`。
2. 推送 `codex/raphael-dynamic` 会验证底包并运行工作区测试。Cargo 版本跟随上游，当前为 `0.5.1`。将 `v0.5.1.raphael.r1` 标签推送到本仓库会触发发布构建。之后按发布顺序递增 `r` 后的数字。本地测试使用 `test` 和独立递增编号。
3. 工作流发布 `skyward-v<版本>-raphael-dynamic-helium.zip` 和 `SHA256SUMS`。Recovery 使用匿名 GitHub API，因此 Release 及其资产须公开可读。在手机进入「设置 → Skyward 更新」，下载后会验证 GitHub 提供的资产 SHA-256 以及镜像内的 `raphael_retrofit` 配置，再写入并回读单槽 `recovery`。

本地复现使用 WSL 或 Linux 的 Rust 和 Android NDK 环境。构建目录需为新目录。

```bash
SKYWARD_RAPHAEL_BUILD=test18 bash scripts/build-raphael.sh --dynamic /path/to/twrp_d_3_By_Helium_Studio.img target/raphael-dynamic-test18
bash scripts/package-raphael-dynamic.sh target/raphael-dynamic-test18
```

本地 r17 ZIP 的 SHA-256 为 `2c07ae885c8c836e3fceb2b235c6d708be70821055abd3006b1682f0d8b837f5`，Rust 工作区测试 965 项通过。`codex/raphael-dynamic` 已推送。经身份验证的 GitHub API 确认仓库为私有，手机的匿名查询返回 404。

如果暂时没有 CI 可访问的底包地址，可以从本仓库对应标签在 WSL 构建，再把 ZIP 和该 ZIP 的 `SHA256SUMS` 上传到本仓库同一标签的 GitHub Release。
