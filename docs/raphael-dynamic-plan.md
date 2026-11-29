# K20 Pro 动态分区版 Skyward

设备为 `raphael`，采用单槽 retrofit。LP 元数据位于物理 `system` 的槽 0，逻辑分区由物理 `system` 和 `vendor` 共同承载。Recovery 底包使用 Helium Studio 的 `twrp_d_3_By_Helium_Studio.img`。实机从 Recovery 写入单独的 `recovery` 分区，并核对完整分区的 SHA-256。

## 实机验收

2026 年 11 月 29 日在 Redmi K20 Pro 上完成以下测试。r17 实测时使用了临时版本号 `0.5.2`，重启后回读完整 Recovery 分区的 SHA-256 为 `7a0e973e22afd7606e04c683e5e0f971ccb0c2835a38dca57988de16eebc4de3`。

| 项目 | 结果 | 本地证据（位于 `target/tmp/`） |
| --- | --- | --- |
| 显示与关于本机 | 保持 KMS 扫描输出，Recovery 正常显示并能唤醒。读取逻辑分区提供的系统属性。「关于本机」显示 Redmi K20 Pro、512 GB 存储、`OS4.0.0.16.XPCCNXM` 和 Android 17。 | `r5-about-small.png`、`r16-home-after-advanced-small.png` |
| 解密 | r16 的 F2FS 检查返回 0。物理 userdata 读写挂载，已解锁用户的内部存储和备份索引可读。 | `r16-home-after-advanced-small.png` |
| HyperOS 刷机包 | r10 从安装页识别并执行原始 5.2 GB `Raphael_HyperOS4.0.0.16_V2.5_KameYuki.zip`。脚本退出 0，五个逻辑分区重新只读挂载，boot 整分区与 dtbo 镜像范围的摘要一致。重启 Android 17 后 `sys.boot_completed=1`。ROM 自带 backuptool 对 EROFS 的 ext4 挂载失败，附加组件迁移未验收。 | `r10-hyperos-install-script.log`、`r10-post-rom-partitions.txt`、`r10-hyperos-boot.txt` |
| 脚本包 | r4 执行 Zundamon 内核 ZIP，随后重建 LP 映射。r13 通过 `adb sideload` 执行测试 `update-binary`，退出 0，读回 `/tmp` 标记。刷写脚本前会释放本 Recovery 的逻辑映射，完成后重建。已识别的静态块 OTA 与 A/B payload 会被拒绝。r16 将动态布局检查接入系统请求的安装、sideload 和 rescue 入口。 | `r13-sideload-and-wlan.txt` |
| Magisk 与模块 | 在 K20 Pro 的 Recovery 中通过 Skyward 安装器执行 Magisk 31.1 和测试模块。Magisk 通过私有挂载命名空间访问只读逻辑 system，成功修补 boot 副本。测试模块通过 Magisk 的安装入口在临时 userdata 中写入标记，并已回读确认。随后通过 Recovery 写入修补的 boot，Android 启动完成，Magisk 31.1 运行正常，测试模块服务以 UID 0 写入标记。已恢复并回读原 boot，原内部存储可读。指定双扬声器模块的 ZIP 未提供。 | `magisk-v31.1/integrated.log`、`test21-boot-acceptance/` |
| 镜像刷写与挂载 | r8 通过 UI 原样回写物理 recovery，r12 通过 UI 原样回写 16 KiB 逻辑 odm 并回读 SHA-256，随后重新只读挂载。对照 Helium Studio 底包 fstab，test22 实机确认 `system`、`vendor`、`system_ext`、`product` 和 `odm` 均以 EROFS 只读挂载。`metadata` 已在早期实测中验证只读挂载。 | `r8-flash-result-small.png`、`r10-post-rom-partitions.txt` |
| 内部存储与 OTG 备份 | r5 完成内部存储启动组和系统组备份及校验，r4 完成 OTG 备份。系统组备份包含物理 `system`、`vendor` 和 LP 元数据。13 个文件另存到电脑的 `target/tmp/raphael-r8-roll-back/20261129-142105`。 | `r5-backup-small.png`、`raphael-r8-roll-back/20261129-142105/backup.toml` |
| Only-A 文件恢复 | r16 从内部存储的合成备份恢复单个文件，回读 SHA-256 和 `1023:1023:660` 一致。恢复范围为 userdata 和内部媒体文件。 | `r16-restore-result-small.png`、`r16-restore-verification.txt` |
| 清除和切换文件系统 | r12 将实机 cache 从 ext4 切换到 F2FS，再挂载读写。单独清除 cache 后，测试文件消失且 recovery 日志摘要一致。切回 ext4 后再次挂载读写。Data 未清除或重新格式化。 | `r12-cache-wipe-verification.txt`、`r12-cache-ext4-verification.txt` |
| Wi-Fi | r16 在 ICNSS 固件就绪后单次写入控制命令，`wlan0` 注册并完成扫描、WPA2 关联、DHCP 和外网探测。刷包前需要停止 WLAN 服务，因为其私有挂载命名空间持有 vendor 映射。 | `r16-wlan-status.txt`、`r16-connected-small.png` |
| Recovery 在线更新 | r16 通过 HTTPS 请求 `chen2940/Skyward_rapheal` 的 `/releases/latest`，收到 404。r17 使用更新程序的解包、布局校验和写入函数，在实机拒绝了模拟的 `super` 布局，从本地 ZIP 写入并完整回读 `recovery`。重启后显示、解密、五个逻辑映射和 WLAN 默认路由通过。test19 连上 WLAN 后，匿名查询私有仓库依然收到 404。test22 加入私有 Release 认证后，用户通过 Recovery 在线更新到 r2。ADB 确认 r2 已启动，整分区摘要与本仓库发布镜像一致。 | `r16-skyward-release.txt`、`r17-ota-device-write.txt`、`r17-ota-after-reboot.txt`、`r17-post-boot-small.png`、`test21-data-rollback/current-device.txt` |

