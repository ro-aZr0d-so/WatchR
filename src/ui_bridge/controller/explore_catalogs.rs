//! Catalogs offered by the Discover page's catalog selector, and its local sort.

use crate::core::store::LocalInstalledAddon;
use crate::core::stremio::catalog_supports_extra;
use crate::MediaCardData;
use serde_json::Value;
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq)]
pub(in crate::ui_bridge) struct CatalogRef {
    pub addon_id: String,
    pub media_type: String,
    pub id: String,
    pub name: String,
    pub addon_name: String,
    /// Selector label: `Name (Type - Addon)`.
    pub label: String,
    pub supports_genre: bool,
    /// The catalog answers nothing without a genre (e.g. Cinemeta "year").
    pub genre_required: bool,
    pub supports_skip: bool,
    /// Genre values the catalog declares, empty when it accepts any.
    pub genres: Vec<String>,
}

impl CatalogRef {
    /// Stable identifier stored in settings: `addon_id|type|catalog_id`.
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.addon_id, self.media_type, self.id)
    }

    /// Extra params for a request: the chosen genre, else the first one when required.
    pub fn extra(&self, genre: Option<&str>, skip: usize) -> Option<Value> {
        let mut map = serde_json::Map::new();
        let genre = genre.filter(|_| self.supports_genre).or_else(|| {
            self.genre_required
                .then(|| self.genres.first().map(String::as_str))
                .flatten()
        });
        if let Some(g) = genre {
            map.insert("genre".into(), Value::String(g.to_string()));
        }
        if skip > 0 && self.supports_skip {
            map.insert("skip".into(), Value::from(skip));
        }
        (!map.is_empty()).then_some(Value::Object(map))
    }
}

pub(in crate::ui_bridge) fn type_label(media_type: &str) -> &str {
    match media_type {
        "movie" => "Films",
        "series" => "Séries",
        "channel" => "Chaînes",
        "tv" => "TV",
        "anime" => "Anime",
        "other" => "Autres",
        other => other,
    }
}

/// Whether `extra_name` is mandatory, in the modern (`extra[].isRequired`) or
/// legacy (`extraRequired`) manifest format.
fn extra_required(cat: &Value, extra_name: &str) -> bool {
    let modern = cat
        .get("extra")
        .and_then(Value::as_array)
        .is_some_and(|ex| {
            ex.iter().any(|e| {
                e.get("name").and_then(Value::as_str) == Some(extra_name)
                    && e.get("isRequired").and_then(Value::as_bool) == Some(true)
            })
        });
    let legacy = cat
        .get("extraRequired")
        .and_then(Value::as_array)
        .is_some_and(|r| r.iter().any(|v| v.as_str() == Some(extra_name)));
    modern || legacy
}

