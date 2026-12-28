//! Turns what Radarr and Sonarr say into one shape for movies and shows.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};

use crate::store::{Kind, Service};
use crate::util::Json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not in the library and not asked for.
    None,
    /// Waiting for an admin.
    Pending,
    /// Asked for, but there is nothing to download yet.
    Unreleased,
    /// Radarr or Sonarr is looking for it.
    Wanted,
    Downloading,
    /// Some episodes are there.
    Partial,
    Available,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Status {
    pub state: State,
    /// From 0 to 1, while downloading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
}

impl From<State> for Status {
    fn from(state: State) -> Status {
        Status {
            state,
            progress: None,
        }
    }
}

fn downloading(progress: f64) -> Status {
    Status {
        state: State::Downloading,
        progress: Some(progress),
    }
}

type Items = Arc<Vec<Value>>;

/// The library, the queue and the open requests at one moment, indexed to look titles up quickly.
#[derive(Default)]
pub struct Snapshot {
    movies: Items,
    shows: Items,
    movie_index: HashMap<i64, usize>,
    show_index: HashMap<i64, usize>,
    movie_progress: HashMap<i64, f64>,
    /// By series and season.
    season_progress: HashMap<(i64, i64), f64>,
    pending: HashSet<(Kind, i64)>,
}

impl Snapshot {
    pub fn new(
        movies: Items,
        shows: Items,
        movie_queue: &[Value],
        show_queue: &[Value],
        pending: HashSet<(Kind, i64)>,
    ) -> Snapshot {
        let index = |items: &Items, key: &str| {
            let ids = items.iter().enumerate();
            ids.map(|(position, item)| (item.int(key), position))
                .collect()
        };
        Snapshot {
            movie_index: index(&movies, "tmdbId"),
            show_index: index(&shows, "tvdbId"),
            movie_progress: progress_by(movie_queue, |q| q.int("movieId")),
            season_progress: progress_by(show_queue, |q| (q.int("seriesId"), q.int("seasonNumber"))),
            movies,
            shows,
            pending,
        }
    }

    pub fn find(&self, kind: Kind, media_id: i64) -> Option<&Value> {
        match kind {
            Kind::Movie => self.movie_index.get(&media_id).map(|&i| &self.movies[i]),
            Kind::Show => self.show_index.get(&media_id).map(|&i| &self.shows[i]),
        }
    }

    pub fn all(&self, kind: Kind) -> &[Value] {
        match kind {
            Kind::Movie => &self.movies,
            Kind::Show => &self.shows,
        }
    }

    pub fn status(&self, kind: Kind, media_id: i64) -> Status {
        let known = match (kind, self.find(kind, media_id)) {
            (_, None) => State::None.into(),
            (Kind::Movie, Some(movie)) => self.movie_status(movie),
            (Kind::Show, Some(show)) => self.show_status(show),
        };
        if known.state == State::None && self.pending.contains(&(kind, media_id)) {
            return State::Pending.into();
        }
        known
    }

    fn movie_status(&self, movie: &Value) -> Status {
        if movie_has_file(movie) {
            State::Available.into()
        } else if let Some(&progress) = self.movie_progress.get(&movie.int("id")) {
            downloading(progress)
        } else if !movie.flag("monitored") {
            State::None.into()
        } else if movie.flag("isAvailable") {
            State::Wanted.into()
        } else {
            State::Unreleased.into()
        }
    }

    pub fn season_status(&self, show: &Value, season: &Value) -> Status {
        let stats = &season["statistics"];
        let files = stats.int("episodeFileCount");
        // Counts aired episodes that are monitored, and those that have a file.
        let expected = stats.int("episodeCount");
        let total = stats.int("totalEpisodeCount");
        let monitored = show.flag("monitored") && season.flag("monitored");
        if total > 0 && files >= total {
            return State::Available.into();
        }
        let key = (show.int("id"), season.int("seasonNumber"));
        if let Some(&progress) = self.season_progress.get(&key) {
            return downloading(progress);
        }
        match (monitored, files) {
            (true, 0) if expected == 0 => State::Unreleased,
            (true, 0) => State::Wanted,
            (true, _) if files >= expected => State::Available,
            (false, 0) => State::None,
            _ => State::Partial,
        }
        .into()
    }

