# pdf-reader

面向 MCP 客户端的本地 PDF 读取服务：`read_pdf`、`get_pdf_info`、`search_pdf` 三个工具，走 stdio 传输。

Rust 重写版（PDFium + rmcp）。原 `pdf_reader_mcp.py` 保留作参考，功能已被本服务取代。

## 为什么是 Rust + PDFium

重写前的实测对比（同一批中英文 PDF，取第 1 页）：

- `pdf-extract`：中文 PDF 直接 panic，且丢失全部 CJK 字符，不可用。
- `pdf_oxide`：功能完整，但打开+抽取需要 0.1-4.4 秒。
- **PDFium（Chromium 引擎）**：16-33 毫秒，CJK 文本、目录、元数据最稳。

因此 PDFium 负责解析与文本抽取，Rust 负责并发、缓存、预算和协议。

## 工具

失败统一以 MCP 工具错误返回（`isError: true`），不再用 `"Error: ..."` 伪装成功。

### `read_pdf`

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `file_path` | 是 | PDF 路径，支持相对路径、引号、`~` |
| `pages` | 否 | 1 起始页码：`3`、`1-5`、`2,7,10-12`、`-5`、`10-`、`all` |
| `max_chars` | 否 | 返回字符上限（字符数而非字节），默认 20000 |
| `password` | 否 | 加密 PDF 的密码 |

每页带 `--- Page N/M (字符数) ---` 头。超出预算时给出精确续读提示：

```text
--- Page 1/8 (1469 chars) ---
...

[Truncated: the 600 char output budget was reached inside page 1 (returned its first 563 of
1469 chars). Use pages="1-8" to continue from the start of page 1, or pages="2-8" to skip the
remaining 906 chars of it. The configured cap is max_output_chars.]
```

### `get_pdf_info`

页数、PDF 版本、文件大小（KB/MB/GB + 精确字节）、加密状态与加密算法、元数据、目录树。

```text
File: report.pdf
Absolute Path: G:\docs\report.pdf
File Size: 7.2 MB (7,600,406 bytes)
Pages: 39
PDF Version: 1.7
Encrypted: false

Metadata:
  Title: ...
Table of Contents / Outline (33 entries):
  - Introduction (Page 2)
    - Infra Debugging Loop (Page 7)
```

加密文档未给密码时仍返回文件名、大小和 `Encrypted: true`，并提示补 `password`。

### `search_pdf`

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `file_path` | 是 | PDF 路径 |
| `query` | 是 | 按字面量匹配（自动转义正则元字符） |
| `max_matches` | 否 | 片段上限，默认 15，最大 200 |
| `context_chars` | 否 | 命中前后上下文字符数，默认 150 |
| `pages` | 否 | 限定搜索页码，语法同 `read_pdf` |
| `case_sensitive` | 否 | 默认 `false` |
| `password` | 否 | 加密 PDF 的密码 |

## 与 Python 版本的差异

- 引擎换成 PDFium：速度提升约一个数量级，CJK 文本质量更好，并能原生读取目录书签。
- 修掉字符预算按字节计算的问题（中文/日文会被砍到约 1/3）。
- 截断续读提示不再猜页码，直接给出"第几页第几个字符 + 两条继续命令"。
- 支持 `password`、`search_pdf.pages`、`case_sensitive`、`-5` / `10-` 开放区间、Unicode 破折号。
- 非法页码语法会报错并指出具体 token，而不是静默丢弃后返回空结果。
- 失败返回 MCP 工具错误，而不是成功文本。
- 跨调用页文本缓存（按文件大小 + 修改时间失效，按字符数限额淘汰）。
- 扫描版 PDF 会明确提示"无可抽取文本，需要 OCR"。
- 结构化日志写入可执行文件目录的 `logs/`，stdout 只保留协议帧。

## 构建

需要 Rust 1.90+。PDFium 以动态库方式加载，不进仓库：

```bash
# Windows
powershell -ExecutionPolicy Bypass -File tools/fetch-pdfium.ps1

# Linux / macOS
bash tools/fetch-pdfium.sh

cargo build --release
```

