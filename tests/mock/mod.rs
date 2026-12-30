//! A pretend Radarr, Sonarr, Jellyfin and TMDB, and places to send messages to, for the tests and the demo.
//!
//! The rules follow the source of Radarr 7.1.2, Sonarr 4.0.20 and Jellyfin 12.4: which fields are in
//! which answer, what gets refused, and how monitoring a season spreads to its episodes.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use pairr::util::{DAY, Json as _, iso_day, now};
use serde_json::{Value, json};

pub const RADARR_KEY: &str = "radarr-test-key";
pub const SONARR_KEY: &str = "sonarr-test-key";
pub const TMDB_KEY: &str = "tmdb-test-key";
/// The only password that Jellyfin takes, for any of its users.
pub const JELLYFIN_PASSWORD: &str = "jellyfin-pass";

#[derive(Default)]
pub struct World {
    pub movies: Vec<Value>,
    pub series: Vec<Value>,
    pub episodes: Vec<Value>,
    pub movie_queue: Vec<Value>,
    pub show_queue: Vec<Value>,
    pub movie_history: Vec<Value>,
    pub show_history: Vec<Value>,
    pub commands: Vec<Value>,
    /// Releases that a manual search returned, with the movie or the show and season they are for. Only
    /// these can be grabbed.
    pub offered: Vec<(String, i64, i64)>,
    /// How long a manual search takes.
    pub search_time: std::time::Duration,
    /// Lists a page full of releases instead of three.
    pub many_releases: bool,
    pub movie_indexers: Vec<Value>,
    pub show_indexers: Vec<Value>,
    /// What was moved with its files: the id and the new folder.
    pub moved: Vec<(i64, String)>,
    /// How often Sonarr is still asked for the episodes of a show before it has them.
    episodes_missing: std::collections::HashMap<i64, usize>,
    pub jellyfin_sessions: usize,
    /// The newest version on GitHub.
    pub release: Option<Value>,
    /// What arrived at the message services, with the service first. Emails are there as they came.
    pub messages: Vec<(String, Value)>,
    /// How the message services answer next, instead of taking the message: a status, "Retry-After" and a body.
    pub refusals: Vec<(u16, &'static str, Value)>,
    /// Answers with an error, as if it was broken.
    pub sonarr_down: bool,
    /// Bytes per second. Downloads stand still at 0, so that tests can look at them.
    pub speed: f64,
    last_tick: Option<Instant>,
    last_id: i64,
}

#[derive(Clone)]
pub struct Mock {
    pub world: Arc<Mutex<World>>,
    pub address: SocketAddr,
    pub mail_port: u16,
}

type Shared = State<Arc<Mutex<World>>>;

impl Mock {
    pub async fn start(address: &str) -> Mock {
        let world = World { movie_indexers: indexers(&["Nyaa", "TorrentLeech", "Usenet Crawler"]), show_indexers: indexers(&["TorrentLeech", "Nyaa"]), ..World::default() };
        let world = Arc::new(Mutex::new(world));
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = router(world.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mail = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mail_port = mail.local_addr().unwrap().port();
        tokio::spawn(mail_server(mail, world.clone()));
        Mock { world, address, mail_port }
    }

    pub fn url(&self, service: &str) -> String {
        format!("http://{}/{service}", self.address)
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }
}

pub const MOVIE_FOLDERS: [&str; 2] = ["/media/movies", "/media/kids"];
pub const SHOW_FOLDERS: [&str; 2] = ["/media/tv", "/media/anime"];

/// As Prowlarr adds them.
pub fn indexers(names: &[&str]) -> Vec<Value> {
    names.iter().enumerate().map(|(index, name)| {
        let torrent = !name.contains("Usenet");
        let mut fields = vec![json!({"order": 0, "name": "baseUrl", "value": "http://prowlarr/1/"}), json!({"order": 1, "name": "apiKey", "value": "********", "privacy": "apiKey"})];
        if torrent {
            fields.push(json!({"order": 2, "name": "minimumSeeders", "value": 1}));
        }
        json!({"id": index + 1, "name": format!("{name} (Prowlarr)"), "protocol": if torrent { "torrent" } else { "usenet" }, "priority": 25,
            "enableRss": true, "enableAutomaticSearch": true, "enableInteractiveSearch": true, "supportsRss": true, "supportsSearch": true, "fields": fields})
    }).collect()
}

/// The token of every message service, and the password of the mail server, where the user is "pairr".
pub const MESSAGE_SECRET: &str = "message-secret";

fn take(State(world): Shared, service: &str, body: Value, answer: Value) -> Response {
    let mut world = world.lock().unwrap();
    // Refused messages are kept too, so that tests see each attempt.
    world.messages.push((service.into(), body));
    if world.refusals.is_empty() {
        return Json(answer).into_response();
    }
    let (status, wait, body) = world.refusals.remove(0);
    let mut response = (StatusCode::from_u16(status).unwrap(), Json(body)).into_response();
    if !wait.is_empty() {
        response.headers_mut().insert("retry-after", wait.parse().unwrap());
    }
    response
}

/// Speaks just enough SMTP to take a message.
async fn mail_server(listener: tokio::net::TcpListener, world: Arc<Mutex<World>>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    // "\0pairr\0message-secret" in base64.
    const LOGIN: &str = "AUTH PLAIN AHBhaXJyAG1lc3NhZ2Utc2VjcmV0";
    while let Ok((stream, _)) = listener.accept().await {
        let world = world.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            let (mut signed_in, mut letter) = (false, None::<String>);
            write.write_all(b"220 mail ESMTP\r\n").await.unwrap();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(text) = &mut letter {
                    if line != "." {
                        *text += &format!("{line}\n");
                        continue;
                    }
                    world.lock().unwrap().messages.push(("email".into(), json!(letter.take())));
                    write.write_all(b"250 2.0.0 Taken\r\n").await.unwrap();
                    continue;
                }
                let answer = match line.split([' ', ':']).next().unwrap_or("") {
                    "EHLO" => "250-mail\r\n250-AUTH PLAIN\r\n250 8BITMIME",
                    "AUTH" if line == LOGIN => {
                        signed_in = true;
                        "235 2.7.0 Welcome"
                    }
                    "AUTH" => "535 5.7.8 Username and password not accepted",
                    "MAIL" | "RCPT" if !signed_in => "530 5.7.0 Sign in first",
                    "RCPT" if line.contains("nobody@") => "550 5.1.1 No such user here",
                    "MAIL" | "RCPT" | "RSET" | "NOOP" => "250 2.1.0 Fine",
                    "DATA" => {
                        letter = Some(String::new());
                        "354 Go ahead"
                    }
                    "QUIT" => "221 2.0.0 Bye",
                    _ => "502 5.5.1 What?",
                };
                if write.write_all(format!("{answer}\r\n").as_bytes()).await.is_err() {
                    return;
                }
            }
        });
    }
}

