# Arke 插件开发指南（Plugin Development Guide）

本指南面向为 Arke 开发第三方插件（WASM Component Model 逻辑插件、纯数据主题包与文件图标包）的开发者。
Arke 插件契约固定为 WIT 包 `arke:plugin@1.0.0`（位于 `crates/plugins/wit/v1/`，SDK 内嵌一份字节一致的副本
`crates/plugin-sdk/wit/v1/`）。宿主使用 `wasmtime 51` 运行组件，采用三层信任模型：

| 来源 | 安装方式 | 是否需要签名 |
| --- | --- | --- |
| 官方源（R2 `https://xarke.180402.xyz/plugins/v1`） | 设置 › 插件 › 市场 | 需要（内置 Arke 公钥 + minisign） |
| 自定义 HTTPS 源 | 设置 › 插件 › 管理源（URL + 公钥） | 需要（该源配置的公钥） |
| 本地侧载 | `.xarke-plugin` 包 / 开发者模式挂载本地目录 | 不需要（仅本机） |

逻辑插件是一个 WASM 组件（`plugin.wasm` + `plugin.toml`），可导出以下可选接口：

- `actions`：右键动作（声明式表单）
- `preview`：文件预览
- `columns`：自定义列、状态徽章、属性元数据
- `search`：搜索提供者、命令面板命令、目录过滤器、内容搜索文本抽取器
- `ui`：侧边声明式面板（受控 UI 树 JSON）
- `hooks`：异步只读文件 / 导航生命周期事件（`on_startup`、`on_dir_changed`、`on_selection_changed`、
  `on_files_created`、`on_files_renamed`、`on_files_deleted`、`on_files_copied`）

纯数据插件不需要 `plugin.wasm`，只需 `plugin.toml` 中声明 `kind`：

- `kind = "theme"`：`assets/theme.json`，以语义调色板补丁的形式提供浅色 / 深色主题（缺失字段继承默认主题，
  宿主会校验必需令牌与对比度下限）。
- `kind = "icon-pack"`：`assets/icons.json` + `assets/icons/*.svg`，按扩展名或精确文件名覆盖文件列表图标
  （SVG 经宿主安全清洗，恶意 / 缺失条目自动回退默认图标）。

---

## 1. 环境准备

- Rust 稳定版工具链（edition 2024）与 `wasm32-wasip2` target：

  ```bash
  rustup target add wasm32-wasip2
  ```

- 本仓库内开发：示例都放在 `plugins/` 独立 Cargo workspace（`plugins/examples/*`），它们的 `plugin.wasm`
  由 `cd plugins && cargo build --release --target wasm32-wasip2` 生成，随后复制到对应插件目录并可用
  `cargo run -q -p xtask -- plugin-validate <插件目录>` 校验。
- 仓库外独立开发：在任意全新目录创建自己的 crate，用 **path 依赖**引用本仓库的 SDK：

  ```toml
  [dependencies]
  arke-plugin-sdk = { path = "C:/Users/14244/Desktop/Code/Arke/crates/plugin-sdk" }
  ```

  独立目录不需要加入任何 workspace（若在已有 workspace 内创建，请在 `Cargo.toml` 里写 `[workspace]` 使其独立）。

## 2. 创建第一个逻辑插件

目录结构（以 `hello` 为例）：

```text
hello/
├── Cargo.toml
├── plugin.toml
├── src/lib.rs
└── plugin.wasm        # 构建产物（cargo build 后复制到此处）
```

`Cargo.toml`：

```toml
[package]
name = "hello-plugin"
version = "1.0.0"
edition = "2024"

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
arke-plugin-sdk = { path = "C:/Users/14244/Desktop/Code/Arke/crates/plugin-sdk" }

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
panic = "abort"
```

`plugin.toml`（清单参考见第 4 节）：

```toml
[plugin]
id = "com.example.hello"
name = "Hello"
version = "1.0.0"
description = "A minimal Arke plugin"
author = "You"
api_version = "1"

[contributions.actions.hello]
label = "Say Hello"
description = "Greets the selected files"
target = "files"
min_selection = 1

[[contributions.actions.hello.form]]
id = "greeting"
label = "Greeting"
kind = "text"
required = true
default = "Hello"
```

