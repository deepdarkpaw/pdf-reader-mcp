# pdf-reader-mcp

Fast MCP stdio server for local PDFs: read text, search, inspect outlines and metadata, and
extract embedded images (figures, photos, scanned pages) for vision models. Rust + PDFium.

面向 MCP 客户端（Claude Desktop、Claude Code、Cursor 等）的本地 PDF 服务。通过 stdio 提供 5 个工具：
读文本、搜索、查看目录/元数据、提取图片给模型“看”、把图片保存到磁盘。

## 快速开始（Windows x64）

1. 从 [Releases](https://github.com/deepdarkpaw/pdf-reader-mcp/releases) 下载
   `pdf-reader-mcp-v<版本>-windows-x64.zip`，用同页的 `SHA256SUMS.txt` 校验后解压到任意目录。
2. 自检：`pdf-reader.exe --check`（应输出 `Status: ok`）。
3. 在 MCP 客户端里注册：

```json
{
  "mcpServers": {
    "pdf-reader": {
      "command": "C:/Tools/pdf-reader-mcp/pdf-reader.exe",
      "args": []
    }
  }
}
```

Claude Code 也可以直接：`claude mcp add pdf-reader -- C:/Tools/pdf-reader-mcp/pdf-reader.exe`。

`pdfium.dll` 必须与 exe 放在同一目录。Linux / macOS 暂无预编译包，请按下文“从源码构建”。

## 工具

所有失败都以 MCP 工具错误返回（`isError: true`），错误信息说明原因和下一步怎么做。
每个工具都接受 `password` 参数以打开加密 PDF。

### `get_pdf_info`

页数、PDF 版本、文件大小、加密状态、元数据、目录树（含页码）。读陌生文档时先调用它。
加密文档未给密码时仍返回文件级信息并提示补 `password`。

### `read_pdf`

| 参数 | 说明 |
| --- | --- |
| `file_path` | PDF 路径，支持相对路径、引号、`~` |
| `pages` | 1 起始：`3`、`1-5`、`2,7,10-12`、`-5`（到第 5 页）、`10-`（到末页）、`all` |
| `max_chars` | 返回字符上限（按字符而非字节计），默认 20000 |

每页带页头，页面含图片时会标出数量，提示可以用图片工具查看：

```text
--- Page 1/39 (2647 chars, 2 images) ---
No Second Run: Does RSI Stop at Frontier Pre-training?
...
[Truncated: the 20,000 char output budget was reached inside page 7 (returned its first 1210 of
3480 chars). Use pages="7-39" to continue from the start of page 7, or pages="8-39" to skip the
remaining 2270 chars of it. The configured cap is max_output_chars.]
```

扫描版页面没有文本层时，会提示改用 `extract_pdf_images` 查看。

### `search_pdf`

| 参数 | 说明 |
| --- | --- |
| `query` | 按字面量匹配（正则元字符会被转义） |
| `max_matches` | 片段上限，默认 15，最大 200 |
| `context_chars` | 命中前后上下文字符数，默认 150 |
| `pages` | 只搜索这些页，语法同 `read_pdf` |
| `case_sensitive` | 默认 `false` |

### `extract_pdf_images`（只读）

提取页面中内嵌的位图，直接作为 MCP 图片内容返回给模型阅读。适合图表、照片和扫描件
（扫描件每页就是一张图，模型可以直接“读”扫描页）。

| 参数 | 说明 |
| --- | --- |
| `pages` | 扫描哪些页，默认全部 |
| `max_images` | 最多返回几张，默认 8，最大 50 |
| `max_dimension` | 长边像素上限，默认 1568（超出按比例缩小），范围 64-4096 |
| `min_side` | 宽或高小于该像素的图视为装饰（图标、分隔线）并跳过，默认 24 |
| `format` | `auto`（默认：PNG；不透明且 PNG 超过 1 MB 时改用 JPEG）、`png`、`jpeg` |

返回内容依次为：摘要、每张图的说明（页码、页内序号、原始尺寸、是否缩放）和图片本身。

```text
Extracted 2 image(s) from paper.pdf (scanned 1 of 39 pages).
[Image 1/2] page 1, image #1: 2520x1248 px, shown at 1568x777 (PNG, 379.9 KB)
<image>
[Image 2/2] page 1, image #2: 1142x1248 px (PNG, 600.8 KB)
<image>
```

- 同一张图在多页重复出现（如 Logo）只返回一次。
- 单次返回的图片数据总量受 `max_inline_image_mb` 限制（默认 4 MB），超出时停止并给出续读页码。
- 解码时会应用蒙版和颜色空间；无透明度时取原始像素，尺寸与 PDF 中完全一致。

### `save_pdf_images`（写文件）

把图片按原始分辨率写到 `output_dir`，文件名为 `<PDF 名>-p<页码>-<序号>.png|jpg`，返回路径列表。
默认不覆盖已有文件（`overwrite=true` 才覆盖），`max_images` 默认 100、最大 500。
这是唯一会写磁盘的工具，MCP 注解中标记为非只读。

### 图片相关的限制

- 只提取位图。矢量绘制的图表（很多论文的折线图、流程图）不是图片对象，不会被提取。
- 超过 6400 万像素的图片会跳过，以保证内存有界。

## 从源码构建

需要 Rust 1.90+。PDFium 以动态库方式加载，固定版本 `chromium/8193`，下载脚本会校验 SHA-256：

```bash
# Windows
powershell -ExecutionPolicy Bypass -File tools/fetch-pdfium.ps1
# Linux / macOS
bash tools/fetch-pdfium.sh

cargo build --release --locked
```

`build.rs` 会把 `vendor/pdfium` 中的库复制到 `target/<profile>/`。打包 Windows 发布件：

```powershell
powershell -ExecutionPolicy Bypass -File tools/package-release.ps1 -Version 0.1.0
# 输出 release/v0.1.0/pdf-reader-mcp-v0.1.0-windows-x64.zip 与 SHA256SUMS.txt
```

## 命令行

```text
pdf-reader                 以 MCP stdio 方式运行（客户端启动时使用）
pdf-reader --check         检查配置与 PDFium，退出码 0/1
pdf-reader --init-config   在 exe 旁生成带注释的 pdf-reader.toml
pdf-reader --config <PATH> 使用指定配置文件
```

## 配置

查找顺序：`--config` → 环境变量 `PDF_READER_CONFIG` → exe 同目录的 `pdf-reader.toml` → 内置默认值。
未知键会直接报错。

| 键 | 默认 | 说明 |
| --- | --- | --- |
| `max_file_size_mb` | 512 | 允许的最大 PDF（整个文件会载入内存） |
| `cache_size_mb` | 128 | 页文本缓存上限，0 关闭缓存 |
| `default_max_chars` | 20000 | `read_pdf` 默认字符预算 |
| `max_output_chars` | 400000 | 单次 `read_pdf` 字符硬上限 |
| `max_outline_entries` | 200 | `get_pdf_info` 默认目录条数 |
| `max_inline_image_mb` | 4 | 单次 `extract_pdf_images` 返回的图片数据上限 |
| `pdfium_library` | `auto` | `auto` = exe 同目录的库；否则为绝对路径 |
| `log_level` | `info` | error / warn / info / debug / trace |
| `log_to_file` | true | 在 exe 目录的 `logs/` 写按天滚动的日志 |

每个数值键都有对应环境变量（`PDF_READER_MAX_FILE_MB`、`PDF_READER_CACHE_MB`、
`PDF_READER_DEFAULT_MAX_CHARS`、`PDF_READER_MAX_OUTPUT_CHARS`、`PDF_READER_MAX_OUTLINE_ENTRIES`、
`PDF_READER_MAX_INLINE_IMAGE_MB`），另有 `PDF_READER_LOG_LEVEL`、`PDF_READER_LOG_TO_FILE`、
`PDF_READER_LOG`（tracing 过滤语法）与 `PDFIUM_DLL_PATH`（绝对路径）。

## 安全与设计

- **只从可信位置加载代码**：PDFium 只从 exe 所在目录或配置的绝对路径加载，配置文件也不会从当前目录读取。
  MCP 客户端常在任意项目目录里启动服务，从当前目录加载 DLL 或配置会导致代码注入。
- **stdout 只走协议**：所有日志写 stderr 和 exe 目录下的 `logs/`；日志不记录搜索词和密码。
- **单引擎线程**：PDFium 不是线程安全的，所有解析在一条专用线程上串行执行，请求队列有上限（满时返回忙碌错误），
  单次调用中的 panic 会被隔离为工具错误，进程继续服务。
- **内存有界**：文件大小上限、页缓存（按字节与页数双重限额）、单图像素上限、单次图片返回量上限。
- **从内存加载 PDF**：PDFium 在 Windows 上无法打开含多字节字符的路径，因此先读入内存再解析，中文路径可用。
- **按字符计数**：所有长度按 Unicode 字符计算，截断不会切碎中日文字符。

## 开发

```bash
cargo test                  # 单元测试 + 生成夹具 PDF 的引擎测试 + 真实 stdio 协议测试
cargo clippy --all-targets
cargo fmt --check
```

测试会在代码中逐字节生成一个夹具 PDF（4 页、元数据、嵌套目录、超长首页、两张内嵌图片），
不依赖外部文件。测试需要 PDFium，缺失时直接失败，而不是静默跳过。

`pdf_reader_mcp.py` 是最初的 pypdf 版本，仅作对照保留。

## 许可

MIT，见 [LICENSE](LICENSE)。发布包内的 `THIRD_PARTY_NOTICES.txt` 与 `licenses/pdfium/` 列出了
所有链接的 Rust crate 以及 PDFium（BSD-3-Clause / Apache-2.0）及其捆绑库的许可。
