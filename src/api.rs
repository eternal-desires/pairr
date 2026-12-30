//! The web API that the interface uses, and the interface itself.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::extract::{Path, Query, Request as HttpRequest, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::actions::{Pick, Start, Wanted};
use crate::app::{App, Slot, service, service_mut};
use crate::arr::{Arr, name};
use crate::auth::{Admin, Client, SignedIn, cookie};
use crate::error::{Error, Result};
use crate::media::{self, State as MediaState, backdrop, media_id, poster};
use crate::notify::{self, News};
use crate::rules::{self, Rules};
use crate::store::{Decision, Kind, Preview, Request, Service, User};
use crate::util::{Json as _, now};

type AppState = State<Arc<App>>;
type Answer = Result<Json<Value>>;

pub const CODENAME: &str = "You've Got Mail";

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/login", get(login_options).post(login))
        .route("/logout", post(logout))
        .route("/me", get(me))
        .route("/me/password", put(change_password))
        .route("/search", get(search))
        .route("/home", get(home))
        .route("/discover", get(discover))
        .route("/library", get(library))
        .route("/movie/{id}", get(movie))
        .route("/show/{id}", get(show))
        .route("/options/{kind}", get(options))
        .route("/place/{kind}/{id}", put(place))
        .route("/rules", get(rules).put(save_rules))
        .route("/download", post(download))
        .route("/releases", post(releases))
        .route("/releases/grab", post(grab))
        .route("/queue", get(queue))
        .route("/queue/cancel", post(cancel))
        .route("/requests", get(requests))
        .route("/requests/{id}", post(decide).delete(withdraw))
        .route("/requests/{id}/releases", post(request_releases))
        .route("/settings", get(settings).put(save_settings))
        .route("/settings/{kind}", put(connect).delete(disconnect))
        .route("/notifications", get(notifications).post(add_notification).put(save_address))
        .route("/notifications/test", post(try_notification))
        .route("/notifications/{id}", put(change_notification).delete(remove_notification))
        .route("/updates", get(updates).put(save_updates))
        .route("/updates/check", post(check_updates))
        .route("/updates/install", post(install_update))
        .route("/users", get(users).post(create_user))
        .route("/users/{id}", put(update_user).delete(delete_user))
        .fallback(|| async { Error::missing("There's nothing at this address.") })
        .layer(middleware::from_fn_with_state(app.clone(), only_from_pairr));
    Router::new()
        .nest("/api", api)
        .merge(crate::assets::routes())
        .layer(middleware::from_fn(security_headers))
        .with_state(app)
}

/// Browsers let other sites send simple requests with the visitor's cookies, but not with a header of
/// their own. So everything that changes something needs one.
async fn only_from_pairr(State(app): AppState, request: HttpRequest, next: Next) -> Response {
    let changes = !matches!(*request.method(), Method::GET | Method::HEAD);
    if changes && !request.headers().contains_key("x-pairr") {
        return Error::forbidden("This request is missing the X-Pairr header.").into_response();
    }
    if changes {
        app.last_change.store(now(), Ordering::Relaxed);
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn security_headers(request: HttpRequest, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (
            "content-security-policy",
            "default-src 'self'; img-src 'self' https: data:; style-src 'self' https://fonts.googleapis.com; \
             font-src https://fonts.gstatic.com; object-src 'none'; base-uri 'none'; form-action 'self'; \
             frame-ancestors 'self'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

// ---------------------------------------------------------------- signing in

async fn login_options(State(app): AppState) -> Json<Value> {
    Json(json!({"jellyfin": app.store.read(|d| !d.settings.jellyfin_url.is_empty())}))
}

#[derive(Deserialize)]
struct Login {
    name: String,
    password: String,
    #[serde(default)]
    jellyfin: bool,
}

async fn login(State(app): AppState, client: Client, Json(form): Json<Login>) -> Result<Response> {
    let name = form.name.trim();
    if name.is_empty() || name.len() > 100 || form.password.len() > 1000 {
        return Err(Error::bad("Enter your name and password."));
    }
    app.attempts.begin(client.ip, name)?;
    let user = if form.jellyfin {
        app.sign_in_with_jellyfin(name, &form.password).await?
    } else {
        app.sign_in(name, &form.password).await?
    };
    app.attempts.succeeded(client.ip, name);
    let cookie = app.open_session(user.id, client.https)?;
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({}))).into_response())
}

async fn logout(State(app): AppState, client: Client, headers: HeaderMap) -> Result<Response> {
    app.close_session(&headers)?;
    Ok(([(header::SET_COOKIE, cookie("", 0, client.https))], Json(json!({}))).into_response())
}

async fn me(State(app): AppState, SignedIn(user): SignedIn) -> Json<Value> {
    let update = app.waiting_update().filter(|_| user.admin);
    let failing = user.admin && app.is_failing();
    Json(app.store.read(|d| {
        let pending = d.requests.iter().filter(|r| r.decision == Decision::Pending);
        json!({
            "id": user.id,
            "name": user.name,
            "admin": user.admin,
            "canDownload": user.can_download(),
            "hasPassword": user.password.is_some(),
            "radarr": d.settings.radarr.is_set(),
            "sonarr": d.settings.sonarr.is_set(),
            "pending": if user.admin { pending.count() } else { 0 },
            "version": env!("CARGO_PKG_VERSION"),
            "codename": CODENAME,
            "build": crate::assets::BUILD.as_str(),
            "update": update,
            "failing": failing,
        })
    }))
}

#[derive(Deserialize)]
struct PasswordChange {
    current: String,
    new: String,
}

async fn change_password(
    State(app): AppState,
    client: Client,
    SignedIn(user): SignedIn,
    Json(form): Json<PasswordChange>,
) -> Result<Response> {
    if user.password.is_none() {
        return Err(Error::bad("You sign in with Jellyfin, so change your password there."));
    }
    app.attempts.begin(client.ip, &user.name)?;
    if !app.verify(form.current, user.password).await {
        return Err(Error::bad("The current password isn't right."));
    }
    app.attempts.succeeded(client.ip, &user.name);
    let hash = app.hash(form.new).await?;
    app.store.update(|d| {
        d.sessions.retain(|s| s.user_id != user.id);
        if let Some(user) = d.users.iter_mut().find(|u| u.id == user.id) {
            user.password = Some(hash);
        }
        Ok(())
    })?;
    // Signs out everywhere else, but not here.
    let cookie = app.open_session(user.id, client.https)?;
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({}))).into_response())
}

