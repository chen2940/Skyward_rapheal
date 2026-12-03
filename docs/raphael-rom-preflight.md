# Raphael ROM ZIP 预检

从本机 `F:\Mindows` 读取原始 ZIP，没有执行包内程序、改写 ZIP 或连接手机。下表为包结构解析与主机布局模拟结果，不是实机刷写结果。

## 同一 Recovery 的双布局构建

`build-raphael.sh --dual STOCK_RECOVERY_IMG HELIUM_BASE_IMG [NEW_OUTPUT_DIR]` 在 Helium 单槽底包上封装原厂 MIUI 12.5.6.0 的物理挂载表。旧的标准版和 `--dynamic` 构建仍可单独生成。双布局版开机时只读识别 `system` 和 `vendor`，拒绝猜测未知盘面；已识别的类型显示在「关于设备 → 分区类型」。

从 test36 开始，可在该页面选择另一种类型并滑动确认。确认后会格式化 Data（包括内部存储）和存在的 `metadata`，改写系统分区头，然后重启到同一 Recovery。系统和 Data 不能保留，须提前备份并在电脑或 OTG 准备对应的全量 ROM。切换不修改 GPT；Flyme 10 仍要在已完成扩容的 6 / 5 GiB 布局上安装。普通安装不会切换类型。

重启后，待刷状态使用专用物理 fstab 打开新 Data，便于从电脑通过 MTP 上传 ZIP 后在安装页选择，或直接用 OTG、ADB sideload。待刷状态和现有 ROM 两条路径都做错包检查。仅在可回退的测试机验证双向切换和三种来源；切换期间不要断电。当前只在进程内尝试回退失败的分区头写入，不承诺断电后自动恢复，也无法找回已格式化的 Data。

### test36 实机验收（2026-12-02）

- 动态 → 标准：重启进入同一 test36，启动日志识别为 `standard`，物理 `system` 保留标准待刷标记。实测物理 `system` / `vendor` 为 3.5 / 1.5 GiB。
- 标准待刷：打开 Data 后，`/data` 和 `/sdcard` 均以 ext4 读写挂载；`metadata` 有 ext4 超级块签名。
- MTP：Windows 枚举到内部存储；通过资源管理器的 MTP 接口上传仅含说明文本的 ZIP，ADB 读回 SHA-256 与主机原件一致。这里只验证传输，不代表安装成功。
- ADB sideload：同一个无脚本 ZIP 传输完成，ADB 报告 `Total xfer: 1.00x`；Recovery 收到 186 字节，按预期报 `Refused(Unknown)`，随后恢复 `mtp,adb`，Windows 重新建立 MTP 会话。未执行刷写。
- 待刷限制：标准待刷时没有可挂载的 ROM vendor，Wi-Fi 请求因缺少 `WCNSS_qcom_cfg.ini` 失败。此结果不代表装包后的 Wi-Fi 状态。
- 标准待刷选择内部存储的 `recovery.img` 时，test36 能读取并识别镜像，但误走 A/B 检查并报 `not an A/B phone`，未刷写。test38 修复标准布局漏走单槽镜像路径；仍不开放直刷物理 `system` / `vendor` 镜像。
- 待验证：安装页打开 MTP 上传的 ZIP、OTG 读取和预检、标准 → 动态及动态待刷下的三种安装来源，以及匹配 ROM 实刷、Android 启动和 Wi-Fi。

### test38 实机验收（2026-12-02）

- 使用引导加载程序 Fastboot 刷写无槽位的 `recovery` 分区；重启后日志为 `0.5.1.raphael.test38`，设备分区读回 SHA-256 `8f27da2d99db55d50f05deac6fe93cea669f6092aec10e4270b94aa192a9f4a6`，与发布镜像一致。
- 标准待刷标记仍在，`/data` 与 `/sdcard` 正常 ext4 读写挂载。Windows MTP 再次成功上传无脚本 ZIP，设备端 SHA-256 与源文件一致；未格式化 Data，未安装 ROM。
- 从内部存储打开 64 MiB `recovery.img` 时，test38 识别镜像并进入单槽目标选择，再取消返回；不再出现 `not an A/B phone`。未在安装页执行写入；本次实际镜像刷写由 Fastboot 完成。
- 原版 MIUI V12.5.6.0.RFKCNXM（2,867,806,132 字节）经 Windows MTP 上传，手机端 SHA-256 `11707c8c4c4e0cfd877a82501bdbb8781b67bc3b1c06b5245b8c72a0e518b9bf` 与主机一致。以标准待刷状态从安装页打开原包，通过包类型与物理分区预检，到达「滑动以安装」后返回；日志为 `Cancelled`，没有运行安装脚本。
- 同一标准原包随后通过 ADB sideload 实际安装。ADB 报告 `Total xfer: 1.00x`，Recovery 报告 `Ran { wipe_cache: false }`，安装脚本退出码为 0，`system` / `vendor` 均读回 ext4 签名，USB 恢复到 `mtp,adb`。此项验证已完成安装，不等同于 Android 已启动。

