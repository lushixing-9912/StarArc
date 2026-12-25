# 简压（StarArc）

简压（内部工程名 StarArc）是一个用 Rust 编写、界面克制简洁的桌面压缩归档工具。它可以创建 `.star`、ZIP、7Z、TAR 系列和单文件 GZ/BZ2/XZ/ZST，同时能解压 ZIP、7Z、RAR/RAR5、TAR、GZ、BZ2、XZ、ZST 等常见格式。

当前版本：`0.7.0`（Windows x64 单文件程序，静态链接，发布版不依赖额外 DLL）。

默认极简界面（窗口按内容自适应高度）：

![极简界面](docs/screenshots/ui_minimal.png)

拖入文件时的全屏提示：

![拖放提示](docs/screenshots/ui_drag.png)

详细界面（右上角按钮或 `Ctrl+M` 切换）：

![详细界面](docs/screenshots/ui_detailed.png)

快捷键与关于（`F1` 或右上角 `?`）：

![快捷键与关于](docs/screenshots/ui_help.png)

编辑归档（支持按名称筛选）：

![编辑归档](docs/screenshots/ui_editor.png)

目标文件已存在时的覆盖确认：

![覆盖确认](docs/screenshots/ui_overwrite.png)

## 功能

### 压缩（创建多种格式）

| 输出格式 | 扩展名 | 标准档 | 极限档 | 仅存储档 |
|---|---|---|---|---|
| StarArc 归档 | `.star` | x86 BCJ + LZMA2 9e / 128 MiB 字典（推荐） | 标准档与 ZPAQ 5 双引擎试压取更小 | 不压缩只打包 |
| ZIP | `.zip` | Deflate 6 | Deflate 9 | 仅存储 |
| 7Z | `.7z` | LZMA2 默认 | LZMA2 9 级 | COPY 仅打包 |
| TAR | `.tar` | 只打包不压缩 | 只打包不压缩 | 只打包不压缩 |
| TAR.GZ | `.tar.gz` | gzip 6 | gzip 9 | gzip 0（最低等级） |
| TAR.BZ2 | `.tar.bz2` | bzip2 6 | bzip2 9 | bzip2 1（最低等级） |
| TAR.XZ | `.tar.xz` | xz 6 | xz 9 | xz 0（最低等级） |
| TAR.ZST | `.tar.zst` | zstd 3 | zstd 19 | zstd 1（最低等级） |
| GZ / BZ2 / XZ / ZST 单文件流 | `.gz` `.bz2` `.xz` `.zst` | 6 / 6 / 6 / 3 | 9 / 9 / 9 / 19 | 0 / 1 / 0 / 1（最低等级） |

- 支持一次添加多个文件/文件夹；ZIP、7Z、TAR 系列与 `.star` 会保留目录结构（含空目录）。
- 单文件流格式（GZ/BZ2/XZ/ZST）只允许单个普通文件，界面会禁用开始按钮并提示；压缩包名为 `原文件名.扩展名`，解压时去掉最后一级扩展名还原。
- `.star` 归档头使用 `STARARC1` 魔数 + JSON 元数据，记录条目列表、原始大小、SHA-256、压缩方式、加密参数与修复块信息。
- 所有格式都先写入同目录临时文件再原子替换目标，失败不会留下半成品；界面默认输出名冲突时自动追加 ` (2)`、` (3)`。
- 命令行未指定 `--format` 时按输出扩展名推断格式，默认 `.star`；未写扩展名时自动补全。
- RAR 仅支持解压，不提供 RAR 创建。

### 密码加密、修复数据、分卷与性能选项

- **密码加密**：支持 `.star`、ZIP、7Z。
  - `.star` 使用自定义 `sha256-ctr-hmac` 流加密（120000 次 SHA-256 迭代派生加密/MAC 密钥、16 字节随机 salt/nonce、SHA-256 MAC 校验），密码错误或密文被篡改都会明确拒绝。
  - ZIP 使用 AES-256；7Z 使用 AES + LZMA2/COPY。
  - TAR 系列与单文件流不支持加密（界面与 CLI 会提示）。
- **`.star` 修复数据**：默认开启，随归档写入按块 SHA-256 哈希与每组 1 块 XOR 奇偶校验（块大小随归档体积在 4KB~64KB 间动态选择，每组 32 块，约占 3% 体积）。任意一组内损坏 1 个块时可用“修复归档”重建，并完整解密/解压校验。
- **分卷归档**：`--split` 或界面“分卷大小”把归档切成 `<文件>.part001`、`.part002`…；解压、查看、批量解压、修复、编辑等入口会自动识别 `.partNNN` 并合并到临时文件；也可用“合并分卷”手动合并成单体归档。
- **多线程与内存上限**：LZMA2 / XZ / ZST 使用多线程编码；“线程”留空或 0 为自动（最多 64）；“内存上限”会限制 LZMA2 字典大小，低于 1024MB 时极限档自动跳过 ZPAQ。默认自动线程 + 不限内存。