// ---------------------------------------------------------------- finding things

#[derive(Deserialize)]
struct Search {
    q: String,
}

/// Collects the messages of what failed, unless the service just isn't set up.
fn warnings<const N: usize>(app: &App, results: [(Kind, Option<&Error>); N]) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for (kind, error) in results {
        if let Some(error) = error
            && app.store.read(|d| service(d, kind).is_set())
            && !list.contains(&error.message)
        {
            list.push(error.message.clone());
        }
    }
    list
}

async fn search(State(app): AppState, _: SignedIn, Query(query): Query<Search>) -> Answer {
    let term = query.q.trim();
    if term.is_empty() || term.len() > 200 {
        return Err(Error::bad("Type something to search for."));
    }
    let lookup = async |kind: Kind, path: &str| -> Result<Vec<Value>> {
        match app.arr(kind)?.get(path, &[("term", term)]).await? {
            Value::Array(items) => Ok(items),
            _ => Ok(Vec::new()),
        }
    };
    let (movies, shows, snapshot) = tokio::join!(
        lookup(Kind::Movie, "movie/lookup"),
        lookup(Kind::Show, "series/lookup"),
        app.snapshot(),
    );
    let warnings = warnings(
        &app,
        [(Kind::Movie, movies.as_ref().err()), (Kind::Show, shows.as_ref().err())],
    );
    let (movies, shows) = match (movies, shows) {
        (Err(error), Err(_)) => return Err(error),
        (movies, shows) => (movies.unwrap_or_default(), shows.unwrap_or_default()),
    };
    let results: Vec<Value> = media::merge_results(term, &movies, &shows)
        .into_iter()
        .take(60)
        .map(|(kind, item)| snapshot.card(kind, item))
        .collect();
    Ok(Json(json!({"results": results, "warnings": warnings})))
}

async fn home(State(app): AppState, _: SignedIn) -> Answer {
    let (movies, shows, films, episodes, snapshot) = tokio::join!(
        app.get(Slot::History(Kind::Movie)),
        app.get(Slot::History(Kind::Show)),
        app.get(Slot::Calendar(Kind::Movie)),
        app.get(Slot::Calendar(Kind::Show)),
        app.snapshot(),
    );
    let warnings = warnings(
        &app,
        [(Kind::Movie, movies.as_ref().err()), (Kind::Show, shows.as_ref().err())],
    );

    let mut recent: Vec<(&str, Value)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (kind, history, key) in [(Kind::Movie, &movies, "movie"), (Kind::Show, &shows, "series")] {
        for entry in history.iter().flat_map(|h| h.iter()) {
            let id = media_id(kind, &entry[key]);
            if id > 0 && seen.insert((kind, id)) {
                recent.push((entry.text("date"), snapshot.card(kind, &entry[key])));
            }
        }
    }
    recent.sort_by(|a, b| b.0.cmp(a.0));
    let recent: Vec<Value> = recent.into_iter().take(20).map(|(_, card)| card).collect();

    let today = crate::util::iso_day(now());
    let mut upcoming: Vec<(String, Value)> = Vec::new();
    for movie in films.iter().flat_map(|f| f.iter()) {
        // The next of its dates, as that's why it's in the calendar.
        let dates = [("In cinemas", "inCinemas"), ("Digital", "digitalRelease"), ("On disc", "physicalRelease")];
        let next = dates.iter().filter(|(_, key)| movie.text(key) >= today.as_str());
        if let Some((label, key)) = next.min_by_key(|(_, key)| movie.text(key)) {
            let entry = json!({"kind": Kind::Movie, "id": media_id(Kind::Movie, movie), "title": movie.text("title"),
                "poster": poster(movie), "date": movie.text(key), "detail": label, "day": true});
            upcoming.push((movie.text(key).to_string(), entry));
        }
    }
    for episode in episodes.iter().flat_map(|e| e.iter()) {
        let show = &episode["series"];
        let date = episode.text("airDateUtc");
        let code = format!("S{:02}E{:02}", episode.int("seasonNumber"), episode.int("episodeNumber"));
        let entry = json!({"kind": Kind::Show, "id": media_id(Kind::Show, show), "title": show.text("title"),
            "poster": poster(show), "date": date, "detail": format!("{code} {}", episode.text("title")), "day": false});
        upcoming.push((date.to_string(), entry));
    }
    upcoming.sort_by(|a, b| a.0.cmp(&b.0));
    let upcoming: Vec<Value> = upcoming.into_iter().take(12).map(|(_, entry)| entry).collect();
    Ok(Json(json!({"recent": recent, "upcoming": upcoming, "warnings": warnings})))
}

