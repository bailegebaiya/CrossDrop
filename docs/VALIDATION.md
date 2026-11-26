# 验证记录

## v0.1.2（2026-11-27）

- 前端生产构建、Rust 格式及 Clippy 检查通过。
- Rust 全量测试 20 项通过，包括历史发送与接收记录的路径解析、文件移除、拒绝链接、空文件夹，以及真实 mDNS 关闭、重启保留状态和重新开启。
- macOS 通用 DMG 已构建。桌面实测发现开关关闭、重启后仍关闭、再次开启。用旧版发送记录定位原件时，访达选中了文件，直接打开操作启动了系统默认阅读器。
- 新图标已生成 macOS ICNS、Windows ICO 和界面 PNG。Windows x64 和 ARM64 安装包由 GitHub Actions 构建，Windows 原生打开与定位操作仍待实机验证。

## v0.1.1（2026-11-27）

- 前端类型检查、生产打包、Rust 格式检查与 Clippy 均通过。
- Rust 全量测试 15 项通过，包括真实本机 TLS、多播发现、暂停续传，以及最终确认丢失后接收端保持完成状态。
- macOS 通用 DMG 已生成，磁盘映像校验和本地签名校验均通过，二进制包含 `arm64` 与 `x86_64` 两个架构。Apple 芯片 Mac 实际启动并核对简体中文菜单和原生文件夹选择器。
- Windows 首次安装和 Mac 与 Windows 双机互传仍待实机验收。

## v0.1.0（2026-11-26）

日期：2026-11-26（Asia/Shanghai）。本机为 macOS Apple Silicon / aarch64；Rust 1.100.0、Node 24.22.3、pnpm 11.25.0。结论仅适用于下列实际执行范围。

## 自动化测试

`cargo test --manifest-path src-tauri/Cargo.toml -- --include-ignored`：**14 通过、0 失败**，包含需要真实多播接口的 mDNS 测试。默认 `pnpm test` 为 13 通过、1 忽略；被忽略的是环境相关的 mDNS 检查，可显式运行。

| 测试 | 实际验证 |
| --- | --- |
| portable_paths | 路径穿越、绝对路径、反斜杠、Windows 保留名、非兼容字符拒绝；中文路径接受 |
| duplicate_paths | 大小写别名冲突拒绝 |
| unicode_aliases_rejected | Unicode NFC/NFD 等价文件名冲突拒绝 |
| parent_conflict | 文件与父目录冲突拒绝 |
| hash_stream | 固定缓冲读取的 BLAKE3 结果正确 |
| sqlite_round_trip | SQLite 任务写入、读取 |
| authentication_is_bound_to_both_devices | 签名不能转用到另一个目标设备 |
| oversized_frame_rejected_before_allocation | 超限帧在分配消息体前拒绝 |
| wrong_tls_certificate_rejected | 不匹配信任证书的真实 TLS 连接失败，不产生完成目录 |
| untrusted_and_changed_identity_rejected | 未信任发送者及发现身份变化拒绝 |
| tls_folder_bidirectional_and_idempotent_finish | 环回 TCP/TLS 文件夹往返、中文名、空目录、空文件、跨块二进制文件、最终确认丢失后的重复完成 |
| partial_resume_and_corruption_recovery | 从已有部分文件继续；损坏部分文件校验失败、清空后重新续传成功 |
| pause_and_restart_resume_from_durable_offset | 16 MiB 文件实际传入至少一块后暂停；重新创建引擎、加载同一身份/SQLite/发送计划后继续，最终散列一致 |
| live_mdns_two_instances | 两个真实 mDNS daemon 互相发现，广播重建的证书指纹与本机身份一致 |

暂停恢复测试会重新创建应用引擎与存储，并使用磁盘保留状态；不是杀死 OS 进程或突然断电测试。网络传输测试是同一 Mac 上的两个独立引擎，经真实环回 TCP/TLS 连接，不是两台物理电脑。

## 构建与静态检查

- `pnpm install --frozen-lockfile`：通过。
- `pnpm build`：TypeScript 类型检查和 Vite 生产打包通过。
- `cargo fmt -- --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过，无警告。
- `pnpm tauri build --bundles app,dmg`：macOS ARM64 release 构建成功，生成 `.app` 与 `.dmg`。
- macOS 包使用本地 ad-hoc 签名，没有 Developer ID 或 Apple 公证。`codesign --verify --deep --strict` 与 DMG `hdiutil verify` 均通过；最终交付目录中的应用重新启动成功。
- Windows x64 / ARM64、macOS Intel / Universal：本轮未构建；已提供构建说明。GitHub Actions 流程文件已提供，但未提交或运行远端流程。

## 桌面界面实测

本机打开打包的 CrossDrop.app，确认界面已连接 Rust 服务、显示本机在线且没有发现启动错误。实际操作系统文件选择器选择 README.md，界面显示「已选择 1 个项目」及文件名；移除项目成功；设备与安全页面显示完整指纹、实际 Downloads/CrossDrop 位置和信任说明。

没有真实第二台已配对桌面设备，因此没有将界面中的发送/接收按钮端到端双机验收记为通过。真实系统拖拽、文件夹选择器、信任弹窗操作、深色模式、辅助功能和高 DPI/多窗口兼容性未逐项实测。

## 后续实机验收

- Mac ↔ Windows 双机发现、互信、发送、接收，尤其 Windows 防火墙/WebView2/目录权限。
- 安装包签名、公证、系统首次启动和本地网络授权。
- 大于 4 GB 文件、超大目录、磁盘不足、进程强制退出、断电、睡眠唤醒、断网重连、网卡切换。
- 高并发、传输速度、内存、CPU、长时间后台运行。
- macOS Intel、Windows ARM64、不同文件系统与特殊 Unicode 文件名。

原方案中的性能指标仍是目标，未由这些测试证明。剪贴板、托盘、右键发送和同步未实现，扩展入口见 ARCHITECTURE.md。