### 解压

支持以下格式（按扩展名与文件头识别）：

| 类型 | 支持读取 | 说明 |
|---|---|---|
| `.star` | 是 | 校验长度与整包 SHA-256 后才落盘解包；支持密码加密与修复数据 |
| ZIP | 是 | 支持 UTF-8 与 Windows 常见 GBK 中文文件名；支持 AES 密码解密 |
| RAR / RAR5 | 是 | 通过 `unrar` 内置库解压，不创建 RAR |
| 7Z | 是 | 支持 LZMA2/LZMA/DEFLATE/BZIP2/PPMd 等常见编码；支持 AES 密码解密 |
| TAR | 是 | 原始 tar |
| TAR.GZ / TGZ | 是 | gzip 与单文件 gzip 自动区分 |
| TAR.BZ2 / TBZ2 | 是 | bzip2 与单文件 bzip2 自动区分 |
| TAR.XZ | 是 | xz 与单文件 xz 自动区分 |
| TAR.ZST | 是 | zstd 与单文件 zstd 自动区分 |
| 单文件 GZ/BZ2/XZ/ZST | 是 | 输出去掉最后一级压缩扩展名 |

安全与健壮性：

- 解压前过滤绝对路径、Windows 盘符、UNC 路径与 `..` 穿越条目。
- `.star` 解压先在内存/临时文件校验 SHA-256（或 MAC + SHA-256），校验失败不会创建目标目录。
- 所有解压任务可取消，进度与阶段实时显示。
- 批量解压：一次选择多个压缩包，各自解压到同目录默认文件夹（冲突自动编号）。

### 归档编辑、修复、合并与批量操作

- **编辑归档**（极简页“编辑…”，详细页“编辑归档…”）：按名称筛选条目、查看匹配数量；支持向已有归档追加/更新文件或文件夹、删除条目、重命名条目；保持原格式、原密码并重新打包，原文件先备份再安全替换。支持 `.star`、ZIP、7Z、TAR、TAR.GZ、TAR.BZ2、TAR.XZ、TAR.ZST；分卷归档需先合并，RAR 与单文件流不支持编辑。
- **修复归档**：
  - `.star`：利用修复数据块哈希与 XOR 奇偶校验重建损坏块，修复后重新生成修复数据并完整校验。
  - `.zip`：优先正常解出全部条目并重建；中央目录损坏时扫描本地文件头抢救未加密、无数据描述符且 CRC/长度校验通过的条目，再重建 ZIP。
  - 其他格式暂不支持自动修复。
- **验证归档**（极简页“验证…”，详细页“验证归档…”或 CLI `verify`）：把全部条目解出到系统临时目录校验 CRC/解压数据/密码，完成后自动清理，不改动原归档；成功后显示文件数、目录数与原始总大小并写入“最近任务”，损坏或密码错误时明确报“校验失败”。
- **合并分卷**：选择 `.part001` 或原始归档名，合并输出为单体归档。
- **批量解压**：极简/详细解压页均提供“批量解压…”入口。

### 界面

