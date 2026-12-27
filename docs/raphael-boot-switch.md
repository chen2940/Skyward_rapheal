# 系统引导导入与切换

此流程适用于设备上已安装且与当前分区布局兼容的系统。Skyward 写入物理 `boot` 和配置中可选的 `dtbo`，校验回读后重启。

## 导入引导镜像

在 Recovery 解锁内部存储。先保存当前可用的引导，再从包含 `boot.img` 的目录导入目标镜像。目录可以附带 `dtbo.img` 和覆盖所有镜像的 `SHA256SUMS`。

```sh
adb shell skyward boot-profile save Primary
adb shell skyward boot-profile import Secondary /sdcard/ROM/Secondary
adb shell skyward boot-profile list
```

保存当前引导需要约 160 MiB。导入项在镜像写完并生成校验清单后出现在「重启 → 切换目标系统」中。选择目标并滑动确认。回到原引导时选择 `Primary`。

## 配置启动项

Skyward 优先读 `/data/setboot/file.txt`。每行使用 `显示名称|Boot 镜像路径|可选 DTBO 路径`，路径相对于 `/data`；下例的 Windows 项不改写 DTBO：

```text
Android|/setboot/android/boot.img|/setboot/android/dtbo.img
Windows|/setboot/windows/boot.img
```

若该文件不存在，Skyward 扫描内部存储 `Skyward/Boot/` 的直接子目录，每项需要 `boot.img`，可选 `dtbo.img` 和 `SHA256SUMS`。如提供校验清单，应列出该项的所有镜像。通过 CLI 保存和导入的条目追加在现有条目之后。`setboot` 的测试模式会停用切换列表。

## 切换与恢复

解锁 Data，确认电量至少 40%，等待其他分区任务完成，再选择目标并滑动确认。只使用适配本机及当前布局的镜像；文件通过检查不保证系统可启动。切换期间不要断电或同时从 ADB 写分区。

Skyward 写入后会回读验证，出错时会尝试恢复已覆盖的分区。临时副本只在当前 Recovery 会话有效；请在切换前另备可用的 Boot 和 DTBO。界面的「当前引导」表示分区内容匹配，不表示对应系统已经成功启动。