fn update_indexer(list: &mut [Value], id: i64, query: &str, body: Value) -> Response {
    // Without this, the real ones test the indexer first.
    assert_eq!(query, "forceSave=true");
    assert_eq!(body.list("fields")[1]["value"], "********", "the key stays hidden and unchanged");
    *list.iter_mut().find(|i| i.int("id") == id).unwrap() = body;
    (StatusCode::ACCEPTED, Json(json!(id))).into_response()
}

fn folders(paths: &[&str]) -> Json<Value> {
    Json(paths.iter().enumerate().map(|(i, path)| json!({"id": i + 1, "path": path, "accessible": true, "freeSpace": 812_000_000_000i64 / (i as i64 * 8 + 1)})).collect())
}

fn router(world: Arc<Mutex<World>>) -> Router {
    let radarr = Router::new()
        .route("/system/status", get(|| async { Json(json!({"appName": "Radarr", "version": "7.1.2.11103"})) }))
        .route("/qualityprofile", get(profiles))
        .route("/rootfolder", get(|| async { folders(&MOVIE_FOLDERS) }))
        .route("/indexer", get(|State(world): Shared| async move { Json(world.lock().unwrap().movie_indexers.clone()) }))
        .route("/indexer/{id}", put(|State(world): Shared, Path(id): Path<i64>, uri: axum::http::Uri, Json(body): Json<Value>| async move {
            update_indexer(&mut world.lock().unwrap().movie_indexers, id, uri.query().unwrap_or(""), body)
        }))
        .route("/movie/editor", put(edit_movies))
        .route("/movie", get(movies).post(add_movie))
        .route("/movie/lookup", get(movie_lookup))
        .route("/movie/lookup/tmdb", get(movie_by_tmdb))
        .route("/movie/{id}", get(one_movie).put(update_movie).delete(delete_movie))
        .route("/importlist/movie", get(discover))
        .route("/command", post(movie_command))
        .route("/queue", get(movie_queue))
        .route("/queue/{id}", axum::routing::delete(remove_movie_download))
        .route("/history", get(movie_history))
        .route("/calendar", get(movie_calendar))
        .route("/release", get(movie_releases).post(grab_movie))
        .layer(middleware::from_fn(|r: Request, n: Next| need_key(RADARR_KEY, r, n)));
    let sonarr = Router::new()
        .route("/system/status", get(|| async { Json(json!({"appName": "Sonarr", "version": "4.0.20.3014"})) }))
        .route("/qualityprofile", get(profiles))
        .route("/rootfolder", get(|| async { folders(&SHOW_FOLDERS) }))
        .route("/indexer", get(|State(world): Shared| async move { Json(world.lock().unwrap().show_indexers.clone()) }))
        .route("/indexer/{id}", put(|State(world): Shared, Path(id): Path<i64>, uri: axum::http::Uri, Json(body): Json<Value>| async move {
            update_indexer(&mut world.lock().unwrap().show_indexers, id, uri.query().unwrap_or(""), body)
        }))
        .route("/series/editor", put(edit_series))
        .route("/series", get(series).post(add_series))
        .route("/series/lookup", get(series_lookup))
        .route("/series/{id}", get(one_series).put(update_series).delete(delete_series))
        .route("/episode", get(episodes))
        .route("/episode/monitor", put(monitor_episodes))
        .route("/command", post(show_command))
        .route("/queue", get(show_queue))
        .route("/queue/{id}", axum::routing::delete(remove_show_download))
        .route("/history", get(show_history))
        .route("/calendar", get(show_calendar))
        .route("/release", get(show_releases).post(grab_show))
        .layer(middleware::from_fn_with_state(world.clone(), sonarr_health))
        .layer(middleware::from_fn(|r: Request, n: Next| need_key(SONARR_KEY, r, n)));
    let jellyfin = Router::new()
        .route("/System/Info/Public", get(|| async { Json(json!({"Id": "server", "ServerName": "Home", "Version": "12.4.0"})) }))
        .route("/Users/AuthenticateByName", post(jellyfin_login))
        .route("/Sessions/Logout", post(jellyfin_logout));
    let tmdb = Router::new()
        .route("/configuration", get(|| async { Json(json!({})) }))
        .route("/trending/tv/week", get(trending_shows))
        .layer(middleware::from_fn(need_tmdb_key));
    Router::new()
        .nest("/radarr/api/v3", radarr)
        .nest("/sonarr/api/v3", sonarr)
        .nest("/jellyfin", jellyfin)
        .nest("/tmdb", tmdb)
        .route("/github", get(|State(world): Shared| async move {
            match &world.lock().unwrap().release {
                Some(release) => Json(release.clone()).into_response(),
                None => (StatusCode::NOT_FOUND, Json(json!({"message": "Not Found"}))).into_response(),
            }
        }))
        .route("/discord/api/webhooks/1/{token}", post(|s: Shared, uri: axum::http::Uri, Path(token): Path<String>, body: Json<Value>| async move {
            if token != MESSAGE_SECRET {
                return (StatusCode::NOT_FOUND, Json(json!({"message": "Unknown Webhook", "code": 10015}))).into_response();
            }
            assert_eq!(uri.query(), Some("wait=true"));
            let embed = &body["embeds"][0];
            assert!((1..=256).contains(&embed.text("title").chars().count()));
            assert!([&embed["url"], &embed["thumbnail"]["url"]].iter().all(|url| url.is_null() || url.as_str().unwrap().starts_with("http")));
            take(s, "discord", body.0, json!({"id": "1"}))
        }))
        .route("/slack/services/T0/B0/{token}", post(|s: Shared, Path(token): Path<String>, body: Json<Value>| async move {
            if token != MESSAGE_SECRET {
                return (StatusCode::NOT_FOUND, "no_team").into_response();
            }
            assert!(!body.text("text").is_empty());
            take(s, "slack", body.0, json!("ok"))
        }))
        .route("/telegram/{bot}/sendMessage", post(|s: Shared, Path(bot): Path<String>, body: Json<Value>| async move {
            if bot != format!("bot1:{MESSAGE_SECRET}") {
                return (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "error_code": 401, "description": "Unauthorized"}))).into_response();
            }
            assert!(!body.text("chat_id").is_empty() && !body.text("text").is_empty());
            take(s, "telegram", body.0, json!({"ok": true}))
        }))
        .route("/ntfy", post(|s: Shared, headers: HeaderMap, body: Json<Value>| async move {
            if headers.get("authorization").is_none_or(|v| v != &format!("Bearer {MESSAGE_SECRET}")) {
                return (StatusCode::FORBIDDEN, Json(json!({"code": 40301, "http": 403, "error": "forbidden"}))).into_response();
            }
            assert!(!body.text("topic").is_empty() && body["tags"].is_array());
            take(s, "ntfy", body.0, json!({"id": "1", "event": "message"}))
        }))
        .route("/pushover/1/messages.json", post(|s: Shared, body: Json<Value>| async move {
            if body.text("token") != MESSAGE_SECRET {
                return (StatusCode::BAD_REQUEST, Json(json!({"token": "invalid", "errors": ["application token is invalid"], "status": 0}))).into_response();
            }
            assert!(!body.text("user").is_empty() && !body.text("message").is_empty());
            take(s, "pushover", body.0, json!({"status": 1}))
        }))
        .route("/gotify/message", post(|s: Shared, headers: HeaderMap, body: Json<Value>| async move {
            if headers.get("x-gotify-key").is_none_or(|v| v != MESSAGE_SECRET) {
                return (StatusCode::UNAUTHORIZED, Json(json!({"error": "Unauthorized", "errorCode": 401, "errorDescription": "you need to provide a valid access token"}))).into_response();
            }
            take(s, "gotify", body.0, json!({"id": 1}))
        }))
        .route("/hook/", post(|s: Shared, headers: HeaderMap, mut body: Json<Value>| async move {
            body["authorization"] = json!(headers.get("authorization").and_then(|v| v.to_str().ok()));
            take(s, "webhook", body.0, json!({}))
        }))
        // Radarr and Sonarr answer unknown addresses with their web page.
        .fallback(|| async { axum::response::Html("<html>the web interface</html>") })
        .with_state(world)
}

