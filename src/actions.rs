//! Everything that changes something in Radarr or Sonarr.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::app::{App, Slot, service};
use crate::arr::Arr;
use crate::error::{Error, Result};
use crate::media;
use crate::store::{Kind, Preview, Request};
use crate::util::Json;

/// How far to go when adding something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Start {
    /// Switch it on and look for a release right away.
    #[default]
    Search,
    /// Switch it on without a search, because a person picks the release.
    Watch,
    /// Leave it switched off. Only for looking at releases: Radarr and Sonarr don't download anything
    /// by themselves for a title that is off, but still search for it and take a release picked by hand.
    Look,
}

/// What to add, and where an admin picked something other than the defaults, what they picked.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    pub media_id: i64,
    pub seasons: Vec<i64>,
    pub profile_id: Option<i64>,
    pub root_folder: Option<String>,
    pub start: Start,
}

/// A release that an admin picked.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pick {
    pub guid: String,
    pub indexer_id: i64,
    /// For shows, the season it was listed for.
    #[serde(default)]
    pub season: i64,
}

/// Radarr and Sonarr only take a picked release for 30 minutes after they listed it.
const KEEP_RELEASES: Duration = Duration::from_secs(15 * 60);

type Found = Option<Result<Vec<Value>>>;

struct Search {
    started: Instant,
    found: watch::Receiver<Found>,
}

/// Searches of the indexers, running and recent, by title and season. They go on without the browser
/// that asked for them, and a second look at the same title is instant.
#[derive(Default)]
pub struct Searches(Mutex<HashMap<(Kind, i64, i64), Search>>);

impl Searches {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(Kind, i64, i64), Search>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn forget(&self) {
        self.lock().clear();
    }
}

impl App {
    /// Adds a title, or turns an existing one on again, and returns its id in Radarr or Sonarr.
    pub async fn add(self: &Arc<Self>, kind: Kind, wanted: &Wanted) -> Result<i64> {
        if wanted.start == Start::Search {
            self.keep_rules(kind).await;
        }
        let _guard = self.adding.lock().await;
        let arr = self.arr(kind)?;
        let id = match kind {
            Kind::Movie => self.add_movie(&arr, wanted).await,
            Kind::Show => self.add_show(&arr, wanted).await,
        };
        self.forget(Slot::Library(kind));
        self.forget(Slot::Queue(kind));
        id
    }

    async fn add_movie(&self, arr: &Arr, wanted: &Wanted) -> Result<i64> {
        let tmdb = wanted.media_id.to_string();
        let known = arr.get("movie", &[("tmdbId", &tmdb)]).await?;
        if let Some(movie) = known.as_array().and_then(|list| list.first()) {
            let id = movie.int("id");
            if media::movie_has_file(movie) && wanted.start == Start::Search {
                return Err(Error::bad("That movie is already in the library."));
            }
            self.place_preview(arr, Kind::Movie, wanted, id).await?;
            if !movie.flag("monitored") && wanted.start != Start::Look {
                let mut movie = arr.get(&format!("movie/{id}"), &[]).await?;
                movie["monitored"] = json!(true);
                arr.put(&format!("movie/{id}"), &movie).await?;
            }
            if wanted.start == Start::Search {
                arr.post("command", &json!({"name": "MoviesSearch", "movieIds": [id]})).await?;
            }
            return Ok(id);
        }
        let mut movie = arr.get("movie/lookup/tmdb", &[("tmdbId", &tmdb)]).await?;
        if movie.int("tmdbId") != wanted.media_id {
            return Err(Error::missing("Radarr doesn't know that movie."));
        }
        let (profile, folder) = self.placement(Kind::Movie, wanted, &movie)?;
        movie["qualityProfileId"] = json!(profile);
        movie["rootFolderPath"] = json!(folder);
        movie["monitored"] = json!(wanted.start != Start::Look);
        movie["minimumAvailability"] = json!("released");
        movie["addOptions"] = json!({"searchForMovie": wanted.start == Start::Search});
        let id = arr.post("movie", &movie).await?.int("id");
        self.remember_preview(Kind::Movie, wanted, id)?;
        Ok(id)
    }

    fn remember_preview(&self, kind: Kind, wanted: &Wanted, id: i64) -> Result<()> {
        if wanted.start != Start::Look {
            return Ok(());
        }
        let media_id = wanted.media_id;
        self.store.update(|d| {
            d.previews.retain(|p| (p.kind, p.media_id) != (kind, media_id));
            d.previews.push(Preview { kind, media_id, id });
            Ok(())
        })
    }

