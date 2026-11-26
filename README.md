# CrossDrop

macOS / Windows 局域网桌面文件传输 V1。Tauri 2 + React + TypeScript + Rust，无账号、无云服务器。

## 下载安装

从 [GitHub Releases](https://github.com/bailegebaiya/CrossDrop/releases) 选择 macOS 通用 DMG 或 Windows x64 / ARM64 安装程序。首次使用请按下方步骤核对指纹并互相信任。

## 从源码运行

需要 Node.js 24 LTS、pnpm 11.25、Rust stable（本轮验证 1.100），以及系统编译工具。macOS 安装 Xcode Command Line Tools（`xcode-select --install`）；Windows 安装 Visual Studio 2022 Build Tools 的「使用 C++ 的桌面开发」、Windows SDK 和 WebView2 Runtime。请使用常规 Node 安装，不要使用其他应用内部带签名加载限制的 Node。

```sh
pnpm install --frozen-lockfile
pnpm tauri dev
```

只看界面：`pnpm dev`。浏览器模式不提供设备发现或传输，页面会明确提示。

## 两台电脑如何传输

1. 两台电脑运行桌面版，处于可互通的同一局域网；允许 CrossDrop 的本地网络权限、防火墙入站访问。应用广播 UDP 5353，并在一个动态 TCP 端口监听 TLS。公司网络、访客 Wi-Fi、AP 隔离可能阻止发现或连接。
2. 在「设备与安全」查看本机完整指纹。在另一台电脑的附近设备列表点击「核对并信任」，通过当面或可信渠道比较完整指纹。
3. **双方都要信任对方**。信任代表允许该设备自动向本机发送文件；V1 没有每次接收确认弹窗。可在「设备与安全」撤销信任。撤销会阻止后续新连接，现有连接需手动暂停。
4. 选择接收设备，拖入文件/文件夹，或通过按钮选择，然后发送。支持多个文件和文件夹、嵌套与空目录、空文件。
5. 可在任一端暂停。继续操作在**发送端**完成；断网恢复或应用重启后，也在发送端历史中点击继续。原文件必须仍在原位置且内容不变。
6. 接收位置为用户 Downloads/CrossDrop；没有 Downloads 时使用应用数据目录下的 CrossDrop。每个传输以 UUID 独立建目录，不覆盖已有同名文件。完整校验前的文件位于 `.partial-<UUID>` 隐藏目录。
7. 在「最近传输」或「传输记录」找到已完成的任务。点击「直接打开」使用系统的默认应用，点击「打开文件位置」在访达或文件资源管理器中定位。批量传输可先选具体项目。发送记录指向本机原件，接收记录指向本机收到的副本。

「附近设备」右上角可关闭设备发现。关闭后，本机停止搜索和广播，列表清空，已在进行的传输继续。应用会记住开关状态。该开关控制自动发现，设备信任和传输记录仍会保留。

## 构建安装包

```sh
# 当前本机平台
pnpm tauri build
# macOS（需在 Mac 上构建）
pnpm tauri build --bundles app,dmg
# Windows（需在 Windows 上构建）
pnpm tauri build --bundles nsis
```

原生构建产物位于 `src-tauri/target/release/bundle/`。指定 `--target` 时，产物位于 `src-tauri/target/<target>/release/bundle/`。

- macOS 通用包需要 `aarch64-apple-darwin` 和 `x86_64-apple-darwin` 两个 Rust 目标。使用 `pnpm tauri build --target universal-apple-darwin --bundles app,dmg`。
- Windows ARM64 需要对应 Rust target 和 MSVC ARM64 工具链。使用 `pnpm tauri build --target aarch64-pc-windows-msvc --bundles nsis`。Windows 安装向导为简体中文。

GitHub Actions 会构建并检查 macOS 通用包、Windows x64 和 Windows ARM64 安装包。`v<版本号>` 标签须与应用版本一致，三个包齐备后才发布 Release 和 SHA-256 校验文件。Mac 使用本地签名，尚未公证。Windows 安装包尚未签名，具体实测范围见 [验证记录](docs/VALIDATION.md)。

## 测试

```sh
pnpm build
pnpm test
# 需要可用的局域网多播接口，默认测试不会运行此项
cargo test --manifest-path src-tauri/Cargo.toml live_mdns_two_instances -- --ignored --nocapture
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

测试使用真实环回 TCP/TLS、临时目录与 SQLite；不依赖模拟成功返回。覆盖路径穿越/Windows 保留名/大小写冲突、流式散列、SQLite、TLS 文件夹往返、空文件和目录、丢失完成确认后的重试、部分文件续传、损坏分块重传、未信任设备、身份变化、签名绑定双方身份、超大消息拒绝、暂停后的持久化恢复。详见 [验证记录](docs/VALIDATION.md)。

## 已实现

- mDNS 自动发现和离线移除；设备身份与 TLS 证书持久化。
- TLS 加密；发送端验证已信任证书和主机名；接收端通过随机挑战与 Ed25519 签名验证已信任发送方。挑战绑定客户端、服务端身份，防止跨设备签名转用。
- 人工核对 BLAKE3 身份指纹、双向信任、撤销信任。
- 双向批量文件与文件夹传输、系统拖入路径、文件/文件夹选择器。
- 256 KiB 分块、固定大小文件读写缓冲，不将整个文件读入内存。
- 每块确认与落盘、进度/采样速度、暂停/继续、断线/重启后手动续传。
- 每文件 BLAKE3 完整性验证、暂存后整体移入完成目录。
- SQLite 信任与任务记录；深浅色极简界面；最近 200 条任务在界面显示。

## V1 边界

- 这是可运行的开发版。跨 macOS/Windows 的真实双机网络、Windows 安装、真实系统拖拽与权限弹窗、大于 4 GB 文件、磁盘满、睡眠唤醒与持续运行仍需实机验收。
- 暂无单次接收审批、自动重连、取消/删除任务、接收目录设置、配额或空闲部分文件自动清理。失败任务保留数据供继续，可退出应用后按 UUID 手动清理 `.partial-*` 和相应计划文件。历史不是无限分页列表。
- 文件在准备阶段先扫描并散列，因此点击发送后大型目录会显示「正在读取并校验文件」；该阶段暂不支持暂停。文件数量上限 100,000，控制消息上限 16 MiB；文件数据本身没有固定大小上限。
- 已信任设备可自动写入接收目录。mDNS 是不可信广播，**必须核对完整指纹**。密钥存储在用户应用数据目录，macOS 目录权限 0700；未接入 Keychain/Windows Credential Manager。不能防护已被攻陷的本机账户。
- 不跟随符号链接，不传输权限、扩展属性、资源叉、硬链接关系或稀疏布局；不支持根磁盘、非 UTF-8 路径、Windows 保留名和不兼容路径字符。大小写与 Unicode 规范形式冲突会拒绝，不会静默覆盖。少数平台特有文件名规则仍需实测。
- V1 每块串行确认并同步落盘，使用 Base64 JSON 帧，优先可恢复性和可审查性；性能未调优，不承诺前期方案中的 80–110 MB/s、20 MB 安装包或 100 MB 内存目标。
- 只监听 IPv4，局域网直传；没有公网中继、NAT 穿透或 IPv6 专用网络支持。

## 源码结构与后续扩展

- `src/main.tsx`：界面、选择器、原生拖放、任务控制。
- `src-tauri/src/main.rs`：Tauri 生命周期和命令适配层。
- `engine.rs`：TLS、设备验证、发送和接收状态机、可恢复计划。
- `discovery.rs`：mDNS 广播、浏览与发现开关。
- `job_files.rs`：从已完成任务中查找可打开的本机项目。
- `model.rs`：协议消息、清单和路径验证。
- `storage.rs`：SQLite、文件扫描、流式散列与路径检查。
- [协议与扩展设计](docs/ARCHITECTURE.md)：协议、持久化、安全约束，以及剪贴板、托盘、右键发送扩展位置。

开发参考：[Tauri 2 文档](https://v2.tauri.app/)、[Tauri 原生拖放 API](https://v2.tauri.app/reference/javascript/api/namespacewindow/)、[rustls](https://docs.rs/rustls/)、[mdns-sd](https://docs.rs/mdns-sd/)。