async fn need_key(key: &'static str, request: Request, next: Next) -> Response {
    if request.headers().get("x-api-key").is_some_and(|k| k == key) {
        return next.run(request).await;
    }
    StatusCode::UNAUTHORIZED.into_response()
}

async fn need_tmdb_key(request: Request, next: Next) -> Response {
    if request.uri().query().is_some_and(|q| q.contains(TMDB_KEY)) {
        return next.run(request).await;
    }
    StatusCode::UNAUTHORIZED.into_response()
}

async fn sonarr_health(State(world): Shared, request: Request, next: Next) -> Response {
    if world.lock().unwrap().sonarr_down {
        return problem(StatusCode::INTERNAL_SERVER_ERROR, "database is locked");
    }
    next.run(request).await
}

fn problem(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"message": message, "description": "stack trace"}))).into_response()
}

fn invalid(field: &str, message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!([{"propertyName": field, "errorMessage": message, "severity": "error"}]))).into_response()
}

#[derive(serde::Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Params {
    term: String,
    tmdb_id: Option<i64>,
    tvdb_id: Option<i64>,
    movie_id: i64,
    series_id: i64,
    season_number: Option<i64>,
    blocklist: bool,
    skip_redownload: bool,
    event_type: i64,
    include_movie: bool,
    include_series: bool,
    include_episode: bool,
    delete_files: bool,
}

async fn profiles() -> Json<Value> {
    Json(json!([{"id": 1, "name": "Any"}, {"id": 4, "name": "HD-1080p"}, {"id": 5, "name": "Ultra-HD"}]))
}

fn page(mut records: Vec<Value>, hide: &[&str]) -> Json<Value> {
    for record in &mut records {
        for key in hide {
            record.as_object_mut().unwrap().remove(*key);
        }
    }
    Json(json!({"page": 1, "pageSize": 500, "totalRecords": records.len(), "records": records}))
}

impl World {
    pub fn id(&mut self) -> i64 {
        self.last_id += 1;
        self.last_id
    }

    pub fn movie(&self, tmdb: i64) -> &Value {
        self.movies.iter().find(|m| m.int("tmdbId") == tmdb).expect("movie isn't in Radarr")
    }

    pub fn show(&self, tvdb: i64) -> Value {
        let show = self.series.iter().find(|s| s.int("tvdbId") == tvdb).expect("show isn't in Sonarr");
        self.with_statistics(show)
    }

    pub fn command_names(&self) -> Vec<&str> {
        self.commands.iter().map(|c| c.text("name")).collect()
    }

    /// Puts a movie into Radarr. With a file, it counts as downloaded.
    pub fn have_movie(&mut self, tmdb: i64, has_file: bool, monitored: bool) -> i64 {
        let mut movie = catalogue_movie(tmdb).expect("not in the catalogue");
        let id = self.id();
        let path = format!("/media/movies/{}", movie.text("title"));
        let available = movie.text("status") == "released";
        merge(&mut movie, json!({"id": id, "monitored": monitored, "qualityProfileId": 4, "rootFolderPath": "/media/movies",
            "path": path, "isAvailable": available,
            "added": iso_day(now() - id * DAY), "movieFileId": 0, "statistics": {"movieFileCount": 0, "sizeOnDisk": 0}}));
        self.movies.push(movie);
        if has_file {
            self.import_movie(id, now() - id * DAY);
        }
        id
    }

    fn import_movie(&mut self, id: i64, date: i64) {
        let Some(movie) = self.movies.iter_mut().find(|m| m.int("id") == id) else { return };
        merge(movie, json!({"movieFileId": id + 5000, "statistics": {"movieFileCount": 1, "sizeOnDisk": 9_800_000_000i64},
            "movieFile": {"quality": {"quality": {"name": "Bluray-1080p"}}}}));
        self.movie_history.push(json!({"id": id, "movieId": id, "eventType": "downloadFolderImported", "date": iso_day(date), "movie": movie.clone()}));
    }

    /// Puts a show into Sonarr with these seasons on, and these seasons downloaded.
    pub fn have_show(&mut self, tvdb: i64, on: &[i64], downloaded: &[i64]) -> i64 {
        let mut show = catalogue_show(tvdb).expect("not in the catalogue");
        for season in show["seasons"].as_array_mut().unwrap() {
            season["monitored"] = json!(on.contains(&season.int("seasonNumber")));
        }
        merge(&mut show, json!({"monitored": true, "qualityProfileId": 4, "rootFolderPath": "/media/tv"}));
        let id = self.insert_show(show);
        for episode in self.episodes.iter_mut().filter(|e| e.int("seriesId") == id) {
            let aired = episode.text("airDateUtc") <= iso_day(now()).as_str();
            if aired && downloaded.contains(&episode.int("seasonNumber")) {
                episode["hasFile"] = json!(true);
            }
        }
        if !downloaded.is_empty() {
            let series = self.series.last().unwrap().clone();
            self.show_history.push(json!({"id": id, "seriesId": id, "eventType": "downloadFolderImported",
                "date": iso_day(now() - id * DAY), "series": series, "episode": {}}));
        }
        id
    }

