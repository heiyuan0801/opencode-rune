//! Model picker sections, supplier rail entries, WeiLai group summaries, and provider ordering.

use crate::pickers::order::{balance_twins, collapse_aliases, dedup_aliases, newest_first};
use crate::pickers::{Item, Model, ModelVendorFilter, Pickers, search};

/// Whether `provider` belongs to WeiLai.Chat (either its direct API key provider or a group).
pub(crate) fn is_weilai(provider: &str) -> bool {
    provider == "weilai-chat" || provider.starts_with("weilai-chat-group-")
}

/// Top-level supplier bucket shown on the model picker's left rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VendorEntry {
    pub id: String,
    pub name: String,
    pub filter: ModelVendorFilter,
    pub count: usize,
}

pub(super) fn vendor_key(provider: &str) -> String {
    if is_weilai(provider) {
        "weilai-chat".to_owned()
    } else if provider == "opencode-go" {
        "opencode".to_owned()
    } else {
        provider.to_owned()
    }
}

fn matches_vendor(provider: &str, filter: &ModelVendorFilter, searching: bool) -> bool {
    match filter {
        ModelVendorFilter::All => true,
        ModelVendorFilter::WeiLai { group } => {
            if !is_weilai(provider) {
                return false;
            }
            if searching {
                true
            } else {
                group.as_deref().is_none_or(|g| g == provider)
            }
        }
        ModelVendorFilter::Provider(target) => vendor_key(provider) == *target,
    }
}

/// Suppliers with at least one visible model, for the left vertical rail: `All`, then `WeiLai`
/// first, then remaining suppliers in popular / alphabetical order.
pub(crate) fn vendor_entries(pk: &Pickers) -> Vec<VendorEntry> {
    let mut total = 0usize;
    let mut buckets: Vec<(String, String, usize)> = Vec::new();
    for m in pk.catalog.models.iter().filter(|m| !m.is_speed() && pk.visible(m)) {
        total += 1;
        let vk = vendor_key(m.provider());
        if let Some(entry) = buckets.iter_mut().find(|(id, _, _)| *id == vk) {
            entry.2 += 1;
        } else {
            let name = if vk == "weilai-chat" {
                "WeiLai".to_owned()
            } else if vk == "opencode" {
                "WeiLai 内置".to_owned()
            } else {
                pk.catalog.providers.get(&vk).cloned().unwrap_or_else(|| m.group.to_string())
            };
            buckets.push((vk, name, 1));
        }
    }
    buckets.sort_by(|a, b| {
        popular_index(&a.0)
            .cmp(&popular_index(&b.0))
            .then_with(|| cmp_fold(&a.1, &b.1))
    });
    let mut out = Vec::with_capacity(buckets.len() + 1);
    out.push(VendorEntry {
        id: "all".to_owned(),
        name: "全部供应商".to_owned(),
        filter: ModelVendorFilter::All,
        count: total,
    });
    for (id, name, count) in buckets {
        let filter = if id == "weilai-chat" {
            ModelVendorFilter::WeiLai { group: None }
        } else {
            ModelVendorFilter::Provider(id.clone())
        };
        out.push(VendorEntry { id, name, filter, count });
    }
    out
}

/// WeiLai groups `(provider_id, group_name, model_count)` for the group filter bar under WeiLai.
pub(crate) fn weilai_groups(pk: &Pickers) -> Vec<(String, String, usize)> {
    let mut groups: Vec<(String, String, usize)> = Vec::new();
    for m in pk.catalog.models.iter().filter(|m| !m.is_speed() && pk.visible(m) && is_weilai(m.provider())) {
        if let Some(entry) = groups.iter_mut().find(|(id, _, _)| id.as_str() == m.provider()) {
            entry.2 += 1;
        } else {
            let name = pk
                .catalog
                .providers
                .get(m.provider())
                .cloned()
                .unwrap_or_else(|| m.group.to_string());
            groups.push((m.provider().to_owned(), name, 1));
        }
    }
    groups.sort_by(|a, b| cmp_fold(&a.1, &b.1));
    groups
}

fn score_model<'a>(query: &str, m: &'a Model) -> Option<(i64, &'a Model)> {
    let label = if is_weilai(m.provider()) { "WeiLai" } else { m.provider() };
    let fields = [m.name.as_ref(), m.group.as_ref(), label, m.provider(), m.id()];
    search::score(query, &fields).map(|score| (score, m))
}

fn is_exact_name_or_id(query: &str, m: &Model) -> bool {
    let needle = search::normalize(query);
    if needle.is_empty() {
        return false;
    }
    let tight = needle.replace(' ', "");
    [m.name.as_ref(), m.id()].into_iter().any(|field| {
        let text = search::normalize(field);
        text == needle || text.replace(' ', "") == tight
    })
}

