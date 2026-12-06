# Raphael 双布局独立 WLAN

双布局构建使用内核内建 WLAN 驱动和 Recovery 自带的 `wpa_supplicant`。启动 WLAN 时，Recovery 直接只读挂载物理 `modem`，无线服务在私有挂载命名空间中看到由镜像提供的 `/vendor`。它不读已安装 ROM 的 WLAN 配置和程序，也不需要 ROM 提供固件挂载表。设备的 `persist` 只读使用；交给远端存储服务的是 RAM 中的副本。不包含设备的 WLAN MAC 或校准数据。

## 本地构建

`scripts/stage-raphael-radio.sh SOURCE_SNAPSHOT NEW_BUNDLE_DIRECTORY` 从本地提供的 ARM64 `vendor` 和 Recovery `system` 文件树提取运行时。源树须提供 `vendor/bin`、`vendor/lib64`、`vendor/etc/wifi/WCNSS_qcom_cfg.ini`、`vendor/etc/selinux/vndservice_contexts`、`vendor/firmware/ipa_*` 和 Recovery 的 `system/lib64`。脚本使用 `readelf` 遍历 ELF 依赖并生成 `SHA256SUMS`；所需的 `system/lib64` 文件沿用配套 Recovery 底包。将 `SKYWARD_RAPHAEL_RADIO_RUNTIME` 指向该目录，再执行现有 `scripts/build-raphael.sh --dual` 构建流程。第三方运行时未入库；对外分发前另行核实授权。

## 验收记录

test101：从手机 fastbootd 菜单选择「进入 Recovery」时，等待 fastbootd 停止并交还 USB，再显示 5 秒开机画面并在后台预热 WLAN。动态布局真机验证了无需重启内核即可返回：开机画面实测 5.07 秒，返回后多数连续帧间隔约 16.6 ms；无线预热约 11 秒，之后可扫描热点，普通 ADB 可用。若刚进入主界面就打开 WLAN，仍可能需要等待剩余的预热时间。证据见 `target/raphael-dual-test101/fastboot-return.log`。

test99：进入 Recovery 主界面时在后台预热独立 WLAN；开关只启停扫描和连接，关闭后保留已就绪的驱动。普通 USB ADB 和 sideload 等待传包不暂停 WLAN。执行刷机脚本、写入支持的镜像、恢复 System/EFS 或执行分区布局/容量变更前，由工作线程先释放无线资源；释放失败则不开始写入。安装和恢复收尾后恢复 WLAN 开关状态；原热点不会自动重连。布局或容量变更开始后保持暂停，等待重启。

test99 动态布局（OS4）以 `fastboot boot` 实测：主界面约在启动后 2.7 秒显示，无线后台预热耗时约 11 秒。关闭/开启 WLAN 时驱动保持就绪，开启后可扫描且普通 ADB 可用。本地安装和 USB sideload 分别运行了确认无线已暂停、但不写入物理分区的测试 ZIP，均成功；安装后 WLAN 扫描与普通 ADB 可用。证据见 `target/raphael-dual-test99/test99-recovery.log`。未覆盖原 Recovery，未实刷 ROM、未切换布局或清空 Data；标准布局待复测。

test88（2026-12-05）：以 `fastboot boot` 临时启动 64 MiB 镜像，在动态布局下先卸载 ROM 的 `vendor`、`system_root`、`odm`、`product`、`system_ext` 以及旧的 `/firmware` 挂载，再从 UI 开启 WLAN。日志显示固件就绪、`wlan0` 出现且 UI 扫描到 2.4/5 GHz。核验全局挂载表未重新挂载 ROM；无线服务私有 `/vendor` 是 tmpfs，程序链接指向 `/skyward/raphael-radio`，固件来自只读 `modem`。Wi-Fi 建立 CCMP 连接、取得 DHCP IPv4 和默认路由；从同网段主机传入 1 MiB 随机数据，设备计算的 SHA-256 与发送端一致。证据保存于 `target/raphael-probe/wlan-standalone-input/`，测试未写入 Recovery 或清除 Data。

test89：标准布局在设备和分区尺寸检查通过、且未检测到动态分区签名时，如果找不到有效的标准 ROM，就进入待装 ROM 状态。有效的旧系统仍可用于旧 MIUI 兼容；缺少它不阻止独立 WLAN。分区写入和切换的校验未放宽。

test89 标准布局（2026-12-05）：校验双布局 ZIP 内镜像的 SHA-256 后，使用从成品包提取的镜像执行 `fastboot boot`。启动日志确认为 `standard`；开启 WLAN 前卸载旧 `/firmware` 挂载，检查全局未挂载 ROM 的 `system_root`、`vendor` 等分区。无线服务私有 `/vendor` 是 tmpfs，程序来自 `/skyward/raphael-radio`，固件来自只读 `modem`。UI 扫描到热点，完成 CCMP 连接并获取 DHCP IPv4 和默认路由；通过 WLAN 从同网段主机传入 1 MiB 随机数据，收发两端 SHA-256 一致。证据见 `target/raphael-probe/wlan-standalone-input/test89-standard-*.log`。本次未刷写 Recovery、切换布局或清空 Data。

动态布局的完整实测记录属于 test88；test89 成品仍待在动态布局复验。这些测试验证 WLAN 不需要挂载 ROM，不等同于 Recovery 能处理任意损坏的 GPT 或 LP 元数据。

### 标准布局复测取证

1. 用 test89 临时进入 Recovery；不要再切换布局或刷 ROM。开启 WLAN 前执行下列前两条检查：布局应为 `standard`，挂载表不应出现安装在 `/system_root` 或 `/vendor` 的 ROM 分区。`/system` 是 Recovery 自带的运行环境，不需要卸载。
2. 在 WLAN 页面扫描并连接测试热点。完成后执行后两条检查：无线日志应出现 `standalone recovery` 和 `wlan0 ready`，`wlan0` 应获得 IPv4，默认路由应走 `wlan0`。如开启失败，仍保留这两份日志；没有无线日志说明尚未进入无线启动路径。
3. 在连接后用同网段主机传输一个测试文件并核对 SHA-256。能看见 SSID 或只拿到 IP，均不等同于传输验收通过。

```text
adb shell 'grep "Raphael layout" /skyward/run/recovery.log'
adb shell 'grep -E " /(system_root|vendor|firmware)(/| )" /proc/self/mountinfo'
adb shell 'cat /skyward/run/raphael-radio.log'
adb shell 'ifconfig wlan0; cat /proc/net/route'
```