### 标准 ROM 安装后回归

- test39 经 Fastboot 刷入并核对分区读回，重启识别为标准布局，挂载的 `/vendor` 显示 V12.5.6.0.RFKCNXM。发现 Helium 底包内核拒绝标准固件挂载的 `context` 参数，且首次启动 Android 前的新 Data 尚无旧版 vold 模式文件。
- test40 为双布局版复用兼容的只读固件挂载选项，仅在标准布局下允许打开无 ext4 文件加密特性、且根目录仅有 `lost+found` / `media` 的物理 Data；正常旧版加密 Data 仍走 Keymaster。只读实机探测和主机构建测试通过。
- 用户确认启动 MIUI 后，Skyward 被原厂 Recovery 替换。从安装后的物理 vendor 只读确认：`/vendor/etc/init/vendor_flash_recovery.rc` 注册 `class main` 服务，执行 `/vendor/bin/install-recovery.sh`；当独立 `recovery` 分区不是预期原厂镜像时，脚本用 `/vendor/recovery-from-boot.p` 和匹配的 `boot` 恢复原厂镜像。这不是布局切换或 Skyward 刷写验证失败。保留原版 ROM 时不自动修改 `boot`、`vendor` 或验证启动配置；再次启动 MIUI 仍可能覆盖 Skyward。
- 重新由引导加载程序 Fastboot 写入 test40 并直接启动 Recovery。设备分区读回 SHA-256 `fed94cb3f301f5fb3f1254feb3c5e91601f39b86db754cb1d7214524da82be48` 与主机一致；启动日志确认 `0.5.1.raphael.test40`、`standard`，物理 `vendor` 为 V12.5.6.0.RFKCNXM，`/firmware` 已只读挂载。本次只写 `recovery`，未格式化 Data 或重新安装 ROM。
- MIUI 首次启动后，已初始化的 Data 进入 Keymaster 路径，日志报 `unwrap /data/unencrypted/key: Keymaster 4.0 upgradeKey returned -38`；`/data` 和 `/sdcard` 未挂载，USB 只启用 ADB。不能把先前未初始化 Data 的验证视为本场景解密通过；MTP 内部存储、依赖 Data 的备份和 WLAN 仍待验证。证据在 `target/raphael-probe/test40-standard-post-miui/read-only-check.txt`。

### test41 实机验收（2026-12-02）

- test40 的启动头保留 Helium 版本，且重建的 AVB 未包含 boot 版本属性。test41 的双布局构建从经哈希校验的原厂 Recovery 复制 Android 11 启动头版本与完整 AVB 补丁日期 `2021-10-01`，保留 Helium 内核和 DTBO；不修改手机的 `boot`、`vendor` 或 vbmeta 分区。
- 仅通过 Fastboot 刷入 test41 Recovery，读回 SHA-256 `b1daa4d3d6a43fa8cd8b8a308373503ffd7585f13791abbec34456fb45471e52` 与主机一致。日志确认 `0.5.1.raphael.test41` 和 `standard`；同一份已由 MIUI 初始化的 Data 成功解密，`/data` 和 `/sdcard` 以 ext4 和 `inlinecrypt` 读写挂载，系统报告没有仍锁定的用户。没有格式化 Data。`/firmware` 仍正常只读挂载。
- Windows 枚举到内部存储，经 MTP 上传无安装脚本的 ZIP，设备端 SHA-256 与主机一致。未运行安装脚本。证据在 `target/raphael-probe/test41-standard-post-miui/`。动态 ROM 的解密与 USB 路径仍须在切换后验证；本次未更改 MIUI 恢复原厂 Recovery 的行为。
- 通过 ADB sideload 发送同一个无脚本 ZIP：ADB 报告 `Total xfer: 1.00x`，Recovery 按预期报 `Refused(Unknown)`，随后 Windows 重新打开 MTP 会话，`/data` 与 `/sdcard` 仍挂载。此项只验证侧载传输、拒绝无效包和恢复文件传输；原版 ROM 的实际安装结果见 test38。

