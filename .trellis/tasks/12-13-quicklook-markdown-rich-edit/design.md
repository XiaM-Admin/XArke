# Design: Quick Look Markdown 就地富编辑

## 决策摘要

- 不重写 `TextDoc`：源码仍是唯一真相，富编辑视图只是它的另一种画法；输入、撤销、IME、保存、
  未保存守护全部沿用。
- 按**行**建模，不按 AST 建模：每行记住自己的源码范围、块前缀（`## `、`- `、`> `、fence）和
  可编辑内容范围。编辑只改内容字节，前缀与未涉及的行一个字节不动。
- 光标所在行显示原始源码（标记淡化）；其余行把行内标记隐藏后按样式绘制。这样编辑不需要行内
  “显示位置 ↔ 源码位置”的反向投影，点击时只做一次正向换算。
- 新增视图模块 `explorer_rich.rs`；模型与投影放 `arke-core::markdown_edit`，可在无窗口测试。

## 数据模型

```rust
// arke-core/src/markdown_edit.rs

pub struct Doc {
    pub lines: Vec<Line>,
    pub text: String,
}

pub struct Line {
    pub source: Range<usize>,   // 整行，不含换行
    pub prefix: Range<usize>,   // 隐藏的块标记（"## "、"- "、"> "、fence 行）
    pub content: Range<usize>,  // 可编辑内容，source 内
    pub kind: Kind,
    pub depth: u8,              // 列表/引用嵌套，用于缩进
}

pub enum Kind {
    Paragraph,
    Heading(u8),
    Bullet,
    Ordered(u64),
    Task(bool),
    Quote,
    Code,                       // fenced code 内的一行
    Fence { lang: String, open: bool },
    Table,
    Rule,
    Blank,
}
```

`Doc::parse(text)` 线性扫一遍：

- 维护 fence 状态（` ``` ` / `~~~`，长度、语言）。
- 普通行依次剥离 `>`、缩进、列表标记、任务框、标题 `#`；剥掉的部分进 `prefix`，剩余为 `content`。
- `---`、`***`、`___` 只有标记的行是 `Rule`；空行是 `Blank`；表格行以 `|` 开头或结尾判定。
- fence 的开/闭行 `content` 为空、显示成语言条或收尾；代码行整行是内容。

行内投影：

```rust
pub struct Inline {
    pub text: String,            // 显示文本（不含隐藏标记）
    pub runs: Vec<Run>,          // 样式，长度覆盖 text
    pub links: Vec<String>,
    pub map: Vec<Boundary>,      // 显示边界 -> 源码偏移
}

pub struct Boundary { pub display: usize, pub source: usize }
```

扫描 `**`、`__`、`*`、`_`、`~~`、反引号、`[label](url)`、`![alt](url)`、反斜杠转义。
未闭合的标记按字面显示。`display_to_source` 在隐藏标记边界上优先落到标记**内侧**，
`source_to_display` 对落在隐藏标记内的位置取最近的可见边界。

## 视图

`crates/app/src/explorer_rich.rs`：

- `rich_body(&Explorer, text: &Rc<TextDoc>, zoom) -> AnyElement`：一个 `overflow_y_scroll` 容器，
  内部高度 = 所有行布局高度之和，画布负责绘制。
- `RichLayout`：按 `(text revision, width, zoom, active line)` 缓存；每行一个
  `LaidLine { top, height, indent, gutter, wrapped: WrappedLine, map }`。
  活动行用 `Line.content` 原文，其他行用 `Inline::text`。
- 绘制：
  - 背景：代码块卡片、引用竖线、表格斑马纹、选中高亮。
  - 前缀：标题不画 `#`，列表画 `•` / 序号，任务画方框，引用画竖线；缩进按 `depth`。
  - 文本：`WrappedLine::paint`，样式来自 `text_run()`（复用 `explorer_markdown` 的 run 构造）。
  - 光标：`WrappedLineLayout::position_for_index(col - content.start)`；焦点在编辑器时绘制。
- 命中：鼠标坐标 → 行（按 top/height）→ `WrappedLineLayout::index_for_position` → 显示偏移 →
  `Inline::display_to_source` → `TextSel { line, col }`。
- 选区：`look_text_sel` 的 anchor/head 是源码位置；每行把源码区间投到显示区间，按换行边界
  分成多个矩形绘制。

## 输入

- 键盘、IME、剪贴板、撤销继续走 `Explorer` 现有的文本编辑方法（`text_key_edit`、`TextDoc`、
  `EntityInputHandler`）。它们操作 `(line, col)`，与富视图的行号/源码列一致。
- `text_target()` 已包含 Markdown；`text_editing()` 分支改为返回富视图，不再调用
  `look_text_body` 的分栏。
- 活动行 = `look_text_sel.head.line`。每次 `cx.notify()` 后按新 revision 重建布局。
- Ctrl+F：复用 `text_find`，命中位置落在源码上；绘制时把命中范围投到显示区间高亮。
- 滚动跟随：`rich_reveal(line)` 用布局的 top 设置 `look_scroll` 偏移，替代 `text_reveal`。

## 保存与降级

- Ctrl+S 仍走 `text_save` / `save_in_background`，字节由 `TextDoc` 生成，编码/BOM/EOL 逻辑不动。
- 进入富编辑前检查行数 ≤ 400、head ≤ 64 KB；超出则回退现有源码编辑，并在页脚提示。
- 解析失败（理论上不会）回退源码编辑，绝不写盘。

## 分期

- **M1**：`markdown_edit` 行模型 + 富布局/绘制 + 光标/选区/输入/保存；行内标记在活动行显示、
  其余行也先按源码显示（不隐藏），先验证块级样式与编辑链路。
- **M2**：行内投影与隐藏标记、链接/代码样式、点击换算、查找高亮。
- **M3**：任务框点击、表格网格与单元格编辑、降级提示、性能与无障碍收尾。

## 测试

- core：行解析（标题/列表/引用/fence/任务/表格/空行）、行内投影（粗体/斜体/代码/链接/转义/
  中文/emoji）、`display_to_source` / `source_to_display` 边界。
- app：Ctrl+E 后 `rich-md` 存在且无分栏；输入后 buffer 正确；活动行显示源码、非活动行隐藏标记；
  点击行内文字定位；Esc 回阅读；Ctrl+S 写回；任务框点击；表格单元格编辑。
- 回归：`cargo nextest run -p arke-app quick_look`。

## 风险

- 比例字体 + 中文 + 自动换行下的光标/选区矩形是主要工作量；`WrappedLineLayout` 已提供
  `position_for_index` / `index_for_position`，但跨换行选区要自己拆矩形。
- 行级模型不处理跨行合并（Backspace 在行首不并段）、嵌套列表的复杂缩进；先保证不丢字节，
  后续再补块级操作。
- 表格单元格编辑需要把单元格源码区间映射回行；M3 单独实现，失败时退回整行源码编辑。