排查期间，旧截图工具曾误删一张用户截图，已按原字节、所有者和时间恢复。早期 WLAN 临时探测的挂载传播曾覆盖 Recovery 主 `/dev`，重启后恢复。正式 WLAN 进程在递归私有挂载命名空间中运行。

## r1、test19 和 r2 回归

- 本仓库发布的 `0.5.1.raphael.r1` ZIP 通过 GitHub 资产摘要和 `SHA256SUMS` 双重校验。从 Recovery 写入后，完整回读与镜像的 SHA-256 同为 `5985729c437948351c223e11867f16b434d90173b4ed402fac26e26f4e057ad4`。重启后界面显示 `OS4.0.0.16.XPCCNXM`，用户存储解密成功。证据为 `r1-flash.txt`、`r1-after-flash-small.png` 和 `r1-unlocked-small.png`。
- `0.5.1.raphael.test19` 已从 Recovery 写入并重启。完整回读 SHA-256 为 `ad27fc2602c7b39fb3649c2e97b0de45d5c578e85b0e3bde4d5e325e553b0515`。五个逻辑映射存在，F2FS userdata 已解密，`wlan0` 获得默认路由并通过互联网探测。证据为 `test19-flash.txt` 和 `test19-boot-verification.txt`。

- 本仓库发布的 `0.5.1.raphael.r2` 包含 Magisk 兼容修复。GitHub Actions 运行 `46252586107` 通过主机和 Android Clippy 检查及工作区测试，发布运行 `46252772673` 成功上传刷机包。ZIP SHA-256 为 `5bef1ac0e366eb4c64a4804dee6a228605eca3037ae22ad1278833606639ac00`。写入和重启后，64 MiB Recovery 分区 SHA-256 均为 `2cee2ea9fda0f91a6833c5cc46a4ef6f8ab4657060ffb154bdddcebb198d64bd`。实机确认显示、Data 解密、五个逻辑分区以及 WLAN 互联网连通。匿名查询私有 GitHub Release 返回 404。证据为 `r2-flash.txt` 和 `r2-final-verification.txt`。

## 本地 test20 和 test21 回归