### test42 实机验收（2026-12-02）

- 从运行中解密服务的私有挂载命名空间确认，它持有物理 `system` 和 `vendor`。切换前只卸载 Recovery 可见的挂载并不能释放该占用。test42 在标准布局确认安装或切换、释放物理分区之前，先停止并等待该服务退出；仍核对分区的独占打开。未确认的安装不会停止服务。
- ARM64 进程回归测试在机上通过，确认停止操作等待测试工作进程退出。test42 经 Fastboot 写入，读回 SHA-256 `d7e56a2f831462b82ce1606d4d18649ff1f7b2ed860160fb808e2988669cbd4f`，启动后仍识别为 `standard`。原有加密 Data 解密、共享存储挂载及 Windows MTP 会话正常。证据在 `target/raphael-probe/test42-standard-post-miui/`。本轮没有执行 ROM 安装、切换或格式化，仍待完成标准 OTG 及标准 → 动态后的实机安装验收。

### test44 托管服务释放（2026-12-02）

- test42 后续手动切换到动态时，在格式化之前以 `/vendor` 忙失败。实机确认私有助手退出后，七个子进程仍持有挂载；底包的 init 同时运行另两项 HAL。test44 等待整个私有进程组退出，再让 init 停止指定的恢复 HAL，之后才卸载和检查独占访问。
- 正常退出和孤儿进程两项 ARM64 回归均在手机上通过。在 test42 的失败现场只执行服务清理及卸载探测，确认 `/vendor` 可以卸载、`/data` 和 `/sdcard` 保持挂载，ZIP 的 SHA-256 不变。未运行格式化、刷包或切换。证据在 `target/raphael-probe/test44-standard-post-miui/`。
- 重新刷入 test44 并直接进入 Recovery。ADB 枚举为 `recovery`，启动日志显示 `0.5.1.raphael.test44`，`recovery` 分区读回 SHA-256 `e667f3768406114c21c9169aacd3efd9f441c38aaf19f52450daf092c36968db`，与发布镜像一致。

### test44 标准 → 动态实机验收（2026-12-02）

- 用户在同一 Recovery 中手动切换。重启日志识别为 `dynamic`；回读确认物理 `system` / `vendor` 仍为 3.5 / 1.5 GiB，LP 主备 geometry、槽 0 和槽 1 的主备表校验全部通过。两槽均为无逻辑分区的待刷表，未安装动态 ROM。
- 新 Data 以 F2FS 读写挂载到 `/data` 与 `/sdcard`。USB 为 `mtp,adb`，经 Windows MTP 上传 197 字节测试 ZIP，设备端与主机 SHA-256 一致。
- 同一无脚本 ZIP 经 ADB sideload 传输完成（`Total xfer: 1.00x`），按预期被识别为 `Refused(Unknown)`；Windows 重新建立 MTP 会话，Data 和测试文件保持不变。此项验证传输和拒绝流程，未刷写 ROM。
- ADB sideload 退出后，Windows 再通过 MTP 上传 MIUI 14 3.8 原包（4,107,101,920 字节），手机读回 SHA-256 `0811d01fa885f7f7933644b2a9a74a485b1f2b4c237d92fdacf4e1f7602d9887`，与主机一致。
- 用户从安装页打开 MTP 上传的 MIUI 14 并滑动确认；原包安装脚本退出码为 0（`Ran { wipe_cache: false }`）。实机读回逻辑 `system` / `vendor` / `odm` 的 EROFS 签名；F2FS Data、共享存储和 MTP 保持在线，Recovery 分区哈希不变。未验证 Android 启动。
- 装包后逻辑 vendor 已挂载，但 test44 的待刷 fstab 遮蔽了新 ROM 中的 modem 挂载条目。源码修正为从已安装 ROM 获取固件条目；待刷且未挂载 vendor 时跳过固件挂载，不改变 Data 的待刷 fstab。
- 证据在 `target/raphael-probe/test44-dynamic-waiting/`。

