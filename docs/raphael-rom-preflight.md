# Raphael ROM ZIP 预检

从本机 `F:\Mindows` 读取原始 ZIP，没有执行包内程序、改写 ZIP 或连接手机。下表为包结构解析与主机布局模拟结果，不是实机刷写结果。

当前安装策略：手动安装 ZIP 不校验签名或推断机型兼容性。ZIP 中任意目录下的 `dynamic_partitions_op_list` 是动态包的硬指标；有该文件就提示动态包，不自动切换分区类型。能识别的旧包仍可使用专用安装准备，识别不到不会挡住脚本。脚本自己的断言、退出状态和日志照常保留。

手动刷入镜像时，格式识别只作推荐；无法识别时必须手选分区。仍检查 sparse 结构、展开容量和实际目标映射，写入后同步并读回验证。以下原厂文件表是路由示例，不是镜像格式白名单。后文的旧测试记录可能描述已经取消的兼容性拦截。

## 单镜像刷写：标准与动态布局

以 MIUI `V12.5.6.0.RFKCNXM` 线刷包的 `flash_all.sh` 和 `rawprogram*.xml` 为参照。表中大小为 Skyward 解析后占用的字节数（sparse 按展开大小计算），不是 TAR 成员的文件大小。直接选择解出的 `.img`；线刷 TAR 本身不是 Recovery 安装包。

| 镜像 | 格式 / 展开大小 | 标准布局 | Raphael 动态布局 |
| --- | --- | --- | --- |
| `boot.img` | Android boot / 128 MiB | 物理 `boot` | 物理 `boot` |
| `recovery.img` | Android recovery / 64 MiB | 物理 `recovery` | 物理 `recovery` |
| `dtbo.img` | DTBO / 32 MiB | 物理 `dtbo` | 物理 `dtbo` |
| `vbmeta.img` | AVB VBMeta / 4 KiB | 物理 `vbmeta` | 物理 `vbmeta` |
| `logo.img` | 小米开机画面 / 32,874,496 字节 | 物理 `logo` | 物理 `logo` |
| `system.img` | sparse ext4 / 3.5 GiB | 物理 `system` | 只允许同名逻辑 `system`；这份原厂镜像在 OS4 上超容量 |
| `vendor.img` | sparse ext4 / 1.5 GiB | 物理 `vendor` | 只允许同名逻辑 `vendor`；这份原厂镜像在 OS4 上超容量 |
| `cust.img` | sparse ext4 / 1 GiB | 物理 `cust` | 仅当 `cust` 独立于动态池且没有同名逻辑分区时，允许写物理 `cust` |
| `cache.img` | sparse ext4 / 256 MiB | 物理 `cache` | 仅当独立的物理 `cache` 存在且容量足够时允许 |
| `odm.img`、`product.img`、`system_ext.img` | ext4 / EROFS；非该线刷包成员 | 不开放 | 允许同名且有空间的逻辑分区 |

- 标准布局不强制 `vendor` 与 `system` 的刷写顺序。写 `system` 时镜像必须覆盖分区头，避免把待刷标记留在已写入的文件系统中。
- 动态布局分别验证 `system+vendor` 和 `system+vendor+cust` 两种 LP 承载表。不会创建或调整逻辑分区；容量或映射校验失败不回退到物理承载分区。OS4 包的操作表将 `system` 定为 941,780,992 字节、`vendor` 定为 725,094,400 字节，两者低于原厂镜像的展开大小。不要把 `.new.dat.br` 或 `super_dummy.img` 当成单分区文件系统镜像直接刷写。
- 确认后重新核对分区和映射，再卸载或拒绝占用的目标；写入内容进行读回校验。通过检查不代表 ROM、Boot、DTBO 和 VBMeta 可以跨版本混刷，也不代表系统能启动。
- `userdata`、`metadata`、`misc`、`persist`、设备专属数据、基带/引导固件、GPT/EDL 文件以及整张 `super` 镜像不开放通用单刷。整机恢复使用匹配的官方线刷流程；安装动态 ROM 使用匹配的 Recovery ZIP。