`src/lib.rs`（SDK 的 `export_plugin!` 会导出 `arke:plugin/full` world 的 `init` 与全部扩展接口——未实现的
接口返回 `Err("not supported ...")` 即可，宿主只在插件声明了对应贡献点时才会调用）：

```rust
use arke_plugin_sdk::{
    actions, columns, form_value, hooks, preview, search, ui, FileRef, Guest, InitResult,
};

struct Hello;

impl Guest for Hello {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Hello".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

impl actions::Guest for Hello {
    fn run_action(
        action_id: String,
        files: Vec<FileRef>,
        form_values: Vec<(String, String)>,
    ) -> Result<String, String> {
        if action_id != "hello" {
            return Err(format!("unknown action `{action_id}`"));
        }
        let greeting = form_value(&form_values, "greeting").unwrap_or("Hello");
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        Ok(format!("{greeting}, {}!", names.join(", ")))
    }
}

impl preview::Guest for Hello {
    fn render_preview(
        _file: FileRef,
        _width: u32,
        _height: u32,
    ) -> Result<preview::PreviewOutput, String> {
        Err("not supported".into())
    }
}

impl columns::Guest for Hello {
    fn evaluate_columns(
        _files: Vec<FileRef>,
        _col_ids: Vec<String>,
    ) -> Result<Vec<Vec<String>>, String> {
        Err("not supported".into())
    }

    fn evaluate_cells(
        _files: Vec<FileRef>,
        _col_ids: Vec<String>,
    ) -> Result<Vec<Vec<columns::CellValue>>, String> {
        Err("not supported".into())
    }

    fn get_properties(_file: FileRef) -> Result<Vec<(String, String)>, String> {
        Err("not supported".into())
    }
}

impl search::Guest for Hello {
    fn query(_text: String, _scope: Option<String>) -> Result<Vec<String>, String> {
        Err("not supported".into())
    }

    fn query_hits(
        _text: String,
        _scope: Option<String>,
    ) -> Result<Vec<search::SearchHit>, String> {
        Err("not supported".into())
    }

    fn run_command(_cmd_id: String) -> Result<(), String> {
        Err("not supported".into())
    }

    fn run_command_context(
        _cmd_id: String,
        _dir: String,
        _selected: Vec<String>,
        _surface: String,
    ) -> Result<String, String> {
        Err("not supported".into())
    }

    fn match_filter(_file: FileRef) -> bool {
        false
    }

    fn extract_text(_file: FileRef) -> Result<String, String> {
        Err("not supported".into())
    }
}

impl ui::Guest for Hello {
    fn render_panel(_panel_id: String, _ctx: String) -> Result<String, String> {
        Err("not supported".into())
    }

    fn handle_event(_panel_id: String, _event: String) -> Result<String, String> {
        Err("not supported".into())
    }
}

impl hooks::Guest for Hello {
    fn on_event(_event: String) {}
}

arke_plugin_sdk::export_plugin!(Hello);
```

构建并放到插件目录：

```bash
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/hello_plugin.wasm plugin.wasm
```

校验：

```bash
cargo run -q -p xtask -- plugin-validate <hello 目录>
# valid: com.example.hello (Hello) v1.0.0 api 1
```

## 3. SDK 用法

`arke-plugin-sdk` 面向 guest，不依赖 `wasmtime`。主要导出：

- `export_plugin!(MyPlugin)`：生成组件导出（`world full` 的 `init` 与全部扩展接口）。
- `Guest`、`InitResult`、`FileRef`、`LogLevel` 以及 `actions` / `preview` / `columns` / `search` / `ui` / `hooks`
  接口 trait 与记录类型；`host` 模块是宿主能力（`host::log`、`host::notify`、`host::storage_get` 等）。
- `PreviewBuilder`：

  ```rust
  PreviewBuilder::markdown(file.name, "# Title\n\nBody").into_result()
  PreviewBuilder::svg("diagram.svg", svg_text).into_result()
  ```

