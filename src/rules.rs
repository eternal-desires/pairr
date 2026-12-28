//! The conditions for automatic downloads. Radarr and Sonarr do the choosing, so Pairr writes the
//! conditions into their indexers. That way they also hold for what the two find on their own later.
//!
//! Prowlarr puts its own values back whenever it syncs, so Pairr checks before every search that it
//! starts, and every few minutes.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::{App, service};
use crate::arr;
use crate::error::Result;
use crate::store::Kind;
use crate::util::Json;

/// What an admin set in Pairr. Everything else stays as it is in Radarr and Sonarr.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub min_seeders: Option<i64>,
    /// By name, as `plain_name` gives it.
    pub indexers: BTreeMap<String, Level>,
}

impl Rules {
    pub fn is_empty(&self) -> bool {
        self.min_seeders.is_none() && self.indexers.is_empty()
    }
}

/// How much an indexer is preferred. Radarr and Sonarr have a number from 1 to 50 for it. Three steps are
/// enough, and indexers on the same step still compete by seeders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    First,
    Normal,
    Last,
    /// Only when someone picks a release by hand.
    Never,
}

const NORMAL: i64 = 25;

/// Prowlarr adds itself to the names of the indexers that it manages.
const PROWLARR: &str = " (Prowlarr)";

pub fn from_prowlarr(indexer: &Value) -> bool {
    indexer.text("name").ends_with(PROWLARR)
}

/// The same indexer has the same name in Radarr and Sonarr.
pub fn plain_name(indexer: &Value) -> &str {
    let name = indexer.text("name");
    name.strip_suffix(PROWLARR).unwrap_or(name).trim()
}

fn automatic(indexer: &Value) -> bool {
    indexer.flag("enableAutomaticSearch") || indexer.flag("enableRss")
}

/// Whether it's switched off altogether.
pub fn is_off(indexer: &Value) -> bool {
    !automatic(indexer) && !indexer.flag("enableInteractiveSearch")
}

pub fn level(indexer: &Value) -> Level {
    match indexer.int("priority") {
        _ if !automatic(indexer) => Level::Never,
        priority if priority < NORMAL => Level::First,
        NORMAL => Level::Normal,
        _ => Level::Last,
    }
}

/// Only torrent indexers have this setting.
pub fn min_seeders(indexer: &Value) -> Option<i64> {
    let field = indexer.list("fields").iter().find(|f| f.text("name") == "minimumSeeders")?;
    Some(field.int("value"))
}

/// The indexer with the rules applied, or nothing if it's already that way.
pub fn apply(rules: &Rules, indexer: &Value) -> Option<Value> {
    // Someone switched it off in Prowlarr, Radarr or Sonarr. A rule doesn't bring it back.
    if is_off(indexer) {
        return None;
    }
    let mut next = indexer.clone();
    let wanted = rules.indexers.iter().find(|(name, _)| name.eq_ignore_ascii_case(plain_name(indexer)));
    if let Some((_, &wanted)) = wanted
        && wanted != level(indexer)
    {
        let on = wanted != Level::Never;
        if on != automatic(indexer) {
            next["enableRss"] = json!(on && indexer.flag("supportsRss"));
            next["enableAutomaticSearch"] = json!(on && indexer.flag("supportsSearch"));
        }
        if !on {
            // Otherwise it would be off altogether.
            next["enableInteractiveSearch"] = json!(true);
        }
        // An exact number that someone chose in Radarr stays if it already means the same.
        let priority = match wanted {
            Level::First => 10,
            Level::Normal => NORMAL,
            Level::Last => 40,
            Level::Never => indexer.int("priority"),
        };
        if on && level(&next) != wanted {
            next["priority"] = json!(priority);
        }
    }
    if let (Some(least), Some(now)) = (rules.min_seeders, min_seeders(indexer))
        && least != now
        && let Some(fields) = next["fields"].as_array_mut()
    {
        for field in fields.iter_mut().filter(|f| f.text("name") == "minimumSeeders") {
            field["value"] = json!(least);
        }
    }
    (next != *indexer).then_some(next)
}