test114 验收范围：已用九个原厂文件验证格式、容量和两类路由，用合成 LP 表验证两承载和三承载、缺失、超容、越界和 `cust` 独立性。尚未对真机执行写入或验证 Android 启动。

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

## 标准 MIUI：Recovery 还原

标准布局的「高级 → 固化skyward」已移除。Skyward 不再读写 Vendor 上的 MIUI Recovery 还原脚本，也不会自动撤销旧版本对脚本的重命名。保留原厂脚本时，启动 MIUI 仍可能恢复原厂 Recovery。

## Magisk ZIP 安装兼容

Raphael 的 Magisk 安装器和带 `#MAGISK` 标记的模块使用独立挂载命名空间。若已挂载的 Data 禁止执行二进制，只在安装器内部为 Magisk 工作目录建立可执行视图，其他 Data 路径和 Recovery 本身保留 `noexec`。Data 不可写或只是临时 `tmpfs` 时，同样的规则适用于已挂载的可写 Cache 工作目录。普通 ZIP 和 ROM 不启用此兼容模式。

MIUI 的系统工具在安装器重新挂载 `/system` 后可能不可用。Recovery 默认让 Magisk 保留强制加密，即使它无法通过 `getprop` 读取加密状态；不会为安装而调整 Vendor 或关闭完整性验证。

在标准布局的国行 MIUI V12.5.6.0 手机上，Magisk 23.0 和 31.1 的原版安装函数均在隔离的 RAM 目录内完成原厂 Boot 解包、修补，以及将补丁写入普通文件；两版都保留了完整性验证和强制加密。这两次测试没有改写物理 Boot。test67 的 ARM64 安装器集成测试覆盖普通 ZIP 保持 `noexec`、Magisk 工作目录可执行，以及 Data 只读时回退到 Cache。后续的 Linux 隔离挂载回归直接调用同一工作目录选择函数，覆盖 Data 可写、只读、未挂载和被临时 `tmpfs` 覆盖的情况。可用下列测试复验两个原包是否进入兼容路径：

```bash
SKYWARD_MAGISK_ZIP_DIR=/path/to/magisk-zips \
  cargo test --locked -p skyward-install --lib original_magisk_archives -- --ignored
```

test67 实机排查（2026-12-04）：物理 Boot 的 SHA-256 从原厂的 `a7577d1df492027894a96c27c03331d0d8b73b20c518709f1fead0023c396ca6` 变为 `ef1db38190261cc37cb7b5965dfd65e7c3fe77ac44b0ae08e9d80dfd3abf2101`，VBMeta 标志仍为 `00 00 00 00`。读回的 Boot 已包含 Magisk ramdisk，但内核仍与原厂一致，保留 `skip_initramfs`，MIUI 启动后 Root 未生效。双布局 Recovery 从 Helium 底包继承了 `androidboot.super_partition=system`；这使标准布局也进入 Magisk 的动态分区分支，跳过旧版 system-as-root 所需的内核补丁。

test69 标准布局实机验收（2026-12-04）：双布局镜像不再固化动态标记，标准布局实测 `/proc/cmdline` 和 `ro.boot.super_partition` 均不含该标记。从 Recovery 刷入原版 Magisk 31.1 后，MIUI `V12.5.6.0.RFKCNXM` 启动正常，`magisk -V` 返回 `31100`；Shell 获得授权后，`su -c id` 返回 `uid=0(root) gid=0(root)`、`context=u:r:magisk:s0`。

test70 切换校验（2026-12-04）：待刷布局校验物理 `vendor` 头；动态待刷另校验 `system` 上两份 LP geometry 和两个槽的主备区，避免把仍可读取主表的半成品当成完整布局。临时分区文件覆盖双向写入、损坏拒绝和进程内回滚；Linux 私有挂载空间验证动态标记只读，返回标准时标记消失。实机仅刷 Recovery，镜像读回 SHA-256 为 `bcfdfb8f31c61ba05a824ba69ac727a790173de8ae056e7cc98f4f07b11a08ed`，开机识别为 `standard`，未发布动态标记。另在真机私有挂载空间验证动态标记可读、全局 cmdline 不变，并以 Recovery 域验证 Android 属性服务接受 `ro.boot.super_partition=system`，随后重启清除临时属性。