- `FormBuilder` / `form_value` / `form_flag` / `form_i64`：构造或读取 `form-values` 键值对。
- `UiTreeBuilder`：构造宿主受控的声明式 UI 树（节点表 + 根索引），并支持宿主意图：

  ```rust
  let mut ui = UiTreeBuilder::new();
  let title = ui.styled_text("Status", "title", "default");
  let button = ui.button("refresh", "Refresh");
  let root = ui.column(&[title, button]);
  ui.keep_only(&[root]);
  // render-panel 返回纯树：
  let tree = ui.tree_json();
  // handle-event 返回新树 + 宿主意图：
  let response = ui.response_json(&[
      UiIntent::notify("done"),
      UiIntent::copy_text("hello"),
  ]);
  // 也可以用 parse_ui_event(&event_json) 解析宿主发回的控件事件。
  ```

  受控组件：`column` / `row` / `section` / `divider` / `spacer` / `text` / `styled_text` / `icon` / `badge` /
  `key_value` / `progress` / `empty_state` / `code_block` / `button` / `text_input` / `toggle` / `select` /
  `list` / `tree`。宿主限制：单树 ≤ 2000 节点、深度 ≤ 16、JSON ≤ 512 KiB、列表 / 树条目 ≤ 5000。
- 错误辅助：`invalid_argument` / `permission_denied` / `not_found` / `unsupported` / `io_error`，返回
  `PluginResult<T> = Result<T, String>` 中的错误文本。

### 用其他语言开发

WIT 契约是语言无关的，可使用 `wit-bindgen` 生态对应的工具链直接消费本契约：

- 契约包：`crates/plugins/wit/v1/`（或 SDK 内嵌的字节一致副本 `crates/plugin-sdk/wit/v1/`），包名
  `arke:plugin@1.0.0`。
- Rust：`wit-bindgen`（SDK 即封装它）；Rust 以外的语言（Go / JavaScript 的 ComponentizeJS / Python 的
  componentize-py 等）请把 `world full`（或只导出需要的接口，见 `world.wit`）生成为组件并导出对应
  `arke:plugin/<interface>@1.0.0` 接口，打包时仍是 `plugin.toml` + `plugin.wasm`。
- 官方 compress-excel / convert-image 使用较轻量的 `world guest`（只需 `init` + `actions` + `preview`）。

### 宿主能力与权限对照

`host` 接口中的每个函数都需要清单开启对应权限（默认全部关闭）：

| 权限 | 能力 |
| --- | --- |
| `fs_read_selected` | 按调用读取宿主授权（选中）的文件：`host::read_file` |
| `fs_write_selected` | 按调用写回授权文件：`host::write_file` |
| `fs_create_sibling` | 在授权文件旁创建唯一兄弟文件：`host::create_sibling` |
| `fs_read_dir` | 枚举授权目录 |
| `clipboard` | `host::set_clipboard` |
| `notify` | `host::notify` |
| `storage` | 插件私有持久化存储：`host::storage_get` / `storage_set` / `storage_delete` |
| `net_hosts = ["api.example.com"]` | 通过宿主代理发起 HTTPS 请求：`host::http_fetch`（仅白名单域名） |
| `high_memory` | 线性内存上限从 128 MiB 提升到 512 MiB |
| `hooks` | 订阅 `contributions.hooks` 生命周期事件 |

## 4. 清单（`plugin.toml`）参考

`[plugin]`：`id`（反域名、小写，如 `com.example.hello`）、`name`、`version`（semver）、`description`、`author`、
`api_version = "1"`、可选 `kind = "logic" | "theme" | "icon-pack"`（缺省为逻辑插件）。

`[permissions]`：见上表；另有 `fs_write_selected`、`hooks` 等布尔开关，未列出的字段会报错（deny-by-default）。

`[contributions]`：

- `actions.<id>`：`label`、`description`、`group`、`extensions`、`target = "files" | "folders" | "both"`、
  `min_selection` / `max_selection`、`form = [...]`（字段 `kind = "radio" | "select" | "number" | "range" | "checkbox" | "text"`）。