/// Suggestions: what Radarr offers on its Discover page, and trending shows if there is a TMDB key.
async fn discover(State(app): AppState, _: SignedIn) -> Answer {
    let (movies, shows, snapshot) = tokio::join!(
        app.get(Slot::Discover),
        app.get(Slot::TrendingShows),
        app.snapshot(),
    );
    let movies = movies.unwrap_or_default();
    let row = |flag: &str| -> Vec<Value> {
        let picks = movies.iter().filter(|m| m.flag(flag) && !m.flag("isExcluded"));
        // Suggestions are for finding something new.
        let new = picks.filter(|m| flag == "isTrending" || snapshot.find(Kind::Movie, m.int("tmdbId")).is_none());
        new.take(20).map(|m| snapshot.card(Kind::Movie, m)).collect()
    };
    let by_tmdb: std::collections::HashMap<i64, &Value> = snapshot
        .all(Kind::Show)
        .iter()
        .filter(|s| s.int("tmdbId") > 0)
        .map(|s| (s.int("tmdbId"), s))
        .collect();
    let trending_shows: Vec<Value> = shows
        .unwrap_or_default()
        .iter()
        .take(20)
        .map(|show| {
            let tmdb = show.int("id");
            if let Some(known) = by_tmdb.get(&tmdb) {
                return snapshot.card(Kind::Show, known);
            }
            let poster = match show.text("poster_path") {
                "" => String::new(),
                path => format!("https://image.tmdb.org/t/p/w342{path}"),
            };
            let year = show.text("first_air_date").get(..4).and_then(|y| y.parse::<i64>().ok());
            // Sonarr goes by TVDB ids. The details page looks this one up by its TMDB id.
            json!({"kind": Kind::Show, "id": format!("tmdb-{tmdb}"), "title": show.text("name"),
                "year": year.unwrap_or(0), "poster": poster, "status": {"state": "none"}})
        })
        .collect();
    Ok(Json(json!({
        "trendingMovies": row("isTrending"),
        "trendingShows": trending_shows,
        "recommended": row("isRecommendation"),
        "popular": row("isPopular"),
    })))
}

async fn library(State(app): AppState, _: SignedIn) -> Answer {
    let (movies, shows) = tokio::join!(
        app.get(Slot::Library(Kind::Movie)),
        app.get(Slot::Library(Kind::Show)),
    );
    let warnings = warnings(
        &app,
        [(Kind::Movie, movies.as_ref().err()), (Kind::Show, shows.as_ref().err())],
    );
    let snapshot = app.snapshot().await;
    let previews = app.store.read(|d| d.previews.clone());
    let mut items: Vec<(&str, Value)> = Vec::new();
    for kind in [Kind::Movie, Kind::Show] {
        for item in snapshot.all(kind).iter().filter(|i| !only_looked_at(&previews, kind, i)) {
            let mut card = snapshot.card(kind, item);
            card["added"] = json!(item.text("added"));
            items.push((item.text("sortTitle"), card));
        }
    }
    items.sort_by(|a, b| a.0.cmp(b.0));
    let items: Vec<Value> = items.into_iter().map(|(_, card)| card).collect();
    Ok(Json(json!({"items": items, "warnings": warnings})))
}

/// Whether a title is only in Radarr or Sonarr so that an admin can see its releases.
fn only_looked_at(previews: &[Preview], kind: Kind, item: &Value) -> bool {
    !item.flag("monitored") && previews.iter().any(|p| p.kind == kind && p.id == item.int("id"))
}

// ---------------------------------------------------------------- one title

/// What the details pages of movies and shows have in common.
async fn describe(app: &Arc<App>, user: &User, kind: Kind, item: &Value) -> Value {
    let snapshot = app.snapshot().await;
    let id = media_id(kind, item);
    let previews = app.store.read(|d| d.previews.clone());
    let known = snapshot.find(kind, id).filter(|k| !only_looked_at(&previews, kind, k));
    let mut quality = String::new();
    if let Some(known) = known {
        let profiles = app.get(Slot::Profiles(kind)).await.unwrap_or_default();
        let profile = profiles.iter().find(|p| p.int("id") == known.int("qualityProfileId"));
        quality = profile.map(|p| p.text("name").to_string()).unwrap_or_default();
    }
    let requests: Vec<Value> = app.store.read(|d| {
        let same = d.requests.iter().filter(|r| r.kind == kind && r.media_id == id);
        let pending = same.filter(|r| r.decision == Decision::Pending);
        pending
            .filter(|r| user.admin || r.user_id == user.id)
            .map(|r| json!({"id": r.id, "user": r.user_name, "seasons": r.seasons}))
            .collect()
    });
    let genres: Vec<&str> = item.list("genres").iter().filter_map(|g| g.as_str()).take(4).collect();
    json!({
        "kind": kind,
        "id": id,
        "title": item.text("title"),
        "year": item.int("year"),
        "overview": item.text("overview"),
        "poster": poster(item),
        "backdrop": backdrop(item),
        "genres": genres,
        "runtime": item.int("runtime"),
        "certification": item.text("certification"),
        "ratings": media::ratings(kind, item),
        "status": snapshot.status(kind, id),
        "inLibrary": known.is_some(),
        "profile": quality,
        "path": known.filter(|_| user.admin).map_or("", |k| k.text("path")),
        "sizeOnDisk": known.map_or(0.0, |k| k["statistics"].num("sizeOnDisk").max(k.num("sizeOnDisk"))),
        "requests": requests,
    })
}

async fn movie(State(app): AppState, SignedIn(user): SignedIn, Path(id): Path<i64>) -> Answer {
    let known = app.get(Slot::Library(Kind::Movie)).await?;
    let found;
    let item = match known.iter().find(|m| m.int("tmdbId") == id) {
        Some(movie) => movie,
        None => {
            let arr = app.arr(Kind::Movie)?;
            found = arr.get("movie/lookup/tmdb", &[("tmdbId", &id.to_string())]).await?;
            &found
        }
    };
    if item.int("tmdbId") != id {
        return Err(Error::missing("Radarr doesn't know that movie."));
    }
    let mut page = describe(&app, &user, Kind::Movie, item).await;
    page["studio"] = json!(item.text("studio"));
    page["trailer"] = json!(item.text("youTubeTrailerId"));
    page["quality"] = json!(item["movieFile"]["quality"]["quality"].text("name"));
    page["dates"] = json!({
        "cinemas": item.text("inCinemas"),
        "digital": item.text("digitalRelease"),
        "disc": item.text("physicalRelease"),
    });
    Ok(Json(page))
}