### test45 安装后重启 Recovery（2026-12-02）

- Fastboot 只写 `recovery`。重启启动日志显示 `0.5.1.raphael.test45`，读回哈希 `605e401408af360526d7517c1d1e1f765ec129428ee402bd0f14973be0da1a68` 与镜像一致。
- 动态布局下，逻辑 vendor 和 odm 以 EROFS 只读挂载，modem 同时只读挂载到 `/vendor/firmware_mnt` 和 `/firmware`。`/data`、`/sdcard` 保持 F2FS 读写，测试 ZIP 哈希不变，Windows MTP 重新枚举内部存储。证据在 `target/raphael-probe/test45-dynamic-post-miui14/`。
- 尚未验证 test45 从待刷状态装完 ROM 后不重启即恢复固件，也未验证两种布局的 OTG 安装或 MIUI 14 启动 Android。
- 动态 OTG 已验证枚举和文件写入：test45 从 Kingston DataTraveler 的第一分区以 VFAT 挂载到 `/mnt/usb`，用户导出的 `recovery.log` 和 `kernel.log` 在 Windows 上可读；拔盘后恢复 MTP。U 盘原有的 11 月 29 日 9 项分区备份分片均通过解压后大小及 SHA-256 校验，未还原。12 月 2 日的新备份写在手机内部存储，是 4 项启动相关分区，不是 Data 或 ROM 全量备份。此项不代表已验证从 OTG 安装。
- 同一 FAT32 U 盘上的 MIUI 14 和原版 MIUI 12.5 均在 PC 写入后校验 SHA-256。动态 Recovery 从 `/mnt/usb` 打开两份原包：MIUI 14 到达「从 U 盘安装 → 滑动以安装」，用户返回以导出日志，故记录为 `Cancelled`，未执行脚本；MIUI 12.5 在标准布局检查处被拒绝，未自动切换或运行脚本。日志、确认页截图分别在 `target/raphael-probe/test45-dynamic-post-miui14/otg-miui14-preflight.txt`、`target/raphael-probe/test45-dynamic-post-miui14/otg-miui14-confirmation.png`。
- 同一 MIUI 14 原包随后经 ADB sideload 在动态 test45 实际刷写：主机显示 `Total xfer: 1.00x`、退出码 0；Recovery 记录 `Ran { wipe_cache: false }`，三个逻辑分区读回 EROFS 签名。Recovery 哈希未变，`/data`、`/sdcard` 保持 F2FS 读写，`/firmware` 只读可用，ADB 和 MTP 恢复。此项从已有动态 ROM 状态开始，不代表已复现待刷状态同一次开机的固件恢复，也未重启至 Android。主机、设备证据见 `target/raphael-probe/test45-dynamic-post-miui14/sideload-miui14-host.txt`、`target/raphael-probe/test45-dynamic-post-miui14/sideload-miui14-device.txt`。

### test46 标准布局功能回归

- 同一双布局镜像在标准布局也提供内部存储和 OTG 备份。内部目标必须是当前可写的物理 userdata，旧布局跨区的只读 Data 仍只允许备份到 OTG。标准布局支持恢复 Data 和内部存储文件，不开放原始分区镜像恢复。
- 标准待刷状态的挂载页不再因为 ROM 尚未安装而拒绝显示，Data 仍经解密页面打开。标准 ROM 安装结束后重新挂载物理 vendor 和 modem 固件，并恢复私有 Keymaster 服务；同次启动仍保留待刷 Data 挂载表。动态布局继续使用 LP 映射。
- 四组件主机回归及 Mindows 原包只读预检通过；不能替代实机验收。优先在标准 ROM 刚装完且未重启 Recovery 时检查 vendor、firmware、MTP 和 WLAN，再检查已加密 Data 的解锁及内部／OTG 备份。两个布局的 OTG 实刷仍待验证。
- 实机仅刷写 Recovery。test46 读回 SHA-256 为 `41358ecd00584140e68998c9c04f4f41f3905543db6a826025af2bb80f3d038a`。切到标准待刷布局后，`/data` 和 `/sdcard` 以 ext4 读写挂载，Windows MTP 打开会话。此时未装标准 ROM；实机复现默认备份拒绝不存在的系统文件系统。日志见 `target/raphael-probe/test46-standard-waiting/standard-waiting.txt`。