- 默认启动极简模式：窗口高度随内容自适应（空态约 520×276，展开“更多选项”约 520×403），没有底部大块空白；只保留压缩/解压切换、文件拖放区、格式与档位两个小下拉框、保存位置和右下角主按钮。
- “更多选项”是带折叠箭头的描边按钮，展开/收起时箭头旋转、窗口以缓动回弹动画平滑调整高度；内含密码、分卷大小、线程数、内存上限与 `.star` 修复数据开关。
- 极简↔详细切换在右上角都是显眼的胶囊按钮（带滑杆/四角收拢图标、悬停光晕、按压和尾部箭头滑动动画），文字显示目标模式“详细模式 / 极简模式”，也可以按 `Ctrl+M`；切换时窗口尺寸弹簧缓动、内容淡入并轻微上移，压缩/解压页签带滑动胶囊指示。
- 窗口采用无边框现代单层顶栏：Logo、简压、压缩/解压页签、模式切换与最小化/最大化/关闭合并在一行，支持拖动、双击最大化、四边/四角缩放；详细模式固定 780×640 暖灰白背景 + 低饱和青绿主色（`#2F6B66`），操作区贴底、拖放卡自适应剩余高度，最大化时拖放区自动撑满，无下半部大块空白；极简模式最大化时内容保持 520 宽居中显示。模式选择保存在 `%APPDATA%\JianYa\ui_style.txt`，下次启动沿用。
- 全局快捷键：`Ctrl+Enter` 开始压缩/解压，`Ctrl+Tab` 切换压缩/解压页，`Ctrl+O` 添加文件/选择压缩包，`Ctrl+M` 切换极简/详细，`Esc` 取消任务/关闭弹窗，`F1` 打开“快捷键与关于”（也可点右上角 `?`）。
- 拖放文件到窗口任意位置时显示全屏提示层，明确说明松开后会添加还是切换压缩包；任务进行中拖放会提示等待。
- 压缩输出文件已存在时弹出“确认覆盖”窗口（取消 / 覆盖并压缩），不会静默覆盖；任务进行中关闭窗口会弹确认窗，可继续或取消任务并在安全清理后自动退出。
- 自动记住上次选择的输出格式、压缩档位与修复数据开关（`%APPDATA%\JianYa\settings.json`）；顶栏“最近”窗口最多保留 8 条成功任务记录（`history.json`），可一键打开位置或清空，重启后仍保留。
- 解压页提供“内容预览”（极简页压缩包卡片“预览”）：解压前查看归档内部文件/文件夹、原始大小、加密标记与汇总统计，可按文件名筛选、按名称/大小排序，窗口底部可直接“开始解压”。
- 进度区显示阶段、百分比与已用时间，取消后显示“取消中…”且不可重复触发；主要按钮和链接带手型光标与快捷键提示。
- 极简模式下打开帮助、编辑、覆盖确认/退出确认弹窗时，窗口会临时平滑增高以防遮挡，关闭后自动缩回内容高度。
- 编辑窗口支持按名称筛选、显示匹配数量和一键清除筛选；支持滚动条目、选中改名、重命名、删除、追加/更新文件或文件夹与刷新。
- 支持文件选择框、文件夹选择框、拖放，以及命令行传入路径直接打开压缩页或解压页（`--compress` / `--extract` 可立即开始）。

### 图标、文件关联与右键菜单

- 程序内置极简图标（深灰圆角方块 + 三条由长到短的浅色横线），通过 `build.rs` + `windres` 嵌入 exe，窗口标题栏与资源管理器均显示该图标。
- 启动时自动把当前用户（HKCU）的 `.star` 文件关联到程序并注册图标；不写系统级注册表，卸载/移动后重新运行一次程序或 `stararc-cli associate --exe <路径>` 即可刷新。
- 在当前用户注册表注册右键菜单：
  - 常见归档（star/zip/7z/rar/tar/gz/tgz/bz2/tbz2/xz/txz/zst/tzst）右键“用简压解压”，命令为 `<exe> --extract "%1"`；
  - 文件与文件夹右键“压缩到 .star”，命令为 `<exe> --compress "%1"`（目录背景空白处也提供同一入口）；
  - 通过右键菜单启动时会自动切到对应页面并立即开始任务；加密归档未带密码时会提示输入密码后再次解压。
- 若资源管理器仍显示旧图标，刷新桌面或重新打开资源管理器即可。

### 命令行（开发与自动化）

```text
stararc-cli <命令>

create --output <输出文件> [--format <格式>] [--profile standard|extreme|store]
       [--password <密码>] [--split <大小，如 10M/1G>] [--threads <线程数>]
       [--memory <内存上限MB>] [--no-repair] <文件或文件夹...>
       格式：star（默认）| zip | 7z | tar | tar.gz | tar.bz2 | tar.xz | tar.zst | gz | bz2 | xz | zst
       未指定 --format 时按输出文件扩展名推断；gz/bz2/xz/zst 只支持单个普通文件。
       加密仅支持 star / zip / 7z；--split 生成 <文件>.part001、.part002…

extract [--dest <目录>] [--password <密码>] <压缩包>
batch-extract [--dest <目录>] [--password <密码>] <压缩包...>
list [--password <密码>] <压缩包...>
info [--password <密码>] <压缩包>
edit <压缩包> [--password <密码>] [--add <文件或目录>]... [--delete <条目>]... [--rename <旧=新>]...
repair <压缩包> [--output <输出文件>] [--password <密码>]   （支持 star 与 zip）
merge <分卷或原归档名> [--output <输出文件>]               合并 .part001/.part002…
verify <压缩包> [--password <密码>]      临时解出校验完整性（不改动归档）
formats                          列出可创建与可解压的格式
associate [--exe <程序路径>]     注册 .star 关联、右键菜单（当前用户）
version                          显示版本信息（也可 --version / -V）
```

