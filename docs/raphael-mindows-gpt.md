# Raphael：Mindows 分区后的扩容预检

记录日期：2026-12-09。用户报告安装 Mindows、从 Android `userdata` 划出约 128 GB 后，Skyward 的扩容入口触发预警。128 GB 只是本次案例，不是兼容逻辑的固定参数。尚未取得该设备的 GPT 或预检报错原文，未修改分区。

## 已确认

- [`raphael_gpt.rs`](../crates/skyward/src/raphael_gpt.rs) 从 GPT 读取并保留 `userdata` 的实际结束扇区。仅缩短 `userdata` 尾部不一定会触发预检；扩容后的 Data 仍须至少保留 8 GiB。
- 原厂 SYSTEM 布局的共用预检当前要求 `sda` 的第 32 号条目为空，因为 SYSTEM 扩容会用这个位置存放 `userdata`。如果 Windows 或 EFI 占了该条目，预检连 CUST 操作也会挡住。这是待核对的假设，不是对该设备的结论。
- 现有扩容仍会清空 Android Data。即使能保留 Windows 分区，也不代表 Android Data 可以无损扩容。

## 下一步

收集 Mindows 安装后的 `sda`、`sde` GPT 分区清单（编号、名称和起止扇区），以及 `kernel.log` 中 `Raphael GPT capacity options unavailable` 的完整错误。先区分第 32 号条目冲突、分区几何结构变化和 GPT 校验失败。

兼容设计应先拆分 CUST 与 SYSTEM 的预检。CUST 不需要迁移 `userdata` 的编号，但规划器也必须停止无条件清除第 32 号条目。SYSTEM 如需改用其他条目，应先验证 Android 和 Recovery 都能识别迁移后的 `userdata`。所有非目标条目（含 Windows 和 EFI）的编号、GUID、属性和起止扇区均应保持不变；不按 Windows 容量选择布局，也不提供 Windows 分区还原操作。

## 同次记录：AERA SysInfo 中的 TWRP 字样

离线核对本地 `target/raphael-dual-r6/recovery.img`：其 `prop.default` 仍有 `ro.build.display.id=twrp_raphael-eng …`，以及多个带 `twrp_raphael` 的产品名和 fingerprint。Skyward 的 Recovery 程序与界面是独立实现，但该 r6 镜像仍借用了 Helium Studio 的 TWRP 衍生底包；这些属性来自打包底包，不能用来给 Skyward 本体定性。

[AERA SysInfo 0.1.3](https://github.com/AERA-Plugins/sysinfo/blob/v0.1.3/source/main.c) 会在「全部 Android 属性」中展示原值，并可能用 `ro.build.display.id` 作为「Installed ROM」的回退。插件另将 `ro.twrp.version` 用作「AERA build」的候选字段，但在本地 r6 镜像的 `prop.default` 中未找到这个键，尚不能据此判断实机是否设置了该属性。修正时应区分 Skyward 的显示版本、当前安装的 ROM 与底包的兼容属性，不要在宿主全局过滤或改写真实属性，也不要把清理显示名等同于替换底包。