/// Groups `models` by provider id in the order each provider first appears.
fn group_by_provider<'a>(models: impl IntoIterator<Item = &'a Model>) -> Vec<(String, Vec<&'a Model>)> {
    let mut out: Vec<(String, Vec<&'a Model>)> = Vec::new();
    for m in models {
        match out.iter_mut().find(|(p, _)| p.as_str() == m.provider()) {
            Some((_, list)) => list.push(m),
            None => out.push((m.provider().to_owned(), vec![m])),
        }
    }
    out
}

/// Models organized strictly by **Supplier → (WeiLai Group) → Model**, filtered by the active
/// left-rail supplier / WeiLai group tab and optional search query.
pub(super) fn model_items(pk: &Pickers, current: &str) -> Vec<Item> {
    let balance = balance_twins(&pk.catalog.models);
    let item = |m: &Model| {
        let heading = if is_weilai(m.provider()) && m.provider().starts_with("weilai-chat-group-") {
            format!("WeiLai · {}", m.group)
        } else {
            m.group.to_string()
        };
        Item {
            key: m.key.to_string(),
            label: m.name.to_string(),
            group: m.provider().to_owned(),
            heading,
            note: String::new(),
            free: m.free(),
            balance: m.provider() == "opencode" && balance.contains(m.id()),
            latest: m.latest(),
            workspace: None,
        }
    };
    let current = &pk.standard_key(current);
    let searching = !pk.search.text.trim().is_empty();
    let matches_provider = |m: &Model| match pk.provider_filter.as_deref() {
        Some(provider) => m.provider() == provider,
        None => matches_vendor(m.provider(), &pk.vendor_filter, searching),
    };
    let raw_groups = if searching {
        let visible_hits: Vec<(i64, &Model)> = pk.catalog.models.iter()
            .filter(|m| !m.is_speed() && pk.visible(m) && matches_provider(m))
            .filter_map(|m| score_model(&pk.search.text, m))
            .collect();
        let has_named_visible = visible_hits.iter().any(|(score, _)| search::named(*score));
        let hidden_hits: Vec<(i64, &Model)> = pk.catalog.models.iter()
            .filter(|m| pk.discoverable_in_search(m) && matches_provider(m))
            .filter(|m| !has_named_visible || search::score(&pk.search.text, &[m.name.as_ref(), m.id()]).is_some_and(search::named))
            .filter_map(|m| score_model(&pk.search.text, m))
            .filter(|(score, _)| search::named(*score))
            .collect();
        let hits: Vec<(i64, &Model)> = if has_named_visible {
            visible_hits.into_iter().chain(hidden_hits).collect()
        } else if !hidden_hits.is_empty() {
            hidden_hits
        } else {
            visible_hits
        };
        let mut kept: Vec<(usize, u8, i64, &Model)> = collapse_aliases(hits, current, &pk.prefs)
            .into_iter()
            .enumerate()
            .map(|(seq, (score, m))| {
                let tier = if pk.visible(m) {
                    if search::named(score) { 2 } else { 0 }
                } else if is_exact_name_or_id(&pk.search.text, m) {
                    2
                } else {
                    1
                };
                (seq, tier, score, m)
            })
            .collect();
        kept.sort_unstable_by(|a, b| {
            cmp_provider_rank(a.3, b.3)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| newest_first(a.3, b.3))
                .then_with(|| a.0.cmp(&b.0))
        });
        group_by_provider(kept.into_iter().map(|(_, _, _, m)| m))
    } else {
        let prefs = &pk.prefs;
        let mut rest: Vec<(usize, &Model)> = dedup_aliases(
            pk.catalog
                .models
                .iter()
                .filter(|m| !m.is_speed() && pk.visible(m) && matches_provider(m)),
            current,
            prefs,
        )
        .into_iter()
        .enumerate()
        .collect();
        rest.sort_unstable_by(|&(ia, a), &(ib, b)| {
            cmp_provider_rank(a, b)
                .then_with(|| newest_first(a, b))
                .then_with(|| cmp_fold(a.name.as_ref(), b.name.as_ref()))
                .then_with(|| ia.cmp(&ib))
        });
        group_by_provider(rest.into_iter().map(|(_, m)| m))
    };

    let items = raw_groups
        .into_iter()
        .flat_map(|(_, models)| models.into_iter().map(item))
        .collect();
    crate::pickers::workspace::apply_workspace_grouping(pk, items)
}

/// Desktop's `popularProviders` (`providers/catalog/order.ts`), with WeiLai.Chat pinned first.
// `packages/app/src/providers/catalog/order.ts` (`opencode#66736`).
const POPULAR: [&str; 11] = [
    "weilai-chat",
    "opencode-go",
    "opencode",
    "google-ai-plan",
    "openai",
    "anthropic",
    "claude-agent",
    "github-copilot",
    "google",
    "openrouter",
    "vercel",
];

fn cmp_fold(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a
            .as_bytes()
            .iter()
            .map(u8::to_ascii_lowercase)
            .cmp(b.as_bytes().iter().map(u8::to_ascii_lowercase));
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}

fn popular_index(provider: &str) -> usize {
    if is_weilai(provider) {
        return 0;
    }
    POPULAR.iter().position(|p| *p == provider).unwrap_or(POPULAR.len())
}

pub(in crate::pickers) fn cmp_provider_rank(a: &Model, b: &Model) -> std::cmp::Ordering {
    let pa = popular_index(a.provider());
    let pb = popular_index(b.provider());
    pa.cmp(&pb).then_with(|| {
        if pa == 0 || pa == POPULAR.len() {
            cmp_fold(&a.group, &b.group)
        } else {
            std::cmp::Ordering::Equal
        }
    })
}

/// Where a model's provider goes: a popular one by its place, the rest after them by name.
pub(in crate::pickers) fn provider_rank(m: &Model) -> (usize, String) {
    let idx = popular_index(m.provider());
    if idx == 0 || idx == POPULAR.len() {
        (idx, m.group.to_lowercase())
    } else {
        (idx, String::new())
    }
}