## 基准测试摘要

同一份确定性 tar 输入、单线程设置下与 WinRAR 7.23 x64 的对比，完整数据见 [`bench/REPORT.md`](bench/REPORT.md)。

Rust 源码文本语料（714 文件，tar 13,678,080 B）：

| 引擎 | 归档大小 | 压缩比 | 压缩耗时 | 解压耗时 |
|---|---:|---:|---:|---:|
| StarArc 标准档：x86 BCJ + LZMA2 9e 128MiB | 1,788,604 B | 7.65× | 7.11 s | 0.14 s |
| StarArc 极限档：ZPAQ method 5 | 1,322,732 B | 10.34× | 27.58 s | 25.21 s |
| WinRAR RAR5 `-m5 -ma5 -md128m -mt1` | 1,948,364 B | 7.02× | 2.27 s | 0.08 s |

程序二进制语料（4 个 exe，tar 24,513,024 B）：

| 引擎 | 归档大小 | 压缩比 | 压缩耗时 | 解压耗时 |
|---|---:|---:|---:|---:|
| StarArc 标准档：x86 BCJ + LZMA2 9e 128MiB | 4,595,672 B | 5.33× | 13.48 s | 0.33 s |
| StarArc 极限档：ZPAQ method 5 | 6,030,448 B | 4.06× | 60.71 s | 55.78 s |
| WinRAR RAR5 `-m5 -ma5 -md128m -mt1` | 5,192,351 B | 4.72× | 4.09 s | 0.16 s |

结论：

- 文本类数据上 ZPAQ 5 比标准档再小 26.05%，比 WinRAR 最高档小 32.11%，但压缩慢约 3.9 倍、解压慢约 200 倍；因此只适合作为“极限档”。
- 程序二进制上 x86 BCJ + LZMA2 比 WinRAR 最高档小 11.49%，比 ZPAQ 5 小 23.79%；所以标准档默认使用 BCJ + LZMA2。
- 两种档位均由极限档“双引擎试压取小”兜底，不会出现选了极限档反而比标准档更大的情况。

## 构建与测试

环境：Windows x64、Rust（`x86_64-pc-windows-gnu`）、MinGW-w64 g++（编译 C++ 依赖）。`.cargo/config.toml` 配置 rsproxy 镜像与 `-static`；本机由 `D:\StarArc\scripts\env.ps1` 加载 D 盘工具链，并把 Windows GNU 链接器设为 `D:\StarArc\tools\linker-wrap.exe`。该包装器在调用 MinGW gcc 前把 rustc 响应文件里的 `-Wl,-Bdynamic` 改写为 `-Wl,-Bstatic`，避免 `-lpthread` 误选 MSYS2 的 `libpthread.dll.a` 而导致成品依赖 `libwinpthread-1.dll`/`libstdc++-6.dll`。

```powershell
. D:\StarArc\scripts\env.ps1
cargo build --release --bin StarArc --bin stararc-cli
cargo test --release --lib -- --test-threads=1
cargo test --release --test core_tests -- --test-threads=1
cargo test --release --test cli_tests -- --test-threads=1
```

低内存环境（如 4GB 云主机）请加 `--test-threads=1`，避免多个极限档同时运行造成内存峰值。Linux 下使用相同的 `cargo` 命令即可构建验证（`vendor/zpaq_rs/build.rs` 已对 Linux 关闭 C++ LTO）。

产物位于 `target\release\StarArc.exe` 和 `target\release\stararc-cli.exe`；发布目录使用 `dist\简压.exe` 和 `dist\stararc-cli.exe`，只依赖 Windows 系统 DLL。

界面验证脚本与测试钩子：

- `tools\make_icon.ps1`：重新生成 `assets\icon.ico` 与 `assets\icon_256.png`。
- `tools\ui_shot_isolated.ps1`：在隔离桌面启动程序；配合内置测试环境变量 `STARARC_SHOT` 抓取 egui 实际渲染像素（不占用当前桌面）。
- `tools\ui_switch_test.ps1`：在隔离桌面自动验证“极简 → 详细 → 极简”切换、窗口尺寸与配置持久化，不占用当前桌面。
- `STARARC_TEST_ADV=1` 启动即展开高级选项；`STARARC_TEST_HOVER=1` 模拟拖放悬停提示；`STARARC_TEST_EDIT=1` 配合压缩包参数打开编辑窗口，`STARARC_TEST_EDIT_FILTER=关键字` 可预填筛选；`STARARC_TEST_OUTPUT=<路径>` 在自动压缩前指定输出路径（用于验证覆盖确认）；`STARARC_TEST_HELP=1` 启动即打开帮助窗口；`STARARC_TEST_HISTORY=1` 启动即打开“最近任务”窗口；`STARARC_TEST_PREVIEW=1` 配合压缩包参数启动即打开“内容预览”，`STARARC_TEST_PREVIEW_FILTER=关键字` 可预填筛选；`STARARC_TEST_VERIFY=1` 配合压缩包参数启动即开始校验归档；`STARARC_TEST_WAIT_IDLE=1` 等后台压缩/解压/校验任务结束后再截图；`STARARC_SHOT=<bmp路径>` 会等窗口高度动画稳定后再抓取实际渲染画面。