/// The id is a TVDB id, or `tmdb-` and a TMDB id for shows that come from TMDB's lists.
async fn show(State(app): AppState, SignedIn(user): SignedIn, Path(id): Path<String>) -> Answer {
    let (key, field, number) = match id.strip_prefix("tmdb-") {
        Some(number) => ("tmdb", "tmdbId", number),
        None => ("tvdb", "tvdbId", id.as_str()),
    };
    let number: i64 = number.parse().map_err(|_| Error::missing("There's no such show."))?;
    let known = app.get(Slot::Library(Kind::Show)).await?;
    let found;
    let item = match known.iter().find(|s| s.int(field) == number) {
        Some(show) => show,
        None => {
            let arr = app.arr(Kind::Show)?;
            found = arr.get("series/lookup", &[("term", &format!("{key}:{number}"))]).await?;
            let results = found.as_array().map(Vec::as_slice).unwrap_or(&[]);
            // Older versions of Sonarr take "tmdb:123" for a title, so the id has to match.
            results
                .iter()
                .find(|s| s.int(field) == number)
                .ok_or_else(|| Error::missing("Sonarr doesn't know that show."))?
        }
    };
    let mut page = describe(&app, &user, Kind::Show, item).await;
    let snapshot = app.snapshot().await;
    let mut seasons: Vec<&Value> = item.list("seasons").iter().collect();
    seasons.sort_by_key(|s| s.int("seasonNumber"));
    let in_library = page.flag("inLibrary");
    let seasons: Vec<Value> = seasons
        .into_iter()
        .map(|season| {
            let stats = &season["statistics"];
            let status = if in_library {
                snapshot.season_status(item, season)
            } else {
                MediaState::None.into()
            };
            json!({
                "number": season.int("seasonNumber"),
                "status": status,
                "files": stats.int("episodeFileCount"),
                "episodes": stats.int("totalEpisodeCount"),
                "nextAiring": stats.text("nextAiring"),
            })
        })
        .collect();
    page["seasons"] = json!(seasons);
    page["network"] = json!(item.text("network"));
    page["ended"] = json!(item.text("status") == "ended");
    Ok(Json(page))
}

#[derive(Deserialize)]
struct ForTitle {
    id: Option<i64>,
}

/// The quality profiles and folders to choose from. For a title, marks what it has, or would get.
async fn options(State(app): AppState, _: Admin, Path(kind): Path<Kind>, Query(title): Query<ForTitle>) -> Answer {
    let (profiles, folders) = tokio::join!(app.get(Slot::Profiles(kind)), app.get(Slot::Folders(kind)));
    let (mut service, previews) = app.store.read(|d| (service(d, kind).clone(), d.previews.clone()));
    let mut in_library = false;
    if let Some(id) = title.id {
        let library = app.get(Slot::Library(kind)).await?;
        let known = library.iter().find(|i| media_id(kind, i) == id);
        in_library = known.is_some_and(|k| !only_looked_at(&previews, kind, k));
        match known {
            Some(item) if in_library => {
                service.profile_id = item.int("qualityProfileId");
                service.root_folder = item.text("rootFolderPath").to_string();
            }
            Some(item) => service.root_folder = media::usual_folder(kind, item, &service),
            // Only worth asking Sonarr about if it makes a difference.
            None if kind == Kind::Show && !service.anime_folder.is_empty() => {
                let found = app.arr(kind)?.get("series/lookup", &[("term", &format!("tvdb:{id}"))]).await?;
                let shows = found.as_array().map(Vec::as_slice).unwrap_or(&[]);
                if let Some(show) = shows.iter().find(|s| media_id(kind, s) == id) {
                    service.root_folder = media::usual_folder(kind, show, &service);
                }
            }
            None => {}
        }
    }
    let mut answer = choices(&profiles?, &folders?, &service);
    answer["inLibrary"] = json!(in_library);
    Ok(Json(answer))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    profile_id: Option<i64>,
    root_folder: Option<String>,
}

/// Moves a title in the library to another folder, or gives it another quality profile.
async fn place(State(app): AppState, _: Admin, Path((kind, id)): Path<(Kind, i64)>, Json(form): Json<Place>) -> Answer {
    let moving = app.relocate(kind, id, form.profile_id, form.root_folder.as_deref()).await?;
    Ok(Json(json!({"moving": moving})))
}

fn choices(profiles: &[Value], folders: &[Value], service: &Service) -> Value {
    let profiles: Vec<Value> = profiles
        .iter()
        .map(|p| json!({"id": p.int("id"), "name": p.text("name")}))
        .collect();
    let folders: Vec<Value> = folders
        .iter()
        .map(|f| json!({"path": f.text("path"), "free": f.num("freeSpace")}))
        .collect();
    json!({"profiles": profiles, "folders": folders, "profileId": service.profile_id, "rootFolder": service.root_folder,
        "animeFolder": service.anime_folder})
}

// ---------------------------------------------------------------- downloading

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadForm {
    kind: Kind,
    id: i64,
    #[serde(default)]
    seasons: Vec<i64>,
    profile_id: Option<i64>,
    root_folder: Option<String>,
    /// For picking a release: search again, even if there is a recent result.
    #[serde(default)]
    again: bool,
}

impl DownloadForm {
    fn wanted(&self, start: Start) -> Wanted {
        Wanted {
            media_id: self.id,
            seasons: self.seasons.clone(),
            profile_id: self.profile_id,
            root_folder: self.root_folder.clone().filter(|f| !f.is_empty()),
            start,
        }
    }
}

