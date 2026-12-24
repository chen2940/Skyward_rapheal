# Skyward Recovery for Redmi K20 Pro

[English](README.md) | 简体中文

这是 [Skyward Recovery](https://github.com/kirklin/skyward) 的 Redmi K20 Pro（`raphael`）适配版。Skyward 使用 Rust 编写。**同一个镜像**自动识别原厂静态分区和 retrofit 动态分区，安装或更新 Recovery 不需要转换分区布局。

**[前往 GitHub Releases 下载](https://github.com/chen2940/Skyward_raphael/releases)** · [使用指南](docs/raphael.md) · [CLI 手册](docs/cli.zh-CN.md) · [构建与发布](docs/build.md)

![Skyward Recovery](assets/hero.jpg)

## 安装与更新

1. 确认机型代号为 `raphael`，解锁 Bootloader，并将重要数据备份到手机之外。从本仓库下载，使用测试版前请阅读相应的发布说明。
2. 用发布页提供的 `SHA256SUMS` 校验 ZIP，解出其中的 `.img`。进入 Bootloader Fastboot，将镜像刷入 `recovery`（将命令中的 `recovery.img` 替换为实际文件名）：

   ```sh
   fastboot flash recovery recovery.img
   ```

3. 刷完直接进入 Recovery，确认版本。不要刷入 `boot`，也不要把下载的 ZIP 当成 ROM 刷机包。

支持在线更新的 Raphael 版本可通过 **设置 → Skyward 更新** 直接升级。若未显示更新，请按上面的步骤手动安装。更新只写 `recovery`，不会清除 Data 或修改布局。

## 主要功能

- 使用现有锁屏凭据解密 Data，支持文件管理、备份与恢复（备份集合与单分区镜像分栏管理）、ADB 和 MTP。
- 支持内部存储 / OTG 安装 ROM、脚本 ZIP、镜像及 ADB Sideload，可在 **设置 → 安全 → 安装设置** 中按需调整校验与低电量安装选项。
- 支持分区挂载、按布局提供的分区工具、WLAN、Recovery 在线更新及可选 AERA 插件（**设置 → 安全 → AERA 插件**）。
- 支持切换已配置的系统引导，以及统一的 Magisk / KernelSU（含 Next、SukiSU）Root 管理（模块管理、引导探测及带回读校验的 Magisk Boot 修补与回滚）。
- 文件管理支持排序和新建文件夹，局域网传输支持手机浏览器。时钟包含秒表、倒计时和全局完成提醒。操作路径见[使用指南](docs/raphael.md)。

解密和刷机兼容性因 ROM 及分区布局而异。布局转换、扩容和恢复容量是独立操作，可能清除 Data 或导致系统无法启动；操作前请将备份保存到电脑或 U 盘。

## 项目与反馈

本仓库仅构建和发布适用于 Raphael 单槽布局的 Recovery。反馈问题时，请带上 Skyward 构建版本、ROM 版本、当前分区布局和已脱敏日志。

本项目采用 [AGPL-3.0-or-later](LICENSE) 许可证。
