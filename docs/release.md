# 发布 AradForge

## 版权与分发

原创源码使用 [GPL-3.0-only](../LICENSE)。新增第三方依赖和素材时，记录来源、许可与署名要求，并随分发提供相应声明。

| 范围 | 核查事项 |
| --- | --- |
| 注释和项目素材 | 构建使用 `assets/tag_comments.tsv` 的词条、注释类型、文件类型和释义，以及 `PraseInfo.xml` 的节说明和分组规则。原始标签库的身份字段留在本地。发布包保留项目图标和获准公开的头像。 |
| Rust 与原生依赖 | 按实际目标和 Cargo 特性核对锁定的依赖，保留上游要求的许可证正文、版权及 NOTICE。 |
| 客户端与功能截图 | 原始客户端、封包和素材文件保存在本地。可运行示例使用合成夹具。检查 README 功能截图的画面和元数据。 |

### 开源依赖与二进制分发

在 Windows x64 MSVC 上，`0.1.5` 的默认配置与无 GUI 配置使用与 GPL-3.0 兼容的许可证。CPUI、cpui-icons 和 cpui-render 锁定为 0.4.2，采用 Apache-2.0。部分依赖同时带有其他条款，例如 encoding_rs 的 BSD-3-Clause 声明，以及 Unicode 数据的 Unicode-3.0 声明。多重许可中用 `AND` 连接的条款同时适用。

更新锁文件或发布到其他目标时，重新核对构建和运行依赖。以下命令输出三个发行目标及 Windows 无 GUI 配置的依赖树和许可证表达式。

```powershell
cargo tree --locked --target x86_64-pc-windows-msvc -e normal,build -f '{p} {l}'
cargo tree --locked --target x86_64-pc-windows-msvc -e normal,build -f '{p} {l}' --no-default-features
cargo tree --locked --target x86_64-unknown-linux-gnu -e normal,build -f '{p} {l}'
cargo tree --locked --target x86_64-unknown-linux-musl -e normal,build -f '{p} {l}'
```

发布二进制时，在下载处提供对应源码，并在发布包中附上 GPL 许可证及随二进制分发的依赖所要求的许可和署名。默认构建须保留 CPUI 的 Apache-2.0 许可证和 NOTICE，原生 mimalloc 和 Unicode 数据也应保留各自的许可声明。Linux 包同时包含 AccessKit UNIX/AT-SPI 和 OpenCC 对照表的许可声明。核对上游原文，Cargo 的许可证字段只提供索引。

## 源码快照与 Git 历史

发布核查覆盖三个对象：源码快照、远端将收到的提交和引用、最终交付的二进制。源码快照的检查通过后，还要核对计划公开范围内的提交作者与提交者、标签、提交说明，以及旧文件和二进制资源。私有备份引用留在本机。创建公开远端时请显式选择审查通过的分支和标签。

```powershell
git status --short --branch
git diff --check
python tools/check_privacy.py
python tools/check_privacy.py --staged
```

扫描器隐藏命中的值。检查输出所在文件并核对截图画面、版权来源和最终产物。旧提交即使已删除相应文件，仍可能包含其数据。首次发布可以选择从审查过的快照建立独立的公开仓库。保留并发布旧历史时，先审查所有可达提交及引用。

## 构建与验收

从已合并的提交推送 `v*` 标签会触发 **GUI Release**。流程并行构建 Windows x64 ZIP、Linux GNU x64 和 Linux musl x64 tar.gz。Windows 对分发副本执行 `upx --brute --no-lzma --compress-icons=0` 后验证压缩完整性。三份包都解包检查许可证及 GUI 启动；两个 Linux 包分别在 Ubuntu 和 Alpine 的虚拟 X11 下检查窗口是否可见。全部成功后，先上传到同一个草稿 Release，通过下载比对三个压缩包的 SHA-256，再公开 Release。

发行包文件名保留完整标签，基础版本须与 `Cargo.toml` 中的 `arad-forge` 版本一致。也可在 Actions 手动运行同一流程，只上传验证包。在手动构建中，文件名使用包版本和本次构建提交的前 12 位哈希。

| 构建方式 | Windows x64 | Linux GNU x64 | Linux musl x64 |
| --- | --- | --- | --- |
| 正式版 `v0.1.8` | `arad-forge-windows-x64-v0.1.8.zip` | `arad-forge-linux-x64-v0.1.8.tar.gz` | `arad-forge-linux-x64-musl-v0.1.8.tar.gz` |
| 热修版 `v0.1.8-hotfix.1` | `arad-forge-windows-x64-v0.1.8-hotfix.1.zip` | `arad-forge-linux-x64-v0.1.8-hotfix.1.tar.gz` | `arad-forge-linux-x64-musl-v0.1.8-hotfix.1.tar.gz` |
| 手动验证 | `arad-forge-windows-x64-v0.1.8-0123456789ab.zip` | `arad-forge-linux-x64-v0.1.8-0123456789ab.tar.gz` | `arad-forge-linux-x64-musl-v0.1.8-0123456789ab.tar.gz` |

Windows 解压后运行 `arad-forge.exe`。Linux 解包后运行 `./arad-forge`。