/// Starts a download, or files a request if this user needs approval.
async fn download(State(app): AppState, SignedIn(user): SignedIn, Json(form): Json<DownloadForm>) -> Answer {
    if form.kind == Kind::Show && form.seasons.is_empty() {
        return Err(Error::bad("Pick at least one season."));
    }
    let id = form.id.to_string();
    // Title and poster come from Radarr or Sonarr, not from the browser.
    let page = match form.kind {
        Kind::Movie => movie(State(app.clone()), SignedIn(user.clone()), Path(form.id)).await?,
        Kind::Show => show(State(app.clone()), SignedIn(user.clone()), Path(id)).await?,
    };
    let mut seasons = form.seasons.clone();
    seasons.sort();
    seasons.dedup();
    let mut request = Request {
        user_id: user.id,
        user_name: user.name.clone(),
        kind: form.kind,
        media_id: form.id,
        title: page.text("title").to_string(),
        year: page.int("year"),
        poster: page.text("poster").to_string(),
        seasons,
        created: now(),
        ..Request::default()
    };

    if user.can_download() {
        let mut wanted = form.wanted(Start::Search);
        if !user.admin {
            (wanted.profile_id, wanted.root_folder) = (None, None);
        }
        app.add(form.kind, &wanted).await?;
        request.decision = Decision::Approved;
        request.decided_by = user.name;
    } else if page["status"].text("state") == "available" {
        return Err(Error::bad("That's already in the library."));
    }

    let started = request.decision == Decision::Approved;
    let news = app.store.update(|d| {
        let mut pending = d.requests.iter_mut().filter(|r| {
            r.decision == Decision::Pending && r.kind == request.kind && r.media_id == request.media_id
        });
        if started {
            // Settles what others were still waiting for, as far as this download covers it.
            for other in pending {
                if other.seasons.iter().all(|s| request.seasons.contains(s)) {
                    other.decision = Decision::Approved;
                    other.decided_by = request.decided_by.clone();
                }
            }
        } else if let Some(mine) = pending.find(|r| r.user_id == request.user_id) {
            let more: Vec<i64> = request.seasons.iter().copied().filter(|s| !mine.seasons.contains(s)).collect();
            mine.seasons.extend(&more);
            mine.seasons.sort();
            // Asking for the same thing twice is nothing new.
            return Ok((!more.is_empty()).then(|| News::about(mine, more, notify::Event::Requested)));
        }
        request.id = d.next_id();
        let event = if started { notify::Event::Started } else { notify::Event::Requested };
        let news = News::about(&request, request.seasons.clone(), event);
        d.requests.push(request);
        // Admins know what they do themselves.
        Ok((!user.admin).then_some(news))
    })?;
    if let Some(news) = news {
        app.tell_admins(news);
    }
    app.clear_previews().await;
    Ok(Json(json!({"started": started})))
}

async fn releases(State(app): AppState, _: Admin, Json(form): Json<DownloadForm>) -> Answer {
    if form.kind == Kind::Show && form.seasons.len() != 1 {
        return Err(Error::bad("Pick one season to search for."));
    }
    let season = form.seasons.first().copied().unwrap_or(0);
    let found = app.releases(form.kind, form.wanted(Start::Watch), season, form.again).await?;
    Ok(Json(release_list(found)))
}