### test47 标准待刷备份

- 待刷状态不再默认选择或允许选择系统分区，仍支持启动分区备份；实际验证到标准系统恢复后才重新启用系统分区选项。待刷标记通过校验后，启动分区备份不要求 system 和 vendor 已经是 ext4。新增 UI 回归锁定此行为。
- 570 项主机回归和原包只读预检通过。实机仅刷 Recovery 后运行 `0.5.1.raphael.test47`，标准布局保持不变；Recovery 读回 SHA-256 `e9f8156b46213b00f73d16254125b6069f6450bb2ab43c0b89127d149e8b34e1` 与镜像一致。
- 已在标准待刷状态打开 ext4 Data，并把 boot、recovery、dtbo、vbmeta 备份到 `/sdcard/Skyward/backups/20261202-230802`。四项均显示已校验，备份清单中的 Recovery 哈希与实机读回一致；备份不含 Data 或 ROM。证据见 `target/raphael-probe/test47-standard-waiting/boot-backup-result.txt` 和 `backup-complete.png`。
- 同一份无脚本 ZIP 经 MTP 上传后哈希一致，安装器从内部存储读取后报告 `Refused(Unknown)`；随后经 ADB sideload 传输同一个包，主机 `Total xfer: 1.00x`、退出码 0，设备再次拒绝无效包并恢复 `mtp,adb` 会话，Data 及布局不变。此测试不写 ROM，尚未覆盖 test47 装好标准 ROM 后的服务恢复或 OTG 实刷。证据与照片见 `target/raphael-probe/test47-standard-waiting/`。
- 已在标准 3.5 GiB `system` 布局通过 MTP 完整上传 MIUI 12.5.6.0 原包（2,867,806,132 字节），手机与主机的 SHA-256 均为 `11707c8c4c4e0cfd877a82501bdbb8781b67bc3b1c06b5245b8c72a0e518b9bf`。安装器已识别脚本并到达「滑动以安装」，保留用户手动确认，未执行脚本。留档 `target/raphael-probe/test47-standard-waiting/mtp-original-rom-confirm.png`。
- 用户随后滑动安装该原包，日志记录 `Ran { wipe_cache: false }`。未重启即恢复物理 vendor、两个 modem 固件挂载及 Keymaster 助手；ext4 Data 和 MTP 保持可用，刷后用 Windows MTP 再上传并校验 ZIP。此时 WLAN 仍以退出码 139 失败。证据见 `target/raphael-probe/test47-standard-post-miui/`。

### test48 同次启动的待刷状态

- 跟踪本次 Recovery 会话的安装限制：只有安装成功且通过物理盘面重新识别出同布局的 ROM，才允许安装后续补丁，标准系统备份选项也在此时恢复。仍然要求手动切换布局，且不会在同次 Recovery 会话中替换已经用于打开 Data 的待刷 fstab。
- 570 项主机回归及原包只读预检通过。64 MiB 双布局镜像 SHA-256 为 `62390100aa19abb062c6cbd073dbfb1d7ea29cbc0263739c0bbbfef6450d4026`。手机当时仍在 test47 的原包安装确认页，未刷新镜像；同次启动切出待刷状态仍待实机验证。
- 在源码上回归 block、install、UI、LP 四个组件，554 项测试通过；默认忽略的原包预检另行显式运行通过。主机测试不覆盖手机从 U 盘刷写、重启和 Android 启动。

### test50 / test51 标准分区功能恢复