    async fn add_show(&self, arr: &Arr, wanted: &Wanted) -> Result<i64> {
        if wanted.seasons.is_empty() {
            return Err(Error::bad("Pick at least one season."));
        }
        let picked: HashSet<i64> = wanted.seasons.iter().copied().collect();
        let tvdb = wanted.media_id.to_string();
        let known = arr.get("series", &[("tvdbId", &tvdb)]).await?;
        if let Some(show) = known.as_array().and_then(|list| list.first()) {
            let id = show.int("id");
            self.place_preview(arr, Kind::Show, wanted, id).await?;
            if wanted.start != Start::Look {
                self.add_seasons(arr, wanted, id, &picked).await?;
            }
            return Ok(id);
        }

        let found = arr.get("series/lookup", &[("term", &format!("tvdb:{tvdb}"))]).await?;
        let mut show = found
            .as_array()
            .and_then(|list| list.iter().find(|s| s.int("tvdbId") == wanted.media_id))
            .cloned()
            .ok_or_else(|| Error::missing("Sonarr doesn't know that show."))?;
        check_seasons(&show, &picked)?;
        let (profile, folder) = self.placement(Kind::Show, wanted, &show)?;
        let on = wanted.start != Start::Look;
        let mut everything = true;
        if let Some(seasons) = show["seasons"].as_array_mut() {
            for season in seasons {
                let number = season.int("seasonNumber");
                let monitored = picked.contains(&number);
                everything &= monitored || number == 0;
                season["monitored"] = json!(monitored && on);
            }
        }
        let anime = media::is_anime(&show);
        show["qualityProfileId"] = json!(profile);
        show["rootFolderPath"] = json!(folder);
        show["monitored"] = json!(on);
        show["seasonFolder"] = json!(true);
        show["seriesType"] = json!(if anime { "anime" } else { "standard" });
        // Whoever wants all seasons also wants the next one.
        show["monitorNewItems"] = json!(if everything { "all" } else { "none" });
        // Sonarr acts on these once it has read the folder, with the seasons as they were when the show
        // was added. That could undo an approval that was quicker, so a preview goes without them.
        show["addOptions"] = if on {
            json!({
                "ignoreEpisodesWithFiles": true,
                "ignoreEpisodesWithoutFiles": false,
                "searchForMissingEpisodes": wanted.start == Start::Search,
            })
        } else {
            Value::Null
        };
        let id = arr.post("series", &show).await?.int("id");
        self.remember_preview(Kind::Show, wanted, id)?;
        Ok(id)
    }

    async fn add_seasons(&self, arr: &Arr, wanted: &Wanted, id: i64, picked: &HashSet<i64>) -> Result<()> {
        if self.store.read(|d| d.preview(Kind::Show, wanted.media_id).is_some()) {
            wait_for_episodes(arr, id).await?;
        }
        let mut show = arr.get(&format!("series/{id}"), &[]).await?;
        check_seasons(&show, picked)?;
        let was_on = show.flag("monitored");
        show["monitored"] = json!(true);
        if let Some(seasons) = show["seasons"].as_array_mut() {
            for season in seasons {
                if picked.contains(&season.int("seasonNumber")) {
                    season["monitored"] = json!(true);
                } else if !was_on {
                    // Nothing was being downloaded for this show, so turning it on must not start
                    // seasons that nobody asked for.
                    season["monitored"] = json!(false);
                }
            }
        }
        arr.put(&format!("series/{id}"), &show).await?;

        // A season can be on while some of its episodes are off, and a search skips those.
        let episodes = arr.get("episode", &[("seriesId", &id.to_string())]).await?;
        let off: Vec<i64> = episodes
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .filter(|e| picked.contains(&e.int("seasonNumber")))
            .filter(|e| !e.flag("monitored") && !e.flag("hasFile"))
            .map(|e| e.int("id"))
            .collect();
        if !off.is_empty() {
            arr.put("episode/monitor", &json!({"episodeIds": off, "monitored": true})).await?;
        }
        if wanted.start == Start::Search {
            search_seasons(arr, id, &wanted.seasons).await?;
        }
        Ok(())
    }

    /// The quality profile and folder: what was picked, else the default from the settings.
    fn placement(&self, kind: Kind, wanted: &Wanted, item: &Value) -> Result<(i64, String)> {
        let defaults = self.store.read(|d| service(d, kind).clone());
        let profile = wanted.profile_id.unwrap_or(defaults.profile_id);
        let folder = wanted.root_folder.clone().unwrap_or_else(|| media::usual_folder(kind, item, &defaults));
        if profile == 0 || folder.is_empty() {
            return Err(Error::bad(format!(
                "Pick a default quality and folder for {} in Settings first.",
                crate::arr::name(kind)
            )));
        }
        Ok((profile, folder))
    }