“关于”窗口的署名可选。本地构建前可创建已忽略的 `assets/about-author.local.txt`（UTF-8，第一行是作者名，第二行是可选的联系邮箱）。GUI Release 从仓库 Actions 变量 `ARAD_FORGE_ABOUT_AUTHOR` 读取同样的多行文本。未配置时不显示作者行。署名会随二进制公开，只填写获准公开的信息。

1. 从审查通过的提交导出源码，在新的临时目录构建。用 `git archive` 导出时会包含全部跟踪文件，先检查快照内容。按[贡献指南](../CONTRIBUTING.md#提交前检查)核对默认和无 GUI 配置。
2. 在干净的环境运行 `cargo build --locked --release --bin arad-forge`，用 `--version` 和 `--help` 检查版本及入口。检查压缩包清单与最终二进制中可见的路径、元数据和字符串。二进制构建使用的编译参数、环境变量和本机工具链配置也可能进入产物。
3. [生成练习封包](pvf-recovery.md#从零建立并运行实验)，再用最终程序测试编辑、撤销、重做、另存和重开。核对源包、副本和完整性报告，再检查桌面 AI 协助及 [CLI 和 MCP 入口](automation.md#启动后在等什么)。另记需要桌面或音频设备的检查。
4. 随发布记录版本、对应源码、依赖声明、构建配置、验证范围和压缩包的 SHA-256。Windows 可用 `Get-FileHash -Algorithm SHA256` 生成摘要。应用配置、缓存、恢复记录和 MCP 审计均保存在本地。

### Linux 运行环境

- **GNU**（`x86_64-unknown-linux-gnu`）：默认选项，在 Ubuntu 22.04（glibc 2.35）构建和验收。需要系统的桌面及 ALSA 运行库，不承诺兼容更旧的 glibc。
- **musl**（`x86_64-unknown-linux-musl`）：面向 Alpine 3.23，在 Alpine 容器中以 `-C target-feature=-crt-static` 构建，保留与 GNU 包相同的 GUI 和音频功能。程序需要 Alpine 的动态加载器及系统运行库，不是全静态包。

两个包都需要桌面会话。若系统缺少运行库，可按发行版安装以下依赖和 CJK 字体；音频预览还需要可用的 ALSA 默认设备。

```sh
# Ubuntu / Debian
sudo apt install libasound2 libfontconfig1 libwayland-client0 libwayland-cursor0 \
  libxkbcommon0 libxkbcommon-x11-0 libx11-6 libx11-xcb1 libxcursor1 libxi6 libxrandr2 libxinerama1 fonts-noto-cjk
```

在使用 64 位 time_t 包名的发行版上，音频运行库可能名为 `libasound2t64`。

```sh
# Alpine
apk add alsa-lib libgcc libstdc++ fontconfig font-noto-cjk \
  wayland-libs-client wayland-libs-cursor libxkbcommon libx11 libxcursor libxi libxrandr libxinerama libxkbcommon-x11
```

虚拟 X11 启动检查不验证原生 Wayland 交互或实体音频设备。其他发行版可按 [Linux 源码构建](../README.md#linux)安装依赖后自行构建。

### Windows 构建路径重映射

Windows 本地构建时可重映射源码、Cargo 缓存和工具链路径，减少诊断字符串带出的本机信息。以下命令在导出的源码根目录和新的 PowerShell 会话中执行。使用自定义原生构建环境时，把其路径前缀纳入检查。

```powershell
$sourceDir = (Get-Location).Path
$cargoDir = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$sysroot = rustc --print sysroot
if ($LASTEXITCODE -ne 0) { throw '无法确定 Rust 工具链路径' }

$remaps = @(
    @{ From = $sourceDir; To = '/src/arad-forge' }
    @{ From = $cargoDir; To = '/cargo' }
    @{ From = $sysroot; To = '/rust' }
)
if ($env:CARGO_TARGET_DIR) {
    $remaps += @{ From = $env:CARGO_TARGET_DIR; To = '/target' }
}
$flags = foreach ($entry in $remaps) {
    $nativePath = [IO.Path]::GetFullPath($entry.From)
    foreach ($prefix in @($nativePath, $nativePath.Replace('\', '/'))) {
        "--remap-path-prefix=$prefix=$($entry.To)"
    }
}
$previousFlags = $env:CARGO_ENCODED_RUSTFLAGS
try {
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
    cargo build --locked --release --bin arad-forge
    if ($LASTEXITCODE -ne 0) { throw '发布构建失败' }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previousFlags
}
```

重映射后仍须检查实际交付产物。发布包只应包含所需文件，构建缓存、调试符号和本地测试记录保存在本地。

## 更新文档截图

合成样本截图由 CPUI 离屏渲染。命令在仓库根目录的 PowerShell 中执行。

```powershell
$env:ARAD_FORGE_UI_REVIEW_OUTPUT = Join-Path (Get-Location) 'private-artifacts/readme-preview'
cargo test --locked --test integration ui_review::capture_readme_screenshots -- --exact --ignored
```

检查图中文字、路径、缩放和 PNG 元数据后，再将四张合成预览复制到 [docs/screenshots](screenshots)。

README 的 `showcase-*.png` 使用真实封包离屏渲染。启用真实样本截图测试之前，按各用例的说明设置本地 PVF、配套 NPK 和输出目录。发布图裁去显示本机路径的标题栏及含本地信息的侧栏，清除 PNG 附加元数据，并逐张检查裁切结果和角色画面。候选原图留在本地。
