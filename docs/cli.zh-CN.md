# Skyward Recovery CLI 手册

[项目首页](../README.zh-CN.md) · [Raphael 使用指南](raphael.md)

## 开始使用

手机启动到 Skyward Recovery 后，在电脑上用 ADB 运行以下命令。在 Recovery 的内置终端中可直接输入 `skyward ...`。

```sh
adb devices
adb shell skyward --version
adb shell skyward --help
adb shell skyward about
```

连接多台设备时，在 `adb` 后加 `-s <序列号>`。交给 `adb shell skyward` 的路径位于手机上。可先用 `adb push` 把电脑上的文件传到 `/tmp` 或已解密的 `/sdcard`。`/tmp` 在重启后清空。路径含空格时，可写成 `adb shell 'skyward install "/tmp/My ROM.zip"'`。

`skyward` 是完整命令入口。速查表中标为「兼容」的命令可用 `twrp` 替换 `skyward`，便于迁移已有脚本。可用 `adb shell twrp --help` 查看该入口支持的命令。安装 ZIP 内的脚本受安装环境限制，可用挂载、卸载、列出挂载点、创建目录和打印文本。

## 命令速查

| 命令 | 用途 | `twrp` 入口 |
| --- | --- | --- |
| `about` | 显示「全部参数与信息」和可用的 OTA 构建号 | |
| `set [选项 [值]]` | 列出、查询或修改 Recovery 设置 | |
| `update [更新包.zip]` | 更新 Skyward Recovery | |
| `install <安装包.zip>` | 安装 ROM 等受支持的 ZIP | 兼容 |
| `sideload` | 启动 ADB Sideload 接收 | 兼容 |
| `flash <分区> <镜像>` | 写入指定分区 | |
| `backup [选项] [组…]` | 创建 Skyward 备份 | |
| `restore <名称> [选项] [组…]` | 还原选定的组或镜像 | |
| `mount <卷>` | 挂载卷 | 兼容 |
| `unmount <卷>` / `umount <卷>` | 卸载卷 | 兼容 |
| `listmounts` | 每行输出一个已挂载路径 | 兼容 |
| `decrypt <凭据> [用户 ID]` | 解锁 Android 用户数据，默认用户为 `0` | 兼容 |
| `wipe <范围>` | 按范围清除数据 | 兼容 |
| `format <范围>` | 格式化 Data | 兼容 |
| `reboot [目标]` | 切换启动目标，默认启动系统 | 兼容 |
| `mkdir <目录>` | 创建目录及缺少的父目录 | 兼容 |
| `print [文本…]` | 将参数以空格拼接并输出一行 | 兼容 |
| `dev <命令> [参数]` | 运行开发诊断工具 | |

`about`、`set`、`update`、`flash`、`backup`、`restore` 和 `dev` 支持子命令级 `--help`。例如 `adb shell skyward backup --help`。

## 安装、刷写与更新

```sh
# 安装手机上的 ROM ZIP
adb push rom.zip /tmp/rom.zip
adb shell skyward install /tmp/rom.zip

# 或通过 Sideload 从电脑发送安装包
adb shell skyward sideload
adb sideload rom.zip

# 将已放到手机上的镜像写入 recovery 分区
adb shell skyward flash recovery /tmp/recovery.img
```

`install` 使用 Recovery 的安装设置。开始前确认安装包与机型、分区布局匹配。`flash` 接受安装器能识别的镜像，允许的目标由镜像类型、大小和设备布局共同决定。指定的目标不匹配时，错误信息会列出该镜像的可用目标（如有）。

Raphael 本地 OTA 使用只含一份 64 MiB `recovery.img` 的 Skyward 更新包。可先用发布页的 `SHA256SUMS` 在电脑上核对 ZIP。Recovery 会校验机型、布局和 OTA 构建号，只接受比当前运行构建新的包，并保留源 ZIP。当前 Recovery 也需带有 OTA 构建号。

```sh
adb push skyward-update.zip /tmp/skyward-update.zip
adb shell skyward update /tmp/skyward-update.zip
```

在线更新需要 Recovery 已连上 WLAN。运行 `adb shell -t skyward update`，找到兼容的新版本时输入 `y` 并回车开始下载，或输入 `n` 并回车取消。联网更新会核对下载包的 SHA-256。成功后用 `adb shell skyward reboot recovery` 启动新 Recovery，再用 `adb shell skyward about` 核对 OTA 构建号。在 Raphael 的 Bootloader Fastboot 中，`fastboot reboot recovery` 可能直接进系统。

## 备份与还原

每次必须明确选择至少一个备份组或一个 `--image <分区>`。可组合使用，重复 `--image` 可选多个分区。分区镜像须由当前布局支持，且不能与已选组重复。还原会校验所选内容，写入时会覆盖对应的数据或分区。

| 组 | 内容 |
| --- | --- |
| `boot` | 启动相关分区。Raphael 包括 Boot、Recovery、DTBO、VBMeta |
| `system` | 系统分区组，实际成员取决于设备和布局 |
| `data` | Data 中受支持的应用及系统数据 |
| `media` | 用户在内部共享存储中的文件 |
| `efs` | 基带配置、设备标识和校准分区 |

| 参数 | 适用命令 | 用途 |
| --- | --- | --- |
| `--to <internal\|usb>` | `backup` | 备份位置，默认 `internal` |
| `--from <internal\|usb>` | `restore` | 读取位置，默认 `internal` |
| `--name <名称>` | `backup` | 指定文件夹名称，默认使用时间戳 |
| `--compress` | `backup` | 使用 LZ4 压缩 |
| `--raw-images` | `backup` | 每个分区镜像单独存成一个文件，可与压缩组合 |
| `--image <分区>` | 两者 | 选择单个分区镜像，可重复指定 |
| `--password-stdin` | 两者 | 从标准输入读取一行密码，用于加密备份或解密还原 |