test70 标准 → 动态实机验收（2026-12-04）：从切换页滑动确认后自动重启至同一 Recovery，盘面识别为 `dynamic`，待刷 Data 为 F2FS，metadata 为 ext4，物理 system/vendor 仍为 3.5 / 1.5 GiB。Recovery 启动完成后，`/proc/cmdline` 显示 `androidboot.super_partition=system`，且 `ro.boot.super_partition` 返回 `system`。物理 `system` 的首 1 MiB 与 test44 校验过的空 LP 镜像相同，`vendor` 的首 1 MiB 全零。设备仍用原 VBMeta（标志 `00 00 00 00`）；本地三份改版动态 ROM 的包内 VBMeta 标志均为 `00 00 00 02`，尚未刷入。Magisk 31.1 已重新传入 Recovery 并校验，未对待刷盘面执行 Magisk 安装。真机证据见 `target/raphael-probe/test70-live/`。

test70 此轮只验收标准 → 动态的待刷盘面；后续动态 ROM 启动结果见 test71。此轮动态 → 标准实机回切尚未验收。Recovery 发布属性不代表早期 init 已读到该属性。实机切换会格式化 Data。进程内回滚只恢复两个分区头，不恢复 Data，也不保证断电时原子回滚。

test71 增加动态 Magisk 安装前的挂载校验：`/vendor` 和 `/system_root` 必须来自对应的只读逻辑分区，不能用物理分区、错设备或子目录挂载替代。此校验在安装脚本执行前完成，不等同于完整 ROM 校验。主机单测和 ARM64 构建、ZIP 校验通过。真机仅刷写 Recovery，启动后识别为 `dynamic`，读回 SHA-256 为 `91ffc6a9897d0d0215c29806bd42e76fff1365b3074b7d31f187356dfa0bb8de`；动态标记及 F2FS Data 保持不变。

test71 动态待刷实测：ADB sideload 发送原版 Magisk 31.1，Recovery 识别脚本 ZIP 后在执行前拒绝，提示先装与布局匹配的完整 ROM。ADB 退出码 0 只代表侧载会话完成，安装结果以 Recovery 日志为准。Boot 和 VBMeta 的前后哈希相同，未再次格式化 Data。证据见 `target/raphael-probe/test71-live/`。

test71 从动态待刷状态实刷 MIUI 14 3.8（2026-12-04）：从安装页进入 ADB sideload，原包脚本成功退出，Recovery 在同一次会话确认 ROM 就绪，并将逻辑 `system`、`vendor`、`odm` 以 EROFS 只读挂载，`/firmware` 恢复。Boot 和 VBMeta 前 4096 字节与包内镜像一致，VBMeta 标志为 `00 00 00 02`；未单独改写 VBMeta，Recovery 哈希不变。证据见 `target/raphael-probe/test71-dynamic-miui14/`。此项只验证 Recovery 刷写，不代表 Android 已启动。

同一 Recovery 会话，从打开的 F2FS Data 安装 `/sdcard/Download/Magisk-v31.1.zip`，日志确认安装脚本成功退出（`Ran { wipe_cache: false }`）。重启后 `sys.boot_completed=1`，Android 13 `V14.0.23.10.15.DEV`。该 ROM 不把 `/debug_ramdisk` 放在 Shell 的 `PATH`；`/debug_ramdisk/magisk -V` 返回 `31100`，授权 Shell 后 `/debug_ramdisk/su -c id` 返回 `uid=0(root)`。Boot SHA-256 从 `711195cd5f73f62dacc880b24863ab72aaa4afa5a8fcb4f5868f8689c697d7ca` 变为 `37fff016218e6cbf373ae1ad64e7aeebe2ed30db44a624ceace7620217a32e4c`，VBMeta 与 Recovery 的分区哈希保持不变。

