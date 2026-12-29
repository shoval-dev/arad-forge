# AradForge · 阿拉德锻炉

DNF 的本地 PVF / NPK 工作台，支持脚本编辑、游戏数据可视化和 AI 协助。

[AI 协助](#ai-协助) · [功能展示](#功能展示) · [快速开始](#快速开始) · [从源码构建](#从源码构建)

[![格挡技能脚本，文件树、标签释义和自定义书签同屏显示](docs/screenshots/showcase-bookmarks.png)](docs/screenshots/showcase-bookmarks.png)

- **PVF 编辑**　搜索文件、正文和标签，沿大纲或引用跳转。内置 5,604 条标签注释，支持自定义书签、译名、备注及 JSON 导入导出。批量改动可预检和对比，支持撤销、恢复草稿、校验另存。
- **游戏数据**　浏览 NPC 商店、商城、世界掉落、物品图鉴、NPC 图鉴、技能树和任务链。可编辑的字段能在表单里直接修改。
- **地图与媒体**　挂载 NPK 查看地图的基础层、扩展层、背景和对象。预览 ANI 和 IMG、导出 PNG，在 Windows 和 Linux 上试听 WAV 和 Ogg/Vorbis。
- **命令行**　用 CLI 查询、校验和编辑封包，用 JSONL 在同一会话批量操作。

## AI 协助

点桌面右下角的 **AI 协助**，可复制适用于改包、校订书签、翻译游戏名称和审阅改动的提示词，并带上当前脚本位置和选区。要接入 AI 客户端，可从同一面板复制本机 HTTP / Stdio MCP 配置或导出 `SKILL.md`。

接入后，AI 可以查当前封包、追踪引用、校订标签和译名，也可以先预检再修改可写条目。在右侧 **历史 → 仅 AI** 查看改动，需要时可撤回，确认后再另存 PVF。

[桌面 AI 协助](docs/user-guide.md#ai-协助与本地记录) · [MCP 与 JSONL](docs/automation.md)

## 功能展示

| 极昼 | 雾隐之地：雾之幕 |
| --- | --- |
| [![极昼的窗景、飞艇、地砖和怪物摆放](docs/screenshots/showcase-tile-whitenight.png)](docs/screenshots/showcase-tile-whitenight.png) | [![雾之幕的基础瓦片、扩展层、熔岩远景和首领](docs/screenshots/showcase-tile-asrahan.png)](docs/screenshots/showcase-tile-asrahan.png) |

| NPC 商店 | 技能树 |
| --- | --- |
| [![带物品词典和拖放货架的 NPC 商店](docs/screenshots/showcase-npc-shop.png)](docs/screenshots/showcase-npc-shop.png) | [![狂战士的技能树、前置连线和学习条件](docs/screenshots/showcase-skill-tree.png)](docs/screenshots/showcase-skill-tree.png) |

| 任务链 | NPK 帧预览 |
| --- | --- |
| [![任务的后续关系、完成条件和奖励](docs/screenshots/showcase-quest-chain.png)](docs/screenshots/showcase-quest-chain.png) | [![角色装扮的逐帧预览、循环播放和 PNG 导出](docs/screenshots/showcase-npk-frames.png)](docs/screenshots/showcase-npk-frames.png) |

[脚本大纲](docs/screenshots/showcase-script-editor.png) · [标签跳转](docs/screenshots/showcase-tag-picker.png) · [2024 版任务页](docs/screenshots/showcase-modern-quest.png)

## 快速开始

从 [Releases](https://github.com/shoval-dev/arad-forge/releases) 下载对应系统的 x64 发行包。Windows 解压后运行 `arad-forge.exe`。Linux 解包后运行 `./arad-forge`：Ubuntu、Debian 等 glibc 发行版选择 `linux-x64`，Alpine 选择动态链接的 `linux-x64-musl`。[查看 Linux 运行依赖](docs/release.md#linux-运行环境)。

按 `Ctrl+O` 打开 PVF 或 NPK，按 `Ctrl+P` 找文件。改完按 `Ctrl+S` 应用修改，按 `Ctrl+Shift+S` 另存副本。命令行可用 `arad-forge status Script.pvf --json` 查封包能力，或用 `arad-forge verify Script.pvf --json` 校验。

[首次编辑与另存](docs/user-guide.md#应用与另存) · [生成练习封包](docs/pvf-recovery.md#从零建立并运行实验)

## 从源码构建

Windows 使用支持 Rust 2024 的稳定版 MSVC 工具链、Visual Studio Build Tools 的「使用 C++ 的桌面开发」和 Windows SDK。

```powershell
cargo build --release --locked
.\target\release\arad-forge.exe
```

只需要 CLI 和 Stdio MCP 时，构建加 `--no-default-features`。

### Linux

需要 Rust 1.97 或更新版本。安装编译依赖后构建：

```bash
# Arch
sudo pacman -S --needed base-devel pkgconf fontconfig wayland libxkbcommon alsa-lib
# Debian / Ubuntu
sudo apt install build-essential pkg-config libfontconfig-dev libwayland-dev libxkbcommon-dev libasound2-dev

cargo build --release --locked
./target/release/arad-forge
```

试听使用 ALSA 默认设备。Arch 上使用 PipeWire 时需安装 `pipewire-alsa`，使用 PulseAudio 时需安装 `pulseaudio-alsa`。

已知限制：暂不支持把条目拖出到其他程序；原生 Wayland 下暂不支持把文件拖入窗口。

## 文档

- [用户指南](docs/user-guide.md) · [快捷键](docs/user-guide.md#快捷键) · [PVF / NPK 兼容性](docs/compatibility.md)
- [NPK 媒体](docs/npk-media.md) · [脚本声音](docs/sound-tags.md) · [性能复测](docs/performance.md)
- [贡献指南](CONTRIBUTING.md) · [行为准则](CODE_OF_CONDUCT.md) · [架构](docs/architecture.md) · [发布检查](docs/release.md)

## 许可证

原创源码采用 [GPL-3.0-only](LICENSE)，依赖沿用各自许可证。截图中的游戏素材归各自权利人。

感谢 pvfUtility-WE 作者拾君对移植工作的支持。