    /// Whoever looked at the releases first got the title added with the defaults. If something else was
    /// picked since, this changes it. Titles that were there before stay where they are.
    async fn place_preview(&self, arr: &Arr, kind: Kind, wanted: &Wanted, id: i64) -> Result<()> {
        if self.store.read(|d| d.preview(kind, wanted.media_id).is_none()) {
            return Ok(());
        }
        self.place(arr, kind, id, wanted.profile_id, wanted.root_folder.as_deref(), false).await.map(|_| ())
    }

    /// Changes the quality profile or the folder of a title, with its files if `move_files` is set. Says
    /// whether the folder changed.
    async fn place(
        &self,
        arr: &Arr,
        kind: Kind,
        id: i64,
        profile: Option<i64>,
        folder: Option<&str>,
        move_files: bool,
    ) -> Result<bool> {
        let (path, key) = match kind {
            Kind::Movie => ("movie", "movieIds"),
            Kind::Show => ("series", "seriesIds"),
        };
        if profile.is_none() && folder.is_none() {
            return Ok(false);
        }
        let item = arr.get(&format!("{path}/{id}"), &[]).await?;
        let profile = profile.filter(|p| *p != item.int("qualityProfileId"));
        let same = |a: &str, b: &str| a.trim_end_matches(['/', '\\']) == b.trim_end_matches(['/', '\\']);
        let folder = folder.filter(|f| !same(f, item.text("rootFolderPath")));
        if profile.is_none() && folder.is_none() {
            return Ok(false);
        }
        let mut change = json!({key: [id], "moveFiles": move_files && folder.is_some()});
        if let Some(profile) = profile {
            change["qualityProfileId"] = json!(profile);
        }
        if let Some(folder) = folder {
            change["rootFolderPath"] = json!(folder);
        }
        arr.put(&format!("{path}/editor"), &change).await?;
        self.forget(Slot::Library(kind));
        Ok(folder.is_some())
    }

    /// Moves a title that is in the library, together with its files.
    pub async fn relocate(&self, kind: Kind, media_id: i64, profile: Option<i64>, folder: Option<&str>) -> Result<bool> {
        let _guard = self.adding.lock().await;
        let arr = self.arr(kind)?;
        let (path, key) = match kind {
            Kind::Movie => ("movie", "tmdbId"),
            Kind::Show => ("series", "tvdbId"),
        };
        let found = arr.get(path, &[(key, &media_id.to_string())]).await?;
        let id = found.as_array().and_then(|list| list.first()).map(|item| item.int("id"));
        let id = id.ok_or_else(|| Error::missing("That title isn't in the library any more."))?;
        self.place(&arr, kind, id, profile, folder, true).await
    }

    /// Lists what the indexers have, for picking one by hand. Adds the title first if needed. Gives
    /// nothing if the search needs longer. It then goes on, and the next call gets the result.
    pub async fn releases(self: &Arc<Self>, kind: Kind, wanted: Wanted, season: i64, again: bool) -> Result<Option<Vec<Value>>> {
        let key = (kind, wanted.media_id, season);
        let mut found = {
            let mut searches = self.searches.lock();
            searches.retain(|_, s| s.found.borrow().is_none() || s.started.elapsed() < KEEP_RELEASES);
            let usable = |s: &&Search| {
                let running = s.found.borrow().is_none();
                (running && s.found.has_changed().is_ok()) || (!running && !again)
            };
            match searches.get(&key).filter(usable) {
                Some(search) => search.found.clone(),
                None => {
                    let (sender, found) = watch::channel(None);
                    searches.insert(key, Search { started: Instant::now(), found: found.clone() });
                    let app = self.clone();
                    tokio::spawn(async move {
                        let result = app.search_indexers(kind, &wanted, season).await;
                        let _ = sender.send(Some(result));
                    });
                    found
                }
            }
        };
        let done = tokio::time::timeout(self.options.patience, found.wait_for(Option::is_some)).await;
        let result = match done {
            Err(_) => return Ok(None),
            Ok(Ok(result)) => result.clone().unwrap_or_else(|| Ok(Vec::new())),
            Ok(Err(_)) => Err(Error::internal("the search for releases broke off")),
        };
        if result.is_err() {
            // So that the next look tries again.
            self.searches.lock().remove(&key);
        }
        result.map(Some)
    }