    fn show_status(&self, show: &Value) -> Status {
        let seasons: Vec<Status> = show
            .list("seasons")
            .iter()
            .filter(|s| s.int("seasonNumber") > 0)
            .map(|s| self.season_status(show, s))
            .collect();
        let has = |state| seasons.iter().any(|s| s.state == state);
        if has(State::Downloading) {
            let active: Vec<f64> = seasons.iter().filter_map(|s| s.progress).collect();
            return downloading(active.iter().sum::<f64>() / active.len() as f64);
        }
        if seasons.is_empty() {
            return if show.flag("monitored") {
                State::Unreleased.into()
            } else {
                State::None.into()
            };
        }
        // A new season that hasn't started yet doesn't make a show incomplete.
        let done = |s: &Status| matches!(s.state, State::Available | State::Unreleased);
        if has(State::Available) && seasons.iter().all(done) {
            State::Available
        } else if has(State::Available) || has(State::Partial) {
            State::Partial
        } else if has(State::Wanted) {
            State::Wanted
        } else if has(State::Unreleased) {
            State::Unreleased
        } else {
            State::None
        }
        .into()
    }

    /// What a poster in a list needs.
    pub fn card(&self, kind: Kind, item: &Value) -> Value {
        let id = media_id(kind, item);
        json!({
            "kind": kind,
            "id": id,
            "title": item.text("title"),
            "year": item.int("year"),
            "poster": poster(item),
            "status": self.status(kind, id),
        })
    }
}

/// Newer versions of Radarr leave `hasFile` out, so this looks at the other signs too.
pub fn movie_has_file(movie: &Value) -> bool {
    movie.flag("hasFile")
        || movie.int("movieFileId") > 0
        || movie["statistics"].int("movieFileCount") > 0
}

pub fn is_anime(show: &Value) -> bool {
    show.list("genres").iter().any(|g| g.as_str().is_some_and(|g| g.eq_ignore_ascii_case("anime")))
}

/// The folder that a new title goes to unless an admin picks another.
pub fn usual_folder(kind: Kind, item: &Value, service: &Service) -> String {
    if kind == Kind::Show && !service.anime_folder.is_empty() && is_anime(item) {
        return service.anime_folder.clone();
    }
    service.root_folder.clone()
}

pub fn media_id(kind: Kind, item: &Value) -> i64 {
    item.int(match kind {
        Kind::Movie => "tmdbId",
        Kind::Show => "tvdbId",
    })
}

fn image(item: &Value, cover: &str) -> String {
    item.list("images")
        .iter()
        .find(|i| i.text("coverType") == cover)
        .map(|i| i.text("remoteUrl"))
        .filter(|url| url.starts_with("http"))
        .unwrap_or("")
        .replacen("http://", "https://", 1)
}

pub fn poster(item: &Value) -> String {
    let mut url = image(item, "poster");
    if url.is_empty() {
        url = item.text("remotePoster").replacen("http://", "https://", 1);
    }
    url.replacen("/t/p/original/", "/t/p/w342/", 1)
}

pub fn backdrop(item: &Value) -> String {
    image(item, "fanart").replacen("/t/p/original/", "/t/p/w1280/", 1)
}

/// Size and what is left of it. The names are changing from `sizeleft` to `sizeLeft`.
fn sizes(entry: &Value) -> (f64, f64) {
    let left = entry.num("sizeleft").max(entry.num("sizeLeft"));
    (entry.num("size"), left)
}