fn release_list(found: Option<Vec<Value>>) -> Value {
    match found {
        Some(list) => json!({"releases": list}),
        None => json!({"searching": true}),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grab {
    kind: Kind,
    guid: String,
    indexer_id: i64,
}

async fn grab(State(app): AppState, _: Admin, Json(form): Json<Grab>) -> Answer {
    app.grab(form.kind, &form.guid, form.indexer_id).await?;
    Ok(Json(json!({})))
}

async fn queue(State(app): AppState, _: SignedIn) -> Answer {
    let (movies, shows) = tokio::join!(
        app.get(Slot::Queue(Kind::Movie)),
        app.get(Slot::Queue(Kind::Show)),
    );
    let warnings = warnings(
        &app,
        [(Kind::Movie, movies.as_ref().err()), (Kind::Show, shows.as_ref().err())],
    );
    let mut items = media::downloads(Kind::Movie, &movies.unwrap_or_default());
    items.extend(media::downloads(Kind::Show, &shows.unwrap_or_default()));
    let rank = |stage: &str| match stage {
        "problem" => 0,
        "importing" => 1,
        "downloading" => 2,
        _ => 3,
    };
    // Steady while the numbers change, so that a row doesn't move away from under the mouse.
    items.sort_by(|a, b| (rank(a.stage), &a.title, &a.detail).cmp(&(rank(b.stage), &b.title, &b.detail)));
    Ok(Json(json!({"items": items, "warnings": warnings})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cancel {
    service: Kind,
    ids: Vec<i64>,
    try_another: bool,
}

async fn cancel(State(app): AppState, _: Admin, Json(form): Json<Cancel>) -> Answer {
    app.cancel(form.service, &form.ids, form.try_another).await?;
    Ok(Json(json!({})))
}

// ---------------------------------------------------------------- requests

async fn requests(State(app): AppState, SignedIn(user): SignedIn) -> Json<Value> {
    let snapshot = app.snapshot().await;
    let mut list = app.store.read(|d| d.requests.clone());
    list.retain(|r| user.admin || r.user_id == user.id);
    // Open ones first, then the newest.
    list.sort_by_key(|r| (r.decision != Decision::Pending, std::cmp::Reverse(r.id)));
    let list: Vec<Value> = list
        .iter()
        .take(200)
        .map(|r| {
            json!({
                "id": r.id,
                "user": r.user_name,
                "mine": r.user_id == user.id,
                "kind": r.kind,
                "mediaId": r.media_id,
                "title": r.title,
                "year": r.year,
                "poster": r.poster,
                "seasons": r.seasons,
                "decision": r.decision,
                "reason": r.reason,
                "decidedBy": r.decided_by,
                "created": r.created,
                "status": snapshot.status(r.kind, r.media_id),
            })
        })
        .collect();
    Json(json!({"requests": list}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verdict {
    approve: bool,
    #[serde(default)]
    reason: String,
    /// The releases to download. Without any, Radarr or Sonarr picks.
    #[serde(default)]
    picks: Vec<Pick>,
    profile_id: Option<i64>,
    root_folder: Option<String>,
}

fn pending(app: &App, id: u64) -> Result<Request> {
    let request = app.store.read(|d| d.requests.iter().find(|r| r.id == id).cloned());
    match request {
        Some(r) if r.decision == Decision::Pending => Ok(r),
        Some(_) => Err(Error::bad("Someone already decided on that request.")),
        None => Err(Error::missing("That request is gone.")),
    }
}

#[derive(Deserialize)]
struct Look {
    #[serde(default)]
    season: i64,
    #[serde(default)]
    again: bool,
}

/// What the indexers have for a request, for picking a release before approving it.
async fn request_releases(State(app): AppState, _: Admin, Path(id): Path<u64>, Json(form): Json<Look>) -> Answer {
    let request = pending(&app, id)?;
    if request.kind == Kind::Show && !request.seasons.contains(&form.season) {
        return Err(Error::bad("That season isn't part of the request."));
    }
    let wanted = Wanted {
        media_id: request.media_id,
        seasons: request.seasons,
        start: Start::Look,
        ..Wanted::default()
    };
    let found = app.releases(request.kind, wanted, form.season, form.again).await?;
    Ok(Json(release_list(found)))
}

async fn decide(State(app): AppState, Admin(admin): Admin, Path(id): Path<u64>, Json(form): Json<Verdict>) -> Answer {
    let request = pending(&app, id)?;
    let problems = match form.approve {
        true => app.approve(&request, &form.picks, form.profile_id, form.root_folder).await?,
        false => Vec::new(),
    };
    app.store.update(|d| {
        if let Some(request) = d.requests.iter_mut().find(|r| r.id == id) {
            request.decision = if form.approve { Decision::Approved } else { Decision::Denied };
            request.reason = form.reason.trim().chars().take(300).collect();
            request.decided_by = admin.name.clone();
        }
        Ok(())
    })?;
    app.clear_previews().await;
    Ok(Json(json!({"problems": problems})))
}

/// Users can take back a request while it's open. Admins can remove any entry from the list.
async fn withdraw(State(app): AppState, SignedIn(user): SignedIn, Path(id): Path<u64>) -> Answer {
    app.store.update(|d| {
        let before = d.requests.len();
        d.requests.retain(|r| {
            let allowed = user.admin || (r.user_id == user.id && r.decision == Decision::Pending);
            r.id != id || !allowed
        });
        if d.requests.len() == before {
            return Err(Error::missing("That request is gone or can't be withdrawn any more."));
        }
        Ok(())
    })?;
    app.clear_previews().await;
    Ok(Json(json!({})))
}

// ---------------------------------------------------------------- settings

async fn settings(State(app): AppState, _: Admin) -> Json<Value> {
    let (radarr, sonarr) = tokio::join!(connection(&app, Kind::Movie), connection(&app, Kind::Show));
    Json(app.store.read(|d| {
        json!({
            "movie": radarr,
            "show": sonarr,
            "jellyfinUrl": d.settings.jellyfin_url,
            "jellyfinAutoApprove": d.settings.jellyfin_auto_approve,
            "hasTmdbKey": !d.settings.tmdb_key.is_empty(),
        })
    }))
}

/// How the connection is doing. The API key itself never leaves the server.
async fn connection(app: &Arc<App>, kind: Kind) -> Value {
    let service = app.store.read(|d| service(d, kind).clone());
    let mut answer = json!({"url": service.url, "connected": false, "version": "", "error": ""});
    if !service.is_set() {
        return answer;
    }
    let checked = async {
        let version = app.arr(kind)?.check().await?;
        let (profiles, folders) = tokio::join!(app.get(Slot::Profiles(kind)), app.get(Slot::Folders(kind)));
        Ok::<_, Error>((version, choices(&profiles?, &folders?, &service)))
    };
    match checked.await {
        Ok((version, options)) => {
            answer["connected"] = json!(true);
            answer["version"] = json!(version);
            answer["options"] = options;
        }
        Err(error) => answer["error"] = json!(error.message),
    }
    answer
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Connection {
    pub url: String,
    pub key: String,
    pub profile_id: Option<i64>,
    pub root_folder: Option<String>,
    pub anime_folder: Option<String>,
}

pub fn clean_url(url: &str) -> Result<String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(String::new());
    }
    let full = if url.contains("://") { url.to_string() } else { format!("http://{url}") };
    let parsed = reqwest::Url::parse(&full).map_err(|_| Error::bad(format!("{url} isn't a valid address.")))?;
    if !["http", "https"].contains(&parsed.scheme()) || parsed.host_str().is_none() {
        return Err(Error::bad("The address has to start with http:// or https://."));
    }
    Ok(full.trim_end_matches('/').to_string())
}

impl App {
    /// Saves a connection after trying it. Fills in a quality profile and folder if there are none yet.
    pub async fn connect(self: &Arc<Self>, kind: Kind, form: Connection) -> Result<()> {
        let mut next = self.store.read(|d| service(d, kind).clone());
        if !form.url.trim().is_empty() {
            next.url = clean_url(&form.url)?;
        }
        if !form.key.trim().is_empty() {
            next.key = form.key.trim().to_string();
        }
        if !next.is_set() {
            return Err(Error::bad(format!("{} needs an address and an API key.", name(kind))));
        }
        let arr = Arr::new(kind, &next, self.http.clone())?;
        arr.check().await?;
        let (profiles, folders) = tokio::try_join!(arr.get("qualityprofile", &[]), arr.get("rootfolder", &[]))?;
        let profiles = profiles.as_array().cloned().unwrap_or_default();
        let folders = folders.as_array().cloned().unwrap_or_default();

        next.profile_id = form.profile_id.unwrap_or(next.profile_id);
        if !profiles.iter().any(|p| p.int("id") == next.profile_id) {
            let full_hd = profiles.iter().find(|p| p.text("name").contains("1080"));
            next.profile_id = full_hd.or(profiles.first()).map_or(0, |p| p.int("id"));
        }
        next.root_folder = form.root_folder.unwrap_or(next.root_folder);
        if !folders.iter().any(|f| f.text("path") == next.root_folder) {
            next.root_folder = folders.first().map_or(String::new(), |f| f.text("path").to_string());
        }
        next.anime_folder = form.anime_folder.unwrap_or(next.anime_folder);
        if !folders.iter().any(|f| f.text("path") == next.anime_folder) {
            next.anime_folder = String::new();
        }
        self.store.update(|d| {
            *service_mut(d, kind) = next;
            Ok(())
        })?;
        self.forget_everything();
        self.keep_rules(kind).await;
        Ok(())
    }
}

async fn connect(State(app): AppState, _: Admin, Path(kind): Path<Kind>, Json(form): Json<Connection>) -> Answer {
    app.connect(kind, form).await?;
    Ok(Json(connection(&app, kind).await))
}

async fn disconnect(State(app): AppState, _: Admin, Path(kind): Path<Kind>) -> Answer {
    app.store.update(|d| {
        *service_mut(d, kind) = Service::default();
        Ok(())
    })?;
    app.forget_everything();
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsForm {
    jellyfin_url: Option<String>,
    jellyfin_auto_approve: Option<bool>,
    /// An empty text removes the key.
    tmdb_key: Option<String>,
}

async fn save_settings(State(app): AppState, _: Admin, Json(form): Json<SettingsForm>) -> Answer {
    let url = form.jellyfin_url.as_deref().map(clean_url).transpose()?;
    if let Some(url) = url.as_deref().filter(|u| !u.is_empty()) {
        let info = app.http.get(format!("{url}/System/Info/Public")).send().await;
        let info = info.map_err(|_| Error::upstream("Jellyfin can't be reached at that address."))?;
        let info: Value = info.json().await.unwrap_or_default();
        if info.text("Id").is_empty() {
            return Err(Error::upstream("Something answered at that address, but not Jellyfin."));
        }
    }
    let key = form.tmdb_key.map(|k| k.trim().to_string());
    if let Some(key) = key.as_deref().filter(|k| !k.is_empty()) {
        app.tmdb(key, "configuration").await?;
    }
    app.store.update(|d| {
        if let Some(url) = url {
            d.settings.jellyfin_url = url;
        }
        if let Some(on) = form.jellyfin_auto_approve {
            d.settings.jellyfin_auto_approve = on;
        }
        if let Some(key) = key {
            d.settings.tmdb_key = key;
        }
        Ok(())
    })?;
    app.forget(Slot::TrendingShows);
    Ok(Json(json!({})))
}

// ---------------------------------------------------------------- download rules

/// The rules, and the indexers of both services as one list.
async fn rules(State(app): AppState, _: Admin) -> Json<Value> {
    let rules = app.store.read(|d| d.settings.rules.clone());
    let list = async |kind: Kind| -> Result<Vec<Value>> {
        let indexers = app.arr(kind)?.get("indexer", &[]).await?;
        Ok(indexers.as_array().cloned().unwrap_or_default())
    };
    let (movies, shows) = tokio::join!(list(Kind::Movie), list(Kind::Show));
    let warnings = warnings(
        &app,
        [(Kind::Movie, movies.as_ref().err()), (Kind::Show, shows.as_ref().err())],
    );
    let mut merged: Vec<Value> = Vec::new();
    let mut seeders = std::collections::BTreeSet::new();
    let mut prowlarr = false;
    for (kind, indexers) in [(Kind::Movie, movies.unwrap_or_default()), (Kind::Show, shows.unwrap_or_default())] {
        for indexer in &indexers {
            let plain = rules::plain_name(indexer);
            let saved = rules.indexers.iter().find(|(n, _)| n.eq_ignore_ascii_case(plain)).map(|(_, level)| *level);
            if rules::is_off(indexer) {
                continue;
            }
            prowlarr |= rules::from_prowlarr(indexer);
            seeders.extend(rules::min_seeders(indexer));
            match merged.iter_mut().find(|m| m.text("name").eq_ignore_ascii_case(plain)) {
                Some(known) => known["services"].as_array_mut().into_iter().for_each(|s| s.push(json!(name(kind)))),
                None => merged.push(json!({
                    "name": plain,
                    "torrent": indexer.text("protocol") == "torrent",
                    "services": [name(kind)],
                    "level": saved.unwrap_or(rules::level(indexer)),
                })),
            }
        }
    }
    merged.sort_by_key(|m| m.text("name").to_lowercase());
    // What it is without a rule, if that's the same everywhere.
    let current = if seeders.len() == 1 { seeders.first().copied() } else { None };
    Json(json!({
        "minSeeders": rules.min_seeders,
        "currentSeeders": current,
        "indexers": merged,
        "prowlarr": prowlarr,
        "active": !rules.is_empty(),
        "warnings": warnings,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RulesForm {
    /// Takes all rules back. Radarr and Sonarr keep the values that they have then.
    #[serde(default)]
    reset: bool,
    min_seeders: Option<i64>,
    #[serde(default)]
    indexers: std::collections::BTreeMap<String, rules::Level>,
}

/// Saves what is in the form. Indexers that aren't in it keep the rule that they have.
async fn save_rules(State(app): AppState, _: Admin, Json(form): Json<RulesForm>) -> Answer {
    if form.min_seeders.is_some_and(|n| !(0..=100_000).contains(&n)) {
        return Err(Error::bad("The number of seeders has to be 0 or more."));
    }
    app.store.update(|d| {
        let rules = &mut d.settings.rules;
        if form.reset {
            *rules = Rules::default();
            return Ok(());
        }
        rules.min_seeders = form.min_seeders;
        for (name, level) in form.indexers {
            rules.indexers.retain(|n, _| !n.eq_ignore_ascii_case(&name));
            rules.indexers.insert(name, level);
        }
        Ok(())
    })?;
    let mut problems = Vec::new();
    for kind in [Kind::Movie, Kind::Show] {
        if app.store.read(|d| service(d, kind).is_set())
            && let Err(e) = app.apply_rules(kind).await
        {
            problems.push(e.message);
        }
    }
    // Lists from before show the old order.
    app.searches.forget();
    Ok(Json(json!({"problems": problems})))
}

// ---------------------------------------------------------------- updates

async fn updates(State(app): AppState, _: Admin) -> Json<Value> {
    Json(app.describe_updates())
}

async fn check_updates(State(app): AppState, _: Admin) -> Answer {
    app.check_for_updates().await?;
    Ok(Json(app.describe_updates()))
}

async fn install_update(State(app): AppState, _: Admin) -> Answer {
    app.install_update()?;
    Ok(Json(app.describe_updates()))
}

#[derive(Deserialize)]
struct UpdatesForm {
    mode: crate::updates::Mode,
}

async fn save_updates(State(app): AppState, _: Admin, Json(form): Json<UpdatesForm>) -> Answer {
    app.store.update(|d| {
        d.settings.updates = form.mode;
        Ok(())
    })?;
    Ok(Json(app.describe_updates()))
}

// ---------------------------------------------------------------- notifications

async fn notifications(State(app): AppState, _: Admin) -> Json<Value> {
    Json(app.describe_channels())
}

async fn add_notification(State(app): AppState, _: Admin, Json(form): Json<notify::Form>) -> Answer {
    app.save_channel(&notify::Form { id: 0, ..form })?;
    Ok(Json(app.describe_channels()))
}

async fn change_notification(State(app): AppState, _: Admin, Path(id): Path<u64>, Json(form): Json<notify::Form>) -> Answer {
    app.save_channel(&notify::Form { id, ..form })?;
    Ok(Json(app.describe_channels()))
}

async fn remove_notification(State(app): AppState, _: Admin, Path(id): Path<u64>) -> Answer {
    app.remove_channel(id)?;
    Ok(Json(app.describe_channels()))
}

async fn try_notification(State(app): AppState, _: Admin, Json(form): Json<notify::Form>) -> Answer {
    app.try_channel(&form).await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct AddressForm {
    address: String,
}

async fn save_address(State(app): AppState, _: Admin, Json(form): Json<AddressForm>) -> Answer {
    let address = clean_url(&form.address)?;
    app.store.update(|d| {
        d.settings.address = address;
        Ok(())
    })?;
    Ok(Json(app.describe_channels()))
}

// ---------------------------------------------------------------- users

async fn users(State(app): AppState, Admin(admin): Admin) -> Json<Value> {
    Json(app.store.read(|d| {
        let list: Vec<Value> = d
            .users
            .iter()
            .map(|u| {
                json!({"id": u.id, "name": u.name, "admin": u.admin, "autoApprove": u.auto_approve,
                    "jellyfin": u.jellyfin_id.is_some(), "me": u.id == admin.id, "created": u.created})
            })
            .collect();
        json!({"users": list})
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewUser {
    name: String,
    password: String,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    auto_approve: bool,
}

impl App {
    pub async fn create_user(&self, name: &str, password: String, admin: bool, auto_approve: bool) -> Result<()> {
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 50 {
            return Err(Error::bad("The name needs 1 to 50 characters."));
        }
        let hash = self.hash(password).await?;
        self.store.update(|d| {
            if d.local_user(&name).is_some() {
                return Err(Error::bad(format!("There's already a user called {name}.")));
            }
            let id = d.next_id();
            d.users.push(User {
                id,
                name,
                password: Some(hash),
                admin,
                auto_approve,
                created: now(),
                ..User::default()
            });
            Ok(())
        })
    }
}

async fn create_user(State(app): AppState, _: Admin, Json(form): Json<NewUser>) -> Answer {
    app.create_user(&form.name, form.password, form.admin, form.auto_approve).await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserChange {
    admin: Option<bool>,
    auto_approve: Option<bool>,
    password: Option<String>,
}

async fn update_user(State(app): AppState, _: Admin, Path(id): Path<u64>, Json(form): Json<UserChange>) -> Answer {
    let hash = match form.password {
        Some(password) => Some(app.hash(password).await?),
        None => None,
    };
    app.store.update(|d| {
        let user = d.users.iter_mut().find(|u| u.id == id);
        let user = user.ok_or_else(|| Error::missing("That user is gone."))?;
        if let Some(on) = form.auto_approve {
            user.auto_approve = on;
        }
        if let Some(on) = form.admin {
            user.admin = on;
        }
        if let Some(hash) = hash {
            if user.jellyfin_id.is_some() {
                return Err(Error::bad("This user signs in with Jellyfin, so the password is there."));
            }
            user.password = Some(hash);
            d.sessions.retain(|s| s.user_id != id);
        }
        need_an_admin(d.admins())
    })?;
    Ok(Json(json!({})))
}

fn need_an_admin(admins: usize) -> Result<()> {
    if admins == 0 {
        return Err(Error::bad("There has to be at least one admin."));
    }
    Ok(())
}

async fn delete_user(State(app): AppState, Admin(admin): Admin, Path(id): Path<u64>) -> Answer {
    if admin.id == id {
        return Err(Error::new(StatusCode::BAD_REQUEST, "You can't delete yourself."));
    }
    app.store.update(|d| {
        d.users.retain(|u| u.id != id);
        d.sessions.retain(|s| s.user_id != id);
        d.requests.retain(|r| r.user_id != id || r.decision != Decision::Pending);
        need_an_admin(d.admins())
    })?;
    app.clear_previews().await;
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(clean_url(" 192.168.1.5:7878/ ").unwrap(), "http://192.168.1.5:7878");
        assert_eq!(clean_url("http://nas/radarr/").unwrap(), "http://nas/radarr");
        assert_eq!(clean_url("").unwrap(), "");
        assert!(clean_url("ftp://nas").is_err());
        assert!(clean_url("http://").is_err());
    }
}