待刷重启保护：Recovery 主动请求进入系统前，检查当前会话是否仍待刷匹配的完整 ROM；未就绪时保留 Recovery。不拦截进入 Recovery、Fastboot 或关机；同一会话确认 ROM 就绪后可正常重启到系统。这不是对 Bootloader 或外部 ADB 重启命令的限制。

test72 离线验收：ARM64 双布局镜像 SHA-256 为 `af4f27a6d0abb7cc96d5f5c427577e3a58a55e092c1ec6a70a8f536c35c946b8`，发布 ZIP 解出的 64 MiB 镜像与原镜像一致；标准与动态升级配置都接受此包，并各在 WSL 临时环回设备完成写入与回读。隔离挂载测试验证了反复切换时 `/proc/cmdline` 的动态标记有无及只读属性。标准回刷原包哈希已核对，目前未向手机写入 test72，也未清空 Data。

test73 补充动态待刷检查：LP 分区表已分配空间，但逻辑 `system` 或 `vendor` 不含 EROFS/ext4 签名时，保持待刷，不把可读取的分区表当作完整 ROM。检查按已校验的逻辑区段只读取前缀，不创建映射，也不判断文件内容是否完整；旧签名仍残留的中断情形不能仅靠此检查识别。缺 `system`、仅缺 `vendor`、两者就绪的回归用例通过；当前动态 MIUI 14 的两个逻辑设备实测均含 EROFS 签名。

test73 已装动态 ROM 真机回归（2026-12-04）：只写入 Recovery，读回 SHA-256 为 `233cb0eaf45dacc077af88fbb2d3b19701dfa7d0c5f3598c31e009996d11d402`。冷启动识别为 `dynamic`，逻辑 `system`、`vendor`、`odm` 和 `/firmware` 只读挂载；没有误报待刷，Boot 和 VBMeta 哈希不变。重启回 MIUI 14 后 `sys.boot_completed=1`、Magisk 版本 `31100`、Shell Root `uid=0(root)`，未清空 Data。证据见 `target/raphael-probe/test73-dynamic-live/01-recovery.txt` 至 `03-android.txt`。

test73 动态 → 标准真机回切（2026-12-04）：从「分区类型」滑动确认后，设备自动回到同一 test73，启动 ID 变化，盘面识别为 `standard`。物理 `system` 读到 `SKYWARD-RAPHAEL-STANDARD-WAITING-v1`，Data 和 metadata 均读到 ext4 签名，Recovery 与 VBMeta 的哈希在切换前后不变。`/proc/cmdline` 不含 `androidboot.super_partition`，`ro.boot.super_partition` 为空；Recovery 自带 `/prop.default` 仍声明 `ro.boot.dynamic_partitions=true`，不能拿这个通用属性判断当前盘面。通过「重启 → 系统」滑动确认，Recovery 记录 `system reboot stopped: Raphael is waiting for a matching ROM`，ADB 仍连接到同一启动会话。证据见 `target/raphael-probe/test73-dynamic-live/06-standard-waiting.txt` 和 `09-reboot-blocked.txt`。

同一会话侧载原版 MIUI `V12.5.6.0.RFKCNXM`，安装脚本成功退出，Recovery 解除待刷限制。物理 `system` 和 `vendor` 读回 ext4 签名，Boot、VBMeta 前 4096 字节与原包一致，物理 `/vendor` 与 `/firmware` 只读挂载。继续侧载原版 Magisk 31.1，脚本成功退出，物理 Boot 哈希由 `a7577d1df492027894a96c27c03331d0d8b73b20c518709f1fead0023c396ca6` 变为 `e3266f0bf6d3e2622f1d1f71eb96a35da6e60d4e5fe80a7ce9d2fcbd27b394be`，VBMeta 与 Recovery 哈希不变。随后由恢复界面请求启动系统。刷写证据见 `target/raphael-probe/test73-dynamic-live/12-after-stock-rom.txt` 和 `14-after-magisk.txt`。

