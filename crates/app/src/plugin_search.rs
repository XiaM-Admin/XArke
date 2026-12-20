//! 全局搜索里的插件搜索提供者：前缀路由（如 `demo:`）与参与全局混合的提供者并发查询。
//!
//! 纯后台逻辑，不依赖 GPUI：调用方把 [`PluginService`] 快照、输入文本和取消标记传进来，
//! 在后台线程同步等待各提供者（单个 500 ms 超时、最多 50 条/源），失败/超时/禁用静默降级。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arke_plugins::{SEARCH_QUERY_TIMEOUT, SearchHit, provider_prefix_text};

use crate::plugins::{PluginService, PluginSearchProviderContribution};

/// 单个插件搜索提供者最多返回的命中数。
pub(crate) const MAX_HITS_PER_PROVIDER: usize = 50;

/// 插件搜索命中项的动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PluginHitAction {
    /// 打开或定位到该本地路径。
    Path(PathBuf),
    /// 执行插件命令（调用 `run-command-context`）。
    Action {
        /// 来源插件 ID。
        plugin_id: String,
        /// 插件内动作 ID。
        action_id: String,
        /// 可选附加负载（暂存供动作使用）。
        payload: Option<String>,
    },
}

/// 插件搜索的结构化命中项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PluginSearchHit {
    /// 展示标题。
    pub(crate) title: String,
    /// 副标题（路径 / 说明）。
    pub(crate) subtitle: String,
    /// 语义图标名（插件自定义，可空）。
    pub(crate) icon: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 命中动作。
    pub(crate) action: PluginHitAction,
}

/// 一次插件搜索的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PluginSearchOutcome {
    /// 按提供者声明顺序汇总的命中项。
    pub(crate) hits: Vec<PluginSearchHit>,
    /// 是否由提供者前缀触发（此时 Enter 优先执行插件结果）。
    pub(crate) prefix_triggered: bool,
}

/// 按输入选择要查询的提供者：命中前缀时只查命中前缀的提供者；否则查 `global = true` 的提供者。
fn select_providers<'a>(
    providers: &'a [PluginSearchProviderContribution],
    input: &'a str,
) -> (Vec<(&'a PluginSearchProviderContribution, &'a str)>, bool) {
    let prefixed: Vec<_> = providers
        .iter()
        .filter_map(|provider| {
            provider_prefix_text(&provider.provider, input).map(|rest| (provider, rest))
        })
        .collect();
    if !prefixed.is_empty() {
        return (prefixed, true);
    }
    let global = providers
        .iter()
        .filter(|provider| provider.provider.global)
        .map(|provider| (provider, input))
        .collect();
    (global, false)
}

/// 在后台线程查询所有匹配的插件搜索提供者。
///
/// 单源 500 ms 超时、最多 50 条/源；取消标记触发后正在运行的 WASM 会被 epoch 中断，
/// 失败或缺失导出只记录调试日志并跳过，不影响其它来源。
pub(crate) fn query_plugins(
    service: &PluginService,
    input: &str,
    cancel: &Arc<AtomicBool>,
) -> PluginSearchOutcome {
    let mut outcome = PluginSearchOutcome::default();
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return outcome;
    }
    let contributions = service.contributions();
    let providers = contributions.providers;
    let (selected, prefix_triggered) = select_providers(&providers, trimmed);
    outcome.prefix_triggered = prefix_triggered;
    for (provider, text) in selected {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        let hits = match service.query_hits_blocking(
            &provider.plugin_id,
            Some(provider.provider.id.as_str()),
            text,
            SEARCH_QUERY_TIMEOUT,
            cancel,
        ) {
            Ok(hits) => hits,
            Err(err) => {
                log::debug!(
                    "plugin search provider {}/{} unavailable: {err}",
                    provider.plugin_id,
                    provider.provider.id
                );
                continue;
            }
        };
        for hit in hits.into_iter().take(MAX_HITS_PER_PROVIDER) {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            if let Some(mapped) = map_hit(provider, hit) {
                outcome.hits.push(mapped);
            }
        }
    }
    outcome
}

