# 子任务 5 执行计划：`12-19-plugin-ext-columns-metadata`

## 前置依赖

- 必须先完成 `12-19-plugin-core-runtime`。

## 有序实现清单

1. 在 `crates/plugins` 实现 `columns` / `badges` / `properties` 宿主批处理调用与缓存辅助结构。
2. 在 `crates/app/src/prefs.rs` 与 `settings.rs` 引入兼容的 `ColKey`（保持旧 `settings.json` 与备份导入 100% 兼容）。
3. 在 `crates/app/src/explorer_details.rs` 接入插件列头渲染、显隐菜单、拖拽重排、排序支持、可见窗口批处理调度与状态徽章绘制。
4. 在 `crates/app/src/properties.rs` 接入异步插件元数据分区渲染与超时降级。
5. 编写单元测试（`ColKey` 序列化/兼容、LRU 失效与取消）及 GPUI 测试（列显隐/排序/重排、徽章渲染、属性卡片扩展）。

## 验证命令

- `cargo test -p arke-plugins`
- `cargo test -p arke-app columns`
- `cargo test -p arke-app properties`
- `cargo clippy --workspace --all-targets -- -D warnings`

## 回滚点

- 仅当存在已启用的列/徽章/属性插件时触发插件分支，无插件安装时走纯内置快速路径。