- `[contributions.preview]`：`label`、`extensions`、`priority = "fallback" | "override"`。
- `[[contributions.columns]]`：`id`、`label`、`default_width`、`align`、`sort`、`extensions`、`target`。
- `[[contributions.badges]]`：`id`、`label`、`extensions`、`target`。
- `[contributions.properties]`：`label`、`extensions`、`target`。
- `[contributions.search]`：`[[contributions.search.providers]]`（`id`、`label`、`prefix`、`global`、`extensions`）
  与 `[[contributions.search.commands]]`（`id`、`label`/`title`、`description`、`changes_files`）。
- `[[contributions.filters]]`：`id`、`label`、`description`、`extensions`、`target`。
- `[[contributions.text_extractors]]`：`id`、`label`、`extensions`（必填）。
- `[[contributions.ui]]`：`id`、`title`、`icon`（受限图标名白名单或内联 SVG）、`dock = "left" | "right"`、`order`。
- `[contributions] hooks = ["on_startup", ...]`（事件白名单：`on_startup`、`on_dir_changed`、
  `on_selection_changed`、`on_files_created`、`on_files_renamed`、`on_files_deleted`、`on_files_copied`；
  必须同时声明 `permissions.hooks = true`）。

纯数据主题包 `assets/theme.json`：

```json
{
  "name": "Ocean",
  "light": {
    "surface": "#fbfcfe",
    "ink": "#16202c",
    "signal": "#0b5fd0",
    "on_signal": "#ffffff",
    "ground": "#eef2f7"
  },
  "dark": {
    "surface": "#141b24",
    "ink": "#e6edf5",
    "signal": "#6cb6ff",
    "on_signal": "#0c1520"
  }
}
```

每个分节必需 `surface` / `ink` / `signal` / `on_signal`，可选 `ground` / `overlay` / `danger` /
`danger_surface` / `synced` / `diff_unique` / `diff_changed` / `veil`；对比度下限：`ink` 对 `surface` ≥ 4.5、
`on_signal` 对 `signal` ≥ 3.0、`signal` 对 `surface` ≥ 3.0、`ink` 对 `ground`（若提供）≥ 3.0。
安装并启用后，在 设置 › 外观 › 插件主题 选择；卸载 / 禁用会自动回退默认主题。

纯数据图标包 `assets/icons.json`：

```json
{
  "extensions": { "rs": "icons/rust.svg", "toml": "icons/config.svg" },
  "names": { "Cargo.lock": "icons/config.svg" }
}
```

- 映射值必须是 `assets/` 下的相对路径（拒绝 `..` / 绝对路径 / 符号链接越界）；
- SVG 最大 16 KiB，与 UI 图标共用安全白名单（仅 `svg`/`g`/`path`/`circle`/`rect`/`line`/`polyline`/`polygon`/`ellipse`
  与安全属性；拒绝 `<script>`、`<foreignObject>`、事件属性、外链、`style`、`url()` 等）；
- 损坏、缺失或未通过清洗的条目在加载时被忽略并回退 Arke 默认图标，不会导致插件安装失败。

## 5. 本地调试与热重载

1. **本地安装 `.xarke-plugin`**（最接近发布形态）：

   ```bash
   cargo run -q -p xtask -- plugin-pack <插件目录> --out <输出目录>
   ```

   然后在 Arke：设置 › 插件（已安装页）工具栏点「加载本地包」，选择生成的 `.xarke-plugin`。

2. **开发者模式挂载目录（热重载）**：
   - 设置 › 插件 › 内置 → 打开「开发者模式」；
   - 已安装页工具栏会出现「加载本地目录」，选中包含 `plugin.toml` + `plugin.wasm` 的插件目录即挂载为本地插件；
   - 宿主每次调用都会从该目录重新加载组件（引擎按内容 SHA-256 缓存编译产物），所以改完代码
     ```bash
     cargo build --release --target wasm32-wasip2 && cp target/wasm32-wasip2/release/<crate>.wasm <插件目录>/plugin.wasm
     ```
     后，下一次动作 / 预览 / 面板渲染即使用的是新组件，无需重启 Arke；
   - 钩子分发会按插件版本缓存组件实例（保留熔断计数）：调试钩子时请递增 `plugin.toml` 的 `version`（或重新挂载 / 重启）；
   - 纯数据插件（`kind = "theme"` / `"icon-pack"`）同样可以直接挂载目录，不需要 `plugin.wasm`。