    fn insert_show(&mut self, mut show: Value) -> i64 {
        let id = self.id();
        let path = format!("{}/{}", show.text("rootFolderPath"), show.text("title"));
        merge(&mut show, json!({"id": id, "path": path, "added": iso_day(now() - id * DAY)}));
        for season in show.list("seasons").to_vec() {
            let number = season.int("seasonNumber");
            for episode in 1..=season.int("mockEpisodes") {
                let episode_id = self.id();
                let ended = show.text("status") == "ended";
                let latest = show.list("seasons").iter().all(|s| s.int("seasonNumber") <= number);
                // The latest season of a running show is half way through.
                let airs = if !ended && latest { now() + (episode - 4) * 7 * DAY } else { 1_400_000_000 + number * 365 * DAY + episode * 7 * DAY };
                self.episodes.push(json!({"id": episode_id, "seriesId": id, "seasonNumber": number, "episodeNumber": episode,
                    "title": format!("Chapter {episode}"), "airDateUtc": iso_day(airs), "hasFile": false,
                    // New episodes take this from their season.
                    "monitored": season.flag("monitored")}));
            }
        }
        self.series.push(show);
        id
    }

    fn with_statistics(&self, show: &Value) -> Value {
        let mut show = show.clone();
        let id = show.int("id");
        let today = iso_day(now());
        let count = |season: Option<i64>, test: &dyn Fn(&Value) -> bool| {
            let mine = self.episodes.iter().filter(|e| e.int("seriesId") == id);
            mine.filter(|e| season.is_none_or(|s| e.int("seasonNumber") == s) && test(e)).count()
        };
        let statistics = |season: Option<i64>| {
            let files = count(season, &|e| e.flag("hasFile"));
            json!({
                "episodeFileCount": files,
                "episodeCount": count(season, &|e| e.flag("hasFile") || (e.flag("monitored") && e.text("airDateUtc") <= today.as_str())),
                "totalEpisodeCount": count(season, &|_| true),
                "sizeOnDisk": files as i64 * 2_100_000_000,
            })
        };
        show["statistics"] = statistics(None);
        for season in show["seasons"].as_array_mut().unwrap() {
            season["statistics"] = statistics(Some(season.int("seasonNumber")));
            season.as_object_mut().unwrap().remove("mockEpisodes");
        }
        show
    }

    pub fn download_movie(&mut self, id: i64, title: &str) {
        let Some(movie) = self.movies.iter().find(|m| m.int("id") == id).cloned() else { return };
        let queue_id = self.id();
        self.movie_queue.push(json!({"id": queue_id, "movieId": id, "movie": movie, "title": title, "downloadId": format!("M{queue_id}"),
            "size": 8_400_000_000i64, "sizeleft": 6_300_000_000i64, "timeleft": "00:14:20", "status": "downloading",
            "trackedDownloadState": "downloading", "trackedDownloadStatus": "ok", "statusMessages": [],
            "quality": {"quality": {"name": "Bluray-1080p"}}, "downloadClient": "qBittorrent", "protocol": "torrent", "indexer": "Indexer A"}));
    }

    /// A season pack: one download, listed once per episode.
    pub fn download_season(&mut self, id: i64, season: i64) {
        let Some(series) = self.series.iter().find(|s| s.int("id") == id).cloned() else { return };
        let today = iso_day(now());
        let mine = self.episodes.iter().filter(|e| e.int("seriesId") == id && e.int("seasonNumber") == season);
        let missing: Vec<Value> = mine.filter(|e| !e.flag("hasFile") && e.text("airDateUtc") <= today.as_str()).cloned().collect();
        let download = format!("S{id}-{season}");
        for episode in missing {
            let queue_id = self.id();
            self.show_queue.push(json!({"id": queue_id, "seriesId": id, "episodeId": episode["id"], "seasonNumber": season,
                "series": series, "episode": episode, "title": format!("{}.S{season:02}.1080p.WEB-DL", series.text("title").replace(' ', ".")),
                "downloadId": download, "size": 21_000_000_000i64, "sizeleft": 12_600_000_000i64, "timeleft": "01:05:00", "status": "downloading",
                "trackedDownloadState": "downloading", "trackedDownloadStatus": "ok", "statusMessages": [],
                "quality": {"quality": {"name": "WEBDL-1080p"}}, "downloadClient": "SABnzbd", "protocol": "usenet", "indexer": "Indexer B"}));
        }
    }

    /// Only finds something for monitored episodes, like the real search.
    fn search_season(&mut self, id: i64, season: i64) {
        let on = |e: &&Value| e.int("seriesId") == id && e.int("seasonNumber") == season && e.flag("monitored") && !e.flag("hasFile");
        if self.episodes.iter().any(|e| on(&e)) {
            self.download_season(id, season);
        }
    }

    fn tick(&mut self) {
        let elapsed = self.last_tick.replace(Instant::now()).map_or(0.0, |t| t.elapsed().as_secs_f64());
        if self.speed == 0.0 {
            return;
        }
        let step = elapsed * self.speed;
        for entry in self.movie_queue.iter_mut().chain(&mut self.show_queue) {
            if entry.text("status") == "downloading" {
                let left = (entry.num("sizeleft") - step).max(0.0);
                let seconds = (left / self.speed) as i64;
                entry["sizeleft"] = json!(left);
                entry["timeleft"] = json!(format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60));
            }
        }
        self.finish(|entry| entry.num("sizeleft") == 0.0);
    }

    /// Imports the downloads that match, as Radarr and Sonarr do when a download is complete.
    pub fn finish(&mut self, done: impl Fn(&Value) -> bool) {
        let (finished, rest) = std::mem::take(&mut self.movie_queue).into_iter().partition(&done);
        self.movie_queue = rest;
        for entry in finished {
            self.import_movie(entry.int("movieId"), now());
        }
        let (finished, rest) = std::mem::take(&mut self.show_queue).into_iter().partition(&done);
        self.show_queue = rest;
        for entry in finished {
            for episode in self.episodes.iter_mut().filter(|e| e["id"] == entry["episodeId"]) {
                episode["hasFile"] = json!(true);
            }
            self.show_history.push(json!({"id": entry["id"], "seriesId": entry["seriesId"], "eventType": "downloadFolderImported",
                "date": iso_day(now()), "series": entry["series"], "episode": entry["episode"]}));
        }
    }
}

fn merge(target: &mut Value, extra: Value) {
    for (key, value) in extra.as_object().unwrap() {
        target[key] = value.clone();
    }
}

// ---------------------------------------------------------------- Radarr

