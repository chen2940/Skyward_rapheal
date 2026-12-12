# Raphael Root 入口

主页 WLAN 下方的 Root 页读取接下来会启动的 `boot` 分区，不把 Recovery 进程的权限当成 Android Root，也不根据 `Skyward/Boot` 的目录名判断。当前探测支持已知的 Raphael 旧式 Android 引导，以及原始、gzip、LZ4、LZMA 或 XZ 格式的 newc ramdisk；无法识别的目标（包括本机 Mindows 样本）不会修补。Magisk 与 KernelSU 的显示依据镜像中的标记；「未识别」不代表没有 Root。

**Root → 模块管理**不依赖 Boot 探测。解锁 Data 后可查看模块当前的 `module.prop` 标题与描述，进入列表或手动刷新时重新读取。缺少标题时显示目录 ID。启用或停用会更新 `disable` 标记，在下次启动时生效。滑动确认卸载会写入 `remove` 标记，由 Magisk 在下次 Android 启动时处理；重启前可以取消。若有同 ID 的待更新副本，也会同步修改标记。Recovery 不运行卸载脚本，也不直接删除模块目录。

在已识别 Android、内部存储解锁且 WLAN 已连接时，提供者页可从官方 GitHub 发布接口同步最新正式版 APK。只接受正式 APK，核对大小和发布资源 SHA-256 后保存到 `Skyward/Download`。同步 APK 本身不改写引导。

**Root → Magisk → 滑动修补当前 Boot**：只用于识别通过、未检出 Magisk 或 KernelSU 的 Raphael Android Boot。需要解锁 Data、电量至少 40%。优先读取内部存储 `Skyward/Download/Magisk-v31.1.apk`，没有时经 WLAN 下载官方 APK；两条路径都会校验固定大小和 SHA-256。Skyward 保留 verity 和强制加密，校验产物后写入 Boot 并完整回读；不写 DTBO、Recovery 或 VBMeta，不自动重启。修补脚本诊断可在 Recovery 内核日志中查找 `Magisk:`。KernelSU 页仅同步 APK；例如 Rikka 样本带有内置 KernelSU，Skyward 不会向它重复注入 Magisk。

**KernelSU 信息**：详情页区分内置内核和 Boot ramdisk 中的 LKM；同时看到两种迹象时分别标出，不推断实际运行的是哪一种。只有 LKM 显式记录版本时才显示组件版本。Data 解锁后从已安装管理器的 APK 清单读取版本，不运行其中的程序，也不拿管理器版本代替内核组件版本。

**刷机后自动修补**：可从 Root 页或刷机页选择「关闭」或「Magisk」，默认关闭，仅在本次 Recovery 会话生效。手动选择本地 ZIP、ADB sideload 或直接刷入 Boot 时，安装成功且物理 Boot 内容变化后复用同一条 Magisk 修补路径。刷机结果和自动修补结果分别显示；不处理失败的安装、未改变 Boot 的包、需要后续清理或自动重启的流程，也不支持 KernelSU 自动修补。刷机时 WLAN 可能被暂时断开；可提前准备上述 APK 离线修补。

原始 Boot 的完整分区镜像保存在 `/data/.skyward-root-rollback/<修补后分区SHA-256>/boot.img`，不占用 `Skyward/Boot`。修补写入或回读失败时自动尝试原样写回；如果自动恢复也失败，Skyward 在当前会话阻止重启到系统。成功写入后，可在同一页滑动回滚，不需要 WLAN。回滚要求当前 Boot 和 DTBO 的哈希与记录一致，避免把旧备份还原到另一个系统。断电时不保证写入原子性；若哈希无法匹配，Skyward 不会自动选取旧镜像。格式化 Data 会删除回滚记录。

支持 WLAN 写入互锁的 Raphael 在安装结束、恢复 ROM 挂载后恢复原有 WLAN 开关状态，并尝试重新连接安装前已连接的网络。重连所需信息只保留于当前 Recovery 会话，不额外持久化密码。