3. **纯数据插件调试**：修改 `assets/theme.json` / `assets/icons.json` 后，重新触发安装或重启 Arke 即可看到效果；
   主题可选条目出现在 设置 › 外观，图标覆盖实时反映在文件列表。

4. **日志**：插件里用 `host::log(LogLevel::Info, "...")` 写日志（受 `log` 记录上限限制）；宿主侧插件失败会记录
   `log::warn!`，并计入熔断器（连续失败达到阈值后暂停调用，稍后半开探测）。

## 6. 权限与安全最佳实践

- **最小权限**：只声明真正需要的权限。`fs_*` 权限是按调用授权的——宿主只把本次调用涉及（或用户选中）的路径交给插件；
  `net_hosts` 只写主机名并配合 `https://`。
- **钩子是异步只读广播**：`on_event` 在后台分发线程执行，单次 1s 超时；队列容量 256，队满丢弃最旧事件；
  `on_dir_changed` / `on_selection_changed` 做 100ms 尾节流合并。钩子失败不会影响文件操作或导航，请不要在钩子里做重活。
- **不要阻塞**：动作 / 预览 / 列求值 / 面板调用都有严格超时（动作 300s、预览按调用、列 2s、搜索 500ms、UI 2s、
  钩子 1s），CPU 密集循环会被 epoch 中断并触发熔断。
- **输入不可信**：面板返回的 JSON 经过严格 schema 校验；不要拼接 HTML/脚本，SVG 必须遵守安全白名单。
- **隐私**：插件私有数据放在 `host::storage_*`（宿主存储于插件数据目录）；不要把密钥或用户隐私写进日志 / 通知。
- **版本与契约**：`api_version` 必须为 `"1"`；修改契约（WIT）会导致 SDK 一致性测试失败，请同步 `crates/plugins/wit/v1`
  与 `crates/plugin-sdk/wit/v1`。
- **发布安全**：R2 上的索引与包都必须附带 minisign 签名，信任根为 Arke 内置公钥（官方源）或用户为自定义源配置的公钥。

## 7. 打包、签名与发布

在仓库根目录执行：

```bash
# 1) 校验清单与产物（逻辑插件编译 plugin.wasm；纯数据插件校验 assets）
cargo run -q -p xtask -- plugin-validate <插件目录>

# 2) 打包 .xarke-plugin 并生成 .sha256（默认输出 dist/plugins/packages/<id>/<version>/）
cargo run -q -p xtask -- plugin-pack <插件目录> [--out <目录>]

# 3) 用发布私钥签名（MINISIGN_SECRET_KEY 环境变量指向私钥文件；trusted_comment 绑定包名/id/版本）
cargo run -q -p xtask -- plugin-sign <dist/plugins/packages/<id>/<version>/<id>-<version>.xarke-plugin>

# 4) 汇总 dist/plugins/packages/** 生成 registry.json、签名并用 cf CLI 上传到 R2（--dry-run 只生成并打印命令）
cargo run -q -p xtask -- plugin-publish --dry-run
cargo run -q -p xtask -- plugin-publish [--bucket xarke]
```

仓库对象布局（官方 R2 桶 `xarke`）：

```text
plugins/v1/registry.json  (+ registry.json.minisig)
plugins/v1/packages/<id>/<version>/<id>-<version>.xarke-plugin  (+ .minisig, + .sha256)
```

`registry.json` schema 1：`{ "schema": 1, "plugins": [{ "id", "name", "description", "author",
"versions": [{ "version", "min_api_version", "max_api_version", "package", "sha256", "size" }] }] }`。

- **提交官方仓库**：把插件目录（含 `plugin.wasm` 或纯数据资产）提交 PR 到 Arke 仓库 `plugins/` 下，由维护者用发布密钥执行上述
  pack / sign / publish 流程。
