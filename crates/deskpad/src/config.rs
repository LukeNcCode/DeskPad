use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app_catalog::AffinityRank;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Persisted manual drag-and-drop ordering using normalized lowercase item IDs.
    #[serde(default)]
    pub order: Vec<String>,
    /// When `false` (default), Launchpad automatically groups similar apps together via smart
    /// category affinity sorting. Flips to `true` once the user manually drags an icon.
    #[serde(default)]
    pub custom_order_enabled: bool,
    /// `shell:AppsFolder` item IDs (`"appx:..."`) explicitly pinned to the main Launchpad grid.
    #[serde(default)]
    pub pinned_system_apps: Vec<String>,
    /// Desktop/Vault item IDs manually hidden from the main Launchpad grid (files stay untouched).
    #[serde(default)]
    pub hidden_items: Vec<String>,
    /// Default web search engine when Launchpad finds no matching local app ("bing" | "baidu" | "google").
    #[serde(default = "default_search_engine")]
    pub web_search_engine: String,
}

fn default_search_engine() -> String {
    "bing".to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            custom_order_enabled: false,
            pinned_system_apps: Vec::new(),
            hidden_items: Vec::new(),
            web_search_engine: default_search_engine(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("DeskPad").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&text) {
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &json).is_ok() {
                let _ = fs::rename(&tmp, &path);
            } else {
                let _ = fs::write(&path, &json);
            }
        }
    }

    /// Sorts items by smart category affinity (same-type apps grouped together).
    /// When `custom_order_enabled` is true, preserves the user's manual drag-and-drop sequence
    /// while intelligently inserting newly added/pinned items next to their same-category peers.
    pub fn apply_affinity_order<T, FId, FName, FAff>(
        &self,
        items: &mut Vec<T>,
        id_fn: FId,
        name_fn: FName,
        aff_fn: FAff,
    ) where
        FId: Fn(&T) -> &str,
        FName: Fn(&T) -> &str,
        FAff: Fn(&T) -> AffinityRank,
    {
        if !self.custom_order_enabled || self.order.is_empty() {
            items.sort_by(|a, b| {
                aff_fn(a)
                    .cmp(&aff_fn(b))
                    .then_with(|| name_fn(a).to_lowercase().cmp(&name_fn(b).to_lowercase()))
            });
            return;
        }

        let rank: HashMap<&str, usize> = self
            .order
            .iter()
            .enumerate()
            .map(|(idx, id)| (id.as_str(), idx))
            .collect();

        let mut ordered: Vec<(usize, T)> = Vec::with_capacity(items.len());
        let mut newcomers: Vec<T> = Vec::new();
        for item in items.drain(..) {
            if let Some(&r) = rank.get(id_fn(&item)) {
                ordered.push((r, item));
            } else {
                newcomers.push(item);
            }
        }

        ordered.sort_by_key(|(r, _)| *r);
        let mut result: Vec<T> = ordered.into_iter().map(|(_, it)| it).collect();

        // Sort newcomers by affinity, then insert each newcomer next to its same-category peers
        newcomers.sort_by(|a, b| {
            aff_fn(a)
                .cmp(&aff_fn(b))
                .then_with(|| name_fn(a).to_lowercase().cmp(&name_fn(b).to_lowercase()))
        });
        for new_item in newcomers {
            let new_cat = aff_fn(&new_item).category;
            if let Some(last_same_idx) = result
                .iter()
                .rposition(|existing| aff_fn(existing).category == new_cat)
            {
                result.insert(last_same_idx + 1, new_item);
            } else {
                result.push(new_item);
            }
        }

        *items = result;
    }

    pub fn update_order_from_ids<I, S>(&mut self, ids: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.order = ids.into_iter().map(Into::into).collect();
        self.custom_order_enabled = true;
        self.save();
    }

    pub fn reset_to_affinity_sort(&mut self) {
        self.order.clear();
        self.custom_order_enabled = false;
        self.save();
    }

    pub fn pin_system_app(&mut self, id: &str) {
        let key = id.to_lowercase();
        if !self.pinned_system_apps.iter().any(|x| x == &key) {
            self.pinned_system_apps.push(key.clone());
        }
        self.hidden_items.retain(|x| x != &key);
        self.save();
    }

    pub fn unpin_system_app(&mut self, id: &str) {
        let key = id.to_lowercase();
        self.pinned_system_apps.retain(|x| x != &key);
        self.order.retain(|x| x != &key);
        self.save();
    }

    pub fn hide_item(&mut self, id: &str) {
        let key = id.to_lowercase();
        if !self.hidden_items.iter().any(|x| x == &key) {
            self.hidden_items.push(key.clone());
        }
        self.pinned_system_apps.retain(|x| x != &key);
        self.order.retain(|x| x != &key);
        self.save();
    }

    pub fn unhide_item(&mut self, id: &str) {
        let key = id.to_lowercase();
        self.hidden_items.retain(|x| x != &key);
        self.save();
    }

    pub fn clear_hidden_items(&mut self) {
        self.hidden_items.clear();
        self.save();
    }

    pub fn is_item_hidden(&self, id: &str) -> bool {
        let key = id.to_lowercase();
        self.hidden_items.iter().any(|x| x == &key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_catalog::AppCategory;

    #[test]
    fn groups_same_category_apps_by_default_and_inserts_newcomers_near_peers() {
        let aff = |cat: AppCategory, sub: u8| AffinityRank {
            category: cat,
            sub_rank: sub,
        };

        // 1. Default mode: sorts purely by category affinity (browsers -> social -> games)
        let cfg_default = AppConfig::default();
        let mut items = vec![
            ("steam", "Steam", aff(AppCategory::Games, 0)),
            ("qq", "QQ", aff(AppCategory::Social, 0)),
            ("edge", "Microsoft Edge", aff(AppCategory::Browser, 1)),
            ("chrome", "Google Chrome", aff(AppCategory::Browser, 0)),
        ];
        cfg_default.apply_affinity_order(&mut items, |x| x.0, |x| x.1, |x| x.2);
        let ids: Vec<&str> = items.iter().map(|x| x.0).collect();
        assert_eq!(ids, vec!["chrome", "edge", "qq", "steam"]);

        // 2. Custom drag order preserved, while a newly installed browser sits beside existing browsers!
        let cfg_custom = AppConfig {
            order: vec!["steam".to_string(), "chrome".to_string(), "qq".to_string()],
            custom_order_enabled: true,
            ..Default::default()
        };
        let mut items2 = vec![
            ("qq", "QQ", aff(AppCategory::Social, 0)),
            ("chrome", "Google Chrome", aff(AppCategory::Browser, 0)),
            ("firefox", "Firefox", aff(AppCategory::Browser, 2)),
            ("steam", "Steam", aff(AppCategory::Games, 0)),
        ];
        cfg_custom.apply_affinity_order(&mut items2, |x| x.0, |x| x.1, |x| x.2);
        let ids2: Vec<&str> = items2.iter().map(|x| x.0).collect();
        assert_eq!(ids2, vec!["steam", "chrome", "firefox", "qq"]);
    }
}