- `0.5.1.raphael.test20` 补上没有 `updater-script` 时的静态镜像识别。在 K20 Pro 上用 ADB sideload 送入带占位 `system.img` 的 shell ZIP，以及使用官方 MIUI `V12.5.6.0.RFKCNXM` 原始 Edify 脚本和无害执行标记的测试 ZIP。两者均被拒绝，执行标记均未出现。普通 shell ZIP 经滑动确认后执行成功，五个逻辑映射重新建立。真实 boot 的完整 SHA-256 和物理 system、vendor、cust 各自前 4 MiB 的 SHA-256 与测试前相同。日志在 `target/tmp/raphael-static-acceptance/`。
- `0.5.1.raphael.test21` 修复恢复出厂设置选择 Data fstab 的逻辑。当前 ROM 在 F2FS 前面列出 ext4，两条记录均指向同一 userdata，只有 F2FS 标记为 `formattable`。默认恢复出厂设置选择可由 Android 自动重建的条目。用户显式选择文件系统时按 fstab 匹配。
- test21 已从 Recovery 写入并重启。Recovery 回读 SHA-256 为 `189e742e101efad1f4f1d340f6f8722d8dc85033ad3f88d22d884f3732f2086c`，ZIP SHA-256 为 `b70e262ebd19f0ceadbf72811c212eb52d8ebc940ecadab5f909623436dda0c1`。Android ARM64 Clippy 和 967 项本地工作区测试通过。K20 Pro 使用私有挂载命名空间和临时 ext4 镜像执行了 8 项清除测试，覆盖 Data 文件系统选择、用户密钥状态、应用数据、应用缓存、日志目录及 cache 的格式化和日志保留。真实 Data 仍为 F2FS 并可读，boot 摘要一致。证据为 `test21-flash.txt`、`test21-verification.txt` 和 `test21-loop-wipe.txt`。
- 另用 256 MiB 临时 loop 镜像，调用 Skyward 的格式化和挂载代码，按当前 ROM 的 Data fstab 完成 ext4 → F2FS → ext4。每轮均识别到所选文件系统，挂载后写入并读回测试文件，卸载成功。日志为 `test21-loop-filesystem.txt`。
- test21 的 WLAN 探测成功，私有 Release 的匿名查询返回 404。真实 Data 清除与回滚后的 Android 启动仍待验收。

## 本地 test22 回归

- `0.5.1.raphael.test22` 加入 Raphael 私有 Release 认证。回归测试覆盖 GitHub 直接返回 ZIP、通过 HTTPS 重定向到资产、断点续传及服务端从头发送。重定向后的请求只携带下载所需的请求头。
- 使用同一客户端在电脑上从 `chen2940/Skyward_rapheal` 查到 `0.5.1.raphael.r2`，下载 43,352,007 字节，校验 SHA-256 为 `5bef1ac0e366eb4c64a4804dee6a228605eca3037ae22ad1278833606639ac00`。证据见 `test22-ota-host.txt`。用户在 K20 Pro 上通过在线更新安装了 r2。实机启动日志显示 `0.5.1.raphael.r2`，recovery 回读 SHA-256 为 `2cee2ea9fda0f91a6833c5cc46a4ef6f8ab4657060ffb154bdddcebb198d64bd`，与发布镜像一致。随后从 Recovery 刷回 test22 继续 Data 验收。
- 本地 ZIP SHA-256 为 `cb60377e132256142a330394093e92fca70870023cdae55344854b1bb493b963`。Android ARM64 Clippy 和 969 项本地工作区测试通过。
- 通过 ADB 启动日志确认手机当前运行 `0.5.1.raphael.test22`。完整 recovery 分区和本地镜像的 SHA-256 均为 `9648ad55f35ab27cd632ab0c96d7dd7e29e1deff2e33c9c9ff043d0bade2a84d`。
- `metadata` 和 `cache` 的完整备份已在电脑上重新解压并核对 SHA-256。`userdata` 备份已按用户要求停止，保留 117 个连续的 1 GiB 分段，约占 463 GiB 分区的四分之一，整分区回滚需要完整备份。分段写回与 SHA-256 回读使用了临时镜像，证据见 `test21-data-rollback/range-restore-device-check.txt`。

## 本地 test24 回归

- 用户手动清除 Data 后，test22 的 `blkid` 无法识别 `userdata` 的文件系统。通用探测继续调用底包未提供的 `dump.erofs`，导致 Data 挂载和文件系统页面报错。手机的五个逻辑系统分区保持 EROFS 只读挂载。证据见 `test22-after-manual-data-wipe.txt`。
- `0.5.1.raphael.test24` 直接读取 EROFS 签名，让空白分区在文件系统页面保留可选格式。对当前 ROM 的未加密 userdata，默认全清后按 fstab 创建 F2FS，显式转换使用所选格式。格式化后可在「挂载」中重新打开 Data。首次启动 Android 后才能访问由系统初始化的内部存储。
- 本地镜像 SHA-256 为 `30dd4066c7556e3ddaf0692e46690111ccf3642d5d02969571ee45aa4c6b317a`，ZIP SHA-256 为 `5f9b07151cb2ba970113d7ee6e5146a613ce27335fa91e812777a2fb7d037c7d`。ZIP 中只有一个 `.img`，其 SHA-256 与单独提供的 `recovery.img` 一致。手动刷入时在镜像安装页选择 `recovery.img`，目标分区选 `recovery`。Android ARM64 Clippy 和 971 项工作区测试通过。实机等待手动复测。

