# DuckDuck

一个用 Rust + Tauri 2 编写的桌面压缩包管理与解压工具，界面为资源管理器风格的虚拟文件夹视图。

## 功能

- 打开并浏览 `zip` / `7z` / `tar` / `tar.gz` / `gz` 压缩包（虚拟目录树、面包屑、搜索、导航历史）
- 排序（名称 / 修改日期 / 类型 / 大小 / 压缩后）、详细信息与图标网格两种视图
- 右侧预览面板 + 空格键放大预览（文本、图片、音频、视频、PDF、docx / xlsx / pptx；xlsx 以带行列号、可横向滚动的结构化表格渲染，支持多工作表、合并/稀疏单元格、公式缓存值、布尔值和内联字符串）
- 多选条目后拖出到资源管理器或桌面，即解压到目标位置；从外部拖入文件/文件夹则追加到当前压缩包
- 右键「移除」从压缩包删除条目或整个文件夹
- 智能解压到当前文件夹（已自带单个顶层文件夹时直接解压，否则自动创建一层）并显示进度条；支持一次选中多个压缩包批量智能解压
- 资源管理器右键菜单（首次运行程序时自动写入当前用户 HKCU 注册表，无需管理员权限；Windows 11 可能显示在「显示更多选项」里）：统一为一个级联菜单「使用 DuckDuck」，悬停后展开二级菜单
  - 压缩包（`.zip` / `.7z` / `.tar` / `.gz` / `.tgz`）：二级菜单包含「打开」「智能解压」「压缩为 zip 文件」「压缩为 7z 文件」「分别压缩为 zip 文件」「分别压缩为 7z 文件」
  - 其他文件与文件夹：二级菜单包含「压缩为 zip 文件」「压缩为 7z 文件」「分别压缩为 zip 文件」「分别压缩为 7z 文件」
  - 「打开」显示主界面并加载压缩包（`duckduck.exe <压缩包>`，多选时不显示）；「智能解压」不进入主界面，只弹出解压进度小窗，完成后自动退出（`duckduck.exe --smart-extract <压缩包>...`）
  - 压缩不进入主界面，只弹出压缩进度小窗，压缩包生成在同目录下（同名，已存在时自动加序号避免覆盖），完成后自动退出（`duckduck.exe --compress-zip <路径>...` / `--compress-7z`）
  - **多选压缩**（最多 100 项，受 Windows 静态动词限制）：选「压缩为 zip / 7z 文件」会把所有选中项合并进一个压缩包（默认命名为公共父目录名，同名自动加序号；来自不同目录的同名条目自动改名避免包内重名）；选「分别压缩为 zip / 7z 文件」会为每个选中项各生成一个压缩包，放在各自所在目录
  - **多选智能解压**：同一批启动的实例会自动汇总为一个任务窗口，按顺序解压全部压缩包，窗口显示整体进度和当前项；单个失败不会中断其余，完成后汇总错误
  - 多选时资源管理器仍按项启动进程（Windows 静态菜单动词的机制），由 DuckDuck 通过本机命名管道汇总到首个进程，只弹出一个进度窗口，其余进程交接后立即退出
- 安装时注册为 `.zip` / `.7z` / `.tar` / `.gz` / `.tgz` 的候选应用并尽量设为默认打开应用；Windows 10/11 对已有默认程序的格式需在完成页勾选后在系统「默认应用」界面确认一次（系统不允许安装程序静默覆盖 UserChoice）；卸载时清理对应 ProgID / 默认关联 / UserChoice（仅当仍指向 DuckDuck），并调用 `SHChangeNotify` 通知资源管理器刷新图标缓存
- 导航栏 / 工具栏图标按钮均带悬停提示

## 环境要求

- Windows 10 / 11（WebView2 运行时通常已随系统安装）
- Node.js 20+（本项目在 Node 22 下测试）
- Rust stable（`x86_64-pc-windows-gnu` 或 `x86_64-pc-windows-msvc` 均可）
- Tauri CLI（通过 `npm install` 安装的 devDependency 提供）

### 关于工具链

`start.ps1` / `build.ps1` 会按以下顺序查找便携工具链：

1. 同级目录的 `../all-in-ai/.toolchain`
2. 项目根目录的 `.toolchain`

如果都不存在，脚本会直接使用系统 `PATH` 中的 `cargo` / `npm`，因此普通环境安装好 Rust 和 Node.js 即可。

## 开发与构建

```powershell
# 安装前端依赖（tauri cli）
npm install

# 开发模式（热更新）
npm run dev
# 或
.\start.ps1

# 打包安装包（NSIS）
npm run build
# 或
.\build.ps1
```

