# 子任务 6 技术设计：全局搜索源、目录过滤与命令面板扩展

## 1. 全局搜索聚合模型

- `GlobalSearch` 在派发原有 Everything / `IndexService` 查询时，按前缀匹配或混合模式并行向 `PluginService::query_search_providers(query_id, text, scope, cancel)` 投递请求。
- 每个插件提供者独立限时 500ms、最多返回 50 条结构化 `SearchHit { title, subtitle, icon, kind: Path(PathBuf) | Action { plugin_id, action_id, payload } }`；通过 `query_id` 严格丢弃过期结果，保持既有本地文件搜索的零阻塞响应。

## 2. 动态命令注册与快捷键重建

- `commands.rs` 保留静态 `COMMANDS` 数组，新增 `DynamicCommand` 表由 `PluginService` 在插件安装/启停/卸载时同步刷新，并触发 `rebuild_keymap` 重建 GPUI 键位映射。
- 所有插件命令共享一个带参数的 GPUI Action（如 `RunPluginCommand { plugin_id: String, command_id: String }`），避免为每个插件编译期声明静态 Action 类型；快捷键存储复用 `Settings::shortcuts` 的 `BTreeMap<String, String>`（键为 `"plugin:<plugin_id>:<command_id>"`），零结构破坏。

## 3. 过滤与内容文本抽取

- `explorer_filters.rs` 支持勾选已安装插件提供的过滤器芯片（Filter Chip），对当前列表在后台做批量谓词评估并缓存至当前目录 generation。
- 内容搜索在遇到内置不支持的扩展名且存在匹配插件 `text_extractor` 时，传入只读文件切片调用 `extract-text`（限 1s / 4 MiB 输出上限），安全参与内容匹配。