标准 MIUI 首次重启后实测 `sys.boot_completed=1`、Android 11、`V12.5.6.0.RFKCNXM`。标准 ROM 同样不把 `/debug_ramdisk` 放在默认 `PATH`，`/debug_ramdisk/magisk -V` 返回 `31100`；安装管理器并允许 Shell 后，`/debug_ramdisk/su -c id` 返回 `uid=0(root)` 和 `context=u:r:magisk:s0`。在首次启动的 Android 会话中只读核对 Boot、VBMeta 和 Recovery，三者哈希均与重启前一致；Recovery 仍为 test73（SHA-256 `233cb0eaf45dacc077af88fbb2d3b19701dfa7d0c5f3598c31e009996d11d402`），这次首启没有覆盖它，不代表其他启动或 ROM 场景也不会覆盖。证据见 `target/raphael-probe/test73-dynamic-live/16-standard-android.txt`、`17-standard-root.txt` 和 `18-standard-post-boot-partitions.txt`。

## ROM 矩阵

| ROM | 安装路径 | 3.5 / 1.5 GiB 物理 system/vendor | 6 / 5 GiB 扩容布局 |
| --- | --- | --- | --- |
| MIUI 14 3.8 KameYuki | 动态 Recovery，`System/` 操作表 | 已有有效 LP 时通过模拟 | 已有有效 LP 时通过模拟 |
| HyperOS 2 R8.7 KameYuki | 动态 Recovery，`image/` 操作表 | 已有有效 LP 时通过模拟 | 已有有效 LP 时通过模拟 |
| HyperOS 4.0.0.16 V2.5 KameYuki | 动态 Recovery，`image/` 操作表 | 已有有效 LP 时通过模拟 | 已有有效 LP 时通过模拟 |
| 原版 MIUI V12.5.6.0.RFKCNXM | 标准 Recovery，直接写物理分区 | 通过容量校验 | 通过容量校验，未测系统启动 |
| Flyme 10 白日做梦第二版 | 标准 Recovery，直接写物理分区 | `system` 写入范围超过物理容量，拒绝 | 通过容量校验 |

三份动态包的 `super_dummy.img` 都描述 `3.5 GiB system + 1.5 GiB vendor` 两个物理设备，约 5 GiB 是合计容量，不是 HyperOS 2 或 HyperOS 4 要求单独的 5 GiB `system`。逻辑 `system` 可以跨这两个物理设备；不要按 ZIP 大小或物理 `system` 单独判断动态包能否安装。OS4 原包不会被重打包成标准版。

2026-12-04 的 OS4 故障报告描述的是设备上已安装的 LP 表，与上述本地 ZIP 的模板不同：`system`、`vendor` 之外还有 `cust`，报告中的 extent 未使用 `cust`。Recovery 的启动探测和只读挂载接受这两种物理设备表，按 LP 表顺序解析 `target_source`，并校验每个实际设备、容量和 extent 范围。即使 `cust` 没有 extent，也会核对其设备与容量。现有动态 ROM 刷写入口、原始系统备份／恢复和布局切换仍限双设备；三设备的 OS4 盘面尚未在真机复测。

test74 复测（2026-12-04）：双布局 ARM64 镜像已打包，`recovery.img` 和 ZIP 成员的 SHA-256 均为 `6a1486de032605ec6092313bfc28b41757addcda625ed55ba36e4cb2ecf51fa2`。主机复跑 Raphael LP、启动探测和本地 OS4 ZIP 预检通过。在仍装标准 MIUI 的 `ffa1ebd` 上用 `fastboot boot` 临时启动 test74，日志显示识别为 `standard`、首页已呈现，`vendor` 和 `/firmware` 只读挂载，Boot、VBMeta、物理 Recovery 的哈希与临时启动前一致。证据见 `target/raphael-probe/test74-os4/`。尚需在已安装三设备 OS4 的机器上临时启动 test74，核验 `dynamic`、首页和逻辑分区只读挂载；不需要刷 ROM 或清空 Data。