不使用脚本时也可直接运行 `cargo build`（工作目录 `src-tauri`）编译调试可执行文件。

## 测试与检查

```powershell
# 前端语法检查 + 渲染安全测试（Node 内置测试运行器）
npm run check

# Rust 单元测试（包含压缩包修改、路径安全、跳过策略等）
npm run test:rust
# 或
cargo test --manifest-path src-tauri/Cargo.toml

# 单独测量 ZIP 目录读取与包内文本预览耗时（3,000 个小文件和 16 MiB 日志）
cargo test --release --manifest-path src-tauri/Cargo.toml archive_timings -- --ignored --nocapture
```

CI 配置见 `.github/workflows/ci.yml`（Windows 上执行前端检查、前端测试、Rust 测试与构建）。

## 项目结构

```
frontend/          HTML / CSS / JS（无打包器，直接由 Tauri 加载）
  render.js        安全的 DOM 构建（textContent，禁止 innerHTML 拼接）
  main.js          界面逻辑、IPC 调用、选择/拖拽/预览
  index.html
  styles.css
src-tauri/         Rust 后端（Tauri commands）
  src/main.rs      命令、解压/预览/拖出等核心逻辑
  src/entry_reader.rs  ZIP 缓冲读取、单条目读取、批量拖出
  src/archive_edit.rs  直接修改 zip/7z/tar 的内容
  src/dragout.rs   Windows OLE 拖出（DoDragDrop + CF_HDROP）
  src-tauri/icons/ 应用图标（卡通小鸭子）
tests/             前端 Node 测试
_testdata/         测试用压缩包
```

## 安全与行为约定

- 压缩包内的所有名称/类型只通过 `textContent` 写入 DOM，不拼接 `innerHTML`；同时启用了 CSP。
- 双击打开文件使用系统 `ShellExecuteW`，不再经过 `cmd /C`。
- 解压时逐级检查路径，拒绝 `..`、绝对路径、Windows 冒号（备用数据流），并拒绝穿过符号链接 / 重解析点。
- **覆盖策略**：默认解压（智能解压）**不覆盖已有文件**，冲突条目会被跳过并在完成提示中给出数量；tar 中的符号链接、硬链接等非普通文件条目也会被跳过。
- 拖出、预览等临时文件使用按进程 / 任务独立的临时目录（`%TEMP%\duckduck_*_<pid>_<时间戳>_<序号>`），拖出完成后自动清理；不再使用共享固定目录。

## 大压缩包优化

- 读取条目列表、修改压缩包（追加/移除）、预览提取、拖出提取均在后台线程执行，不阻塞界面；打开时状态栏显示“正在读取压缩包条目…”。
- 详细信息和左侧目录树使用固定行高（30px）虚拟滚动，滚动时复用仍可见的文件行。图标视图每批渲染 200 项，滚动接近底部再追加。
- 建树时累计目录大小，搜索复用当前目录的排序结果，切换目录或更新压缩包时自动刷新。
- ZIP 按名称定位单个文件，拖出多个文件时共用一次打开的压缩包。普通文本预览只读取前 512 KiB，额外读取一个字节判断是否截断。预览截断的文本不会校验完整文件。
- 右键压缩和智能解压只加载任务进度窗口。同一模式的多选实例会合并为一个批次，避免每个选中项各弹一个窗口。普通启动时在后台抽查多类右键命令与应用注册，缺失或路径变化时才重新注册。
- 搜索输入按动画帧合并，快速输入时不会每个按键都重建列表。
- 安装程序会把 DuckDuck 注册为 `.zip` / `.7z` / `.tar` / `.gz` / `.tgz` 的候选与默认打开应用（ProgID + RegisteredApplications/Capabilities）：先尝试官方 API 静默设为默认，没有 UserChoice 的格式直接生效；Windows 10/11 若已有默认程序（UserChoice 受保护），完成页勾选默认项会打开系统「默认应用」确认界面，由用户一键确认。
- 选择、Shift 连选、Ctrl+A、拖出、预览等仍基于完整条目数组工作，与虚拟滚动兼容。

## 已知限制

- 条目数量极大（数万以上）时，条目元数据仍需全部保存在内存中并构建目录树；如遇极端规模，下一步可考虑流式 / 分页加载目录。
- 旧版二进制 Office 格式（`.doc` / `.xls` / `.ppt`）暂不支持预览。
- 修改压缩包仅支持 zip / 7z / tar / tar.gz；`gz` 单文件格式不支持修改。
- 音视频播放能力受 WebView2 内置解码器限制（MP4/WebM/MP3/WAV/FLAC 等通常可用，部分 MKV/AVI/WMV 编码可能无法播放）。