    async fn search_indexers(self: &Arc<Self>, kind: Kind, wanted: &Wanted, season: i64) -> Result<Vec<Value>> {
        // The rules decide the order, and what is marked as skipped.
        self.keep_rules(kind).await;
        let library = self.get(Slot::Library(kind)).await?;
        let known = library
            .iter()
            .find(|item| media::media_id(kind, item) == wanted.media_id)
            .map(|item| item.int("id"));
        let id = match known {
            Some(id) => id,
            None => self.add(kind, wanted).await?,
        };
        let arr = self.arr(kind)?;
        let new = known.is_none() || self.store.read(|d| d.preview(kind, wanted.media_id).is_some());
        if kind == Kind::Show && new {
            wait_for_episodes(&arr, id).await?;
        }
        let (id, season) = (id.to_string(), season.to_string());
        let query = match kind {
            Kind::Movie => vec![("movieId", id.as_str())],
            Kind::Show => vec![("seriesId", id.as_str()), ("seasonNumber", &season)],
        };
        let found = arr.get("release", &query).await?;
        let list = found.as_array().map(Vec::as_slice).unwrap_or(&[]);
        Ok(list.iter().map(media::release).collect())
    }

    /// Starts what someone asked for: the releases that the admin picked, and a search for the seasons
    /// without one. No picks at all leaves everything to Radarr or Sonarr. Returns what went wrong
    /// after the first download had started.
    pub async fn approve(
        self: &Arc<Self>,
        request: &Request,
        picks: &[Pick],
        profile_id: Option<i64>,
        root_folder: Option<String>,
    ) -> Result<Vec<String>> {
        let kind = request.kind;
        let wanted = |start| Wanted {
            media_id: request.media_id,
            seasons: request.seasons.clone(),
            profile_id,
            root_folder: root_folder.clone(),
            start,
        };
        if picks.is_empty() {
            self.add(kind, &wanted(Start::Search)).await?;
            return Ok(Vec::new());
        }
        match kind {
            Kind::Movie if picks.len() > 1 => return Err(Error::bad("Pick one release for a movie.")),
            Kind::Show if picks.iter().any(|p| !request.seasons.contains(&p.season)) => {
                return Err(Error::bad("One of the releases is for a season that wasn't asked for."));
            }
            _ => {}
        }
        // Before anything downloads, so that a folder that doesn't work leaves the request open.
        if let Some(preview) = self.store.read(|d| d.preview(kind, request.media_id).cloned()) {
            self.place(&self.arr(kind)?, kind, preview.id, profile_id, root_folder.as_deref(), false).await?;
        }
        let mut problems = Vec::new();
        for (index, pick) in picks.iter().enumerate() {
            match self.grab(kind, &pick.guid, pick.indexer_id).await {
                Ok(()) => {}
                // Nothing has started yet, so the request can stay open.
                Err(e) if index == 0 => return Err(e),
                Err(e) => problems.push(e.message),
            }
        }
        // A download is running, so from here on the request counts as approved, whatever happens.
        let rest: Vec<i64> = request.seasons.iter().copied().filter(|s| picks.iter().all(|p| p.season != *s)).collect();
        let follow = async {
            let id = self.add(kind, &wanted(Start::Watch)).await?;
            if kind == Kind::Show {
                search_seasons(&self.arr(kind)?, id, &rest).await?;
            }
            Ok::<(), Error>(())
        };
        if let Err(e) = follow.await {
            problems.push(e.message);
        }
        Ok(problems)
    }

    /// Takes titles out of Radarr and Sonarr again that were only added to look at releases and that
    /// nobody approved. If that fails, the next decision on a request tries again.
    pub async fn clear_previews(self: &Arc<Self>) {
        for preview in self.store.read(|d| d.old_previews()) {
            let _guard = self.adding.lock().await;
            // Someone may have asked for it again in the meantime.
            if !self.store.read(|d| d.old_previews().contains(&preview)) {
                continue;
            }
            let result = match self.remove_unused(&preview).await {
                Ok(()) => self.store.update(|d| {
                    d.previews.retain(|p| *p != preview);
                    Ok(())
                }),
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                eprintln!("a title that was only looked at is still in {}: {e}", crate::arr::name(preview.kind));
            }
        }
    }

