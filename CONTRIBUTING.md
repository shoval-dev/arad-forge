# 参与 AradForge 开发

欢迎提交问题报告、兼容性反馈、文档改进和代码。报告问题时，请提供程序版本、最小复现步骤、预期和实际结果。交流时遵守 [行为准则](CODE_OF_CONDUCT.md)。代码入口见 [架构与关键路径](docs/architecture.md)，提交约定见 [AGENTS.md](AGENTS.md)。以下命令在仓库根目录的 PowerShell 中执行。

## Windows 准备

- 安装 Git、Python 3（用于隐私检查和合成样本实验）和 Visual Studio Build Tools，选择“使用 C++ 的桌面开发”，包含 MSVC 与 Windows SDK。[build.rs](build.rs) 在 Windows 上编译图标资源，关闭 GUI 也需要资源编译器。
- 用 rustup 安装支持 Rust 2024 的稳定版 MSVC 工具链，并执行 `rustup component add --toolchain stable rustfmt clippy`。若找不到 `link.exe` 或 `rc.exe`，先检查上述组件，再用 Developer PowerShell 重试。
- [Cargo.toml](Cargo.toml) 默认启用 `gui`（CPUI）。`--no-default-features` 保留库、CLI 和 MCP，用来发现无界面路径误引入的 GUI 依赖。常规回归不需要游戏客户端。

## 按改动选测试

先用最小用例复现，再跑相关模块。集成测试由 [tests/integration/main.rs](tests/integration/main.rs) 汇总，目标名是 `integration`，不是各文件名。新增模块要在这里登记；仅 GUI 用例加 `#[cfg(feature = "gui")]`。

```powershell
cargo test --locked --no-default-features --lib transaction_tests
cargo test --locked --no-default-features --test integration 'archive::'
cargo test --locked --test integration 'ui_offscreen::'
```

下表每个筛选词可单独替换上例中的 `archive::`。GUI 相关测试保留默认特性；遇到 0 条匹配，用 `cargo test --locked --test integration -- --list` 核对名称和配置。

| 改动 | 优先筛选 | 至少检查 |
| --- | --- | --- |
| 封包、编译、编码 | `archive::`、`catalog::`、`deferred::` | 未改字节、混合编码、另存重开、校验失败保留原目标 |
| 编辑器、会话、历史 | `script::`、`service::` | 多字节位置、过期草稿、撤回重做与分支 |
| CLI、JSONL、MCP | `cli::`、`stream::`、`mcp::`、`interfaces::` | 输出协议、批次失败不发布、已有目标不覆盖 |
| 游戏数据、媒体 | `game_data::`、`cash_shop::`、`media::`、`media_audio::`、`sound::` | 引用解析、越界输入、编辑后刷新 |
| 桌面交互 | `ui_offscreen::`、`editor_hover::`、`ui_window_interactions::` | 切包、非活动标签草稿、焦点与窄窗口 |

优先复用 [合成夹具](tests/integration/fixtures.rs) 和临时目录。改写入逻辑时，检查预检失败是否留下部分修改、发布失败是否影响已有目标；成功时重开副本核对条目。离屏测试不能替代系统对话框、真实拖放或音频设备验证。

## 提交前检查

所有检查都在本地执行。默认构建和无 GUI 构建会编译不同的分支，不能用其中一组替代另一组。格式检查不必按特性重复。隐私检查在每组改动暂存后执行。以下命令建议在新的 PowerShell 会话中逐项执行；若任一命令退出码非零，先修复再继续。

```powershell
$env:RUSTUP_TOOLCHAIN = 'stable'
$env:RUSTDOCFLAGS = '-D warnings'

cargo fmt --all
cargo fmt --all -- --check

cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo doc --locked --no-deps --document-private-items

cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo test --locked --no-default-features
cargo doc --locked --no-deps --document-private-items --no-default-features
```

改 Rust 时，定向测试不能替代两套检查。逐项确认成功，失败先修复；[rustfmt.toml](rustfmt.toml) 指定 Unix 换行，不能把格式失败当作换行警告忽略。若格式化会改到他人的在途工作，先隔离自己的改动再检查。

`--document-private-items` 让内部实现模块也参与文档检查。需要把程序交给他人测试时，按[本地构建与交付检查](docs/release.md)准备独立副本。

### 按需运行 Windows CI