async fn movies(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let world = world.lock().unwrap();
    let list = world.movies.iter().filter(|m| params.tmdb_id.is_none_or(|id| m.int("tmdbId") == id));
    Json(list.cloned().collect())
}

async fn one_movie(State(world): Shared, Path(id): Path<i64>) -> Response {
    match world.lock().unwrap().movies.iter().find(|m| m.int("id") == id) {
        Some(movie) => Json(movie.clone()).into_response(),
        None => problem(StatusCode::NOT_FOUND, "NotFound"),
    }
}

async fn movie_lookup(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let world = world.lock().unwrap();
    let found = catalogue_movies().into_iter().filter(|m| matches(m, &params.term));
    // Known movies come with their id, but without statistics.
    Json(found.map(|mut m| {
        if let Some(known) = world.movies.iter().find(|k| k["tmdbId"] == m["tmdbId"]) {
            merge(&mut m, json!({"id": known["id"], "monitored": known["monitored"], "movieFileId": known["movieFileId"]}));
        }
        m
    }).collect())
}

async fn movie_by_tmdb(Query(params): Query<Params>) -> Response {
    match catalogue_movie(params.tmdb_id.unwrap_or(0)) {
        Some(movie) => Json(movie).into_response(),
        None => problem(StatusCode::NOT_FOUND, "Movie not found"),
    }
}

async fn add_movie(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let tmdb = body.int("tmdbId");
    if world.movies.iter().any(|m| m.int("tmdbId") == tmdb) {
        return invalid("TmdbId", "This movie has already been added");
    }
    if !MOVIE_FOLDERS.contains(&body.text("rootFolderPath")) {
        return invalid("RootFolderPath", "Root folder does not exist");
    }
    if ![1, 4, 5].contains(&body.int("qualityProfileId")) {
        return invalid("QualityProfileId", "Quality Profile does not exist");
    }
    let id = world.have_movie(tmdb, false, body.flag("monitored"));
    let movie = world.movies.last_mut().unwrap();
    merge(movie, json!({"qualityProfileId": body["qualityProfileId"], "minimumAvailability": body["minimumAvailability"], "added": iso_day(now()),
        "rootFolderPath": body["rootFolderPath"], "path": format!("{}/{}", body.text("rootFolderPath"), body.text("title"))}));
    let movie = movie.clone();
    if body["addOptions"].flag("searchForMovie") && movie.flag("isAvailable") {
        world.download_movie(id, &format!("{}.1080p.BluRay.x264", movie.text("title").replace(' ', ".")));
    }
    (StatusCode::CREATED, Json(movie)).into_response()
}

async fn update_movie(State(world): Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let movie = world.movies.iter_mut().find(|m| m.int("id") == id).unwrap();
    movie["monitored"] = body["monitored"].clone();
    (StatusCode::ACCEPTED, Json(movie.clone())).into_response()
}

/// Changes several titles at once. Without a folder in the body, they stay where they are.
fn edit(list: &mut [Value], ids: &[Value], body: &Value, folders: &[&str], moved: &mut Vec<(i64, String)>) -> Response {
    let folder = body.text("rootFolderPath");
    if !folder.is_empty() && !folders.contains(&folder) {
        return invalid("RootFolderPath", "Root folder does not exist");
    }
    for item in list.iter_mut().filter(|i| ids.contains(&i["id"])) {
        if body.int("qualityProfileId") > 0 {
            item["qualityProfileId"] = body["qualityProfileId"].clone();
        }
        if !folder.is_empty() {
            let path = format!("{folder}/{}", item.text("title"));
            merge(item, json!({"rootFolderPath": folder, "path": path}));
            if body.flag("moveFiles") {
                moved.push((item.int("id"), folder.to_string()));
            }
        }
    }
    (StatusCode::ACCEPTED, Json(json!([]))).into_response()
}

async fn edit_movies(State(world): Shared, Json(body): Json<Value>) -> Response {
    let World { movies, moved, .. } = &mut *world.lock().unwrap();
    edit(movies, body.list("movieIds"), &body, &MOVIE_FOLDERS, moved)
}

async fn edit_series(State(world): Shared, Json(body): Json<Value>) -> Response {
    let World { series, moved, .. } = &mut *world.lock().unwrap();
    edit(series, body.list("seriesIds"), &body, &SHOW_FOLDERS, moved)
}

async fn delete_movie(State(world): Shared, Path(id): Path<i64>, Query(params): Query<Params>) -> Json<Value> {
    assert!(!params.delete_files);
    world.lock().unwrap().movies.retain(|m| m.int("id") != id);
    Json(json!({}))
}

async fn movie_command(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    if body.text("name") == "MoviesSearch" {
        for id in body.list("movieIds") {
            world.download_movie(id.as_i64().unwrap(), "Found.By.Search.1080p");
        }
    }
    world.commands.push(body.clone());
    (StatusCode::CREATED, Json(body)).into_response()
}

async fn movie_queue(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let mut world = world.lock().unwrap();
    world.tick();
    page(world.movie_queue.clone(), if params.include_movie { &[] } else { &["movie"] })
}

async fn remove_movie_download(State(world): Shared, Path(id): Path<i64>, Query(params): Query<Params>) -> Response {
    let mut world = world.lock().unwrap();
    let Some(entry) = world.movie_queue.iter().find(|q| q.int("id") == id).cloned() else {
        return problem(StatusCode::NOT_FOUND, "NotFound");
    };
    world.movie_queue.retain(|q| q["downloadId"] != entry["downloadId"]);
    if params.blocklist && !params.skip_redownload {
        world.download_movie(entry.int("movieId"), "Another.Release.1080p");
    }
    Json(json!({})).into_response()
}

async fn movie_history(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    assert_eq!(params.event_type, 3);
    let mut list = world.lock().unwrap().movie_history.clone();
    list.sort_by(|a, b| b.text("date").cmp(a.text("date")));
    page(list, if params.include_movie { &[] } else { &["movie"] })
}

async fn movie_calendar(State(world): Shared) -> Json<Value> {
    let world = world.lock().unwrap();
    Json(world.movies.iter().filter(|m| m.flag("monitored") && !m.flag("isAvailable")).cloned().collect())
}

async fn discover(State(world): Shared) -> Json<Value> {
    let world = world.lock().unwrap();
    let mut list = catalogue_movies();
    for (index, movie) in list.iter_mut().enumerate() {
        let known = world.movies.iter().any(|m| m["tmdbId"] == movie["tmdbId"]);
        merge(movie, json!({"isTrending": index % 2 == 0, "isPopular": index % 3 != 0, "isRecommendation": index % 4 == 1, "isExisting": known, "isExcluded": false}));
    }
    Json(json!(list))
}