测试分为三组：

- `src/app.rs` 单元测试 6 个：编辑条目筛选（大小写、中文、空白）、进度已用时间格式化、最近任务去重与 8 条上限、北京时间格式化、设置 JSON 解析与回退、内容预览统计。
- `tests/core_tests.rs` 6 个核心集成测试：标准/极限/仅存储 `.star` 往返、12 种可创建格式往返、单文件流限制、路径穿越拒绝、加密/修复数据/损坏块修复/分卷创建-解压-合并、加密 ZIP、归档追加/删除/重命名编辑、分卷拒绝直接编辑、取消标记与篡改校验、归档完整性校验统计与临时目录清理。
- `tests/cli_tests.rs` 2 个命令行集成测试：`version/--version/--help/formats`；CLI `create → list → info → verify → extract → edit → repair → split → merge → batch-extract`、篡改 ZIP 校验失败、加密 ZIP 无密码拒绝与有密码校验/解压、输出内容比对。

发布版产物已用 7-Zip 25.01 命令行逐一 `t`（完整性测试）通过：
`pack.zip`、`pack.7z`、`pack.tar`、`pack.tar.gz`、`pack.tar.bz2`、`pack.tar.xz`、`pack.tar.zst`，以及单文件 `单文件 测试.txt.gz/.bz2/.xz/.zst`。

版本变更记录见 [`CHANGELOG.md`](CHANGELOG.md)。

## 目录结构

```text
StarArc
├─ src\
│  ├─ container.rs   .star 容器读写、多格式创建（ZIP/7Z/TAR/压缩流）、tar 生成与完整性校验
│  ├─ formats.rs     格式识别、ZIP/7Z/RAR/TAR/压缩流解压、解包、密码与分卷入口
│  ├─ ops.rs         归档条目列表、内容统计/完整性校验、编辑（追加/删除/重命名）、修复与分卷合并
│  ├─ util.rs        进度/取消、路径安全、命名、临时文件与分卷工具
│  ├─ assoc.rs       Windows 当前用户 .star 关联、图标与右键菜单注册
│  ├─ theme.rs       极简/详细调色板、字体与图标
│  ├─ app.rs         egui 桌面界面（极简 + 详细双模式，快捷键/弹窗保护/设置记忆/最近任务/内容预览/编辑筛选/校验/加密/分卷/修复/批量）
│  ├─ main.rs        GUI 入口
│  └─ bin\stararc_cli.rs  命令行工具
├─ build.rs          将 assets\icon.ico 编译并链接进 GUI 可执行文件
├─ assets\           图标源文件（icon.ico / icon_256.png）
├─ tools\            图标生成与隔离桌面截图/切换验证脚本
├─ vendor\zpaq_rs\   本地修补的 zpaq_rs（MinGW/Linux 构建修复）
├─ tests\            core_tests.rs（核心集成）与 cli_tests.rs（CLI 集成）
├─ bench\            基准报告、脚本、语料与结果
├─ docs\screenshots\ 极简/详细/拖放/帮助/编辑/覆盖确认界面截图
├─ CHANGELOG.md      版本迭代记录
└─ dist\             发布用 简压.exe、stararc-cli.exe 与使用说明.txt
```

## 当前限制

- RAR 只支持解压，不提供 RAR 创建能力，也不支持编辑与修复。
- 密码加密仅支持 `.star`、ZIP、7Z；TAR 系列与单文件流不能加密。
- 修复数据仅写入 `.star`；自动修复支持 `.star` 与 `.zip`，其他格式暂不支持。
- 分卷归档不支持直接编辑，需先使用“合并分卷”合并为单体归档。
- ZIP 本地文件头抢救只恢复未加密、无 data descriptor 且 CRC/长度校验通过的条目。
- ZIP 加密归档需提供正确密码后才能读取条目与解压。