## 待验收

- 实机 Data 由用户手动测试。需用 test24 复测空白 Data 的格式切换、挂载，以及 Android 启动后访问新建的内部存储。
- 指定的双扬声器模块仍需取得 ZIP，并验证该包能通过 Skyward 安装及重启后生效。通用模块的安装和运行已单独通过。

## 在本仓库构建和发布更新

动态版的构建和发布由 `chen2940/Skyward_rapheal` 中的 **Raphael dynamic Recovery** 工作流负责。它检出触发运行的分支或标签，使用该提交的代码和 `devices/local/raphael-dynamic.toml` 构建。Release 发布作业与手机查询使用同一仓库。

1. 本仓库从 `raphael-build-inputs` 私有草稿 Release 读取 Helium Studio 底包。Actions 变量 `RAPHAEL_DYNAMIC_BASE_ASSET_ID` 指定该资产。自托管下载地址也可通过 `RAPHAEL_DYNAMIC_BASE_URL` 配置。原始镜像的 SHA-256 为 `4161f9f59b510d5dac34d1e21138e9f904aab0f9ad4b86664ff908ec8e84b8bf`。
2. 推送 `codex/raphael-dynamic` 会验证底包并运行工作区测试。Cargo 版本跟随上游，当前为 `0.5.1`。将 `v0.5.1.raphael.r1` 标签推送到本仓库会触发发布构建。之后按发布顺序递增 `r` 后的数字。本地测试使用 `test` 和独立递增编号。
3. 工作流发布 `skyward-v<版本>-raphael-dynamic-helium.zip` 和 `SHA256SUMS`。公开 Release 可匿名读取。私有 Release 可在 `0.5.1.raphael.test22` 及包含此改动的后续构建中使用下述临时凭据。在手机进入「设置 → Skyward 更新」，下载后会验证 GitHub 提供的资产 SHA-256 以及镜像内的 `raphael_retrofit` 配置，再写入并回读单槽 `recovery`。

### 私有 Release

在 GitHub 创建 fine-grained personal access token。仓库访问仅选择 `chen2940/Skyward_rapheal`，仓库权限设置 `Contents: Read-only`，有效期按测试需要设置。手机在 Recovery 且 ADB 已连接时，将令牌写到 Recovery 的临时文件。例如，在 PowerShell 将 `<令牌文件路径>` 换成本地令牌文件路径。

```powershell
Get-Content -Raw -LiteralPath '<令牌文件路径>' | adb shell -T 'umask 077; cat > /tmp/skyward-github-token && chmod 600 /tmp/skyward-github-token'
```

连上 Wi-Fi 后在「设置 → Skyward 更新」检查并安装。文件只在当前 Recovery 会话使用，重启后清除。客户端只向本仓库的 GitHub API 发送令牌。如果 GitHub 返回限时资产地址，客户端通过 HTTPS 下载，按 Release 提供的长度和 SHA-256 校验。

### 本地构建

本地复现使用 WSL 或 Linux 的 Rust 和 Android NDK 环境。构建目录需为新目录。

```bash
SKYWARD_RAPHAEL_BUILD=test18 bash scripts/build-raphael.sh --dynamic /path/to/twrp_d_3_By_Helium_Studio.img target/raphael-dynamic-test18
bash scripts/package-raphael-dynamic.sh target/raphael-dynamic-test18
```

本地 r17 ZIP 的 SHA-256 为 `2c07ae885c8c836e3fceb2b235c6d708be70821055abd3006b1682f0d8b837f5`，Rust 工作区测试 965 项通过。`codex/raphael-dynamic` 已推送。经身份验证的 GitHub API 确认仓库为私有，手机的匿名查询返回 404。

如果暂时没有 CI 可访问的底包地址，可以从本仓库对应标签在 WSL 构建，再把 ZIP 和该 ZIP 的 `SHA256SUMS` 上传到本仓库同一标签的 GitHub Release。