/// Genre options: `extra[name=genre].options`, or the legacy catalog-level `genres`.
fn genre_options(cat: &Value) -> Vec<String> {
    cat.get("extra")
        .and_then(Value::as_array)
        .and_then(|ex| {
            ex.iter()
                .find(|e| e.get("name").and_then(Value::as_str) == Some("genre"))
        })
        .and_then(|g| g.get("options"))
        .or_else(|| cat.get("genres"))
        .and_then(Value::as_array)
        .map(|o| {
            o.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn addon_name(addon: &LocalInstalledAddon) -> &str {
    addon
        .manifest
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&addon.id)
}

/// Every browsable catalog of the enabled addons, in addon order. Search-only
/// catalogs are skipped: they return nothing without a query and are only
/// used by the global search.
pub(in crate::ui_bridge) fn all_catalogs(addons: &[LocalInstalledAddon]) -> Vec<CatalogRef> {
    let mut out = Vec::new();
    for addon in addons.iter().filter(|a| a.enabled) {
        let addon_name = addon_name(addon);
        let Some(catalogs) = addon.manifest.get("catalogs").and_then(Value::as_array) else {
            continue;
        };
        for cat in catalogs {
            let (Some(cat_type), Some(id)) = (
                cat.get("type")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty()),
                cat.get("id")
                    .and_then(Value::as_str)
                    .filter(|i| !i.is_empty()),
            ) else {
                continue;
            };
            if extra_required(cat, "search") {
                continue;
            }
            let name = cat
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(id);
            let genres = genre_options(cat);
            let genre_required = extra_required(cat, "genre");
            if genre_required && genres.is_empty() {
                continue; // unusable: a genre is mandatory but none is offered
            }
            out.push(CatalogRef {
                addon_id: addon.id.clone(),
                media_type: cat_type.to_string(),
                id: id.to_string(),
                name: name.to_string(),
                addon_name: addon_name.to_string(),
                label: format!("{name} ({} - {addon_name})", type_label(cat_type)),
                supports_genre: catalog_supports_extra(cat, "genre") || !genres.is_empty(),
                genre_required,
                supports_skip: catalog_supports_extra(cat, "skip"),
                genres,
            });
        }
    }
    out
}

/// Catalogs for `media_type` ("all" = every type).
pub(in crate::ui_bridge) fn catalogs_for(
    addons: &[LocalInstalledAddon],
    media_type: &str,
) -> Vec<CatalogRef> {
    all_catalogs(addons)
        .into_iter()
        .filter(|c| media_type == "all" || c.media_type == media_type)
        .collect()
}

/// Catalog types offered by the Discover tabs: movie and series first, then any
/// other type an addon declares, in order of appearance.
pub(in crate::ui_bridge) fn catalog_types(addons: &[LocalInstalledAddon]) -> Vec<String> {
    let mut types = vec!["movie".to_string(), "series".to_string()];
    for c in all_catalogs(addons) {
        if !types.contains(&c.media_type) {
            types.push(c.media_type);
        }
    }
    types
}

/// Home rails: catalogs that answer without a genre, alternating addons so a
/// first addon with many catalogs (Cinemeta) cannot crowd the others out.
pub(in crate::ui_bridge) fn home_catalogs(
    addons: &[LocalInstalledAddon],
    max: usize,
) -> Vec<CatalogRef> {
    let mut per_addon: Vec<Vec<CatalogRef>> = Vec::new();
    for c in all_catalogs(addons)
        .into_iter()
        .filter(|c| !c.genre_required)
    {
        match per_addon.iter_mut().find(|l| l[0].addon_id == c.addon_id) {
            Some(list) => list.push(c),
            None => per_addon.push(vec![c]),
        }
    }
    let mut out = interleave(per_addon);
    out.truncate(max);
    out
}

/// Round-robin merge of several lists.
pub(in crate::ui_bridge) fn interleave<T>(lists: Vec<Vec<T>>) -> Vec<T> {
    let mut iters: Vec<_> = lists.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::new();
    loop {
        let before = out.len();
        for it in &mut iters {
            out.extend(it.next());
        }
        if out.len() == before {
            return out;
        }
    }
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

    fn addon_with(id: &str, name: &str, catalogs: Value) -> LocalInstalledAddon {
        let mut a = addon(true);
        a.id = id.into();
        a.manifest = json!({ "name": name, "catalogs": catalogs });
        a
    }

    #[test]
    fn legacy_extra_format_and_required_extras() {
        let a = addon_with(
            "tmdb",
            "TMDB",
            json!([
                {"type": "movie", "id": "tmdb.top", "genres": ["Action"],
                 "extraSupported": ["genre", "skip"]},
                {"type": "movie", "id": "tmdb.search",
                 "extraSupported": ["search"], "extraRequired": ["search"]},
                {"type": "anime", "id": "seasonal"},
                {"type": "movie", "id": "by-year",
                 "extra": [{"name": "genre", "isRequired": true, "options": ["2024"]}]},
                {"type": "movie", "id": "broken", "extraRequired": ["genre"]}
            ]),
        );
        let all = all_catalogs(std::slice::from_ref(&a));
        let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["tmdb.top", "seasonal", "by-year"]);
        assert_eq!(
            all[0].label, "tmdb.top (Films - TMDB)",
            "name falls back to id"
        );
        assert!(all[0].supports_genre && all[0].supports_skip);
        assert_eq!(all[0].genres, ["Action"]);
        assert_eq!(all[1].label, "seasonal (Anime - TMDB)");
        assert_eq!(catalog_types(&[a]), ["movie", "series", "anime"]);
        // A required genre defaults to its first option; skip only when supported.
        assert_eq!(all[2].extra(None, 0), Some(json!({"genre": "2024"})));
        assert_eq!(all[2].extra(None, 100), Some(json!({"genre": "2024"})));
        assert_eq!(
            all[0].extra(Some("Action"), 20),
            Some(json!({"genre": "Action", "skip": 20}))
        );
        assert_eq!(all[1].extra(Some("Action"), 0), None);
    }

    #[test]
    fn home_catalogs_alternate_addons_and_skip_genre_required() {
        let cats = |prefix: &str| {
            json!((0..6)
                .map(|i| json!({"type": "movie", "id": format!("{prefix}{i}")}))
                .collect::<Vec<_>>())
        };
        let mut cinemeta = addon_with("cinemeta", "Cinemeta", cats("c"));
        cinemeta.manifest["catalogs"][0]["extra"] =
            json!([{"name": "genre", "isRequired": true, "options": ["2024"]}]);
        let other = addon_with("other", "Other", cats("o"));
        let ids: Vec<String> = home_catalogs(&[cinemeta, other], 4)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, ["c1", "o0", "c2", "o1"]);
    }

    #[test]
    fn interleave_alternates_and_keeps_leftovers() {
        assert_eq!(
            interleave(vec![vec![1, 3, 5, 6], vec![2, 4]]),
            vec![1, 2, 3, 4, 5, 6]
        );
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