- **自托管源**：把同样布局的目录部署到任意 HTTPS 站点（CORS 无需特殊配置），再在 Arke 设置 › 插件 › 管理源
  添加源名称、HTTPS base URL（指向含 `registry.json` 的目录，例如 `https://plugins.example.com/v1`）与公钥；
  源启用后市场页会拉取其索引，安装时按该源公钥验签与校验 SHA-256。
- **本地安装**：无需签名，直接「加载本地包」或开发者模式挂载目录即可。

## 8. 官方示例模板（`plugins/examples/`）

| 目录 | 覆盖扩展点 | 类型 |
| --- | --- | --- |
| `actions-demo` | 动作 + 声明式表单（`FormBuilder` / `form_value` / `form_flag`） | WASM |
| `preview-demo` | 预览器（`PreviewBuilder::markdown`） | WASM |
| `columns-demo` | 自定义列 + 状态徽章 + 属性（`evaluate-cells` / `get-properties`） | WASM |
| `search-demo` | 搜索提供者 + 命令 + 文本抽取器（`search` 接口 + `host::read_file`） | WASM |
| `ui-demo` | 侧边声明式面板（`UiTreeBuilder` / `UiIntent` / 控件事件 / `host::storage_*`） | WASM |
| `hooks-demo` | 生命周期事件钩子（`permissions.hooks` + `hooks::on_event`） | WASM |
| `theme-ocean` | 纯数据主题包（`assets/theme.json`） | 纯数据 |
| `icon-pack` | 纯数据文件图标包（`assets/icons.json` + SVG） | 纯数据 |

构建与校验全部示例（仓库根目录）：

```bash
cd plugins && cargo build --release --target wasm32-wasip2 && cd ..
for d in plugins/examples/*/; do cargo run -q -p xtask -- plugin-validate "$d"; done
```

（WASM 示例需把 `plugins/target/wasm32-wasip2/release/example_*.wasm` 复制为对应目录的 `plugin.wasm`，
仓库里已提交与源码一致的产物。）

---

## English Quick Start

Arke plugins are WASM Component Model components speaking WIT package `arke:plugin@1.0.0`
(`crates/plugin-sdk/wit/v1/`, mirrored byte-for-byte from `crates/plugins/wit/v1/`).

```bash
rustup target add wasm32-wasip2
```

1. Create a crate depending on `arke-plugin-sdk` (path dependency to this repo's `crates/plugin-sdk`).
2. Write `plugin.toml` (`id`, `name`, `version`, `api_version = "1"`, `[permissions]`, `[contributions]`).
3. Implement `Guest` (`init`) plus the interfaces you use (`actions::Guest`, `preview::Guest`,
   `columns::Guest`, `search::Guest`, `ui::Guest`, `hooks::Guest`), then call
   `arke_plugin_sdk::export_plugin!(MyPlugin);`. Builders: `PreviewBuilder`, `UiTreeBuilder`,
   `FormBuilder`; helpers: `form_value`, `form_flag`, `form_i64`, `parse_ui_event`, `UiIntent`.
4. Build: `cargo build --release --target wasm32-wasip2`, copy the `.wasm` to `plugin.wasm` next to
   `plugin.toml`.
5. Validate & pack from the Arke repo root:
   `cargo run -q -p xtask -- plugin-validate <dir>` then `plugin-pack <dir>`, `plugin-sign <pkg>`,
   `plugin-publish` (R2 layout: `plugins/v1/registry.json` plus
   `plugins/v1/packages/<id>/<version>/<id>-<version>.xarke-plugin{,.minisig,.sha256}`).
6. Debug locally: Settings › Plugins › Load local package (`.xarke-plugin`) or enable Developer mode and
   mount the plugin folder — mounted folders are reloaded on every call, so rebuilding `plugin.wasm`
   applies without restarting Arke (bump the manifest version when debugging hooks).

Pure-data plugins need no `.wasm`: `kind = "theme"` with `assets/theme.json` (semantic palette patch,
contrast-checked) or `kind = "icon-pack"` with `assets/icons.json` plus sanitized SVGs under `assets/icons/`.
See `plugins/examples/` for a complete template per extension point.