产物位于 `target/release/pdf-reader.exe`，PDFium 由 `build.rs` 自动复制到同目录。也可以把 `pdfium.dll`
放在任意位置并用 `PDFIUM_DLL_PATH` 指定。

自检与生成配置：

```bash
pdf-reader --check          # 检查配置、PDFium 绑定与限额，退出码 0/1
pdf-reader --init-config    # 在可执行文件旁生成带注释的 pdf-reader.toml
pdf-reader --help
```

打包发布版本：

```powershell
powershell -ExecutionPolicy Bypass -File tools/package-release.ps1 -Version 0.1.0
# 输出 release/v0.1.0/{pdf-reader.exe, pdfium.dll, pdf-reader.toml}
```

## MCP 客户端配置

```json
{
  "mcpServers": {
    "pdf-reader": {
      "command": "G:/coding/agent-mcp/release/v0.1.0/pdf-reader.exe",
      "args": []
    }
  }
}
```

`pdfium.dll` 必须与 exe 同目录，或通过 `PDFIUM_DLL_PATH` 指定；日志写在 exe 同级的 `logs/`。

## 配置

查找顺序：`--config` → `PDF_READER_CONFIG` → exe 同目录 `pdf-reader.toml` → 当前目录 → 内置默认值。
未知键会报错，避免拼写错误静默生效。

| 键 | 默认 | 说明 |
| --- | --- | --- |
| `max_file_size_mb` | 512 | 允许的最大 PDF（文件整体载入内存） |
| `cache_size_mb` | 128 | 页文本缓存上限（0 关闭） |
| `default_max_chars` | 20000 | `read_pdf` 未给 `max_chars` 时的预算 |
| `max_output_chars` | 400000 | 单次返回字符硬上限 |
| `max_outline_entries` | 200 | `get_pdf_info` 目录条数 |
| `pdfium_library` | `auto` | 或显式指定库路径 |
| `log_level` | `info` | error/warn/info/debug/trace |
| `log_to_file` | true | 写 exe 目录下的滚动日志 |

环境变量：`PDF_READER_CONFIG`、`PDF_READER_LOG`、`PDFIUM_DLL_PATH`，以及 `PDF_READER_MAX_FILE_MB`、
`PDF_READER_CACHE_MB`、`PDF_READER_DEFAULT_MAX_CHARS`、`PDF_READER_MAX_OUTPUT_CHARS`、
`PDF_READER_MAX_OUTLINE_ENTRIES`、`PDF_READER_LOG_LEVEL`、`PDF_READER_LOG_TO_FILE`。

## 设计要点

- **单引擎线程**：PDFium 非线程安全，所有解析串行在一条线程上，工具 handler 只 await `oneshot`，
  不阻塞 Tokio 运行时。
- **一律从内存加载**：PDFium 在 Windows 上打不开含多字节字符的路径，因此先 `fs::read` 再
  `load_pdf_from_byte_slice`，顺带解决 `\\?\` 长路径问题。
- **字符预算**：所有长度按 Unicode 字符计数，切片走 `char_indices`，中文/日文/emoji 都不会切碎。
- **缓存键**：路径 + 文件大小 + 修改时间 + 页码；文件改动后自动失效。
- **panic 隔离**：每次工具调用 `catch_unwind`，畸形 PDF 只让单次调用失败，进程继续服务。

## 开发

```bash
cargo test        # 单元测试 + 生成夹具 PDF 的集成测试 + 真实 stdio 协议测试
cargo clippy --all-targets
cargo fmt
```

集成测试会手写一个 4 页夹具 PDF（含元数据、三级目录、超长首页），不依赖外部素材；缺少 PDFium 时自动跳过。

## 已知限制

- 扫描版 PDF 没有文本层，需要 OCR（本服务不做 OCR）。
- PDFium 只报告落在页面框内的字形，极端排版（超长单行、文字超出页面）可能丢字。
- 加密 PDF 必须提供密码才能读内容；无密码时只能报告文件级信息。
- PDFium 与 pypdf 的抽取顺序、换行位置不完全一致。
- `search_pdf` 是字面量匹配，不支持正则或模糊搜索。
