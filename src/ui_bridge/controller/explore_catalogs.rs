//! Catalogs offered by the Discover page's catalog selector, and its local sort.

use crate::core::store::LocalInstalledAddon;
use crate::core::stremio::catalog_supports_extra;
use crate::MediaCardData;
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq)]
pub(in crate::ui_bridge) struct CatalogRef {
    pub addon_id: String,
    pub media_type: String,
    pub id: String,
    pub label: String,
    pub supports_genre: bool,
    /// Genre values the catalog declares, empty when it accepts any.
    pub genres: Vec<String>,
}

impl CatalogRef {
    /// Stable identifier stored in settings: `addon_id|type|catalog_id`.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.addon_id, self.media_type, self.id)
    }
}

fn type_label(media_type: &str) -> &str {
    match media_type {
        "movie" => "Films",
        "series" => "Séries",
        "channel" => "Chaînes",
        "tv" => "TV",
        other => other,
    }
}

/// Catalogs of enabled addons for `media_type` ("all" = every type), in addon order.
/// Search-only catalogs are skipped: they return nothing without a query.
pub(in crate::ui_bridge) fn catalogs_for(
    addons: &[LocalInstalledAddon],
    media_type: &str,
) -> Vec<CatalogRef> {
    let mut out = Vec::new();
    for addon in addons.iter().filter(|a| a.enabled) {
        let addon_name = addon
            .manifest
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&addon.id);
        let Some(catalogs) = addon.manifest.get("catalogs").and_then(|v| v.as_array()) else {
            continue;
        };
        for cat in catalogs {
            let (Some(cat_type), Some(id)) = (
                cat.get("type").and_then(|v| v.as_str()),
                cat.get("id").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            if media_type != "all" && cat_type != media_type {
                continue;
            }
            let search_only = cat
                .get("extra")
                .and_then(|v| v.as_array())
                .is_some_and(|ex| {
                    ex.iter().any(|e| {
                        e.get("name").and_then(|n| n.as_str()) == Some("search")
                            && e.get("isRequired").and_then(|r| r.as_bool()) == Some(true)
                    })
                });
            if search_only {
                continue;
            }
            let name = cat.get("name").and_then(|v| v.as_str()).unwrap_or(id);
            let genres = cat
                .get("extra")
                .and_then(|v| v.as_array())
                .and_then(|ex| {
                    ex.iter()
                        .find(|e| e.get("name").and_then(|n| n.as_str()) == Some("genre"))
                })
                .and_then(|g| g.get("options"))
                .and_then(|o| o.as_array())
                .map(|o| {
                    o.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            out.push(CatalogRef {
                addon_id: addon.id.clone(),
                media_type: cat_type.to_string(),
                id: id.to_string(),
                label: format!("{name} ({} - {addon_name})", type_label(cat_type)),
                supports_genre: catalog_supports_extra(cat, "genre"),
                genres,
            });
        }
    }
    out
}

fn year_of(card: &MediaCardData) -> u32 {
    card.year
        .chars()
        .take(4)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

/// Sort keys of the "Tri" selector: 0 default order, 1 rating, 2 newest, 3 title.
pub(in crate::ui_bridge) fn compare(sort: i32, a: &MediaCardData, b: &MediaCardData) -> Ordering {
    match sort {
        1 => {
            let r = |m: &MediaCardData| m.rating.parse::<f32>().unwrap_or(0.0);
            r(b).total_cmp(&r(a))
        }
        2 => year_of(b).cmp(&year_of(a)),
        3 => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        _ => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn addon(enabled: bool) -> LocalInstalledAddon {
        serde_json::from_value(json!({
            "id": "cinemeta",
            "manifestUrl": "https://example/manifest.json",
            "baseUrl": "https://example",
            "manifest": {
                "name": "Cinemeta",
                "catalogs": [
                    {"type": "movie", "id": "top", "name": "Popular",
                     "extra": [{"name": "genre", "options": ["Action", "Drama"]}]},
                    {"type": "series", "id": "top", "name": "Popular"},
                    {"type": "movie", "id": "search", "name": "Search",
                     "extra": [{"name": "search", "isRequired": true}]}
                ]
            },
            "enabled": enabled,
            "sortOrder": 0,
            "isDefault": true,
            "createdAt": "",
            "updatedAt": ""
        }))
        .unwrap()
    }

    #[test]
    fn lists_catalogs_by_type_with_labels_and_genres() {
        let all = catalogs_for(&[addon(true)], "all");
        assert_eq!(all.len(), 2, "search-only catalog is skipped");
        let movies = catalogs_for(&[addon(true)], "movie");
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].label, "Popular (Films - Cinemeta)");
        assert!(movies[0].supports_genre);
        assert_eq!(movies[0].genres, vec!["Action", "Drama"]);
        assert!(catalogs_for(&[addon(false)], "all").is_empty());
        assert!(catalogs_for(&[addon(true)], "channel").is_empty());
    }

    #[test]
    fn sorts_by_rating_year_and_title() {
        let card = |title: &str, year: &str, rating: &str| MediaCardData {
            title: title.into(),
            year: year.into(),
            rating: rating.into(),
            ..Default::default()
        };
        let a = card("beta", "2019–2023", "7.1");
        let b = card("Alpha", "2024", "8.0");
        assert_eq!(compare(1, &a, &b), Ordering::Greater);
        assert_eq!(compare(2, &a, &b), Ordering::Greater);
        assert_eq!(compare(3, &a, &b), Ordering::Greater);
        assert_eq!(compare(0, &a, &b), Ordering::Equal);
    }
}