fn share_done(size: f64, left: f64) -> f64 {
    if size > 0.0 {
        ((size - left) / size).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Adds up the queue per title. A season pack is listed once per episode, each time with the size of
/// the whole pack, so every download counts once.
fn progress_by<K: std::hash::Hash + Eq>(queue: &[Value], key: impl Fn(&Value) -> K) -> HashMap<K, f64> {
    let mut seen = HashSet::new();
    let mut sums: HashMap<K, (f64, f64)> = HashMap::new();
    for entry in queue {
        let sum = sums.entry(key(entry)).or_default();
        let download = entry.text("downloadId");
        if !download.is_empty() && !seen.insert((download, entry.int("seasonNumber"))) {
            continue;
        }
        let (size, left) = sizes(entry);
        sum.0 += size;
        sum.1 += left;
    }
    sums.into_iter()
        .map(|(key, (size, left))| (key, share_done(size, left)))
        .collect()
}

/// `1.02:03:04`, `02:03:04` or `02:03:04.5` in seconds.
fn seconds(span: &str) -> Option<i64> {
    let (days, clock) = match span.split_once('.') {
        Some((days, rest)) if rest.contains(':') => (days.parse().ok()?, rest),
        _ => (0, span),
    };
    let parts: Vec<&str> = clock.split(':').collect();
    let [hours, minutes, seconds] = parts[..] else {
        return None;
    };
    let whole = seconds.split('.').next()?;
    Some(
        days * 86_400
            + hours.parse::<i64>().ok()? * 3_600
            + minutes.parse::<i64>().ok()? * 60
            + whole.parse::<i64>().ok()?,
    )
}

/// One download in the list, whatever it came from.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    pub service: Kind,
    /// The queue entries that belong to it: one, or one per episode of a season pack.
    pub ids: Vec<i64>,
    pub media_id: i64,
    pub title: String,
    pub detail: String,
    pub poster: String,
    pub release: String,
    pub quality: String,
    pub client: String,
    pub size: f64,
    pub progress: f64,
    pub seconds_left: Option<i64>,
    pub stage: &'static str,
    /// Why it's stuck, if it is.
    pub problems: Vec<String>,
}

fn stage(entry: &Value) -> &'static str {
    if entry.text("trackedDownloadStatus") == "error" {
        return "problem";
    }
    match entry.text("trackedDownloadState") {
        "importBlocked" | "failed" | "failedPending" => return "problem",
        "importPending" if entry.text("trackedDownloadStatus") == "warning" => return "problem",
        "importPending" | "importing" => return "importing",
        "imported" => return "done",
        _ => {}
    }
    match entry.text("status") {
        "downloading" => "downloading",
        "paused" => "paused",
        "completed" => "importing",
        "failed" | "warning" | "downloadClientUnavailable" => "problem",
        "delay" => "delayed",
        _ => "queued",
    }
}

fn problems(entry: &Value) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut add = |text: &str| {
        if !text.is_empty() && !lines.iter().any(|l| l == text) {
            lines.push(text.to_string());
        }
    };
    add(entry.text("errorMessage"));
    if entry.text("status") == "downloadClientUnavailable" {
        add("The download client can't be reached.");
    }
    for message in entry.list("statusMessages") {
        let details = message.list("messages");
        for detail in details {
            add(detail.as_str().unwrap_or(""));
        }
        if details.is_empty() {
            add(message.text("title"));
        }
    }
    lines.truncate(4);
    lines
}

fn episode_code(season: i64, episode: i64) -> String {
    format!("S{season:02}E{episode:02}")
}

/// `S01E03 Title` for one episode, `Season 1, 8 episodes` for a pack.
fn episodes_label(entries: &[&Value]) -> String {
    let first = entries[0];
    if let [only] = entries {
        let episode = &only["episode"];
        if episode.is_null() {
            return String::new();
        }
        let code = episode_code(episode.int("seasonNumber"), episode.int("episodeNumber"));
        return format!("{code} {}", episode.text("title")).trim().to_string();
    }
    let seasons: std::collections::BTreeSet<i64> =
        entries.iter().map(|e| e.int("seasonNumber")).collect();
    let count = entries.len();
    if seasons.len() == 1 {
        format!("Season {}, {count} episodes", first.int("seasonNumber"))
    } else {
        format!("{} seasons, {count} episodes", seasons.len())
    }
}

pub fn downloads(kind: Kind, queue: &[Value]) -> Vec<Download> {
    // Grouped in a map that keeps an order, so that the list doesn't jump around.
    let mut groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for entry in queue {
        let download = entry.text("downloadId");
        let key = if download.is_empty() {
            format!("#{}", entry.int("id"))
        } else {
            download.to_string()
        };
        groups.entry(key).or_default().push(entry);
    }
    groups
        .into_values()
        .map(|entries| {
            let first = entries[0];
            let media = &first[match kind {
                Kind::Movie => "movie",
                Kind::Show => "series",
            }];
            let (size, left) = sizes(first);
            let left_text = match first.text("timeleft") {
                "" => first.text("timeLeft"),
                text => text,
            };
            let worst = entries.iter().find(|e| stage(e) == "problem");
            let shown = worst.unwrap_or(&first);
            Download {
                service: kind,
                ids: entries.iter().map(|e| e.int("id")).collect(),
                media_id: media_id(kind, media),
                title: match media.text("title") {
                    "" => first.text("title").to_string(),
                    title => title.to_string(),
                },
                detail: match kind {
                    Kind::Movie if media.int("year") > 0 => media.int("year").to_string(),
                    Kind::Movie => String::new(),
                    Kind::Show => episodes_label(&entries),
                },
                poster: poster(media),
                release: first.text("title").to_string(),
                quality: first["quality"]["quality"].text("name").to_string(),
                client: first.text("downloadClient").to_string(),
                size,
                progress: share_done(size, left),
                seconds_left: seconds(left_text),
                stage: stage(shown),
                problems: if stage(shown) == "problem" {
                    problems(shown)
                } else {
                    Vec::new()
                },
            }
        })
        .collect()
}

