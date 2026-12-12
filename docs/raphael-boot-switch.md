# Raphael 的系统引导切换

Skyward 安装在独立的 `recovery` 分区，在非 A/B 的 Raphael 上检测到独立的 `boot`、`dtbo` 和 `recovery` 后显示「重启 → 切换目标系统」，不要求 Mindows 分区。它不安装系统、不修改 GPT，也不格式化 Data。「重启到系统」仍使用当前引导。

优先读取 raphael-bootmenu 的 `/data/setboot/file.txt`，按文件顺序列举启动项。格式为 `显示名称|Boot 镜像路径|可选 DTBO 路径`。路径基于 `/data`，例如 `/setboot/android/boot.img` 与 `/data/setboot/android/boot.img` 指向同一文件。`#` 和 `;` 开头的行是注释。下面两行分别配置有 DTBO 和无 DTBO 的目标：

```text
Android|/setboot/android/boot.img|/setboot/android/dtbo.img
Windows|/setboot/windows/boot.img
```

图标、主题、默认项、倒计时、分区映射和重启目标不会应用到 Skyward。开启 `test` 模式时不提供可刷写项。Skyward 始终写物理 `boot` 和可选的 `dtbo`，然后正常重启，不覆盖 `recovery`，也不通过 `boot-recovery` 启动目标。

仅当 `file.txt` 不存在时，才回退扫描内部存储的 `Skyward/Boot/`，以直接子目录名为选项名，读取其中的 `boot.img` 和可选的 `dtbo.img`。旧目录中的 `SHA256SUMS` 仍可选；提供时必须列出所有镜像。

Boot 与 DTBO 都不再按镜像头或预设哈希筛选；文件须为非空普通文件且不超过对应分区大小。DTBO 可为全零文件，不提供则保留当前分区。通过这些检查不代表系统能启动，请自行确认镜像适配设备和当前分区布局。

在 Recovery 解锁内部存储、电量达到 40% 且没有安装、备份或其他分区任务后，选择目标并完整滑动确认。Skyward 会先校验文件，再将本次要覆盖的分区暂存到 Recovery 的 `/tmp`，仅用于回滚。写入后读回验证并更新索引才重启。出错会尝试恢复已写分区，不会自动重启。切换或回滚成功后清理临时副本；若自动回滚失败，临时副本仅保留在当前 Recovery 会话供手动修复。不再向 `Skyward/Boot` 写入备份，已有 `.backups` 不会自动删除。不要在写入期间强制关机或从 ADB 同时操作分区。

`/data/setboot/index.json`（兼容列表）或 `Skyward/Boot/index.json`（旧目录）记录当前匹配的配置 (`current`) 和上次由 Skyward 成功应用的配置 (`last`)，不代表系统已成功开机。打开切换页时，后台先显示可用项，再核对实际分区并标注「当前引导」。配置文件在选择后若有变动，须重新打开切换页确认。

为本机 test149 准备的 Windows 包源于切换前只读导出的 UEFI `boot` 与完整 `dtbo` 分区；Android 包源于 `RAPHAEL_OS1.0.7.0_14_240517_LITE_19F7B9A3` 的 `boot.img` 与 `firmware-update/dtbo.img`。两套引导包不包含在 Recovery 镜像中。