test74 Android 内核模拟盘复测：在同一标准测试机的私有挂载命名空间，用三个只读 loop 设备模拟报告中的 3.5 / 1.5 / 1 GiB 盘面。`cust` 未被使用、`vendor` extent 位于 `cust` 两种情况均由实际启动探测函数识别为非待刷动态布局，并通过实际挂载代码把 `system`、`vendor`、`product`、`odm`、`system_ext` 以只读 device-mapper 挂载。模拟盘和 ext4 内容为合成数据，未启动已安装三设备 OS4 的 Recovery 界面；Boot、VBMeta、物理 Recovery 的哈希再次核对无变化。证据见 `target/raphael-probe/test74-os4/06-android-unused-cust.txt`、`06-android-used-cust.txt` 与 `07-after-android-fixtures.txt`。

test74 标准 → 动态待刷真机复测（2026-12-04）：在 `ffa1ebd` 上用 Fastboot 只写入 `recovery`，分区读回 SHA-256 与 test74 镜像一致，先确认标准盘面可以进入首页。用户从 Recovery 界面执行切换后，新启动会话仍为 test74，识别为 `dynamic` 并呈现首页；F2FS Data 正常挂载，MTP 已打开会话。物理 `system` 的 LP 主备 geometry 校验通过；槽 0、1 的主备 header/table 校验均通过，均为 `system` 3.5 GiB、`vendor` 1.5 GiB 的空表，没有逻辑分区。Boot、VBMeta 哈希未变。此轮未安装 OS4，不能据此验收装有三设备 OS4 的启动或挂载。

本地、OTG 和 sideload 共用 ZIP 预检。动态包按 LP 分配逻辑模拟完整操作表，并检查每份 transfer list 的范围。扩容布局还在确认前只读核对已知 GPT 边界、旧 userdata 跨区痕迹和两个 LP 槽；只有确认后才会在独占设备时复检并按需校正 LP 表。静态包先拒绝仍有 LP 标识的物理 `system`，再按 transfer list 的最高目标块比较物理容量。不允许跨 Recovery 配置安装。独立的 `K20PRO扩容SYSTEM至6GB.zip` 会写 GPT，本入口拒绝，不自动执行扩容、迁移或格式化。刷机包原有 `update-binary` 仍会运行；预检不等于对整个安装脚本做了安全审计。

## 分区类型中的物理容量选项

分区类型页将最终布局和物理容量分开选择。在标准或动态布局下，都可扩容 `system` / `vendor` 至 6 / 5 GiB 或恢复 3.5 / 1.5 GiB，也可扩容实体 `cust` 至 8 GiB 或恢复 1 GiB。容量默认不选；可以单独选一项，也可以同时选两项。保持当前分区类型即可只调整容量。普通切换不改 GPT，也不会自动恢复已扩容分区。容量变更和普通切换都会移除当前系统并清空 Data；改 `cust` 容量也会清除旧 `cust` 文件系统。

初始化动态布局时，`super` 的新 LP 表根据 `system` / `vendor` 实际物理设备及其尺寸生成，不复用旧逻辑映射。SYSTEM 扩容后，物理 `system` 会移到 Data 所在 UFS LUN，仍按分区名加入 `super`，配合物理 `vendor` 组成 6 / 5 GiB 双设备布局；恢复原容量后重新按 3.5 / 1.5 GiB 生成。调整 `cust` 容量不会自动将它纳入 `super`；若当前 ROM 已把 `cust` 当作第三个 LP 设备，仍拒绝执行此处的分区调整。