/// Lower case letters and digits, with single spaces. `Spider-Man: Homecoming` is `spider man homecoming`.
fn plain(title: &str) -> String {
    let spaced: String = title
        .to_lowercase()
        .replace(['\'', '’'], "")
        .replace('&', " and ")
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = spaced.split_whitespace().collect();
    match words.split_first() {
        Some((&"the" | &"a" | &"an", rest)) if !rest.is_empty() => rest.join(" "),
        _ => words.join(" "),
    }
}

/// What was typed, and for a search like `dune 2021` also the title and the year on their own.
struct Query {
    full: String,
    dated: Option<(String, i64)>,
}

impl Query {
    fn new(text: &str) -> Query {
        let dated = text.trim().rsplit_once(' ').and_then(|(title, last)| {
            let year = last.trim_matches(['(', ')']).parse().ok()?;
            (1880..=2100).contains(&year).then(|| (plain(title), year))
        });
        Query {
            full: plain(text),
            dated,
        }
    }

    /// How well a title fits what was typed. Radarr and Sonarr each sort their own results, and this
    /// makes the two lists comparable.
    fn closeness(&self, item: &Value) -> u8 {
        let title = plain(item.text("title"));
        let compare = |query: &str| {
            if title == query {
                3
            } else if title.starts_with(&format!("{query} ")) {
                2
            } else if query.split(' ').all(|word| title.split(' ').any(|w| w == word)) {
                1
            } else {
                0
            }
        };
        // "Blade Runner 2049" is a title, "Dune 1984" is a title and a year. Trying both tells them apart.
        let dated = match &self.dated {
            Some((title, year)) if item.int("year") == *year => compare(title),
            _ => 0,
        };
        dated.max(compare(&self.full))
    }
}

/// Merges the two result lists: best match first, and otherwise in the order that each came in.
pub fn merge_results<'a>(query: &str, movies: &'a [Value], shows: &'a [Value]) -> Vec<(Kind, &'a Value)> {
    let query = Query::new(query);
    let mut seen = HashSet::new();
    let mut results: Vec<(Reverse<u8>, usize, Kind, &Value)> = Vec::new();
    for (kind, items) in [(Kind::Movie, movies), (Kind::Show, shows)] {
        for (rank, item) in items.iter().enumerate() {
            let id = media_id(kind, item);
            if id > 0 && seen.insert((kind, id)) {
                results.push((Reverse(query.closeness(item)), rank, kind, item));
            }
        }
    }
    results.sort_by_key(|&(closeness, rank, kind, _)| (closeness, rank, kind == Kind::Show));
    results.into_iter().map(|(_, _, kind, item)| (kind, item)).collect()
}

/// The ratings worth showing, as a label and a value.
pub fn ratings(kind: Kind, item: &Value) -> Vec<Value> {
    let ratings = &item["ratings"];
    let mut found = Vec::new();
    let mut add = |label: &str, text: String, value: f64| {
        if value > 0.0 {
            found.push(json!({"label": label, "value": text}));
        }
    };
    match kind {
        Kind::Movie => {
            let imdb = ratings["imdb"].num("value");
            add("IMDb", format!("{imdb:.1}"), imdb);
            let tomatoes = ratings["rottenTomatoes"].num("value");
            add("Rotten Tomatoes", format!("{tomatoes:.0}%"), tomatoes);
            let tmdb = ratings["tmdb"].num("value");
            add("TMDB", format!("{tmdb:.1}"), tmdb);
        }
        Kind::Show => {
            let value = ratings.num("value");
            add("Rating", format!("{value:.1}"), value);
        }
    }
    found
}

