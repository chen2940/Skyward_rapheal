# Skyward Raphael OTA 发布规范

本规范只适用于 Redmi K20 Pro (`raphael`) 的 **Skyward Recovery 自身更新**，不适用于 Android ROM OTA。双布局镜像兼容静态分区与 retrofit 动态分区；OTA 只写单槽 `recovery`，不切换布局、不清除 Data，也不写 `boot` 或动态分区后端。

## 版本和资产

| 项目 | 约定 |
| --- | --- |
| 正式 OTA 标签 | `v<上游版本>.raphael.r<正整数>`。旧版 R6/R7 不接受带点的修订号。 |
| R7.1 的兼容映射 | GitHub 标签 `v0.5.2.raphael.r71`；Release 标题和镜像内版本为 `0.5.2.raphael.r7.1`（标题可带 `v`）。新版按 `r7 < r7.1 < r8` 比较；这一映射只适用于上述完整版本，并不是后续补丁的通用编号规则。 |
| 双布局正式 OTA 包 | `skyward-<完整标签>-raphael-dual-ota.zip`。R6/R7 用 `-raphael-dual-` 匹配；不能只上传 `skyward-<标签>-raphael.zip`。新客户端也识别短包名，但正式发布只需要一个兼容包。 |
| 测试包 | `0.5.2.raphael.test184` 这类版本用于本地或预发布测试，不设置为正式 `Latest`。 |
| ZIP 内容 | 恰好一个 `.img`，无目录、脚本或校验清单；Raphael 镜像大小为 64 MiB。`SHA256SUMS` 单独上传，记录发行 ZIP 的 SHA-256。 |

`dual-ota` 表示 OTA 资产匹配规则，不是新的内核变体，也不意味着另发 `dual-helium` 镜像。双布局 OTA 不能使用仅动态的 `raphael-dynamic` 包冒充。

## 构建与发布

1. 从要发布的 Git 提交构建。按 [Raphael 构建说明](raphael-development.md) 准备本地打包依赖；使用 `SKYWARD_RAPHAEL_BUILD=r71`、`scripts/build-raphael.sh --dual` 和 `scripts/package-raphael-dynamic.sh --dual` 构建 R7.1。
2. 检查输出 `VERSION`、镜像哈希和 ZIP 完整性。确认 ZIP 中的镜像与原始 `recovery.img` 哈希相同，并核对镜像配置为 `raphael`、非 A/B、`raphael_retrofit = true` 且 `raphael_dual_layout = true`。
3. 建立 GitHub Release 草稿，绑定对应提交。上传兼容 ZIP 与单独的 `SHA256SUMS`。用 GitHub Release API 核对 ZIP 的文件名、字节数和 `digest`；客户端实际使用资产的 `digest` 字段，而不是 `SHA256SUMS` 文件。
4. 发布为正式 Latest 后，从公开 `/releases/latest` 再检查一次标签和资产。模拟 R6/R7 的整数字段解析及 `skyward-<标签>-raphael-dual-` 匹配，确认升级入口可见；再用新版测试 `r7.1` 不会重复提示本版本、`r8` 能被判定为后续版本。
5. 真机验收至少包含从 R6 或 R7 在线下载、校验、刷入、重启 Recovery、核对新版本。在静态和动态布局各验证一次，确认布局与 Data 未被修改。未跑真机就标注为未验证，不把接口和本地验包视作真机验收。

## 用户更新与故障处理

- 在 Skyward 中打开「设置 → Skyward 更新」，选择下载并等待校验，确认写入后直接重启到 Recovery。写入期间不要断电。
- **显示新版本但没有本机的安装包**：先检查 Release 标签和资产名，不要重发 ROM 或让用户重新分区。R7 的兼容修复只增补同一 ZIP 的 `-raphael-dual-ota.zip` 资产，不替换原资产或移动标签。R6 可在新 Release 发布后直接更新到 R7.1，无需先刷 R7。
- **下载校验失败或机型不匹配**：核对 GitHub 资产 `digest`、64 MiB 镜像和双布局配置；校验失败不得写入。不要通过改包名把其他布局或机型的镜像强行加入 OTA。
- **在线更新不可用**：手动下载 Release ZIP，校验 `SHA256SUMS` 后解出 `.img`。在 Skyward 中手动刷入 `recovery`，或在已解锁设备的 Bootloader Fastboot 中只写 `recovery`，随后直接进入 Recovery。不要把 ZIP 当作 ROM 刷机包，也不要刷入 `boot`。
