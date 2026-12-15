# 邮件 MSG 的空格快速预览

## Goal

空格快速预览 Outlook `.msg` 邮件：卡片里显示主题、发件人、收件人（含抄送）、发送时间、正文，以及附件清单（名称 + 大小）。侧栏预览窗格与空格快速预览共用同一份渲染，滚动、缩放沿用现有行为。

## 背景（已核实）

- `.msg` 不在 `arke_core::filetype` 的扩展名表里，`kind_for_extension("msg")` 返回 `FileKind::Other`；`load()`（`crates/app/src/explorer_preview.rs:1366`）没有对应分支，空格只会显示大图标加系统类型名（`preview_body` 的 `Nothing` 分支）。
- 仓库里没有 OLE 复合文档（CFB）解析：`arke_core::office` 只读 OOXML 的 zip + XML，`.doc`/`.xls`/`.ppt` 明确不解析；CFB 魔数只在识别"加密 OOXML"时用来报 `OfficeError::Protected`。
- 现成的接入路径：`load()` → `PreviewData` → `apply()`（`explorer_preview.rs:2251` 一带）→ `PreviewBody` → 侧栏 `preview_body()`（`:5093`）与快速预览 `look`（`:12180` 起）。Office 文档已经走通这两条路径，可以照搬形状。
- 应用已有一个 ANSI 解码入口：`Shell::decode_ansi`（文本预览 `decode_text` 用它），`arke_core::archive` 也以 `&dyn Fn(&[u8]) -> String` 的形式接收它。`.msg` 的 8 位字符串/正文同样需要按本机 ANSI 代码页解码。

## Requirements

- R1. **类型识别**：`.msg` 归为新的 `FileKind::Mail`；列表图标为信封，类型列显示本地化的"Outlook 邮件"，大小统计归入"文档"类。
- R2. **卡片内容**：主题（无主题时用文件名兜底）、发件人（`姓名 <地址>`）、收件人、抄送、发送时间（本地时区）、正文。
- R3. **正文来源优先级**：`PR_BODY`（纯文本）→ `PR_RTF_COMPRESSED`（LZFu 解压后转文本）→ `PR_HTML`（去标签转文本）。纯文本优先是因为它就是 Outlook 自己生成的阅读版正文；只有 RTF/HTML 时才解析它们。
- R4. **附件清单**：名称 + 大小；没有附件时不显示这一节。附件只列不提取。
- R5. **中文正确**：Unicode 属性（`001F`）优先；只有 8 位属性（`001E`）时按应用 ANSI 代码页解码。RTF 里 `\uN`（含回退字符）、`\'hh`、`\par`/`\line`/`\tab` 要处理；HTML 里常见实体与 `<p>/<br>/<div>/<li>/<tr>` 要换行。
- R6. **异常不崩**：非 CFB、损坏的 CFB、不是邮件、超过 `MAX_FILE`（50 MB）都返回 `PreviewData::Unreadable(原因)`，后台线程读取，和 Office 的失败表现一致。
- R7. **两处一致**：侧栏与快速预览渲染同一份数据；快速预览有滚动条、跟随现有文字缩放。
- R8. **非目标**：不提取/打开附件，不渲染 HTML 样式、图片、表格样式，不解析 `.eml`/`.pst`/`.ost`，不写文件，不做查找/编辑。

## Acceptance Criteria

- [ ] 空格打开 `.msg` 显示主题、发件人、收件人、时间与正文；空格/Esc 关闭照旧。
- [ ] 中文主题、中文正文、中文附件名正确显示，UTF-16 与 GBK(ANSI) 两种来源都不乱码。
- [ ] 只有 RTF 正文的邮件显示段落文字，不出现 `{\rtf1 ...}` 控制字。
- [ ] 附件清单只有真实附件，不把 `__attach_version1.0` 内部存储当附件；大小按 KB/MB 显示。
- [ ] 损坏的 `.msg`、非 CFB 的 `.msg`、> 50 MB 的 `.msg` 显示"无法预览"原因，不崩溃。
- [ ] 列表与详情里的类型是"Outlook 邮件"，图标是信封。
- [ ] 侧栏预览与空格快速预览内容一致，长正文可滚动，快速预览缩放有效。
- [ ] `cargo fmt --all`、`cargo clippy --workspace --all-targets`、相关 `cargo nextest` 全绿。

## Notes

- 代码、注释、测试用英文（仓库约定）；界面文案走 `t!`，`app.yml` 补齐 en/zh-CN/zh-TW/de/es/pt-BR/ja。
- 测试夹具用测试代码自己写出的最小 CFB（不提交真实邮件），真实邮件只做本机手动验证。
- 技术设计见 `design.md`，执行计划见 `implement.md`。