- 双布局镜像不再根据 ROM 分区类型切换 WLAN 用户态运行库。标准和动态均使用 Recovery 自带运行库；内置驱动与模块驱动的启动步骤按 WLAN 配置选择。标准分区仍以只读方式使用物理 vendor 和 modem 固件，远端存储服务继续使用 RAM 副本。单独的原厂 Recovery 配置仍选择原厂 Android 运行库。
- test50 仅刷 Recovery，读回 SHA-256 `25fcc99352bbb8de69e51dd2ff71d0f15549820bc00afcf2ba34efc5366beeec` 与镜像一致。MIUI 12.5.6.0 的标准布局保持不变。WLAN 在界面成功扫描、连接、取得 DHCP 地址并通过联网检测；关闭后 `wlan0` 为 down，radio readiness 文件消失，RAM 副本的 loop 设备已释放。
- test50 从内部存储重新打开同一 MIUI 原包。确认页成功写出 `recovery.log` 和 `kernel.log` 到 `/sdcard/Skyward/logs/20261202-235817`，导出后仍可滑动安装，未重新执行脚本。证据见 `target/raphael-probe/test50-standard/device-standard.txt`、`export-readback.txt` 和 `confirm-ready.png`。
- test50 标准布局也从 FAT32 U 盘的 `/mnt/usb` 识别同一 MIUI 12.5 原包，到达「从 U 盘安装 → 滑动以安装」，并在该页直接导出 `recovery.log` 和 `kernel.log` 到 `G:\Skyward\logs\20261203-000249`。随后设备实时日志记录 `Cancelled`，没有标签为 `Ran` 的本次安装结果；拔盘后重新建立 MTP 会话，Data 保持 ext4 读写。PC 上 U 盘的 MIUI 12.5 和 MIUI 14 包均与原文件 SHA-256 一致。证据见 `target/raphael-probe/test50-standard/otg-20261203-000249/`。
- test51 修正标准布局挂载页误报 super 分区的说明，未改变挂载行为。镜像位于 `F:\Mindows\Skyward-raphael-dual-test51\recovery.img`，未刷入。在线自更新尚无双布局发布通道，不应把动态单布局发布包用作双布局镜像的升级包。
- test50 记录结束时尚未确认两种布局的 OTG 整包实刷；后续结果见下方验收表。test48 之后从待刷状态完成安装并在同次 Recovery 会话解除限制仍未独立验收。

### test52 OTG 多盘稳定性

- OTG 轮询以当前盘的 sysfs 实例识别拔盘。另一块盘枚举且排序更靠前时，不会自动替换正在读取的 U 盘；同一设备名被新实例复用则重新挂载。此修复不解决日志中另有记录的 USB 集线器实际断连，整包测试中仍需保持连接。
- 604 项主机回归及原包只读预检通过。镜像 `F:\Mindows\Skyward-raphael-dual-test52\recovery.img`，SHA-256 `a696e7e6f582a15561d2925bef32252ebfaf223404c5be5719bfa40b9a164029`。尚未刷入或验证整包 OTG 写入。

## 双布局安装实机验收

| 来源 | 标准布局：原版 MIUI 12.5.6.0 | 动态布局：MIUI 14 3.8 |
| --- | --- | --- |
| MTP 上传后从内部存储安装 | test47：原包哈希一致，安装脚本成功退出 | test44：原包哈希一致，安装脚本成功退出，读回逻辑分区签名 |
| ADB sideload | test38：安装脚本成功退出，恢复 MTP | test45：安装脚本成功退出，读回逻辑分区签名，恢复 MTP |
| OTG 直接安装 | 用户实测确认整包安装成功 | 用户实测确认整包安装成功 |

OTG 整包通过为用户实测确认，早先 test45/test50 的取消日志仍保留为预检记录，不视为整包安装日志，不再复测 OTG。若要验证待刷状态能在同一次启动中解除，须从 test48 或更新版本刚切换后的待刷状态开始；在已有 ROM 上重刷不能证明这项行为。成功退出安装脚本不代表已启动 Android。

### test53 标准布局功能恢复

- 恢复：新备份记录标准／动态布局；标准布局已安装 ROM 时可恢复同布局的 Boot 组与物理 `system`/`vendor`，后两者必须成对并验证 ext4。写入前检查分片哈希、目标容量、设备占用与旧 Data 重叠风险。标准布局不恢复基带／校准镜像。历史 `only-a` 备份无法区分来源布局，仍可恢复 Data／内部存储文件，但不恢复原始分区镜像。
- 分区管理：标准布局的文件系统页列出物理分区和容量，保留现有挂载、Data／Cache 维护；ROM 和启动相关分区在此页只查看，不提供重建或逻辑分区调整。
- 系统信息：从只读标准 ROM 分区取值，刷完 ROM 或恢复系统分区后重新读取。用 test53 ARM64 二进制在仍运行 test50 的标准布局手机上隔离验证，读到 `V12.5.6.0.RFKCNXM`、Android 11 及 2021-10-01 安全补丁；没有写入 ROM 或改变 Recovery 主进程的挂载。
- Skyward 在线更新：标准和动态模式都寻找 `raphael-dual` 发布资产，只写同一个无槽 `recovery`，不接受 dynamic-only 镜像。自 r4 起正式发布只提供一个双布局包；r3 及以前的仅动态版在线更新器找不到新的资产名，须先手动更新 Recovery 镜像一次，不需要切换分区或清空 Data。这不涉及 ROM OTA。
- GitHub 标签构建需配置 `RAPHAEL_STOCK_BASE_ASSET_ID` 或 `RAPHAEL_STOCK_BASE_URL` 指向固定哈希的原厂 Recovery。未配置时工作流只跑测试，正式包可用 `build-raphael.sh --dual` 构建，再用 `package-raphael-dynamic.sh --dual` 打包并上传到对应标签。