提交到 `main` 的 PR 仍须通过 **Rust Clippy (Windows x64)**。创建 PR、推送新提交和合并到 `main` 不会自动运行 Windows CI。

1. 先创建草稿 PR。准备合并时，在 PR 页面点击 **Ready for review**，触发格式检查、全特性和无 GUI 两套 Clippy 检查。检查对象是 PR 与 `main` 的模拟合并结果。
2. 在 PR 的 **Checks** 中查看结果。如果 PR 已经处于待审状态，或上次检查后又有新提交，先点 **Convert to draft**，再点 **Ready for review** 检查最新提交。

只想单独检查某个分支时，可在 **Actions → Windows CI → Run workflow** 选择分支并运行。这种手动运行不计入 PR 的必需检查。需要下载 Windows 或 Linux 验证包时，请改用 [GUI Release](docs/release.md#构建与验收)。

## 真实样本与隐私

- 只在本机使用有权访问的样本。原包和清单放仓库外，输出另选空目录。`ARAD_FORGE_TEST_CORPUS` 指向私有 JSON 清单；键名和定向命令见[本地真实样本回归](docs/user-guide.md#本地真实样本回归)。其他忽略用例先看各自的 `#[ignore]` 说明，不要一次运行全部，部分会访问设备或写截图。
- 需要持久化配置的测试，用临时目录隔离子进程的 `APPDATA`，不要在并行测试中改全局环境。配置、真实样本、输出包、日志、截图、MCP 会话轨迹和编辑计划保存在仓库外或已忽略的本地目录。公开复现使用合成夹具和脱敏摘要。README 截图复现方式见[发布指南](docs/release.md#更新文档截图)。
- [隐私脚本](tools/check_privacy.py) 不加参数时（`python tools/check_privacy.py`）检查跟踪文件及未被忽略的新文件；`--staged` 检查整个索引快照，而不只是变更行。两种模式都跳过扫描器本身，不能替代人工审查。逐个审查文件和提交信息，移除姓名、账号、邮箱、绝对路径、凭据、私有产物位置和可识别的客户端或工作区信息。二进制分发前另查构建环境、发布包清单和最终产物。
- 编辑 `assets/tag_comments.tsv` 时，每行保留标签、注释类型、文件类型和释义四列。原始数据库和含身份字段的导出文件留在本地。

## 从修改到提交 PR

1. **确认问题，验证修改。** 先确定复现条件、影响的格式和入口、验收标准。拟定修改方案，从最小用例开始验证，根据结果迭代。涉及封包时，在可取得的代表性样本上复测，按下表选择与改动相关的检查。没有对应样本时，用合成夹具覆盖可复现的情况，并在 PR 记录待核查范围。维护者会用本地样本补测涉及的格式。
2. **审阅自己的完整改动。** 查看 `git status -sb`、近期提交、完整的 `git diff` 和 `git diff --cached`，也读本次新增文件。沿正常入口走一遍，核对逻辑、数据准确性、边界和性能。覆盖空值、异常输入、兼容旧数据及部分失败等相关情形。修复发现的问题后，重跑受影响的测试和格式、静态检查。
3. **检查隐私，按范围提交。** 用 `git add -p` 或明确路径暂存自己的改动，保留其他人的工作和暂存状态。按可独立审阅的功能分组，每组重读暂存差异并运行 `python tools/check_privacy.py --staged`。使用 `feat:`、`fix:`、`refactor:`、`test:` 等 Conventional Commit 前缀。提交后核对标题、文件范围和工作区，再按 [PR 模板](.github/pull_request_template.md)填写验证结果与未覆盖项。已有提交的历史按 [AGENTS.md](AGENTS.md) 处理。

| 改动涉及 | 真实样本检查 |
| --- | --- |
| PVF 与配套 NPK | 打开 PVF，读取代表性脚本，挂载贴图库并检查索引查询和受影响的资源预览。涉及写入时，校验并重开副本，检查源包和未改条目。 |
| 仅有 PVF | 选受影响的布局和编码，检查脚本语法、无损文本、字符串或列表引用，以及受支持的读写路径。 |
| 大型 PVF 或贴图库 | 用相同构建条件和输入测量首屏、进程峰值内存，以及相关索引的冷、热缓存表现。记录轮次、缓存条件和波动，核对各轮的条目数或校验摘要。见[性能复测](docs/performance.md)。 |