备份目录位于所选存储的 `Skyward/backups`。内部存储需可访问，USB 备份需插入可写的 OTG 盘。备份成功时输出完整目录。还原命令的第一个参数填写该目录的最后一级名称。备份或还原 `data`、`media` 时，先确认相关用户数据或共享存储已经解锁。

```sh
adb shell skyward backup --to usb --name before-update --compress --image recovery
adb shell skyward restore before-update --from usb --image recovery
```

脚本传入备份密码时可用 `adb shell -T` 禁用伪终端，并将一行密码通过管道送给 `--password-stdin`。避免把实际的密码放在命令参数或脚本文件里。

## Recovery 设置

```sh
adb shell skyward set
adb shell skyward set brightness
adb shell skyward set brightness 60
adb shell skyward set --help
```

无参数列出可用的 `选项=值`，只传选项则输出当前值，传入选项和值会修改设置并输出新的 `选项=值`。设置与界面共用，设备和功能不同会影响可用选项。

| 选项 | 可输入的值与用途 |
| --- | --- |
| `theme` | `light` 或 `dark` |
| `language` | 界面支持的语言标签，如 `zh-Hans`、`zh-Hant`、`en` |
| `brightness` | `2`–`100`，整数百分比 |
| `screen-timeout` | `15`、`30`、`60`、`120`、`300`、`600` 秒，`0` 表示常亮 |
| `touch-vibration` | `on` 或 `off`，触摸振动 |
| `vibration-intensity` | `0`–`100`，整数百分比 |
| `media-volume` | `0`–`100`，整数百分比，取决于设备支持 |
| `time-zone` | `system` 跟随系统，或使用设置页提供的时区名，如 `Asia/Shanghai` |
| `wallpaper` | 手机上的 JPEG 或 PNG 文件路径，`default` 恢复默认壁纸 |
| `splash` | 手机上的 JPEG 或 PNG 文件路径，`default` 恢复默认启动图 |
| `usb-transfer` | `on` 或 `off`，USB MTP 传输 |
| `wifi-transfer` | `on` 或 `off`，Wi-Fi 文件传输 |
| `check-signature` | `on` 或 `off`，ZIP 签名校验 |
| `verify-install` | `on` 或 `off`，安装包或镜像完整性校验 |
| `allow-low-battery` | `on` 或 `off`，低电量安装选项 |
| `allow-aera-plugins` | `on` 或 `off`，AERA 插件总开关 |
| `allow-unofficial-aera-plugins` | `on` 或 `off`，需要先开启 AERA 插件 |

USB 和 Wi-Fi 传输开关仅在本次 Recovery 会话生效。开启前需能访问内部存储，Wi-Fi 传输还需连接 WLAN。切换 USB MTP 时 ADB 可能短暂断开。其余设置在保存成功后跨重启保留，启动图在下次启动时显示。

## 挂载、解锁与清除

`mount` 和 `unmount` 接受设备当前布局中的卷名，例如 `system` 或 `data`，也接受 `/system` 等写法。使用 `unmount data` 同时释放该卷上的共享存储。遇到 Data 锁定时，可先在 Recovery 解锁界面输入凭据。`decrypt <凭据> [用户 ID]` 也可执行解锁，但凭据会出现在调用参数中。

| 命令 | 操作范围 |
| --- | --- |
| `wipe data` | 清除应用数据、Dalvik/ART 和系统缓存，保留用户共享存储 |
| `wipe cache` | 清除独立 Cache 分区，要求设备存在该分区 |
| `wipe dalvik` | 清除 Dalvik/ART 缓存 |
| `wipe internal` | 清除用户共享存储中的文件 |
| `format data` | 重建 Data，清除内部存储在内的全部用户数据。根据设备布局，也可能重建 Cache 和 Metadata |

`factory`、`factoryreset` 和 `userdata` 都是 `data` 的别名，实际清除范围取决于前面的 `wipe` 或 `format`。`wipe sdcard` 等同于 `wipe internal`。`wipe art`、`wipe dalvik-cache` 也可清除 Dalvik/ART 缓存。

`reboot` 的目标包括 `system`、`recovery`、`bootloader`、`fastboot`、`edl`、`poweroff`。`bootloader` 进入 Bootloader Fastboot，`fastboot` 进入用户空间 fastbootd，目标是否可用取决于设备。`download` 是 `bootloader` 的别名，`off` 是 `poweroff` 的别名。

## 脚本与诊断

- 安装、刷写、备份、还原、清除及本地更新会等待操作结果。脚本应检查退出状态，失败时读取错误输出。命令成功时可能没有文本输出。
- `sideload` 返回时只表示已受理接收请求，随后用 `adb sideload` 发送 ZIP。重启命令返回后，应等待设备重新连接，再检查启动目标。
- 在线更新显示「已是最新版本」或「已取消」时也会成功退出。需要确认更新是否生效时，重启后用 `about` 对比构建号。
- 看到服务连接失败时，先确认设备已进入 Skyward Recovery，且当前 USB 模式支持 ADB。遇到操作冲突时，等待当前任务完成，再重新发出命令。
- `adb shell skyward dev --help` 查看开发命令，`adb shell skyward dev <命令> --help` 查看参数。常用诊断包括 `dev info`、`dev bcb`、`dev lp`、`dev identify` 和 `dev kms`。