### r5 中断安装恢复修复

- 标准布局切换到动态布局时若 USB 线在安装中途断开，系统可能留下 `/odm -> /vendor/odm -> /odm` 的别名循环。Recovery 现在在已读到有效 `/vendor/etc/fstab.qcom` 后跳过次级 fstab 别名的 `ELOOP`，不再因为 `read /odm/etc/fstab.qcom: Too many symbolic links` 阻塞启动；没有任何有效 fstab 时仍然报错，避免盲目继续。
- 该修复不回滚已写入的分区内容，也不自动格式化 Data。先用 r5 Recovery 启动并导出日志，再重新执行布局检查或安装。

## ROM 矩阵

| ROM | 安装路径 | 3.5 / 1.5 GiB 物理 system/vendor | 6 / 5 GiB 扩容布局 |
| --- | --- | --- | --- |
| MIUI 14 3.8 KameYuki | 动态 Recovery，`System/` 操作表 | 已有有效 LP 时通过模拟 | 已有有效 LP 时通过模拟 |
| HyperOS 2 R8.7 KameYuki | 动态 Recovery，`image/` 操作表 | 已有有效 LP 时通过模拟 | 已有有效 LP 时通过模拟 |
| HyperOS 4.0.0.16 V2.5 KameYuki | 动态 Recovery，`image/` 操作表 | 已有有效 LP 时通过模拟 | 已有有效 LP 时通过模拟 |
| 原版 MIUI V12.5.6.0.RFKCNXM | 标准 Recovery，直接写物理分区 | 通过容量校验 | 通过容量校验，未测系统启动 |
| Flyme 10 白日做梦第二版 | 标准 Recovery，直接写物理分区 | `system` 写入范围超过物理容量，拒绝 | 通过容量校验 |

三份动态包的 `super_dummy.img` 都描述 `3.5 GiB system + 1.5 GiB vendor` 两个物理设备，约 5 GiB 是合计容量，不是 HyperOS 2 或 HyperOS 4 要求单独的 5 GiB `system`。逻辑 `system` 可以跨这两个物理设备；不要按 ZIP 大小或物理 `system` 单独判断动态包能否安装。OS4 原包不会被重打包成标准版。

本地、OTG 和 sideload 共用 ZIP 预检。动态包按 LP 分配逻辑模拟完整操作表，并检查每份 transfer list 的范围。扩容布局还在确认前只读核对已知 GPT 边界、旧 userdata 跨区痕迹和两个 LP 槽；只有确认后才会在独占设备时复检并按需校正 LP 表。静态包先拒绝仍有 LP 标识的物理 `system`，再按 transfer list 的最高目标块比较物理容量。不允许跨 Recovery 配置安装。独立的 `K20PRO扩容SYSTEM至6GB.zip` 会写 GPT，本入口拒绝，不自动执行扩容、迁移或格式化。刷机包原有 `update-binary` 仍会运行；预检不等于对整个安装脚本做了安全审计。

复现只读真包测试（在 WSL）：

```bash
SKYWARD_RAPHAEL_ROM_DIR=/mnt/f/Mindows \
  cargo test --locked -p skyward-install --lib original_mindows_roms -- --ignored
```

真机验收仍需分别覆盖标准与动态 Recovery、安装后 Android 启动、挂载、Data、Wi-Fi、备份，以及失败回退。更换 ROM 可能需要按 ROM 要求另行清理 Data；本预检不承诺跨 ROM 保数据。