impl App {
    /// Brings the indexers of Radarr or Sonarr in line with the rules.
    pub async fn apply_rules(&self, kind: Kind) -> Result<()> {
        let rules = self.store.read(|d| d.settings.rules.clone());
        if rules.is_empty() {
            return Ok(());
        }
        let _guard = self.applying.lock().await;
        let arr = self.arr(kind)?;
        let indexers = arr.get("indexer", &[]).await?;
        for indexer in indexers.as_array().map(Vec::as_slice).unwrap_or(&[]) {
            if let Some(next) = apply(&rules, indexer) {
                // "forceSave" leaves out the test of the indexer, which could fail for other reasons. The
                // API key comes as asterisks, and sent back like that it stays what it was.
                arr.put(&format!("indexer/{}?forceSave=true", indexer.int("id")), &next).await?;
            }
        }
        Ok(())
    }

    /// The same, for when something else is going on that shouldn't fail because of it.
    pub async fn keep_rules(&self, kind: Kind) {
        if let Err(e) = self.apply_rules(kind).await {
            eprintln!("the download rules couldn't be checked in {}: {e}", arr::name(kind));
        }
    }

    pub async fn keep_rules_forever(self: Arc<Self>) {
        loop {
            for kind in [Kind::Movie, Kind::Show] {
                if self.store.read(|d| service(d, kind).is_set()) {
                    self.keep_rules(kind).await;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexer(name: &str, priority: i64, automatic: bool, seeders: Option<i64>) -> Value {
        let mut fields = vec![json!({"name": "apiKey", "value": "********"})];
        fields.extend(seeders.map(|s| json!({"name": "minimumSeeders", "value": s})));
        json!({"id": 1, "name": name, "priority": priority, "enableRss": automatic, "enableAutomaticSearch": automatic,
            "enableInteractiveSearch": true, "supportsRss": true, "supportsSearch": true, "fields": fields})
    }

    fn rules(min_seeders: Option<i64>, levels: &[(&str, Level)]) -> Rules {
        Rules { min_seeders, indexers: levels.iter().map(|(n, l)| (n.to_string(), *l)).collect() }
    }

    #[test]
    fn levels() {
        let rules = rules(None, &[("nyaa", Level::First), ("1337x", Level::Never), ("Old", Level::Normal)]);
        let next = apply(&rules, &indexer("Nyaa (Prowlarr)", 25, true, Some(1))).unwrap();
        assert_eq!((level(&next), next.int("priority")), (Level::First, 10));
        assert_eq!(apply(&rules, &next), None);
        // Already preferred, with a number of its own.
        assert_eq!(apply(&rules, &indexer("Nyaa", 3, true, None)), None);
        assert_eq!(apply(&rules, &indexer("Other", 40, true, Some(1))), None);

        let never = apply(&rules, &indexer("1337x", 25, true, Some(1))).unwrap();
        assert_eq!(level(&never), Level::Never);
        assert!(never.flag("enableInteractiveSearch") && !never.flag("enableRss") && !never.flag("enableAutomaticSearch"));

        let back = apply(&rules, &indexer("Old", 40, false, None)).unwrap();
        assert!(back.flag("enableRss") && back.flag("enableAutomaticSearch"));
        assert_eq!(back.int("priority"), 25);
    }

    #[test]
    fn switched_off_stays_off() {
        let rules = rules(Some(5), &[("Nyaa", Level::First), ("Private", Level::Never)]);
        let mut off = indexer("Nyaa (Prowlarr)", 25, false, Some(1));
        off["enableInteractiveSearch"] = json!(false);
        assert_eq!(apply(&rules, &off), None);
        // Only for automatic downloads so far. "Never" leaves it for picking by hand.
        let mut private = indexer("Private", 25, true, Some(5));
        private["enableInteractiveSearch"] = json!(false);
        let next = apply(&rules, &private).unwrap();
        assert!(!is_off(&next) && level(&next) == Level::Never);
    }

    #[test]
    fn seeders() {
        let rules = rules(Some(5), &[]);
        let next = apply(&rules, &indexer("A", 25, true, Some(1))).unwrap();
        assert_eq!(min_seeders(&next), Some(5));
        assert_eq!(next["fields"][0]["value"], "********");
        assert_eq!(apply(&rules, &next), None);
        assert_eq!(apply(&rules, &indexer("Usenet", 25, true, None)), None);
    }
}
