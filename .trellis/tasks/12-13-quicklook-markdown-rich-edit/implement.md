# Implement: Quick Look Markdown 就地富编辑

## 1. Core 行模型

- [x] `crates/core/src/markdown_edit.rs`：`Doc::parse`、`Kind`、`Line`、fence/quote/list/heading/
  task/table/rule/blank 判定。
- [x] 行前缀剥离与 `content` 范围；fence 语言；列表序号与 depth；表格行整行是 content。
- [x] 单测覆盖标题、列表、引用、fence、空行、CRLF 输入、表格单元格与转义竖线。

## 2. 行内投影

- [x] `Inline` 扫描：粗体、斜体、删除线、代码、链接、图片、转义、未闭合回退字面。
- [x] `display_to_source` / `source_to_display`，边界优先落到标记内侧。
- [x] `runs`/`links` 与 `arke_core::markdown` 的 `Style` 复用。
- [x] 单测：中文、emoji、链接 URL 隐藏、代码内不再解析、转义星号。

## 3. 布局与绘制

- [x] `crates/app/src/explorer_rich.rs`：`Layout`/`Laid`，按 revision/width/zoom/active line 缓存。
- [x] 活动行用源码，非活动行用投影文本。
- [x] 块背景：代码卡片、引用条、表头 wash、分隔线；前缀：项目符号、序号、任务框、fence 语言。
- [x] `WrappedLine::paint` + 光标/选区/查找矩形；焦点态。
- [x] `rich_reveal(line)` 滚动跟随。

## 4. 接入 Explorer

- [x] `PreviewBody::Markdown` 编辑时用 `rich_body`，删除分栏调用与相关字段。
- [x] 鼠标 down/move/up：定位、拖选、双击选词；活动行/表格单元格分别命中。
- [x] `text_target` / `text_editing` / `text_findable` / `markdown_page_open` 分支整理。
- [x] 页脚沿用编辑态的保存/查找提示，不再显示分栏。

## 5. 保存与降级

- [x] 行数 ≤ 400、字节 ≤ 64 KB 检查，超出回退源码编辑并提示。
- [x] Ctrl+S、未保存关闭确认、外部修改/远程只读等现有守卫不变。

## 6. M2/M3

- [x] 任务框点击切换 `[ ]`/`[x]`。
- [x] 表格网格：表头加粗、等宽列、单元格源码区间；点击单元格进入整行源码编辑。
- [x] Ctrl+F 命中高亮与跳转（含表格行内的源码区间映射）。
- [x] 性能：上限 400 行；布局按 revision/宽度/缩放/活动行缓存，仅绘制视口附近行。

## 7. 测试与验收

- [x] `tests_quick_look_text.rs` 新增：进入富页、输入、隐藏标记、点击行内/任务框、表格单元格、
  IME、查找跳转、Esc、保存、400 行降级。
- [x] `cargo fmt --all`。
- [x] `cargo nextest run -p arke-app quick_look`（62 项）。
- [x] scoped clippy（排除仓库既有告警）无新增。
- [x] 更新 spec `quick-look-text.md`、changeset、PRD 勾选。
