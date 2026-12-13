# 快速预览中编辑 Markdown 源文件

## Goal

空格快速预览打开的 Markdown 保持 GitHub 风格渲染；按 Ctrl+E 可在同一张卡片内切到源码编辑，Ctrl+S 按原编码写回，退出编辑回到渲染阅读态。纯文本/代码现有的预览与编辑行为不变。

## 背景（已核实）

- 现在 `.md` 由 `load_text` 在 `is_markdown` 分支直接转成 `PreviewData::Markdown`（只解析前 64 KB、最多 400 行），`PreviewBody::Markdown` 只保存解析结果，没有可编辑的 `TextDoc`；`text_target()` 只认 `PreviewBody::Text`，所以 Ctrl+E 对 md 无效（`explorer_preview.rs:1475`、`6568`、`6991`）。
- 纯文本/代码已有一整套编辑能力：`TextDoc`、IME 组合、撤销/重做、查找、4 MiB 上限、按原编码/BOM/行尾保存、未保存守护（见 `.trellis/spec/arke-app/backend/quick-look-text.md`）。
- 把 `.md` 加进"自定义文本后缀"可以编辑，但会失去渲染；这是现有的逃生口，本任务不改变它的优先级。

## Requirements

- R1. **进入编辑**：渲染态按 Ctrl+E 切到源码，显示完整源文件（不受渲染的 400 行/64 KB 限制）；光标、选择、Ctrl+A/C/V、撤销重做、Delete/Backspace、IME 与纯文本编辑一致。
- R2. **保存**：编辑态 Ctrl+S 写回，编码、BOM、行尾沿用现有文本保存规则；不做 Markdown 解析→再序列化，文件内容只由用户输入决定（不重排表格、不改围栏后缀、不重写标记）。
- R3. **退出编辑**：Ctrl+E 或 Esc 第一次退出编辑；若有未保存改动，阅读态立即用当前缓冲区重新解析显示（不落盘）；无改动则显示原来的渲染结果。
- R4. **查找**：编辑态 Ctrl+F 在缓冲区查找；渲染阅读态不显示也不响应 Ctrl+F（渲染页没有查找实现）。页脚提示随状态变化：阅读态只有 Ctrl+E，编辑态为 Ctrl+S + Ctrl+F。
- R5. **未保存守护**：有关闭/切换/导航动作时沿用现有文本的"先保存"提示与确认，不静默丢弃缓冲区。
- R6. **限制沿用**：超过 4 MiB、远程路径、网络共享、只读目标按现有文本规则提示不可编辑/保存失败；侧边预览窗格保持只读渲染。
- R7. **非目标**：不做 WYSIWYG、块级编辑、渲染页内查找、自动保存；不改变自定义文本后缀把 `.md` 当纯文本的现有行为。

## Acceptance Criteria

- [ ] 空格打开 `.md` 显示渲染页；Ctrl+E 显示源码首行；输入后 Ctrl+S 磁盘内容更新；再次 Ctrl+E 或 Esc 回到渲染，内容与保存结果一致。
- [ ] CRLF + UTF-8 BOM 的 `.md` 保存后仍是 CRLF + BOM；未编辑行的字节与保存前完全一致（逐字节比对）。
- [ ] 编辑态 Ctrl+F 能查找并跳转；渲染态按 Ctrl+F 不打开查找条、不修改文件。
- [ ] 有未保存修改时关闭 Quick Look 或切换文件，出现现有"先保存"守护，内容不丢。
- [ ] `.txt` / `.rs` / `.json` 等纯文本与代码的预览、编辑、保存回归不变。
- [ ] 设置里把 `md` 填入"自定义文本后缀"后，`.md` 仍按纯文本预览（不渲染），行为与现在一致。
- [ ] 大于 4 MiB 的本地 md 与远程/共享路径按现有提示拒绝编辑。
- [ ] `cargo fmt --all`、`cargo lint`、相关 `cargo nextest` 全绿。

## Notes

- 代码、注释、测试用英文（仓库约定）。
- 渲染只解析前 400 行/64 KB 是有意为之（`TEXT_LINES`/`TEXT_HEAD`），编辑不受此限，只受 `EDIT_MAX` 4 MiB 限制。
- 技术设计见 `design.md`，执行计划见 `implement.md`。