fn releases(world: &mut World, name: &str, prefix: &str, target: (i64, i64), sizes: [i64; 3]) -> Json<Value> {
    let name = name.replace(' ', ".");
    let make = |guid: &str, quality: &str, size: i64, seeders: Option<i64>, rejections: Value| {
        json!({"guid": format!("{prefix}{guid}"), "indexerId": 3, "indexer": "Indexer A", "title": format!("{name}.{quality}.x264-GROUP"), "quality": {"quality": {"name": quality}},
            "size": size, "ageHours": 312.4, "protocol": if seeders.is_some() { "torrent" } else { "usenet" }, "seeders": seeders, "leechers": seeders.map(|s| s / 9),
            "fullSeason": target.1 > 0 && !guid.ends_with('5'), "languages": [{"id": 1, "name": "English"}], "customFormats": [{"id": 1, "name": "HDR"}], "customFormatScore": 25,
            "rejected": rejections != json!([]), "rejections": rejections, "downloadAllowed": true, "downloadUrl": "http://indexer/get?passkey=PRIVATE"})
    };
    let mut list = vec![
        make("rel-1", "Bluray-1080p", sizes[0], Some(412), json!([])),
        make("rel-2", "WEBDL-1080p", sizes[1], None, json!([])),
        make("rel-3", "Bluray-2160p", sizes[2], Some(38), json!(["Bluray-2160p is not wanted in profile"])),
    ];
    if world.many_releases {
        for number in 4..26 {
            let quality = ["WEBRip-1080p", "Bluray-720p", "HDTV-720p", "WEBDL-1080p"][number % 4];
            let why = if number % 3 == 0 { json!(["Not an upgrade for existing file", "Seeders below the minimum of 5"]) } else { json!([]) };
            let mut release = make(&format!("rel-{number}"), quality, sizes[1] / number as i64 * 5, Some((number as i64 * 37) % 211), why);
            // The same id everywhere keeps grabbing simple. Only the name differs.
            release["indexer"] = json!(["Nyaa", "TorrentLeech", "Indexer A"][number / 2 % 3]);
            release["ageHours"] = json!(number * number * 9);
            list.push(release);
        }
        list.sort_by_key(|r| r.list("rejections").len());
    }
    world.offered.extend(list.iter().map(|r| (r.text("guid").to_string(), target.0, target.1)));
    Json(json!(list))
}

async fn movie_releases(State(world): Shared, Query(params): Query<Params>) -> Response {
    let wait = world.lock().unwrap().search_time;
    tokio::time::sleep(wait).await;
    let mut world = world.lock().unwrap();
    let Some(title) = world.movies.iter().find(|m| m.int("id") == params.movie_id).map(|m| m.text("title").to_string()) else {
        return problem(StatusCode::INTERNAL_SERVER_ERROR, "Movie with ID 0 does not exist");
    };
    world.commands.push(json!({"name": "release", "movieId": params.movie_id}));
    releases(&mut world, &title, "", (params.movie_id, 0), [9_800_000_000, 6_100_000_000, 58_000_000_000]).into_response()
}

async fn grab_movie(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let offered = world.offered.iter().rev().find(|(guid, ..)| guid == body.text("guid"));
    let Some(id) = offered.map(|o| o.1).filter(|_| body.int("indexerId") == 3) else {
        return problem(StatusCode::NOT_FOUND, "Couldn't find requested release in cache, try searching again");
    };
    world.download_movie(id, body.text("guid"));
    Json(body).into_response()
}

// ---------------------------------------------------------------- Sonarr

async fn series(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let world = world.lock().unwrap();
    let list = world.series.iter().filter(|s| params.tvdb_id.is_none_or(|id| s.int("tvdbId") == id));
    Json(list.map(|s| world.with_statistics(s)).collect())
}

async fn one_series(State(world): Shared, Path(id): Path<i64>) -> Response {
    let world = world.lock().unwrap();
    match world.series.iter().find(|s| s.int("id") == id) {
        Some(show) => Json(world.with_statistics(show)).into_response(),
        None => problem(StatusCode::NOT_FOUND, "NotFound"),
    }
}

async fn series_lookup(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let world = world.lock().unwrap();
    let by_id = |prefix: &str, key: &str| -> Option<Vec<Value>> {
        let id: i64 = params.term.strip_prefix(prefix)?.parse().ok()?;
        Some(catalogue_shows().into_iter().filter(|s| s.int(key) == id).collect())
    };
    let found = by_id("tvdb:", "tvdbId")
        .or_else(|| by_id("tmdb:", "tmdbId"))
        .unwrap_or_else(|| catalogue_shows().into_iter().filter(|s| matches(s, &params.term)).collect());
    Json(found.into_iter().map(|mut show| {
        for season in show["seasons"].as_array_mut().unwrap() {
            season.as_object_mut().unwrap().remove("mockEpisodes");
        }
        // The lookup returns shows from the library as they are, but with empty statistics.
        if let Some(known) = world.series.iter().find(|k| k["tvdbId"] == show["tvdbId"]) {
            merge(&mut show, json!({"id": known["id"], "monitored": known["monitored"], "seasons": known["seasons"]}));
        }
        show["statistics"] = json!({"seasonCount": 0, "episodeFileCount": 0, "episodeCount": 0, "totalEpisodeCount": 0, "sizeOnDisk": 0});
        show
    }).collect())
}

async fn add_series(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let tvdb = body.int("tvdbId");
    if world.series.iter().any(|s| s.int("tvdbId") == tvdb) {
        return invalid("TvdbId", "This series has already been added");
    }
    if !SHOW_FOLDERS.contains(&body.text("rootFolderPath")) {
        return invalid("RootFolderPath", "Root folder does not exist");
    }
    if ![1, 4, 5].contains(&body.int("qualityProfileId")) {
        return invalid("QualityProfileId", "Quality Profile does not exist");
    }
    let mut show = body.clone();
    let numbers = catalogue_show(tvdb).unwrap();
    for (season, known) in show["seasons"].as_array_mut().unwrap().iter_mut().zip(numbers.list("seasons")) {
        season["mockEpisodes"] = known["mockEpisodes"].clone();
    }
    let id = world.insert_show(show);
    world.episodes_missing.insert(id, 2);
    if body["addOptions"].flag("searchForMissingEpisodes") {
        for season in body.list("seasons").iter().filter(|s| s.flag("monitored")) {
            world.search_season(id, season.int("seasonNumber"));
        }
    }
    let show = world.show(tvdb);
    (StatusCode::CREATED, Json(show)).into_response()
}