    /// Removes the title, unless it's in use by now: switched on, downloaded or downloading.
    async fn remove_unused(self: &Arc<Self>, preview: &Preview) -> Result<()> {
        let arr = self.arr(preview.kind)?;
        let (path, key, in_queue) = match preview.kind {
            Kind::Movie => ("movie", "tmdbId", "movieId"),
            Kind::Show => ("series", "tvdbId", "seriesId"),
        };
        let found = arr.get(path, &[(key, &preview.media_id.to_string())]).await?;
        let Some(item) = found.as_array().and_then(|list| list.iter().find(|i| i.int("id") == preview.id)) else {
            return Ok(());
        };
        self.forget(Slot::Queue(preview.kind));
        let queue = self.get(Slot::Queue(preview.kind)).await?;
        let used = item.flag("monitored")
            || media::movie_has_file(item)
            || item["statistics"].int("episodeFileCount") > 0
            || queue.iter().any(|q| q.int(in_queue) == preview.id);
        if !used {
            arr.delete(&format!("{path}/{}", preview.id), &[("deleteFiles", "false")]).await?;
            self.forget(Slot::Library(preview.kind));
        }
        Ok(())
    }

    pub async fn grab(&self, kind: Kind, guid: &str, indexer_id: i64) -> Result<()> {
        let release = json!({"guid": guid, "indexerId": indexer_id});
        self.arr(kind)?.post("release", &release).await?;
        self.forget(Slot::Queue(kind));
        Ok(())
    }

    /// Takes a download out of the queue and the download client. Afterwards either looks for another
    /// release, or stops looking.
    pub async fn cancel(self: &Arc<Self>, kind: Kind, ids: &[i64], try_another: bool) -> Result<()> {
        let arr = self.arr(kind)?;
        if try_another {
            self.keep_rules(kind).await;
        }
        let queue = self.get(Slot::Queue(kind)).await?;
        let entries: Vec<&Value> = queue.iter().filter(|q| ids.contains(&q.int("id"))).collect();
        let Some(first) = entries.first() else {
            self.forget(Slot::Queue(kind));
            return Err(Error::missing("That download is no longer in the queue."));
        };
        if !try_another {
            // First, so that it isn't picked up again between the two steps.
            stop_looking(&arr, kind, &entries).await?;
        }
        // Entries of a season pack belong to one download, and removing one removes them all.
        let query = [
            ("removeFromClient", "true"),
            ("blocklist", if try_another { "true" } else { "false" }),
            ("skipRedownload", if try_another { "false" } else { "true" }),
        ];
        let removed = arr.delete(&format!("queue/{}", first.int("id")), &query).await;
        self.forget(Slot::Queue(kind));
        self.forget(Slot::Library(kind));
        removed.map(|_| ())
    }
}

/// Sonarr reads the list of episodes after adding a show, and finds no releases before it has them.
async fn wait_for_episodes(arr: &Arr, id: i64) -> Result<()> {
    for _ in 0..60 {
        let episodes = arr.get("episode", &[("seriesId", &id.to_string())]).await?;
        if episodes.as_array().is_some_and(|list| !list.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

async fn search_seasons(arr: &Arr, id: i64, seasons: &[i64]) -> Result<()> {
    let mut seasons = seasons.to_vec();
    seasons.sort();
    seasons.dedup();
    for season in seasons {
        arr.post("command", &json!({"name": "SeasonSearch", "seriesId": id, "seasonNumber": season})).await?;
    }
    Ok(())
}

async fn stop_looking(arr: &Arr, kind: Kind, entries: &[&Value]) -> Result<()> {
    match kind {
        Kind::Movie => {
            let id = entries[0].int("movieId");
            if id > 0 {
                let mut movie = arr.get(&format!("movie/{id}"), &[]).await?;
                movie["monitored"] = json!(false);
                arr.put(&format!("movie/{id}"), &movie).await?;
            }
        }
        Kind::Show => {
            let episodes: Vec<i64> = entries.iter().map(|e| e.int("episodeId")).filter(|&id| id > 0).collect();
            if !episodes.is_empty() {
                arr.put("episode/monitor", &json!({"episodeIds": episodes, "monitored": false})).await?;
            }
        }
    }
    Ok(())
}

fn check_seasons(show: &Value, picked: &HashSet<i64>) -> Result<()> {
    let known: HashSet<i64> = show.list("seasons").iter().map(|s| s.int("seasonNumber")).collect();
    let mut missing: Vec<i64> = picked.difference(&known).copied().collect();
    missing.sort();
    match missing.first() {
        None => Ok(()),
        Some(season) => Err(Error::bad(format!("Sonarr doesn't list a season {season} for this show."))),
    }
}