/// 把插件返回的 [`SearchHit`] 映射为宿主的 [`PluginSearchHit`]，非法命中静默丢弃。
fn map_hit(
    provider: &PluginSearchProviderContribution,
    hit: SearchHit,
) -> Option<PluginSearchHit> {
    let kind = hit.kind.to_ascii_lowercase();
    let action = match kind.as_str() {
        "path" => {
            let raw = hit.path.unwrap_or_default();
            if raw.trim().is_empty() {
                return None;
            }
            let path = PathBuf::from(raw);
            // 提供者声明了 extensions 时只接受匹配扩展名的路径。
            if !provider.provider.extensions.is_empty() {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase);
                let allowed = ext.is_some_and(|ext| {
                    provider
                        .provider
                        .extensions
                        .iter()
                        .any(|want| want.trim_start_matches('.').eq_ignore_ascii_case(&ext))
                });
                if !allowed {
                    return None;
                }
            }
            PluginHitAction::Path(path)
        }
        "action" => {
            let action_id = hit.action_id?;
            if action_id.trim().is_empty() {
                return None;
            }
            PluginHitAction::Action {
                plugin_id: provider.plugin_id.clone(),
                action_id,
                payload: hit.payload,
            }
        }
        _ => return None,
    };
    let title = if hit.title.trim().is_empty() {
        hit.subtitle.clone()
    } else {
        hit.title
    };
    if title.trim().is_empty() {
        return None;
    }
    Some(PluginSearchHit {
        title,
        subtitle: hit.subtitle,
        icon: hit.icon,
        plugin_name: provider.plugin_name.clone(),
        action,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_plugins::manifest::SearchProviderContribution;

    fn provider(id: &str, prefix: Option<&str>, global: bool) -> PluginSearchProviderContribution {
        PluginSearchProviderContribution {
            plugin_id: format!("p.{id}"),
            plugin_name: "P".to_owned(),
            provider: SearchProviderContribution {
                id: id.to_owned(),
                label: id.to_owned(),
                prefix: prefix.map(str::to_owned),
                global,
                extensions: Vec::new(),
            },
        }
    }

    /// 前缀命中时只路由到带该前缀的提供者，忽略 global 提供者。
    #[test]
    fn prefix_routes_only_to_matching_providers() {
        let providers = vec![
            provider("demo", Some("demo:"), true),
            provider("other", Some("x:"), true),
            provider("mixed", None, true),
            provider("local", None, false),
        ];
        let (selected, prefix) = select_providers(&providers, "demo:hello");
        assert!(prefix);
        let ids: Vec<_> = selected
            .iter()
            .map(|(p, text)| (p.provider.id.as_str(), *text))
            .collect();
        assert_eq!(ids, vec![("demo", "hello")]);

        let (selected, prefix) = select_providers(&providers, "plain");
        assert!(!prefix);
        let mut ids: Vec<_> = selected.iter().map(|(p, _)| p.provider.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["demo", "mixed", "other"]);
    }

    /// 结构化命中项映射：action / path、扩展名白名单与非法项丢弃。
    #[test]
    fn maps_hits_and_drops_invalid_ones() {
        let p = provider("demo", Some("demo:"), true);
        let action = map_hit(
            &p,
            SearchHit {
                title: "Run".to_owned(),
                subtitle: "sub".to_owned(),
                icon: "bolt".to_owned(),
                kind: "action".to_owned(),
                action_id: Some("do".to_owned()),
                payload: Some("x".to_owned()),
                path: None,
            },
        )
        .expect("action hit");
        assert_eq!(action.title, "Run");
        assert_eq!(
            action.action,
            PluginHitAction::Action {
                plugin_id: "p.demo".to_owned(),
                action_id: "do".to_owned(),
                payload: Some("x".to_owned()),
            }
        );
        let path = map_hit(
            &p,
            SearchHit {
                title: String::new(),
                subtitle: "C:/a/b.doc".to_owned(),
                kind: "path".to_owned(),
                path: Some("C:/a/b.doc".to_owned()),
                ..SearchHit::default()
            },
        )
        .expect("path hit falls back to subtitle");
        assert_eq!(path.action, PluginHitAction::Path(PathBuf::from("C:/a/b.doc")));
        // 未知 kind 丢弃。
        assert!(map_hit(
            &p,
            SearchHit {
                title: "X".to_owned(),
                kind: "weird".to_owned(),
                ..SearchHit::default()
            }
        )
        .is_none());

        // 提供者限定扩展名：不匹配的路径被丢弃。
        let mut restricted = provider("demo", None, true);
        restricted.provider.extensions = vec!["log".to_owned()];
        assert!(map_hit(
            &restricted,
            SearchHit {
                title: "X".to_owned(),
                kind: "path".to_owned(),
                path: Some("C:/a/b.txt".to_owned()),
                ..SearchHit::default()
            }
        )
        .is_none());
        assert!(map_hit(
            &restricted,
            SearchHit {
                title: "X".to_owned(),
                kind: "path".to_owned(),
                path: Some("C:/a/b.LOG".to_owned()),
                ..SearchHit::default()
            }
        )
        .is_some());
    }
}