容量预检比对 UFS 主备 GPT 和内核分区边界，只接受已知 Raphael 盘面。两项都扩容时，按 `cust`（8 GiB）、`system`（6 GiB）、`userdata` 顺序统一生成最终边界，保留原 `userdata` 终点及至少 8 GiB 空间；如果合并方案不满足条件，界面不提供确认，执行层也会拒绝。保存旧 GPT 后才通过 `misc` 标记并开始写入。`system` 跨 LUN 时先从源 GPT 移除，再添加到目标 GPT；每个 LUN 保留至少一份已校验的表，逐份写入并读回。重启后只有两块 UFS 的主备表和内核边界都匹配目标，才格式化和初始化；已知的中断状态恢复原表并再次重启。

批量操作必须能重启回支持它的 Recovery；先将同一新版安装到 Recovery，不能用临时启动后会回到旧版的环境执行。容量变更不刷 VBMeta。GPT 回滚只恢复边界，不能找回已格式化的数据；如果设备无法进入对应 Recovery、存储故障或 GPT 状态未知，则不能依赖自动恢复。

test91 真机（2026-12-05）：在 512 GB `ffa1ebd` 上刷入 Recovery 并验证分区读回 SHA-256。先保持标准布局单独恢复 `cust` 至 1 GiB，再在同一次确认中勾选 `cust` 和 `system` 扩容。重启后 test91 完成初始化、仍识别为标准布局，读回 `cust`（`sda30`）8 GiB、`system`（`sda31`）6 GiB、`vendor`（`sde53`）5 GiB；`userdata` 迁到 `sda32`，终点保持不变。两块 UFS 的 GPT 均经 `sgdisk --verify` 校验，只有与基线相同的表尺寸及保留间隙提示；其他分区的列表条目、Boot 与 VBMeta 哈希不变。设备停留在标准待刷状态，未安装 ROM；中断回滚只在模拟盘验证。证据见 `target/raphael-probe/test91-gpt-live/`。

ColorOS Test16 使用双设备 LP 模板，但另外写入约 3.595 GiB 的实体 `cust.img`。安装前检查实体分区容量，空间不足会拒绝。包内 `install/` 大于原 Recovery 默认的 `/tmp`，安装器在私有挂载命名空间内用 Data 临时目录承载 `/tmp/install`；开始前须在 Recovery 打开 Data。

test78 在 `ffa1ebd` 从动态切到标准并勾选 SYSTEM 扩容：写前保存现场主备 GPT，重启后日志确认 GPT 和内核边界一致、初始化完成，标准 Recovery 首页正常。实体 `system` 为 `/dev/block/sda31`（6 GiB），`vendor` 为 `/dev/block/sde53`（5 GiB），`userdata` 移到 `/dev/block/sda32`，`cust` 仍为 1 GiB。Boot 和 VBMeta 未被容量操作改写。证据见 `target/raphael-probe/test78-gpt/`。

### Flyme 10 解密和 SYSTEM 原厂容量回退（2026-12-05）