/// A release from a manual search. Leaves out the download links, which can contain private keys.
pub fn release(item: &Value) -> Value {
    let names = |key: &str| -> Vec<&str> {
        let entries = item.list(key).iter();
        entries.map(|e| e.text("name")).filter(|n| !n.is_empty()).collect()
    };
    let rejections: Vec<&str> = item
        .list("rejections")
        .iter()
        .map(|r| r.as_str().unwrap_or_else(|| r.text("reason")))
        .filter(|r| !r.is_empty())
        .collect();
    json!({
        "guid": item.text("guid"),
        "indexerId": item.int("indexerId"),
        "indexer": item.text("indexer"),
        "title": item.text("title"),
        "quality": item["quality"]["quality"].text("name"),
        "size": item.num("size"),
        "ageHours": item.num("ageHours"),
        "torrent": item.text("protocol") == "torrent",
        "seeders": item["seeders"].as_i64(),
        "leechers": item["leechers"].as_i64(),
        "languages": names("languages"),
        "formats": names("customFormats"),
        "score": item.int("customFormatScore"),
        "fullSeason": item.flag("fullSeason"),
        "rejections": rejections,
        "allowed": item.flag("downloadAllowed"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(movies: Value, shows: Value, movie_queue: Value, show_queue: Value) -> Snapshot {
        let list = |v: Value| Arc::new(v.as_array().unwrap().clone());
        Snapshot::new(
            list(movies),
            list(shows),
            movie_queue.as_array().unwrap(),
            show_queue.as_array().unwrap(),
            HashSet::from([(Kind::Movie, 99), (Kind::Movie, 1)]),
        )
    }

    fn season(number: i64, monitored: bool, files: i64, aired: i64, total: i64) -> Value {
        json!({"seasonNumber": number, "monitored": monitored, "statistics":
            {"episodeFileCount": files, "episodeCount": aired, "totalEpisodeCount": total}})
    }

    fn show_state(monitored: bool, seasons: Vec<Value>) -> State {
        let show = json!({"id": 5, "tvdbId": 50, "monitored": monitored, "seasons": seasons});
        snapshot(json!([]), json!([show]), json!([]), json!([]))
            .status(Kind::Show, 50)
            .state
    }

    #[test]
    fn movie_states() {
        let snapshot = snapshot(
            json!([
                {"id": 1, "tmdbId": 1, "movieFileId": 7, "monitored": true},
                {"id": 2, "tmdbId": 2, "monitored": true, "isAvailable": true},
                {"id": 3, "tmdbId": 3, "monitored": true, "isAvailable": false},
                {"id": 4, "tmdbId": 4, "monitored": false},
                {"id": 5, "tmdbId": 5, "monitored": true, "isAvailable": true},
                {"id": 6, "tmdbId": 6, "statistics": {"movieFileCount": 1}},
            ]),
            json!([]),
            json!([{"id": 1, "movieId": 5, "size": 100, "sizeleft": 25, "downloadId": "A"}]),
            json!([]),
        );
        let state = |id| snapshot.status(Kind::Movie, id).state;
        assert_eq!(state(1), State::Available);
        assert_eq!(state(2), State::Wanted);
        assert_eq!(state(3), State::Unreleased);
        assert_eq!(state(4), State::None);
        assert_eq!(snapshot.status(Kind::Movie, 5), downloading(0.75));
        assert_eq!(state(6), State::Available);
        assert_eq!(state(99), State::Pending);
        assert_eq!(state(100), State::None);
    }

    #[test]
    fn show_states() {
        use State::*;
        let specials = season(0, false, 0, 0, 12);
        assert_eq!(show_state(true, vec![specials.clone(), season(1, true, 8, 8, 8)]), Available);
        // The second season is on air and everything so far is there.
        assert_eq!(show_state(true, vec![season(1, true, 8, 8, 8), season(2, true, 3, 3, 10)]), Available);
        // The second season is announced.
        assert_eq!(show_state(true, vec![season(1, true, 8, 8, 8), season(2, true, 0, 0, 10)]), Available);
        assert_eq!(show_state(true, vec![season(1, true, 8, 8, 8), season(2, false, 0, 0, 10)]), Partial);
        assert_eq!(show_state(true, vec![season(1, true, 3, 8, 8)]), Partial);
        assert_eq!(show_state(true, vec![season(1, true, 0, 8, 8)]), Wanted);
        assert_eq!(show_state(true, vec![season(1, true, 0, 0, 8)]), Unreleased);
        assert_eq!(show_state(false, vec![season(1, true, 0, 8, 8)]), None);
        assert_eq!(show_state(true, vec![specials]), Unreleased);
    }

    #[test]
    fn a_season_pack_counts_once() {
        let entry = |id: i64, episode: i64| {
            json!({"id": id, "seriesId": 5, "seasonNumber": 2, "downloadId": "PACK", "size": 1000,
                "sizeleft": 400, "timeleft": "01:02:03", "status": "downloading", "title": "Show.S02",
                "series": {"title": "Show", "tvdbId": 50}, "episode": {"seasonNumber": 2, "episodeNumber": episode}})
        };
        let queue = [entry(1, 1), entry(2, 2), entry(3, 3)];
        let progress = progress_by(&queue, |q| (q.int("seriesId"), q.int("seasonNumber")));
        assert_eq!(progress[&(5, 2)], 0.6);
        let list = downloads(Kind::Show, &queue);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].ids, [1, 2, 3]);
        assert_eq!(list[0].detail, "Season 2, 3 episodes");
        assert_eq!(list[0].seconds_left, Some(3723));
        assert_eq!(list[0].size, 1000.0);
    }

    #[test]
    fn stages_and_problems() {
        let stuck = json!({"id": 1, "status": "completed", "trackedDownloadState": "importPending",
            "trackedDownloadStatus": "warning", "title": "x",
            "statusMessages": [{"title": "file.mkv", "messages": ["Not an upgrade", "Not an upgrade"]}]});
        assert_eq!(stage(&stuck), "problem");
        assert_eq!(problems(&stuck), ["Not an upgrade"]);
        let stage_of = |value: Value| stage(&value);
        assert_eq!(stage_of(json!({"status": "completed", "trackedDownloadState": "importing"})), "importing");
        assert_eq!(stage_of(json!({"status": "downloading", "trackedDownloadState": "downloading"})), "downloading");
        assert_eq!(stage_of(json!({"status": "delay"})), "delayed");
        assert_eq!(stage_of(json!({"status": "queued"})), "queued");
    }

    #[test]
    fn time_spans() {
        assert_eq!(seconds("00:12:30"), Some(750));
        assert_eq!(seconds("1.02:00:00"), Some(93_600));
        assert_eq!(seconds("00:00:05.1234567"), Some(5));
        assert_eq!(seconds(""), None);
        assert_eq!(seconds("soon"), None);
    }

    #[test]
    fn best_matches_come_first() {
        let movies = [
            json!({"title": "Dune: Part Two", "tmdbId": 1, "year": 2024}),
            json!({"title": "Dune", "tmdbId": 2, "year": 2021}),
            json!({"title": "Dune", "tmdbId": 3, "year": 1984}),
            json!({"title": "Jodorowsky's Dune", "tmdbId": 4, "year": 2013}),
            json!({"title": "No id", "tmdbId": 0}),
        ];
        let shows = [json!({"title": "Dune: Prophecy", "tvdbId": 1, "year": 2024})];
        let order = |query: &str| -> Vec<(Kind, i64)> {
            let merged = merge_results(query, &movies, &shows);
            merged.iter().map(|(k, i)| (*k, media_id(*k, i))).collect()
        };
        use Kind::*;
        assert_eq!(order("dune"), [(Movie, 2), (Movie, 3), (Movie, 1), (Show, 1), (Movie, 4)]);
        assert_eq!(order("Dune (1984)")[0], (Movie, 3));
        let blade = [
            json!({"title": "Blade Runner", "tmdbId": 5, "year": 1982}),
            json!({"title": "Blade Runner 2049", "tmdbId": 6, "year": 2017}),
        ];
        assert_eq!(merge_results("blade runner 2049", &blade, &[])[0].1.int("tmdbId"), 6);
        assert_eq!(merge_results("blade runner 1982", &blade, &[])[0].1.int("tmdbId"), 5);
        assert_eq!(merge_results("1917", &[json!({"title": "1917", "tmdbId": 7})], &[]).len(), 1);
        assert_eq!(plain("The Office (US)"), "office us");
        assert_eq!(plain("Bob's Burgers"), "bobs burgers");
    }

    #[test]
    fn posters_are_small_and_https() {
        let item = json!({"images": [{"coverType": "poster", "remoteUrl": "http://image.tmdb.org/t/p/original/a.jpg"}]});
        assert_eq!(poster(&item), "https://image.tmdb.org/t/p/w342/a.jpg");
        assert_eq!(poster(&json!({"remotePoster": "https://x/y.jpg"})), "https://x/y.jpg");
        assert_eq!(poster(&json!({})), "");
        assert_eq!(poster(&json!({"images": [{"coverType": "poster", "remoteUrl": "javascript:x"}]})), "");
    }

    #[test]
    fn releases_hide_links() {
        let text = release(&json!({"guid": "g", "downloadUrl": "http://x?passkey=SECRET", "rejections": ["Too big"]})).to_string();
        assert!(!text.contains("SECRET"));
        assert!(text.contains("Too big"));
    }
}