async fn update_series(State(world): Shared, Path(id): Path<i64>, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let World { series, episodes, .. } = &mut *world;
    let show = series.iter_mut().find(|s| s.int("id") == id).unwrap();
    show["monitored"] = body["monitored"].clone();
    for season in show["seasons"].as_array_mut().unwrap() {
        let number = season.int("seasonNumber");
        let on = body.list("seasons").iter().find(|s| s.int("seasonNumber") == number).unwrap().flag("monitored");
        // Episodes only follow when their season changes.
        if season.flag("monitored") != on {
            season["monitored"] = json!(on);
            for episode in episodes.iter_mut().filter(|e| e.int("seriesId") == id && e.int("seasonNumber") == number) {
                episode["monitored"] = json!(on);
            }
        }
    }
    (StatusCode::ACCEPTED, Json(json!({"id": id}))).into_response()
}

async fn delete_series(State(world): Shared, Path(id): Path<i64>, Query(params): Query<Params>) -> Json<Value> {
    assert!(!params.delete_files);
    let mut world = world.lock().unwrap();
    world.series.retain(|s| s.int("id") != id);
    world.episodes.retain(|e| e.int("seriesId") != id);
    Json(json!({}))
}

async fn episodes(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let mut world = world.lock().unwrap();
    if let Some(left) = world.episodes_missing.get_mut(&params.series_id).filter(|left| **left > 0) {
        *left -= 1;
        return Json(json!([]));
    }
    Json(world.episodes.iter().filter(|e| e.int("seriesId") == params.series_id).cloned().collect())
}

async fn monitor_episodes(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    for episode in world.episodes.iter_mut().filter(|e| body.list("episodeIds").contains(&e["id"])) {
        episode["monitored"] = body["monitored"].clone();
    }
    (StatusCode::ACCEPTED, Json(json!([]))).into_response()
}

async fn show_command(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    if body.text("name") == "SeasonSearch" {
        world.search_season(body.int("seriesId"), body.int("seasonNumber"));
    }
    world.commands.push(body.clone());
    (StatusCode::CREATED, Json(body)).into_response()
}

async fn show_queue(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let mut world = world.lock().unwrap();
    world.tick();
    let mut hide = Vec::new();
    if !params.include_series {
        hide.push("series");
    }
    if !params.include_episode {
        hide.push("episode");
    }
    page(world.show_queue.clone(), &hide)
}

async fn remove_show_download(State(world): Shared, Path(id): Path<i64>, Query(params): Query<Params>) -> Response {
    let mut world = world.lock().unwrap();
    let Some(entry) = world.show_queue.iter().find(|q| q.int("id") == id).cloned() else {
        return problem(StatusCode::NOT_FOUND, "NotFound");
    };
    world.show_queue.retain(|q| q["downloadId"] != entry["downloadId"]);
    if params.blocklist && !params.skip_redownload {
        world.search_season(entry.int("seriesId"), entry.int("seasonNumber"));
    }
    Json(json!({})).into_response()
}

async fn show_history(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    assert_eq!(params.event_type, 3);
    let mut list = world.lock().unwrap().show_history.clone();
    list.sort_by(|a, b| b.text("date").cmp(a.text("date")));
    page(list, if params.include_series { &[] } else { &["series"] })
}

async fn show_calendar(State(world): Shared, Query(params): Query<Params>) -> Json<Value> {
    let world = world.lock().unwrap();
    let (today, end) = (iso_day(now()), iso_day(now() + 14 * DAY));
    let soon = world.episodes.iter().filter(|e| e.flag("monitored") && e.text("airDateUtc") >= today.as_str() && e.text("airDateUtc") <= end.as_str());
    Json(soon.map(|e| {
        let mut episode = e.clone();
        if params.include_series {
            episode["series"] = world.series.iter().find(|s| s["id"] == e["seriesId"]).unwrap().clone();
        }
        episode
    }).collect())
}

async fn show_releases(State(world): Shared, Query(params): Query<Params>) -> Response {
    let wait = world.lock().unwrap().search_time;
    tokio::time::sleep(wait).await;
    let mut world = world.lock().unwrap();
    let Some(title) = world.series.iter().find(|s| s.int("id") == params.series_id).map(|s| s.text("title").to_string()) else {
        return problem(StatusCode::INTERNAL_SERVER_ERROR, "Series with ID 0 does not exist");
    };
    let season = params.season_number.unwrap();
    world.commands.push(json!({"name": "release", "seriesId": params.series_id, "seasonNumber": season}));
    if world.episodes_missing.get(&params.series_id).is_some_and(|left| *left > 0) {
        return Json(json!([])).into_response();
    }
    releases(&mut world, &format!("{title} S{season:02}"), &format!("s{season}-"), (params.series_id, season), [31_000_000_000, 21_000_000_000, 96_000_000_000]).into_response()
}

async fn grab_show(State(world): Shared, Json(body): Json<Value>) -> Response {
    let mut world = world.lock().unwrap();
    let Some((_, id, season)) = world.offered.iter().rev().find(|(guid, ..)| guid == body.text("guid")).cloned() else {
        return problem(StatusCode::NOT_FOUND, "Couldn't find requested release in cache, try searching again");
    };
    world.download_season(id, season);
    Json(body).into_response()
}

// ---------------------------------------------------------------- Jellyfin and TMDB

