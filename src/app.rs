//! What all requests share: the data, the connections and a short memory of what Radarr and Sonarr said.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::actions::Searches;
use crate::arr::{self, Arr};
use crate::error::{Error, Result};
use crate::media::Snapshot;
use crate::store::{Data, Decision, Kind, Store};
use crate::util::{DAY, Json, iso_day, now};

/// Things that are fetched as a whole and kept for a while.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    Library(Kind),
    Queue(Kind),
    History(Kind),
    Calendar(Kind),
    Profiles(Kind),
    Folders(Kind),
    Discover,
    TrendingShows,
}

impl Slot {
    /// How long it's used as it is, and how long after that it's still used while a new one is fetched.
    fn lifetime(self) -> (Duration, Duration) {
        let (fresh, stale) = match self {
            Slot::Library(_) => (60, 1_800),
            Slot::Queue(_) => (4, 0),
            Slot::History(_) => (60, 600),
            Slot::Calendar(_) => (600, 3_600),
            Slot::Profiles(_) | Slot::Folders(_) => (30, 0),
            Slot::Discover | Slot::TrendingShows => (7_200, 86_400),
        };
        (Duration::from_secs(fresh), Duration::from_secs(stale))
    }
}

type Items = Arc<Vec<Value>>;

#[derive(Default)]
struct Entry {
    value: Mutex<Option<(Instant, Items)>>,
    /// Held while fetching, so that ten open browsers cause one request.
    fetching: tokio::sync::Mutex<()>,
}