- Flyme 10 在标准布局使用 Android 13 归档式 Runtime APEX 和对应 Vendor 的 VNDK 30。私有解密助手同时支持这类归档和 MIUI 展开式 APEX；归档负载在有容量上限的临时文件系统中展开并只读挂载。Keystore2 封装的硬件密钥交回 Keymaster 4.0；未创建合成密码的用户，仅在锁设置未记录保护器且硬件能够解包对应 CE 密钥时自动解锁。
- test81、test82 在 512 GB 真机上解密同一份已初始化的 Flyme Data，`/data` 和 `/sdcard` 以 ext4 + `inlinecrypt` 挂载，既有 Download 目录可读，没有仍锁定的用户。该机未设置锁屏凭据，本轮未验收 Flyme 的 PIN/图案解锁。
- test82 修正同布局容量操作的入口，实机保持标准布局并回退 SYSTEM/VENDOR；这一步移除 Flyme 并清空 Data。回退后 `system` = `/dev/block/sde54`（3.5 GiB），`vendor` = `/dev/block/sde53`（1.5 GiB），`userdata` = `/dev/block/sda31`（503224184832 字节），`cust` 仍为 1 GiB。sda/sde 主备表共四份读回与扩容前逐字节一致；容量回退没有改写 Boot 或 VBMeta。
- 64/128/256/512 GB 恢复包仅作边界参考。部分参考的 Data 终点不等于末尾可用 LBA，甚至 64 GB 包记录的盘长与名称不符。容量操作保留现场 GPT 的 Data 终点、盘长、原有 GUID 和无关条目，不写入参考包的整张表。四种容量的模拟回归覆盖不同终点和扩容/回退；目前只在 512 GB 机上做了实机回退。证据见 `target/raphael-probe/test78-gpt/`。
- 原厂容量下，官方 MIUI V12.5.6.0.RFKCNXM 侧载并启动成功。系统报告 `ro.crypto.state=encrypted`、`ro.crypto.type=file`，并在内部存储写入验证文件。MIUI 启动后恢复了原厂 Recovery，故用 `fastboot boot` 临时启动 test82；`/data` 和 `/sdcard` 以 ext4 + `inlinecrypt` 挂载，MTP 建立会话，验证文件 SHA-256 与 MIUI 系统内一致。这只验证了文件访问，不证明该目录使用了文件加密策略。安装 MIUI 后重新读回 sda/sde 主备 GPT，四份仍与扩容前完全一致。证据见 `target/raphael-probe/test78-gpt/` 的 28–31 号记录。

### 官方 MIUI 锁屏凭据回归

- 设置锁屏凭据后，test82 未提示验证就挂载了 `/sdcard`。实机的 `/data/system_de/0` 有加密标记，但 `/data/data`、`/data/media/0` 和已有验证文件没有加密标记。已确认有锁屏凭据，但不能把此处的文件读写记为解密通过。
- test83 区分无加密策略、密钥未加载、密钥已加载。512 GB 标准布局实机临时启动 test83 后，日志报告 `/data/data` 缺少文件加密策略，`/data` 和 `/sdcard` 未保留挂载，验证文件未暴露。没有清空 Data，也没有改写 Recovery 分区。
- 随后正常启动官方 MIUI，并在手机输入锁屏凭据。`vold` 在准备机主存储时报告 `Failed to set encryption policy of /data/media/0 … Directory not empty`；Data 支持 ext4 `encrypt`，机主的 DE 目录策略已验证，失败发生在对非空的机主共享目录应用 CE 策略时。
- test84 将标准布局下等待 ROM、以及 ROM 尚未初始化的旧版 ICE Data 的 `/sdcard` 安装中转区放在 `/data/.skyward-staging/0`，不再提前创建或写入 Android 的 `/data/media/0`。暂存区只用于安装包，不是加密用户存储。此变更不移动已存在的明文文件，也不改写已有加密策略。
- 真正的凭据解密复测应使用由 MIUI 初始化、已确认有文件加密策略的机主目录及验证文件。每次冷启动 Recovery 后，先确认文件不能读取且提示输入锁屏密码；正确凭据由用户在设备上输入，随后验证文件哈希与系统内一致。此正向用例尚未验收。
- test85 恢复已有明文目录的可读写挂载；有加密策略、但尚无密钥的目录仍走原有解锁流程。512 GB 标准布局实机用同一份 MIUI Data 验证 `/data`、`/sdcard` 读写挂载，现有验证文件 SHA-256 不变，临时文件写入、同步及读回通过。只刷写 Recovery，其读回 SHA-256 与镜像一致；未格式化 Data。此项只验收挂载及读写。

复现只读真包测试（在 WSL）：

```bash
SKYWARD_RAPHAEL_ROM_DIR=/mnt/f/Mindows \
  cargo test --locked -p skyward-install --lib original_mindows_roms -- --ignored
```

真机验收仍需分别覆盖标准与动态 Recovery、安装后 Android 启动、挂载、Data、Wi-Fi、备份，以及失败回退。更换 ROM 可能需要按 ROM 要求另行清理 Data；本预检不承诺跨 ROM 保数据。