async fn jellyfin_login(State(world): Shared, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let identity = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
    let complete = ["MediaBrowser ", "Client=", "Device=", "DeviceId=", "Version="].iter().all(|part| identity.contains(part));
    if !complete || body.text("Pw") != JELLYFIN_PASSWORD {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    world.lock().unwrap().jellyfin_sessions += 1;
    let name = body.text("Username").to_lowercase();
    Json(json!({"User": {"Id": format!("jf-{name}"), "Name": name, "Policy": {"IsAdministrator": true}}, "AccessToken": "token"})).into_response()
}

async fn jellyfin_logout(State(world): Shared, headers: HeaderMap) -> StatusCode {
    if !headers.get("authorization").is_some_and(|v| v.to_str().unwrap().contains(r#"Token="token""#)) {
        return StatusCode::UNAUTHORIZED;
    }
    world.lock().unwrap().jellyfin_sessions -= 1;
    StatusCode::NO_CONTENT
}

async fn trending_shows() -> Json<Value> {
    let shows = catalogue_shows().into_iter().map(|s| {
        let poster = s["images"][0].text("remoteUrl").rsplit('/').next().map(|p| format!("/{p}"));
        json!({"id": s["tmdbId"], "name": s["title"], "first_air_date": format!("{}-01-20", s.int("year")), "poster_path": poster})
    });
    Json(json!({"page": 1, "results": shows.collect::<Vec<_>>()}))
}

// ---------------------------------------------------------------- the catalogue

fn matches(item: &Value, term: &str) -> bool {
    let title = item.text("title").to_lowercase();
    let words = term.to_lowercase();
    words.split_whitespace().filter(|w| w.parse::<i64>().is_err()).any(|word| title.contains(word))
}

fn images(poster: &str, backdrop: &str) -> Value {
    let url = |path: &str| format!("https://image.tmdb.org/t/p/original/{path}");
    let mut list = Vec::new();
    for (cover, path) in [("poster", poster), ("fanart", backdrop)] {
        if !path.is_empty() {
            list.push(json!({"coverType": cover, "url": "/MediaCover/1/x.jpg", "remoteUrl": url(path)}));
        }
    }
    json!(list)
}

fn catalogue_movie(tmdb: i64) -> Option<Value> {
    catalogue_movies().into_iter().find(|m| m.int("tmdbId") == tmdb)
}

fn catalogue_show(tvdb: i64) -> Option<Value> {
    catalogue_shows().into_iter().find(|s| s.int("tvdbId") == tvdb)
}

pub const DUNE: i64 = 438_631;
pub const DUNE_TWO: i64 = 693_134;
pub const MATRIX: i64 = 603;
pub const UNRELEASED: i64 = 900_001;
pub const BREAKING_BAD: i64 = 81_189;
pub const SEVERANCE: i64 = 371_980;
pub const PROPHECY: i64 = 367_118;
pub const FRIEREN: i64 = 424_536;

fn catalogue_movies() -> Vec<Value> {
    let rows = [
        (DUNE, "Dune", 2021, "d5NXSklXo0qyIYkgV94XAgMIckC.jpg", "jYEW5xZkZk2WTrdbMGAPFuBqbDc.jpg", 155, 8.0),
        (DUNE_TWO, "Dune: Part Two", 2024, "1pdfLvkbY9ohJlCjQH2CZjjYVvJ.jpg", "xOMo8BRK7PfcJv9JCnx7s5hj0PX.jpg", 167, 8.5),
        (841, "Dune", 1984, "", "", 137, 6.3),
        (MATRIX, "The Matrix", 1999, "f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg", "", 136, 8.7),
        (27_205, "Inception", 2010, "oYuLEt3zVCKq57qu2F8dT7NIa6f.jpg", "", 148, 8.8),
        (157_336, "Interstellar", 2014, "gEU2QniE6E77NI6lCU6MxlNBvIx.jpg", "", 169, 8.7),
        (155, "The Dark Knight", 2008, "qJ2tW6WMUDux911r6m7haRef0WH.jpg", "", 152, 9.0),
        (680, "Pulp Fiction", 1994, "d5iIlFn5s0ImszYzBPb8JPIfbXD.jpg", "", 154, 8.9),
        (335_984, "Blade Runner 2049", 2017, "gajva2L0rPYkEWjzgFlBXCAVBE5.jpg", "", 164, 8.0),
        (545_611, "Everything Everywhere All at Once", 2022, "w3LxiVYdWWRvEVdn5RYq6jIqkb1.jpg", "", 140, 7.8),
        (76_341, "Mad Max: Fury Road", 2015, "8tZYtuWezp8JbcsvHYO0O46tFbo.jpg", "", 121, 8.1),
        (UNRELEASED, "The Long Signal", 2027, "", "", 0, 0.0),
    ];
    rows.iter().map(|&(id, title, year, poster, backdrop, runtime, rating)| {
        let released = id != UNRELEASED;
        json!({"title": title, "sortTitle": title.to_lowercase().trim_start_matches("the "), "tmdbId": id, "year": year,
            "overview": if released { "A story told at length, with a cast that makes every minute count. This text stands in for the real description." } else { "" },
            "images": images(poster, backdrop), "genres": ["Science Fiction", "Adventure"], "runtime": runtime, "certification": if released { "PG-13" } else { "" },
            "studio": "Example Pictures", "youTubeTrailerId": if released { "n9xhJrPXop4" } else { "" }, "status": if released { "released" } else { "announced" },
            "inCinemas": if released { json!(format!("{year}-03-01T00:00:00Z")) } else { json!(iso_day(now() + 20 * DAY)) },
            "digitalRelease": if released { json!(format!("{year}-06-01T00:00:00Z")) } else { json!(iso_day(now() + 90 * DAY)) },
            "monitored": true, "ratings": {"imdb": {"value": rating, "votes": 1}, "tmdb": {"value": rating, "votes": 1}, "rottenTomatoes": {"value": rating * 10.0, "votes": 0}}})
    }).collect()
}

fn catalogue_shows() -> Vec<Value> {
    let rows: [(i64, i64, &str, i64, &str, &[i64], bool, &str); 6] = [
        (BREAKING_BAD, 1396, "Breaking Bad", 2008, "ggFHVNu6YYI5L9pCfOacjizRGt.jpg", &[2, 7, 13, 13, 13, 16], true, "Drama"),
        (SEVERANCE, 95_396, "Severance", 2022, "pPHpeI2X1qEd1CS1SeyrdhZ4qnT.jpg", &[0, 9, 10], false, "Drama"),
        (PROPHECY, 90_228, "Dune: Prophecy", 2024, "", &[0, 6], true, "Sci-Fi"),
        (FRIEREN, 209_867, "Frieren: Beyond Journey's End", 2023, "dqZENchTd7lp5zht7BdlqM7RBhD.jpg", &[3, 28, 10], false, "Anime"),
        (153_021, 1402, "The Walking Dead", 2010, "", &[20, 6, 13, 16, 16, 16, 16, 16, 16, 16, 22, 24], true, "Horror"),
        (366_524, 100_088, "The Last of Us", 2023, "uKvVjHNqB5VmOrdxqAt2F7J78ED.jpg", &[0, 9, 7], false, "Drama"),
    ];
    rows.iter().map(|&(tvdb, tmdb, title, year, poster, seasons, ended, genre)| {
        let list: Vec<Value> = seasons.iter().enumerate().filter(|(n, count)| *n > 0 || **count > 0)
            .map(|(n, count)| json!({"seasonNumber": n, "monitored": n > 0, "mockEpisodes": count})).collect();
        json!({"title": title, "sortTitle": title.to_lowercase().trim_start_matches("the "), "tvdbId": tvdb, "tmdbId": tmdb, "year": year,
            "overview": "A slow burn that rewards patience, season after season. This text stands in for the real description.",
            "images": images(poster, ""), "genres": [genre, "Thriller"], "runtime": 47, "certification": "TV-MA", "network": "Example TV",
            "status": if ended { "ended" } else { "continuing" }, "seasons": list, "ratings": {"value": 8.9, "votes": 1}, "monitored": true})
    }).collect()
}