impl Entry {
    fn peek(&self) -> Option<(Duration, Items)> {
        let value = self.value.lock().unwrap_or_else(|e| e.into_inner());
        value.as_ref().map(|(at, items)| (at.elapsed(), items.clone()))
    }
    fn set(&self, items: Option<Items>) {
        let next = items.map(|items| (Instant::now(), items));
        *self.value.lock().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

pub struct Options {
    /// Whether to believe the X-Forwarded headers.
    pub trust_proxy: bool,
    /// Only the tests use another one.
    pub tmdb_url: String,
    /// How long a request waits for a search of the indexers before the page has to ask again. Proxies
    /// give up on requests that take long, Cloudflare after 100 seconds.
    pub patience: Duration,
    /// Where to ask for the newest version. Only the tests use another place.
    pub releases_url: String,
    /// Whether the service that installs updates is there.
    pub updater: bool,
    /// Only the tests use other ones.
    pub telegram_url: String,
    pub pushover_url: String,
    /// How long to wait before each further attempt at a notification. All of them together have to be
    /// shorter than the quiet time before an update, because a restart forgets what is still waiting.
    pub retries: [Duration; 2],
}

impl Default for Options {
    fn default() -> Options {
        Options {
            trust_proxy: false,
            tmdb_url: "https://api.themoviedb.org/3".into(),
            patience: Duration::from_secs(25),
            releases_url: crate::updates::LATEST.into(),
            updater: false,
            telegram_url: "https://api.telegram.org".into(),
            pushover_url: "https://api.pushover.net".into(),
            retries: [Duration::from_secs(10), Duration::from_secs(60)],
        }
    }
}

pub struct App {
    pub store: Store,
    pub options: Options,
    pub http: reqwest::Client,
    pub attempts: crate::auth::Attempts,
    /// Checking a password takes a lot of memory on purpose, so only a few run at once.
    pub hashing: Semaphore,
    /// Held while adding something, so that two clicks don't add it twice.
    pub adding: tokio::sync::Mutex<()>,
    /// Held while writing the download rules into Radarr or Sonarr.
    pub applying: tokio::sync::Mutex<()>,
    pub searches: Searches,
    pub updates: crate::updates::Updates,
    pub lines: crate::notify::Lines,
    /// When someone last did something, other than looking at pages.
    pub last_change: AtomicI64,
    cache: Mutex<HashMap<Slot, Arc<Entry>>>,
    /// Goes up when the settings change, so that an answer from the old server isn't kept.
    generation: AtomicU64,
}

impl App {
    pub fn new(folder: &Path, options: Options) -> Result<Arc<App>> {
        Ok(Arc::new(App {
            store: Store::open(folder)?,
            options,
            http: arr::http_client(),
            attempts: Default::default(),
            hashing: Semaphore::new(4),
            adding: Default::default(),
            applying: Default::default(),
            searches: Default::default(),
            updates: Default::default(),
            lines: Default::default(),
            last_change: AtomicI64::new(0),
            cache: Default::default(),
            generation: AtomicU64::new(0),
        }))
    }

    pub fn arr(&self, kind: Kind) -> Result<Arr> {
        let service = self.store.read(|d| service(d, kind).clone());
        Arr::new(kind, &service, self.http.clone())
    }

    fn entry(&self, slot: Slot) -> Arc<Entry> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.entry(slot).or_default().clone()
    }

    pub fn forget(&self, slot: Slot) {
        self.entry(slot).set(None);
    }

    pub fn forget_everything(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.searches.forget();
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.clear();
    }

    /// The remembered value if it's recent enough. An older one is still returned at once, and
    /// replaced in the background.
    pub async fn get(self: &Arc<Self>, slot: Slot) -> Result<Items> {
        let entry = self.entry(slot);
        let (fresh, stale) = slot.lifetime();
        if let Some((age, items)) = entry.peek() {
            if age < fresh {
                return Ok(items);
            }
            if age < fresh + stale {
                let app = self.clone();
                tokio::spawn(async move {
                    if let Ok(_guard) = entry.fetching.try_lock() {
                        let _ = app.refresh(slot, &entry).await;
                    }
                });
                return Ok(items);
            }
        }
        let _guard = entry.fetching.lock().await;
        // Someone else may have fetched it while this waited.
        if let Some((age, items)) = entry.peek()
            && age < fresh
        {
            return Ok(items);
        }
        self.refresh(slot, &entry).await
    }

    async fn refresh(&self, slot: Slot, entry: &Entry) -> Result<Items> {
        let generation = self.generation.load(Ordering::SeqCst);
        let items = Arc::new(self.fetch(slot).await?);
        if let Slot::Queue(kind) = slot {
            self.notice_finished(kind, entry, &items);
        }
        if generation == self.generation.load(Ordering::SeqCst) {
            entry.set(Some(items.clone()));
        }
        Ok(items)
    }

    /// When a download leaves the queue it has probably been imported, so the library changed.
    fn notice_finished(&self, kind: Kind, entry: &Entry, items: &[Value]) {
        let Some((_, before)) = entry.peek() else {
            return;
        };
        let current: HashSet<i64> = items.iter().map(|q| q.int("id")).collect();
        if before.iter().any(|q| !current.contains(&q.int("id"))) {
            self.forget(Slot::Library(kind));
            self.forget(Slot::History(kind));
        }
    }

    async fn fetch(&self, slot: Slot) -> Result<Vec<Value>> {
        let answer = match slot {
            Slot::Library(Kind::Movie) => {
                self.arr(Kind::Movie)?
                    .get("movie", &[("excludeLocalCovers", "true")])
                    .await?
            }
            Slot::Library(Kind::Show) => self.arr(Kind::Show)?.get("series", &[]).await?,
            Slot::Queue(kind) => {
                let extra: &[&str] = match kind {
                    Kind::Movie => &["includeMovie", "includeUnknownMovieItems"],
                    Kind::Show => &["includeSeries", "includeEpisode", "includeUnknownSeriesItems"],
                };
                let mut query = vec![("page", "1"), ("pageSize", "500")];
                query.extend(extra.iter().map(|name| (*name, "true")));
                self.arr(kind)?.get("queue", &query).await?
            }
            Slot::History(kind) => {
                let extra: &[&str] = match kind {
                    Kind::Movie => &["includeMovie"],
                    Kind::Show => &["includeSeries", "includeEpisode"],
                };
                let mut query = vec![
                    ("page", "1"),
                    ("pageSize", "60"),
                    ("sortKey", "date"),
                    ("sortDirection", "descending"),
                    // "Imported from the download folder", the same number in both.
                    ("eventType", "3"),
                ];
                query.extend(extra.iter().map(|name| (*name, "true")));
                self.arr(kind)?.get("history", &query).await?
            }
            Slot::Calendar(kind) => {
                let days = match kind {
                    Kind::Movie => 60,
                    Kind::Show => 14,
                };
                let (start, end) = (iso_day(now()), iso_day(now() + days * DAY));
                let query = [("start", start.as_str()), ("end", &end), ("includeSeries", "true")];
                self.arr(kind)?.get("calendar", &query).await?
            }
            Slot::Profiles(kind) => self.arr(kind)?.get("qualityprofile", &[]).await?,
            Slot::Folders(kind) => self.arr(kind)?.get("rootfolder", &[]).await?,
            Slot::Discover => {
                let query = [
                    ("includeRecommendations", "true"),
                    ("includeTrending", "true"),
                    ("includePopular", "true"),
                ];
                self.arr(Kind::Movie)?.get("importlist/movie", &query).await?
            }
            Slot::TrendingShows => self.trending_shows().await?,
        };
        Ok(match answer {
            Value::Array(items) => items,
            mut paged => match paged["records"].take() {
                Value::Array(items) => items,
                _ => Vec::new(),
            },
        })
    }

    async fn trending_shows(&self) -> Result<Value> {
        let key = self.store.read(|d| d.settings.tmdb_key.clone());
        if key.is_empty() {
            return Ok(json!([]));
        }
        let mut answer = self.tmdb(&key, "trending/tv/week").await?;
        Ok(answer["results"].take())
    }

    /// TMDB has short keys that go in the address and long tokens that go in a header. Either works.
    pub async fn tmdb(&self, key: &str, path: &str) -> Result<Value> {
        let mut request = self.http.get(format!("{}/{path}", self.options.tmdb_url));
        request = if key.len() > 40 {
            request.bearer_auth(key)
        } else {
            request.query(&[("api_key", key)])
        };
        let response = request.send().await;
        let response = response.map_err(|_| Error::upstream("TMDB can't be reached."))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Error::upstream("TMDB didn't accept the key."));
        }
        let answer = response.json().await;
        answer.map_err(|_| Error::upstream("TMDB gave an answer that Pairr doesn't understand."))
    }

    /// The state of everything. If one of the two services is down, the other one still counts.
    pub async fn snapshot(self: &Arc<Self>) -> Snapshot {
        let (movies, shows, movie_queue, show_queue) = tokio::join!(
            self.get(Slot::Library(Kind::Movie)),
            self.get(Slot::Library(Kind::Show)),
            self.get(Slot::Queue(Kind::Movie)),
            self.get(Slot::Queue(Kind::Show)),
        );
        let pending = self.store.read(|d| {
            d.requests
                .iter()
                .filter(|r| r.decision == Decision::Pending)
                .map(|r| (r.kind, r.media_id))
                .collect()
        });
        Snapshot::new(
            movies.unwrap_or_default(),
            shows.unwrap_or_default(),
            &movie_queue.unwrap_or_default(),
            &show_queue.unwrap_or_default(),
            pending,
        )
    }
}

pub fn service(data: &Data, kind: Kind) -> &crate::store::Service {
    match kind {
        Kind::Movie => &data.settings.radarr,
        Kind::Show => &data.settings.sonarr,
    }
}

pub fn service_mut(data: &mut Data, kind: Kind) -> &mut crate::store::Service {
    match kind {
        Kind::Movie => &mut data.settings.radarr,
        Kind::Show => &mut data.settings.sonarr,
    }
}
