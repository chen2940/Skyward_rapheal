# Raphael Recovery OTA

静态分区和 retrofit 动态分区使用同一份 Recovery 镜像。OTA 只更新单槽 `recovery`，不改布局或 Data。

在「设置 → Skyward 更新 → 更新通道」切换。默认使用正式通道，切换后可重新检查更新。

| 通道 | GitHub Release | 标签 | ZIP 资产 |
| --- | --- | --- | --- |
| 正式 | Latest 正式发布 | `v<上游版本>.raphael.r<版本号>` | `skyward-raphael-r<版本号>-b<构建号>.zip` |
| 测试 | 公开预发布 | `v<上游版本>.raphael.test<构建号>` | `skyward-raphael-test<构建号>.zip` |

- 测试通道选择构建号最高的匹配预发布。两个通道共用一套递增构建号，OTA 只接受高于当前运行版本的构建。测试版切回正式通道后，要等正式构建号超过当前版本才可通过 OTA 安装。
- 测试构建号必须高于检出源码中的正式基线 `devices/local/raphael-ota-build`。正式发布前需更新此基线，构建号应高于已经公开发布的测试和正式版本。公开构建号不可重用。
- ZIP 内仅包含单份 64 MiB 的 `recovery.img`。客户端校验 GitHub 提供的 ZIP SHA-256 和镜像内构建号，并检查机型与分区布局。
- [构建工作流](../.github/workflows/raphael-dynamic.yml)按标签生成产物。验收后，将对应 ZIP 和校验清单上传到匹配的 GitHub Release。草稿和工作流产物不会进入 OTA。
