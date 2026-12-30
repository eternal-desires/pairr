//! Runs the whole program against pretend services and uses it like a browser would.

mod mock;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use mock::*;
use pairr::api::{Connection, router};
use pairr::app::{App, Options};
use pairr::store::Kind;
use pairr::util::{Json, random_hex};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};

struct Pairr {
    app: Arc<App>,
    mock: Mock,
    url: String,
    folder: PathBuf,
}

impl Drop for Pairr {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// One person's browser: it keeps the cookie.
struct Browser {
    http: Client,
    url: String,
    cookie: String,
}

const PASSWORD: &str = "a long password";

impl Pairr {
    /// Running, but not connected to anything.
    async fn empty() -> Pairr {
        Pairr::unconnected(Options::default().patience).await
    }

    async fn unconnected(patience: std::time::Duration) -> Pairr {
        let mock = Mock::start("127.0.0.1:0").await;
        let folder = std::env::temp_dir().join(format!("pairr-api-{}", random_hex(8)));
        let options = Options {
            tmdb_url: mock.url("tmdb"),
            releases_url: mock.url("github"),
            telegram_url: mock.url("telegram"),
            pushover_url: mock.url("pushover"),
            retries: [std::time::Duration::from_millis(30); 2],
            updater: true,
            patience,
            ..Options::default()
        };
        let app = App::new(&folder, options).unwrap();
        app.create_user("admin", PASSWORD.into(), true, true).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let service = router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        Pairr { app, mock, url, folder }
    }

    async fn start() -> Pairr {
        Pairr::with(Options::default().patience).await
    }

    async fn with(patience: std::time::Duration) -> Pairr {
        let pairr = Pairr::unconnected(patience).await;
        for (kind, service, key) in [(Kind::Movie, "radarr", RADARR_KEY), (Kind::Show, "sonarr", SONARR_KEY)] {
            let form = Connection { url: pairr.mock.url(service), key: key.into(), ..Connection::default() };
            pairr.app.connect(kind, form).await.unwrap();
        }
        pairr
    }

    fn visitor(&self) -> Browser {
        Browser { http: Client::new(), url: self.url.clone(), cookie: String::new() }
    }

    async fn admin(&self) -> Browser {
        let mut browser = self.visitor();
        browser.sign_in("admin", PASSWORD, false).await.unwrap();
        browser
    }

    async fn member(&self, name: &str, auto_approve: bool) -> Browser {
        self.app.create_user(name, PASSWORD.into(), false, auto_approve).await.unwrap();
        let mut browser = self.visitor();
        browser.sign_in(name, PASSWORD, false).await.unwrap();
        browser
    }

    /// Pairr remembers answers for a moment. Tests that change the pretend services don't wait for that.
    fn refresh(&self) {
        self.app.forget_everything();
    }
}

type Reply = Result<Value, (StatusCode, String)>;

impl Browser {
    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Reply {
        let mut request = self.http.request(method, format!("{}/api{path}", self.url)).header("X-Pairr", "1").header("Cookie", &self.cookie);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap_or_default();
        if status.is_success() { Ok(body) } else { Err((status, body.text("error").to_string())) }
    }
    async fn get(&self, path: &str) -> Value {
        self.send(Method::GET, path, None).await.unwrap()
    }
    async fn post(&self, path: &str, body: Value) -> Reply {
        self.send(Method::POST, path, Some(body)).await
    }
    async fn put(&self, path: &str, body: Value) -> Reply {
        self.send(Method::PUT, path, Some(body)).await
    }
    async fn delete(&self, path: &str) -> Reply {
        self.send(Method::DELETE, path, None).await
    }
    async fn sign_in(&mut self, name: &str, password: &str, jellyfin: bool) -> Reply {
        let body = json!({"name": name, "password": password, "jellyfin": jellyfin});
        let response = self.http.post(format!("{}/api/login", self.url)).header("X-Pairr", "1").json(&body).send().await.unwrap();
        if let Some(cookie) = response.headers().get("set-cookie") {
            let cookie = cookie.to_str().unwrap();
            assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax"));
            self.cookie = cookie.split(';').next().unwrap().to_string();
        }
        let status = response.status();
        let body: Value = response.json().await.unwrap_or_default();
        if status.is_success() { Ok(body) } else { Err((status, body.text("error").to_string())) }
    }
}

fn state(page: &Value) -> &str {
    page["status"].text("state")
}

fn error(reply: Reply) -> String {
    reply.unwrap_err().1
}

#[tokio::test]
async fn search_mixes_movies_and_shows() {
    let pairr = Pairr::start().await;
    pairr.mock.world().have_movie(DUNE, true, true);
    let admin = pairr.admin().await;
    let found = admin.get("/search?q=dune").await;
    let titles: Vec<(&str, i64, &str)> = found.list("results").iter().map(|r| (r.text("kind"), r.int("year"), state(r))).collect();
    assert_eq!(
        titles,
        [("movie", 2021, "available"), ("movie", 1984, "none"), ("show", 2024, "none"), ("movie", 2024, "none")]
    );
    assert_eq!(found.list("warnings").len(), 0);
    assert_eq!(error(admin.send(Method::GET, "/search?q=%20", None).await), "Type something to search for.");
}

#[tokio::test]
async fn one_service_down_leaves_the_other() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    pairr.mock.world().sonarr_down = true;
    let found = admin.get("/search?q=dune").await;
    assert!(found.list("results").iter().all(|r| r.text("kind") == "movie"));
    assert_eq!(found.list("warnings"), [json!("Sonarr: database is locked")]);
    for page in ["/home", "/queue", "/library"] {
        assert_eq!(admin.get(page).await.list("warnings").len(), 1, "{page}");
    }
    admin.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
}

#[tokio::test]
async fn downloads_a_movie_until_it_is_there() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    let path = format!("/movie/{DUNE}");
    assert_eq!(state(&admin.get(&path).await), "none");
    assert_eq!(admin.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap(), json!({"started": true}));
    {
        let world = pairr.mock.world();
        let movie = world.movie(DUNE);
        assert_eq!((movie.int("qualityProfileId"), movie.text("rootFolderPath")), (4, "/media/movies"));
        assert_eq!((movie.flag("monitored"), movie.text("minimumAvailability")), (true, "released"));
    }
    let page = admin.get(&path).await;
    assert_eq!((state(&page), page["status"].num("progress")), ("downloading", 0.25));

    let queue = admin.get("/queue").await;
    let item = &queue.list("items")[0];
    assert_eq!((item.text("title"), item.text("detail"), item.text("stage")), ("Dune", "2021", "downloading"));
    assert_eq!((item.int("secondsLeft"), item.text("client")), (860, "qBittorrent"));

    pairr.mock.world().finish(|_| true);
    // Only the queue is asked again. That it's now empty has to be enough to refresh the library.
    pairr.app.forget(pairr::app::Slot::Queue(Kind::Show));
    tokio::time::sleep(std::time::Duration::from_millis(4100)).await;
    assert_eq!(admin.get("/queue").await.list("items").len(), 0);
    let page = admin.get(&path).await;
    assert_eq!((state(&page), page.text("quality"), page.num("sizeOnDisk")), ("available", "Bluray-1080p", 9.8e9));
    assert_eq!(admin.get("/home").await.list("recent")[0].text("title"), "Dune");
    assert_eq!(error(admin.post("/download", json!({"kind": "movie", "id": DUNE})).await), "That movie is already in the library.");
}

#[tokio::test]
async fn admins_choose_quality_and_folder() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    let options = admin.get("/options/show").await;
    assert_eq!((options.list("folders").len(), options.int("profileId")), (2, 4));
    admin.post("/download", json!({"kind": "show", "id": FRIEREN, "seasons": [1], "profileId": 5, "rootFolder": "/media/anime"})).await.unwrap();
    let show = pairr.mock.world().show(FRIEREN);
    assert_eq!((show.int("qualityProfileId"), show.text("rootFolderPath"), show.text("seriesType")), (5, "/media/anime", "anime"));
    assert_eq!(show.text("monitorNewItems"), "none");
    let refused = admin.post("/download", json!({"kind": "movie", "id": DUNE, "rootFolder": "/nope"})).await;
    assert_eq!(error(refused), "Radarr: Root folder does not exist");

    // Members can send the same fields, but they don't count.
    let member = pairr.member("mia", true).await;
    member.post("/download", json!({"kind": "movie", "id": DUNE, "profileId": 5})).await.unwrap();
    assert_eq!(pairr.mock.world().movie(DUNE).int("qualityProfileId"), 4);
    assert!(member.send(Method::GET, "/options/movie", None).await.is_err());
}

#[tokio::test]
async fn downloads_only_the_picked_seasons() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    let path = format!("/show/{BREAKING_BAD}");
    let page = admin.get(&path).await;
    assert_eq!(page.list("seasons").len(), 6);
    assert_eq!(error(admin.post("/download", json!({"kind": "show", "id": BREAKING_BAD})).await), "Pick at least one season.");
    assert_eq!(
        error(admin.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [9]})).await),
        "Sonarr doesn't list a season 9 for this show."
    );
    admin.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [2, 1]})).await.unwrap();
    let states = |page: &Value| -> Vec<String> { page.list("seasons").iter().map(|s| state(s).to_string()).collect() };
    assert_eq!(states(&admin.get(&path).await), ["none", "downloading", "downloading", "none", "none", "none"]);

    // Two packs, although Sonarr lists every episode.
    let queue = admin.get("/queue").await;
    let details: Vec<&str> = queue.list("items").iter().map(|i| i.text("detail")).collect();
    assert_eq!(details, ["Season 1, 7 episodes", "Season 2, 13 episodes"]);

    pairr.mock.world().finish(|_| true);
    pairr.refresh();
    let page = admin.get(&path).await;
    assert_eq!((state(&page), states(&page)), ("partial", ["none", "available", "available", "none", "none", "none"].map(String::from).to_vec()));

    // More of a show that is already there.
    admin.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [3]})).await.unwrap();
    assert_eq!(pairr.mock.world().command_names(), ["SeasonSearch"]);
    assert_eq!(states(&admin.get(&path).await)[3..], ["downloading", "none", "none"]);
}

#[tokio::test]
async fn all_seasons_include_future_ones() {
    let pairr = Pairr::start().await;
    pairr.admin().await.post("/download", json!({"kind": "show", "id": SEVERANCE, "seasons": [1, 2]})).await.unwrap();
    let show = pairr.mock.world().show(SEVERANCE);
    assert_eq!((show.text("monitorNewItems"), show.text("seriesType")), ("all", "standard"));
}

#[tokio::test]
async fn a_show_that_was_off_only_starts_what_was_picked() {
    let pairr = Pairr::start().await;
    {
        let mut world = pairr.mock.world();
        // Off as a whole, though its seasons are on, and one episode of season 2 is off by itself.
        let id = world.have_show(BREAKING_BAD, &[1, 2, 3, 4, 5], &[]);
        world.series[0]["monitored"] = json!(false);
        let single = world.episodes.iter_mut().find(|e| e.int("seriesId") == id && e.int("seasonNumber") == 2).unwrap();
        single["monitored"] = json!(false);
    }
    let admin = pairr.admin().await;
    assert_eq!(state(&admin.get(&format!("/show/{BREAKING_BAD}")).await), "none");
    admin.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [2]})).await.unwrap();
    let world = pairr.mock.world();
    let on: Vec<i64> = world.show(BREAKING_BAD).list("seasons").iter().filter(|s| s.flag("monitored")).map(|s| s.int("seasonNumber")).collect();
    assert_eq!(on, [2]);
    assert!(world.episodes.iter().all(|e| e.flag("monitored") == (e.int("seasonNumber") == 2)));
}

#[tokio::test]
async fn requests_wait_for_an_admin() {
    let pairr = Pairr::start().await;
    let (admin, mia, bob) = (pairr.admin().await, pairr.member("mia", false).await, pairr.member("bob", false).await);
    let ask = json!({"kind": "show", "id": BREAKING_BAD, "seasons": [1]});
    assert_eq!(mia.post("/download", ask.clone()).await.unwrap(), json!({"started": false}));
    // Asking again adds to the open request.
    mia.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [2, 1]})).await.unwrap();
    bob.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    assert!(pairr.mock.world().series.is_empty());
    assert_eq!(state(&mia.get(&format!("/show/{BREAKING_BAD}")).await), "pending");
    assert_eq!(admin.get("/me").await.int("pending"), 2);
    assert_eq!(mia.get("/me").await.int("pending"), 0);

    // Everyone sees their own, admins see all.
    let list = mia.get("/requests").await;
    let mine = &list.list("requests")[0];
    assert_eq!((list.list("requests").len(), &mine["seasons"]), (1, &json!([1, 2])));
    let all = admin.get("/requests").await;
    assert_eq!(all.list("requests").len(), 2);
    let (for_dune, for_show) = (all.list("requests")[0].int("id"), mine.int("id"));

    // Members can neither decide nor touch what isn't theirs.
    assert_eq!(mia.post(&format!("/requests/{for_show}"), json!({"approve": true})).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert!(mia.delete(&format!("/requests/{for_dune}")).await.is_err());

    admin.post(&format!("/requests/{for_show}"), json!({"approve": true})).await.unwrap();
    assert_eq!(state(&mia.get("/requests").await.list("requests")[0]), "downloading");
    admin.post(&format!("/requests/{for_dune}"), json!({"approve": false, "reason": "We have it on disc"})).await.unwrap();
    let denied = bob.get("/requests").await;
    let denied = &denied.list("requests")[0];
    assert_eq!((denied.text("decision"), denied.text("reason"), state(denied)), ("denied", "We have it on disc", "none"));
    assert_eq!(error(admin.post(&format!("/requests/{for_dune}"), json!({"approve": true})).await), "Someone already decided on that request.");
    assert!(pairr.mock.world().movies.is_empty());
}

#[tokio::test]
async fn a_request_stays_open_if_it_cannot_be_started() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    mia.post("/download", json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await.unwrap();
    pairr.mock.world().sonarr_down = true;
    let id = admin.get("/requests").await.list("requests")[0].int("id");
    assert_eq!(error(admin.post(&format!("/requests/{id}"), json!({"approve": true})).await), "Sonarr: database is locked");
    assert_eq!(admin.get("/requests").await.list("requests")[0].text("decision"), "pending");
    mia.delete(&format!("/requests/{id}")).await.unwrap();
    assert!(admin.get("/requests").await.list("requests").is_empty());
}

#[tokio::test]
async fn an_admin_download_settles_open_requests() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    mia.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    admin.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    assert_eq!(mia.get("/requests").await.list("requests")[0].text("decision"), "approved");
    assert_eq!(admin.get("/me").await.int("pending"), 0);
}

#[tokio::test]
async fn picks_a_release_by_hand() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    let found = admin.post("/releases", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    let releases = found.list("releases");
    assert_eq!(releases.len(), 3);
    assert_eq!(releases[2].list("rejections"), [json!("Bluray-2160p is not wanted in profile")]);
    assert!(!found.to_string().contains("PRIVATE"), "download links can hold private keys");
    // It was added, but nothing was searched for or downloaded yet.
    assert_eq!(state(&admin.get(&format!("/movie/{DUNE}")).await), "wanted");
    assert!(pairr.mock.world().movie_queue.is_empty());

    let gone = admin.post("/releases/grab", json!({"kind": "movie", "guid": "old", "indexerId": 3})).await;
    assert_eq!(error(gone), "Radarr: Couldn't find requested release in cache, try searching again");
    admin.post("/releases/grab", json!({"kind": "movie", "guid": "rel-2", "indexerId": 3})).await.unwrap();
    assert_eq!(admin.get("/queue").await.list("items")[0].text("release"), "rel-2");

    admin.post("/releases", json!({"kind": "show", "id": SEVERANCE, "seasons": [2]})).await.unwrap();
    admin.post("/releases/grab", json!({"kind": "show", "guid": "s2-rel-1", "indexerId": 3})).await.unwrap();
    assert_eq!(admin.get("/queue").await.list("items")[1].text("detail"), "Season 2, 4 episodes");
    let member = pairr.member("mia", true).await;
    assert!(member.post("/releases", json!({"kind": "movie", "id": DUNE})).await.is_err());
}

#[tokio::test]
async fn cancels_or_tries_another_release() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    admin.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    let first = async || admin.get("/queue").await.list("items").first().cloned();
    let item = first().await.unwrap();
    admin.post("/queue/cancel", json!({"service": "movie", "ids": item["ids"], "tryAnother": true})).await.unwrap();
    let item = first().await.unwrap();
    assert_eq!(item.text("release"), "Another.Release.1080p");
    let member = pairr.member("mia", true).await;
    let cancel = json!({"service": "movie", "ids": item["ids"], "tryAnother": false});
    assert!(member.post("/queue/cancel", cancel.clone()).await.is_err());
    admin.post("/queue/cancel", cancel.clone()).await.unwrap();
    assert!(first().await.is_none());
    assert!(!pairr.mock.world().movie(DUNE).flag("monitored"));
    assert_eq!(state(&admin.get(&format!("/movie/{DUNE}")).await), "none");
    assert_eq!(error(admin.post("/queue/cancel", cancel).await), "That download is no longer in the queue.");

    // Stopping a season pack turns off its episodes, so that they aren't picked up again.
    admin.post("/download", json!({"kind": "show", "id": PROPHECY, "seasons": [1]})).await.unwrap();
    let item = first().await.unwrap();
    assert_eq!(item.list("ids").len(), 6);
    admin.post("/queue/cancel", json!({"service": "show", "ids": item["ids"], "tryAnother": false})).await.unwrap();
    assert!(first().await.is_none());
    assert!(pairr.mock.world().episodes.iter().all(|e| !e.flag("monitored")));
}

#[tokio::test]
async fn home_and_discover() {
    let pairr = Pairr::start().await;
    {
        let mut world = pairr.mock.world();
        world.have_movie(MATRIX, true, true);
        world.have_show(BREAKING_BAD, &[1, 2, 3, 4, 5], &[1, 2, 3, 4, 5]);
        world.have_show(SEVERANCE, &[2], &[]);
        world.have_movie(UNRELEASED, false, true);
    }
    let admin = pairr.admin().await;
    let home = admin.get("/home").await;
    let recent: Vec<&str> = home.list("recent").iter().map(|r| r.text("title")).collect();
    assert_eq!(recent, ["The Matrix", "Breaking Bad"]);
    let upcoming: Vec<(&str, &str)> = home.list("upcoming").iter().map(|u| (u.text("title"), u.text("detail"))).collect();
    assert_eq!(upcoming, [("Severance", "S02E04 Chapter 4"), ("Severance", "S02E05 Chapter 5"), ("Severance", "S02E06 Chapter 6"), ("The Long Signal", "In cinemas")]);

    let discover = admin.get("/discover").await;
    assert!(!discover.list("trendingMovies").is_empty());
    assert!(discover.list("recommended").iter().all(|m| m.text("title") != "The Matrix"));
    assert!(discover.list("trendingShows").is_empty(), "needs a TMDB key");
    assert_eq!(error(admin.put("/settings", json!({"tmdbKey": "wrong"})).await), "TMDB didn't accept the key.");
    admin.put("/settings", json!({"tmdbKey": TMDB_KEY})).await.unwrap();
    let discover = admin.get("/discover").await;
    let trending = discover.list("trendingShows");
    // Known shows go by their TVDB id right away, the others are looked up when opened.
    assert_eq!((&trending[0]["id"], state(&trending[0])), (&json!(BREAKING_BAD), "available"));
    assert_eq!(trending[2]["id"], json!("tmdb-90228"));
    let page = admin.get("/show/tmdb-90228").await;
    assert_eq!((page.int("id"), page.text("title")), (PROPHECY, "Dune: Prophecy"));
}

#[tokio::test]
async fn jellyfin_accounts() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    let mut visitor = pairr.visitor();
    assert_eq!(visitor.get("/login").await, json!({"jellyfin": false}));
    assert_eq!(error(admin.put("/settings", json!({"jellyfinUrl": pairr.mock.url("radarr")})).await), "Something answered at that address, but not Jellyfin.");
    admin.put("/settings", json!({"jellyfinUrl": pairr.mock.url("jellyfin/")})).await.unwrap();
    assert_eq!(visitor.get("/login").await, json!({"jellyfin": true}));

    assert_eq!(visitor.sign_in("Mia", "wrong", true).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
    visitor.sign_in("Mia", JELLYFIN_PASSWORD, true).await.unwrap();
    let me = visitor.get("/me").await;
    assert_eq!((me.text("name"), me.flag("admin"), me.flag("canDownload")), ("mia", false, false));
    // The second time it's the same user, and a Jellyfin account named "admin" isn't Pairr's admin.
    visitor.sign_in("mia", JELLYFIN_PASSWORD, true).await.unwrap();
    assert_eq!(visitor.get("/me").await["id"], me["id"]);
    visitor.sign_in("admin", JELLYFIN_PASSWORD, true).await.unwrap();
    assert!(!visitor.get("/me").await.flag("admin"));
    assert_eq!(admin.get("/users").await.list("users").len(), 3);
    assert!(visitor.put("/me/password", json!({"current": "x", "new": "something long"})).await.is_err());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(pairr.mock.world().jellyfin_sessions, 0, "sessions in Jellyfin are closed again");
}

#[tokio::test]
async fn signing_in_and_out() {
    let pairr = Pairr::start().await;
    let mut visitor = pairr.visitor();
    for path in ["/me", "/search?q=dune", "/home", "/queue", "/requests", "/settings", "/users", "/library", "/movie/603"] {
        assert_eq!(visitor.send(Method::GET, path, None).await.unwrap_err().0, StatusCode::UNAUTHORIZED, "{path}");
    }
    assert_eq!(error(visitor.sign_in("admin", "wrong password", false).await), "That name and password don't match.");
    assert_eq!(error(visitor.sign_in("nobody", "wrong password", false).await), "That name and password don't match.");
    visitor.sign_in("ADMIN", PASSWORD, false).await.unwrap();
    assert_eq!(visitor.get("/me").await.text("name"), "admin");

    // Without the header it could be a form on another site.
    let forged = visitor.http.post(format!("{}/api/logout", pairr.url)).header("Cookie", &visitor.cookie).send().await.unwrap();
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);

    let other = pairr.admin().await;
    assert_eq!(error(visitor.put("/me/password", json!({"current": "nope", "new": "another password"})).await), "The current password isn't right.");
    assert!(visitor.put("/me/password", json!({"current": PASSWORD, "new": "short"})).await.is_err());
    visitor.put("/me/password", json!({"current": PASSWORD, "new": "another password"})).await.unwrap();
    assert!(other.send(Method::GET, "/me", None).await.is_err(), "other sessions end with the old password");
    let mut again = pairr.visitor();
    again.sign_in("admin", "another password", false).await.unwrap();
    again.post("/logout", json!({})).await.unwrap();
    assert!(again.send(Method::GET, "/me", None).await.is_err());

    for _ in 0..8 {
        let _ = again.sign_in("mia", "guess", false).await;
    }
    assert_eq!(again.sign_in("mia", "guess", false).await.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn managing_users() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    for (method, path) in [(Method::GET, "/users"), (Method::GET, "/settings"), (Method::DELETE, "/users/1"), (Method::DELETE, "/settings/movie")] {
        assert_eq!(mia.send(method, path, None).await.unwrap_err().0, StatusCode::FORBIDDEN);
    }
    let users = admin.get("/users").await;
    let id = users.list("users")[1].int("id");
    assert!(!users.to_string().contains("argon2"));
    assert!(error(admin.post("/users", json!({"name": "MIA", "password": PASSWORD})).await).contains("already"));
    admin.put(&format!("/users/{id}"), json!({"autoApprove": true})).await.unwrap();
    assert!(mia.get("/me").await.flag("canDownload"));
    let own = users.list("users")[0].int("id");
    assert_eq!(error(admin.put(&format!("/users/{own}"), json!({"admin": false})).await), "There has to be at least one admin.");
    assert!(admin.delete(&format!("/users/{own}")).await.is_err());
    admin.delete(&format!("/users/{id}")).await.unwrap();
    assert_eq!(mia.send(Method::GET, "/me", None).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn connecting_services() {
    let pairr = Pairr::empty().await;
    let admin = pairr.admin().await;
    let me = admin.get("/me").await;
    assert_eq!((me.flag("radarr"), me.flag("sonarr")), (false, false));
    assert!(error(admin.send(Method::GET, "/search?q=dune", None).await).contains("isn't connected yet"));

    let radarr = pairr.mock.url("radarr");
    let connect = async |url: &str, key: &str| admin.put("/settings/movie", json!({"url": url, "key": key})).await;
    assert_eq!(error(connect(&radarr, "").await), "Radarr needs an address and an API key.");
    assert_eq!(error(connect(&radarr, "wrong").await), "Radarr didn't accept the API key.");
    assert!(error(connect(&pairr.mock.url(""), RADARR_KEY).await).contains("URL base"));
    assert!(error(connect("127.0.0.1:1", RADARR_KEY).await).contains("can't be reached"));
    assert!(error(connect("ftp://x", RADARR_KEY).await).contains("http://"));
    // Radarr and Sonarr mixed up.
    let mixed = admin.put("/settings/movie", json!({"url": pairr.mock.url("sonarr"), "key": SONARR_KEY})).await;
    assert_eq!(error(mixed), "That's the address of Sonarr, not Radarr.");
    assert!(!admin.get("/me").await.flag("radarr"), "nothing is saved unless it works");

    let done = connect(&format!("{radarr}/"), RADARR_KEY).await.unwrap();
    assert_eq!((done.flag("connected"), done["options"].int("profileId"), done["options"].text("rootFolder")), (true, 4, "/media/movies"));
    // Later changes don't need the key again, and it's never sent out.
    admin.put("/settings/movie", json!({"profileId": 5})).await.unwrap();
    let settings = admin.get("/settings").await;
    assert_eq!(settings["movie"]["options"].int("profileId"), 5);
    assert!(!settings.to_string().contains(RADARR_KEY));
    // One of the two is enough.
    assert_eq!(admin.get("/search?q=dune").await.list("warnings").len(), 0);
    admin.delete("/settings/movie").await.unwrap();
    assert!(!admin.get("/me").await.flag("radarr"));
}

#[tokio::test]
async fn serves_the_interface() {
    let pairr = Pairr::empty().await;
    let http = Client::new();
    let page = http.get(&pairr.url).send().await.unwrap();
    assert!(page.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    assert!(page.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'self'"));
    let tag = page.headers()["etag"].clone();
    let again = http.get(&pairr.url).header("If-None-Match", tag).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    for path in ["/app.js", "/app.css", "/icon.svg", "/manifest.json", "/api/health"] {
        assert!(http.get(format!("{}{path}", pairr.url)).send().await.unwrap().status().is_success(), "{path}");
    }
}

/// Files a request as mia and returns its id.
async fn ask(mia: &Browser, body: Value) -> i64 {
    mia.post("/download", body).await.unwrap();
    let list = mia.get("/requests").await;
    list.list("requests")[0].int("id")
}

#[tokio::test]
async fn an_admin_picks_the_release_of_a_requested_movie() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE})).await;
    let path = format!("/requests/{id}/releases");
    assert_eq!(mia.post(&path, json!({})).await.unwrap_err().0, StatusCode::FORBIDDEN);
    let found = admin.post(&path, json!({})).await.unwrap();
    assert_eq!(found.list("releases").len(), 3);
    assert!(!found.to_string().contains("PRIVATE"));

    // Looking doesn't approve anything: Radarr has the movie now, but switched off.
    assert!(!pairr.mock.world().movie(DUNE).flag("monitored"));
    assert!(pairr.mock.world().movie_queue.is_empty());
    assert_eq!(state(&admin.get(&format!("/movie/{DUNE}")).await), "pending");
    assert!(admin.get("/library").await.list("items").is_empty());

    // A second look doesn't search again unless it's asked to.
    let searches = || pairr.mock.world().command_names().iter().filter(|c| **c == "release").count();
    admin.post(&path, json!({})).await.unwrap();
    assert_eq!(searches(), 1);
    admin.post(&path, json!({"again": true})).await.unwrap();
    assert_eq!(searches(), 2);

    // A release that is gone leaves the request open.
    let pick = |guids: &[&str]| json!({"approve": true, "picks": guids.iter().map(|g| json!({"guid": g, "indexerId": 3})).collect::<Vec<_>>()});
    let decide = format!("/requests/{id}");
    assert!(error(admin.post(&decide, pick(&["old"])).await).contains("try searching again"));
    assert_eq!(error(admin.post(&decide, pick(&["rel-1", "rel-2"])).await), "Pick one release for a movie.");
    assert_eq!(admin.get("/requests").await.list("requests")[0].text("decision"), "pending");
    assert!(!pairr.mock.world().movie(DUNE).flag("monitored"));

    assert_eq!(admin.post(&decide, pick(&["rel-2"])).await.unwrap(), json!({"problems": []}));
    let queue = admin.get("/queue").await;
    let names: Vec<&str> = queue.list("items").iter().map(|i| i.text("release")).collect();
    assert_eq!(names, ["rel-2"], "exactly the picked one, and no search for another");
    assert!(!pairr.mock.world().command_names().contains(&"MoviesSearch"));
    assert!(pairr.mock.world().movie(DUNE).flag("monitored"));
    let request = &mia.get("/requests").await.list("requests")[0].clone();
    assert_eq!((request.text("decision"), state(request)), ("approved", "downloading"));
    assert!(pairr.app.store.read(|d| d.previews.is_empty()));
}

#[tokio::test]
async fn an_admin_picks_releases_season_by_season() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    let id = ask(&mia, json!({"kind": "show", "id": BREAKING_BAD, "seasons": [1, 2, 3]})).await;
    let path = format!("/requests/{id}/releases");
    assert_eq!(error(admin.post(&path, json!({"season": 4})).await), "That season isn't part of the request.");
    // Sonarr needs a moment to list the episodes of a new show, and finds nothing before that.
    let found = admin.post(&path, json!({"season": 2})).await.unwrap();
    assert_eq!(found.list("releases")[0].text("guid"), "s2-rel-1");
    admin.post(&path, json!({"season": 1})).await.unwrap();
    {
        let world = pairr.mock.world();
        let show = world.show(BREAKING_BAD);
        assert!(!show.flag("monitored") && show.list("seasons").iter().all(|s| !s.flag("monitored")));
        assert!(world.episodes.iter().all(|e| !e.flag("monitored")) && world.show_queue.is_empty());
    }
    let decide = format!("/requests/{id}");
    let wrong = json!({"approve": true, "picks": [{"guid": "s2-rel-1", "indexerId": 3, "season": 5}]});
    assert!(error(admin.post(&decide, wrong).await).contains("wasn't asked for"));

    // Two seasons by hand, and Sonarr looks for the third.
    let picks = json!([{"guid": "s1-rel-2", "indexerId": 3, "season": 1}, {"guid": "s2-rel-1", "indexerId": 3, "season": 2}]);
    admin.post(&decide, json!({"approve": true, "picks": picks})).await.unwrap();
    let world = pairr.mock.world();
    let searched: Vec<i64> = world.commands.iter().filter(|c| c.text("name") == "SeasonSearch").map(|c| c.int("seasonNumber")).collect();
    assert_eq!(searched, [3]);
    let on: Vec<i64> = world.show(BREAKING_BAD).list("seasons").iter().filter(|s| s.flag("monitored")).map(|s| s.int("seasonNumber")).collect();
    assert_eq!((world.show(BREAKING_BAD).flag("monitored"), on), (true, vec![1, 2, 3]));
    assert!(world.episodes.iter().all(|e| e.flag("monitored") == [1, 2, 3].contains(&e.int("seasonNumber"))));
    let mut loading: Vec<i64> = world.show_queue.iter().map(|q| q.int("seasonNumber")).collect();
    loading.dedup();
    assert_eq!(loading, [1, 2, 3]);
}

#[tokio::test]
async fn a_pick_that_fails_later_does_not_undo_the_approval() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    let id = ask(&mia, json!({"kind": "show", "id": BREAKING_BAD, "seasons": [1, 2]})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({"season": 1})).await.unwrap();
    let picks = json!([{"guid": "s1-rel-1", "indexerId": 3, "season": 1}, {"guid": "gone", "indexerId": 3, "season": 2}]);
    let done = admin.post(&format!("/requests/{id}"), json!({"approve": true, "picks": picks})).await.unwrap();
    assert_eq!(done["problems"], json!(["Sonarr: Couldn't find requested release in cache, try searching again"]));
    assert_eq!(mia.get("/requests").await.list("requests")[0].text("decision"), "approved");
    assert!(pairr.mock.world().show(BREAKING_BAD).flag("monitored"));
}

#[tokio::test]
async fn titles_that_were_only_looked_at_leave_no_trace() {
    let pairr = Pairr::start().await;
    let (admin, mia, bob) = (pairr.admin().await, pairr.member("mia", false).await, pairr.member("bob", false).await);
    // Denied, and withdrawn while someone else still waits for it.
    let show = ask(&mia, json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await;
    let movie = ask(&mia, json!({"kind": "movie", "id": DUNE})).await;
    let other = ask(&bob, json!({"kind": "movie", "id": DUNE})).await;
    admin.post(&format!("/requests/{show}/releases"), json!({"season": 1})).await.unwrap();
    admin.post(&format!("/requests/{movie}/releases"), json!({})).await.unwrap();
    let count = || {
        let world = pairr.mock.world();
        (world.series.len(), world.movies.len())
    };
    assert_eq!(count(), (1, 1));
    admin.post(&format!("/requests/{show}"), json!({"approve": false})).await.unwrap();
    assert!(pairr.mock.world().series.is_empty());
    mia.delete(&format!("/requests/{movie}")).await.unwrap();
    assert_eq!(pairr.mock.world().movies.len(), 1, "bob still wants it");
    admin.post(&format!("/requests/{other}"), json!({"approve": false})).await.unwrap();
    assert!(pairr.mock.world().movies.is_empty());

    // What was in the library before stays, switched on or not.
    pairr.mock.world().have_movie(MATRIX, false, false);
    pairr.refresh();
    let id = ask(&mia, json!({"kind": "movie", "id": MATRIX})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({})).await.unwrap();
    admin.post(&format!("/requests/{id}"), json!({"approve": false})).await.unwrap();
    assert!(!pairr.mock.world().movie(MATRIX).flag("monitored"));

    // So does a preview that someone switched on in Radarr itself.
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE_TWO})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({})).await.unwrap();
    for movie in pairr.mock.world().movies.iter_mut() {
        movie["monitored"] = json!(true);
    }
    admin.post(&format!("/requests/{id}"), json!({"approve": false})).await.unwrap();
    assert_eq!(pairr.mock.world().movies.len(), 2);

    // Without Sonarr the decision still counts, and the next one cleans up.
    let id = ask(&mia, json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({"season": 1})).await.unwrap();
    pairr.mock.world().sonarr_down = true;
    admin.post(&format!("/requests/{id}"), json!({"approve": false})).await.unwrap();
    pairr.mock.world().sonarr_down = false;
    assert_eq!(pairr.mock.world().series.len(), 1);
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE})).await;
    mia.delete(&format!("/requests/{id}")).await.unwrap();
    assert!(pairr.mock.world().series.is_empty());
}

#[tokio::test]
async fn approving_after_a_look_can_still_be_left_to_radarr_and_sonarr() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({})).await.unwrap();
    admin.post(&format!("/requests/{id}"), json!({"approve": true})).await.unwrap();
    assert!(pairr.mock.world().command_names().contains(&"MoviesSearch"));
    let id = ask(&mia, json!({"kind": "show", "id": PROPHECY, "seasons": [1]})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({"season": 1})).await.unwrap();
    admin.post(&format!("/requests/{id}"), json!({"approve": true})).await.unwrap();
    assert_eq!(admin.get("/queue").await.list("items").len(), 2);
    assert!(pairr.app.store.read(|d| d.previews.is_empty()));
}

#[tokio::test]
async fn a_slow_search_goes_on_between_requests() {
    let pairr = Pairr::with(std::time::Duration::from_millis(150)).await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE})).await;
    pairr.mock.world().search_time = std::time::Duration::from_millis(500);
    let path = format!("/requests/{id}/releases");
    let mut rounds = 0;
    let found = loop {
        let answer = admin.post(&path, json!({})).await.unwrap();
        if !answer.flag("searching") {
            break answer;
        }
        rounds += 1;
    };
    assert!((2..10).contains(&rounds), "{rounds}");
    assert_eq!(found.list("releases").len(), 3);
    assert_eq!(pairr.mock.world().command_names(), ["release"], "one search, however often the page asks");

    // An error arrives once, and the next look starts over.
    pairr.mock.world().search_time = Default::default();
    let id = ask(&mia, json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await;
    pairr.mock.world().sonarr_down = true;
    let path = format!("/requests/{id}/releases");
    assert_eq!(error(admin.post(&path, json!({"season": 1})).await), "Sonarr: database is locked");
    pairr.mock.world().sonarr_down = false;
    let found = loop {
        let answer = admin.post(&path, json!({"season": 1})).await.unwrap();
        if !answer.flag("searching") {
            break answer;
        }
    };
    assert_eq!(found.list("releases").len(), 3);
}

#[tokio::test]
async fn a_promised_jellyfin_account_becomes_an_admin_once() {
    let pairr = Pairr::start().await;
    let admin = pairr.admin().await;
    admin.put("/settings", json!({"jellyfinUrl": pairr.mock.url("jellyfin")})).await.unwrap();
    let promise = |name: &str| {
        pairr.app.store.update(|d| {
            d.settings.jellyfin_admins.push(name.into());
            Ok(())
        })
    };
    promise("Noah").unwrap();
    let mut visitor = pairr.visitor();
    assert!(visitor.sign_in("noah", "wrong", true).await.is_err());
    visitor.sign_in("mia", JELLYFIN_PASSWORD, true).await.unwrap();
    assert!(!visitor.get("/me").await.flag("admin"));
    visitor.sign_in("noah", JELLYFIN_PASSWORD, true).await.unwrap();
    assert!(visitor.get("/me").await.flag("admin"));
    assert!(pairr.app.store.read(|d| d.settings.jellyfin_admins.is_empty()), "the name is used up");

    // Taking the rights away later lasts.
    let users = admin.get("/users").await;
    let id = users.list("users").iter().find(|u| u.text("name") == "noah").unwrap().int("id");
    admin.put(&format!("/users/{id}"), json!({"admin": false})).await.unwrap();
    visitor.sign_in("noah", JELLYFIN_PASSWORD, true).await.unwrap();
    assert!(!visitor.get("/me").await.flag("admin"));
    // It also works for an account that Pairr knows already.
    promise("NOAH").unwrap();
    visitor.sign_in("noah", JELLYFIN_PASSWORD, true).await.unwrap();
    assert!(visitor.get("/me").await.flag("admin"));
}

#[tokio::test]
async fn an_update_reaches_browsers_behind_a_proxy() {
    let pairr = Pairr::empty().await;
    let http = Client::new();
    let get = async |path: &str| http.get(format!("{}/{path}", pairr.url)).send().await.unwrap();
    let page = get("").await;
    assert_eq!(page.headers()["cache-control"], "no-cache");
    let page = page.text().await.unwrap();
    let admin = pairr.admin().await;
    let build = admin.get("/me").await.text("build").to_string();
    assert_eq!(build.len(), 12);
    // Every file has the build in its address, so that no cache can hand out an old one.
    for file in ["app.js", "app.css", "icon.svg", "manifest.json"] {
        assert!(page.contains(&format!("\"{file}?v={build}\"")), "{file}");
        assert!(get(&format!("{file}?v={build}")).await.headers()["cache-control"].to_str().unwrap().contains("immutable"));
        assert_eq!(get(&format!("{file}?v=000000000000")).await.headers()["cache-control"], "no-cache");
        assert_eq!(get(file).await.headers()["cache-control"], "no-cache");
    }
}

fn indexer(list: &[Value], name: &str) -> (i64, bool, i64) {
    let found = list.iter().find(|i| i.text("name").starts_with(name)).unwrap();
    let seeders = found.list("fields").iter().find(|f| f.text("name") == "minimumSeeders").map_or(-1, |f| f.int("value"));
    (found.int("priority"), found.flag("enableAutomaticSearch"), seeders)
}

#[tokio::test]
async fn download_rules_reach_radarr_and_sonarr() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", true).await);
    assert_eq!(mia.send(Method::GET, "/rules", None).await.unwrap_err().0, StatusCode::FORBIDDEN);
    let rules = admin.get("/rules").await;
    assert_eq!((rules.flag("active"), rules.flag("prowlarr"), rules.int("currentSeeders")), (false, true, 1));
    let names: Vec<&str> = rules.list("indexers").iter().map(|i| i.text("name")).collect();
    assert_eq!(names, ["Nyaa", "TorrentLeech", "Usenet Crawler"]);
    assert_eq!(rules.list("indexers")[0]["services"], json!(["Radarr", "Sonarr"]));

    assert!(error(admin.put("/rules", json!({"minSeeders": -1})).await).contains("0 or more"));
    let form = json!({"minSeeders": 5, "indexers": {"Nyaa": "first", "TorrentLeech": "never"}});
    assert_eq!(admin.put("/rules", form).await.unwrap(), json!({"problems": []}));
    let check = || {
        let world = pairr.mock.world();
        for list in [&world.movie_indexers, &world.show_indexers] {
            assert_eq!(indexer(list, "Nyaa"), (10, true, 5));
            assert_eq!(indexer(list, "TorrentLeech"), (25, false, 5));
        }
        assert_eq!(indexer(&world.movie_indexers, "Usenet Crawler"), (25, true, -1));
    };
    check();
    let rules = admin.get("/rules").await;
    assert_eq!((rules.int("minSeeders"), rules.list("indexers")[1].text("level")), (5, "never"));

    // Prowlarr puts its own values back. The next search that Pairr starts comes after the rules.
    pairr.mock.world().movie_indexers = indexers(&["Nyaa", "TorrentLeech", "Usenet Crawler"]);
    mia.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    check();
    pairr.mock.world().show_indexers = indexers(&["TorrentLeech", "Nyaa"]);
    admin.post("/releases", json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await.unwrap();
    check();

    // Clearing the seeders keeps what is set for the indexers.
    admin.put("/rules", json!({"minSeeders": null})).await.unwrap();
    assert_eq!(admin.get("/rules").await.list("indexers")[1].text("level"), "never");
    // One service that is down doesn't stop the other.
    pairr.mock.world().sonarr_down = true;
    let answer = admin.put("/rules", json!({"minSeeders": 8, "indexers": {"torrentleech": "normal"}})).await.unwrap();
    assert_eq!(answer["problems"], json!(["Sonarr: database is locked"]));
    pairr.mock.world().sonarr_down = false;
    assert_eq!(indexer(&pairr.mock.world().movie_indexers, "TorrentLeech"), (25, true, 8));

    admin.put("/rules", json!({"reset": true})).await.unwrap();
    let rules = admin.get("/rules").await;
    assert_eq!((rules.flag("active"), rules["minSeeders"].is_null()), (false, true));
}

#[tokio::test]
async fn anime_goes_to_its_own_folder() {
    let pairr = Pairr::start().await;
    let (admin, bob, mia) = (pairr.admin().await, pairr.member("bob", true).await, pairr.member("mia", false).await);
    let usual = async |id: i64| admin.get(&format!("/options/show?id={id}")).await.text("rootFolder").to_string();
    assert_eq!(usual(FRIEREN).await, "/media/tv");
    let wrong = admin.put("/settings/show", json!({"animeFolder": "/nowhere"})).await.unwrap();
    assert_eq!(wrong["options"].text("animeFolder"), "");
    let saved = admin.put("/settings/show", json!({"animeFolder": "/media/anime"})).await.unwrap();
    assert_eq!(saved["options"].text("animeFolder"), "/media/anime");
    assert_eq!((usual(FRIEREN).await.as_str(), usual(SEVERANCE).await.as_str()), ("/media/anime", "/media/tv"));

    // Without anyone choosing.
    bob.post("/download", json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await.unwrap();
    let id = ask(&mia, json!({"kind": "show", "id": FRIEREN, "seasons": [1]})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({"season": 1})).await.unwrap();
    assert_eq!(pairr.mock.world().show(FRIEREN).text("path"), "/media/anime/Frieren: Beyond Journey's End");
    assert_eq!(pairr.mock.world().show(SEVERANCE).text("rootFolderPath"), "/media/tv");
    assert_eq!(usual(FRIEREN).await, "/media/anime");
}

#[tokio::test]
async fn an_admin_picks_the_folder_while_approving() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    // After a look at the releases, with one of them picked.
    let id = ask(&mia, json!({"kind": "show", "id": FRIEREN, "seasons": [1]})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({"season": 1})).await.unwrap();
    let approve = |folder: &str| json!({"approve": true, "picks": [{"guid": "s1-rel-1", "indexerId": 3, "season": 1}], "rootFolder": folder, "profileId": 5});
    assert!(error(admin.post(&format!("/requests/{id}"), approve("/nowhere")).await).contains("Root folder does not exist"));
    assert!(pairr.mock.world().show_queue.is_empty(), "nothing starts if the folder is wrong");
    assert_eq!(admin.get("/requests").await.list("requests")[0].text("decision"), "pending");
    admin.post(&format!("/requests/{id}"), approve("/media/anime")).await.unwrap();
    {
        let world = pairr.mock.world();
        let show = world.show(FRIEREN);
        assert_eq!((show.text("rootFolderPath"), show.int("qualityProfileId"), show.flag("monitored")), ("/media/anime", 5, true));
        assert!(world.moved.is_empty() && !world.show_queue.is_empty());
    }
    // Without a look, and left to Radarr.
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE})).await;
    admin.post(&format!("/requests/{id}"), json!({"approve": true, "rootFolder": "/media/kids"})).await.unwrap();
    assert_eq!(pairr.mock.world().movie(DUNE).text("rootFolderPath"), "/media/kids");
    // After a look, and left to Radarr.
    let id = ask(&mia, json!({"kind": "movie", "id": DUNE_TWO})).await;
    admin.post(&format!("/requests/{id}/releases"), json!({})).await.unwrap();
    admin.post(&format!("/requests/{id}"), json!({"approve": true, "rootFolder": "/media/kids"})).await.unwrap();
    let world = pairr.mock.world();
    assert_eq!((world.movie(DUNE_TWO).text("rootFolderPath"), world.movie(DUNE_TWO).flag("monitored")), ("/media/kids", true));
    assert_eq!(world.command_names().last(), Some(&"MoviesSearch"));
}

#[tokio::test]
async fn moves_what_is_in_the_library() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", true).await);
    let id = pairr.mock.world().have_show(FRIEREN, &[1], &[1]);
    pairr.refresh();
    let path = format!("/show/{FRIEREN}");
    assert_eq!(admin.get(&path).await.text("path"), "/media/tv/Frieren: Beyond Journey's End");
    assert_eq!(mia.get(&path).await.text("path"), "", "only admins see where things are");
    let options = admin.get(&format!("/options/show?id={FRIEREN}")).await;
    assert_eq!((options.flag("inLibrary"), options.text("rootFolder"), options.int("profileId")), (true, "/media/tv", 4));

    let place = format!("/place/show/{FRIEREN}");
    assert_eq!(mia.put(&place, json!({"rootFolder": "/media/anime"})).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert_eq!(admin.put(&place, json!({"rootFolder": "/media/tv/", "profileId": 4})).await.unwrap(), json!({"moving": false}));
    assert_eq!(admin.put(&place, json!({"profileId": 5})).await.unwrap(), json!({"moving": false}));
    assert!(pairr.mock.world().moved.is_empty());
    assert_eq!(admin.put(&place, json!({"rootFolder": "/media/anime"})).await.unwrap(), json!({"moving": true}));
    assert_eq!(pairr.mock.world().moved, [(id, "/media/anime".to_string())]);
    let page = admin.get(&path).await;
    assert_eq!((page.text("path"), page.text("profile")), ("/media/anime/Frieren: Beyond Journey's End", "Ultra-HD"));
    assert!(error(admin.put(&format!("/place/movie/{DUNE}"), json!({"profileId": 5})).await).contains("isn't in the library"));

    // Approving more seasons doesn't move a show that is there already.
    let bob = pairr.member("bob", false).await;
    let request = ask(&bob, json!({"kind": "show", "id": FRIEREN, "seasons": [2]})).await;
    admin.post(&format!("/requests/{request}"), json!({"approve": true, "rootFolder": "/media/tv"})).await.unwrap();
    assert_eq!(pairr.mock.world().show(FRIEREN).text("rootFolderPath"), "/media/anime");
}

fn new_release(version: &str) -> Option<Value> {
    Some(json!({"tag_name": format!("v{version}"), "name": format!("{version} \"Encore\""), "body": "- Something new",
        "html_url": format!("https://github.com/eternal-desires/pairr/releases/tag/v{version}")}))
}

#[tokio::test]
async fn an_admin_looks_for_updates_and_installs_one() {
    let pairr = Pairr::empty().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", true).await);
    for (method, path) in [(Method::GET, "/updates"), (Method::POST, "/updates/check"), (Method::POST, "/updates/install")] {
        assert_eq!(mia.send(method, path, None).await.unwrap_err().0, StatusCode::FORBIDDEN);
    }
    let start = admin.get("/updates").await;
    assert_eq!((start.text("mode"), start.flag("newer"), start["checked"].is_null()), ("install", false, true));
    assert!(error(admin.post("/updates/check", json!({})).await).contains("no releases"));
    pairr.mock.world().release = new_release(env!("CARGO_PKG_VERSION"));
    assert!(!admin.post("/updates/check", json!({})).await.unwrap().flag("newer"));
    assert!(error(admin.post("/updates/install", json!({})).await).contains("up to date"));

    pairr.mock.world().release = new_release("99.0.0");
    let found = admin.post("/updates/check", json!({})).await.unwrap();
    assert_eq!((found.flag("newer"), found["latest"].text("notes"), found.text("stage")), (true, "- Something new", "idle"));
    // It installs itself, so there's nothing to point out. Unless an admin wants to do it.
    assert!(admin.get("/me").await["update"].is_null());
    admin.put("/updates", json!({"mode": "notify"})).await.unwrap();
    assert_eq!(admin.get("/me").await.text("update"), "99.0.0");
    assert!(mia.get("/me").await["update"].is_null());

    let (request, result) = (pairr.folder.join("update-request"), pairr.folder.join("update-result"));
    std::fs::write(&result, "failed").unwrap();
    assert_eq!(admin.post("/updates/install", json!({})).await.unwrap().text("stage"), "running");
    assert_eq!(std::fs::read_to_string(&request).unwrap(), "99.0.0");
    assert!(!result.exists(), "the answer to the update before");
    // The service on the server takes the file away while it works, and says how it went.
    std::fs::remove_file(&request).unwrap();
    assert_eq!(admin.get("/updates").await.text("stage"), "running");
    for (word, stage) in [("failed\n", "failed"), ("current\n", "failed"), ("undone\n", "undone")] {
        std::fs::write(&result, word).unwrap();
        assert_eq!(admin.get("/updates").await.text("stage"), stage);
    }
    // Nobody took it.
    std::fs::write(&request, "99.0.0").unwrap();
    pairr.app.store.update(|d| { d.tried.at -= 90; Ok(()) }).unwrap();
    assert_eq!(admin.get("/updates").await.text("stage"), "stuck");
    assert_eq!(admin.post("/updates/install", json!({})).await.unwrap().text("stage"), "running");
}

#[tokio::test]
async fn updates_install_themselves_at_a_quiet_moment() {
    let pairr = Pairr::empty().await;
    let admin = pairr.admin().await;
    let (request, result) = (pairr.folder.join("update-request"), pairr.folder.join("update-result"));
    let quiet = || pairr.app.last_change.store(0, std::sync::atomic::Ordering::Relaxed);
    assert!(!pairr.app.install_if_due().unwrap(), "nothing known yet");
    pairr.mock.world().release = new_release("99.0.0");
    pairr.app.check_for_updates().await.unwrap();
    assert!(!pairr.app.install_if_due().unwrap(), "someone just signed in");
    for mode in ["notify", "off"] {
        admin.put("/updates", json!({"mode": mode})).await.unwrap();
        quiet();
        assert!(!pairr.app.install_if_due().unwrap(), "{mode}");
    }
    admin.put("/updates", json!({"mode": "install"})).await.unwrap();
    quiet();
    assert!(pairr.app.install_if_due().unwrap());
    assert!(!pairr.app.install_if_due().unwrap(), "only once");

    // Without a connection, for example. It tries again a day later.
    let a_day_later = || pairr.app.store.update(|d| { d.tried.at -= 90_000; Ok(()) }).unwrap();
    std::fs::remove_file(&request).unwrap();
    std::fs::write(&result, "failed\n").unwrap();
    assert!(!pairr.app.install_if_due().unwrap());
    a_day_later();
    assert!(pairr.app.install_if_due().unwrap());
    // A version that didn't start isn't tried again. An admin sees that, and the next version is fine.
    std::fs::remove_file(&request).unwrap();
    std::fs::write(&result, "undone\n").unwrap();
    a_day_later();
    assert!(!pairr.app.install_if_due().unwrap());
    assert_eq!(admin.get("/me").await.text("update"), "99.0.0");
    pairr.mock.world().release = new_release("99.0.1");
    pairr.app.check_for_updates().await.unwrap();
    assert!(pairr.app.install_if_due().unwrap());
    assert_eq!(std::fs::read_to_string(&request).unwrap(), "99.0.1");
}

/// The values for each service, as an admin fills them in.
fn channels(mock: &Mock) -> Vec<(&'static str, Value)> {
    vec![
        ("discord", json!({"url": mock.url(&format!("discord/api/webhooks/1/{MESSAGE_SECRET}")), "mention": "role", "mentionId": "42"})),
        ("email", json!({"host": "127.0.0.1", "port": mock.mail_port.to_string(), "security": "none", "user": "pairr", "password": MESSAGE_SECRET,
            "from": "pairr@example.com", "to": "ada@example.com, Bob <bob@example.com>"})),
        ("telegram", json!({"token": format!("1:{MESSAGE_SECRET}"), "chat": "-1001"})),
        ("slack", json!({"url": mock.url(&format!("slack/services/T0/B0/{MESSAGE_SECRET}"))})),
        ("ntfy", json!({"server": mock.url("ntfy"), "topic": "pairr-requests", "token": MESSAGE_SECRET})),
        ("pushover", json!({"user": "ada", "token": MESSAGE_SECRET})),
        ("gotify", json!({"server": mock.url("gotify"), "token": MESSAGE_SECRET})),
        ("webhook", json!({"url": mock.url("hook/"), "authorization": MESSAGE_SECRET})),
    ]
}

impl Pairr {
    /// Waits for that many messages, makes sure that no more come, and clears the list.
    async fn messages(&self, count: usize) -> Vec<(String, Value)> {
        for _ in 0..200 {
            if self.mock.world().messages.len() >= count {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let messages = std::mem::take(&mut self.mock.world().messages);
        assert_eq!(messages.len(), count, "{messages:#?}");
        messages
    }
}

#[tokio::test]
async fn admins_hear_about_requests_everywhere() {
    let pairr = Pairr::start().await;
    let (admin, mia, bob) = (pairr.admin().await, pairr.member("mia", false).await, pairr.member("bob", true).await);
    for (via, values) in channels(&pairr.mock) {
        // Only one of them also wants to know about downloads that nobody has to approve.
        let form = json!({"via": via, "on": true, "downloads": via == "webhook", "values": values, "address": "https://pairr.example.com/"});
        admin.post("/notifications", form).await.unwrap();
    }
    let page = admin.get("/notifications").await;
    assert_eq!((page.list("channels").len(), page.text("address")), (8, "https://pairr.example.com"));
    assert!(!page.to_string().contains(MESSAGE_SECRET), "secrets stay on the server");
    assert_eq!(page["channels"][0]["saved"], json!(["url"]));
    assert_eq!(page["channels"][1].text("target"), "ada@example.com, Bob <bob@example.com>");

    mia.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [1, 2]})).await.unwrap();
    let id = mia.get("/requests").await.list("requests")[0].int("id");
    let link = format!("https://pairr.example.com/#/requests/{id}");
    let messages = pairr.messages(8).await;
    let of = |service: &str| &messages.iter().find(|(s, _)| s == service).unwrap_or_else(|| panic!("nothing for {service}")).1;
    let (heading, text) = ("mia requested Breaking Bad (2008)", "Show, seasons 1 and 2. Waiting for your approval.");

    let discord = of("discord");
    assert_eq!(discord.text("content"), "<@&42>");
    let embed = &discord["embeds"][0];
    assert_eq!((embed.text("title").replace('\\', ""), embed.text("url")), (heading.to_string(), link.as_str()));
    let poster = embed["thumbnail"].text("url");
    assert!(poster.starts_with("https://"), "{discord}");
    for (service, title, body) in [("ntfy", "title", "message"), ("pushover", "title", "message"), ("gotify", "title", "message"), ("webhook", "heading", "text")] {
        assert_eq!((of(service).text(title), of(service).text(body)), (heading, text), "{service}");
    }
    assert_eq!((of("ntfy").text("click"), of("ntfy").text("icon"), &of("ntfy")["tags"]), (link.as_str(), poster, &json!(["tv"])));
    assert_eq!(of("pushover").text("url"), link);
    assert_eq!(of("gotify")["extras"]["client::notification"]["click"].text("url"), link);
    assert_eq!(of("telegram").text("text"), format!("<b>{heading}</b>\n{text}\n\n{link}"));
    assert_eq!(of("telegram")["link_preview_options"].text("url"), poster);
    assert_eq!(of("slack")["blocks"][0]["text"].text("text"), format!("<{link}|{heading}>\n{text}"));
    let hook = of("webhook");
    assert_eq!((hook.text("authorization"), hook.text("event"), hook.text("user"), hook.text("link")), (MESSAGE_SECRET, "requested", "mia", link.as_str()));
    let email = of("email").as_str().unwrap();
    for part in [&format!("Subject: {heading}"), "To: ada@example.com, \"Bob\" <bob@example.com>", "From: \"Pairr\" <pairr@example.com>", &link, "Open in Pairr"] {
        assert!(email.contains(part) || email.replace("\"", "").contains(&part.replace("\"", "")), "{part} in {email}");
    }

    // The same again is no news. One more season is, and only that one.
    mia.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [2, 1]})).await.unwrap();
    pairr.messages(0).await;
    mia.post("/download", json!({"kind": "show", "id": BREAKING_BAD, "seasons": [2, 3]})).await.unwrap();
    assert!(pairr.messages(8).await.iter().any(|(s, m)| s == "ntfy" && m.text("message").starts_with("Show, season 3.")));

    // Bob may download. What admins do themselves isn't news.
    bob.post("/download", json!({"kind": "movie", "id": DUNE})).await.unwrap();
    let messages = pairr.messages(1).await;
    assert_eq!((messages[0].0.as_str(), messages[0].1.text("event"), messages[0].1.text("heading")), ("webhook", "started", "bob is downloading Dune (2021)"));
    assert_eq!(messages[0].1.text("link"), format!("https://pairr.example.com/#/movie/{DUNE}"));
    admin.post("/download", json!({"kind": "movie", "id": MATRIX})).await.unwrap();
    pairr.messages(0).await;
}

#[tokio::test]
async fn notifications_that_fail_are_sent_again() {
    let pairr = Pairr::start().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    let hook = json!({"url": pairr.mock.url(&format!("discord/api/webhooks/1/{MESSAGE_SECRET}"))});
    let saved = admin.post("/notifications", json!({"via": "discord", "name": "Our server", "on": true, "values": hook})).await.unwrap();
    let id = saved["channels"][0].int("id");
    let refuse = |refusals: &[(u16, &'static str, Value)]| pairr.mock.world().refusals = refusals.to_vec();
    let last = async || admin.get("/notifications").await["channels"][0]["last"].clone();
    let request = async |movie: i64| { mia.post("/download", json!({"kind": "movie", "id": movie})).await.unwrap(); };
    assert!(last().await.is_null());

    // A server that restarts, and one that wants a break.
    refuse(&[(503, "", json!({"message": "Service unavailable"})), (429, "1", json!({"message": "You are being rate limited."}))]);
    request(DUNE).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    pairr.messages(3).await;
    assert_eq!(last().await.text("error"), "");
    assert!(!admin.get("/me").await.flag("failing"));

    // Without the poster it works.
    refuse(&[(400, "", json!({"message": "Invalid Form Body"}))]);
    request(MATRIX).await;
    let messages = pairr.messages(2).await;
    assert!(messages[0].1["embeds"][0]["thumbnail"].is_object() && messages[1].1["embeds"][0]["thumbnail"].is_null());
    assert_eq!(last().await.text("error"), "");

    // Nobody has to look at the log to find out that it stopped working. Members aren't bothered.
    refuse(&[(404, "", json!({"message": "Unknown Webhook", "code": 10015}))]);
    request(DUNE_TWO).await;
    pairr.messages(1).await;
    assert_eq!(last().await.text("error"), "Discord refused the message: Unknown Webhook");
    assert!(admin.get("/me").await.flag("failing") && !mia.get("/me").await.flag("failing"));
    admin.post("/notifications/test", json!({"id": id})).await.unwrap();
    assert!(!admin.get("/me").await.flag("failing"), "a test that arrives settles it");
    assert_eq!(pairr.messages(1).await[0].1["embeds"][0].text("title"), "A test from Pairr");

    // Switched off, and then removed.
    let path = format!("/notifications/{id}");
    let off = admin.put(&path, json!({"via": "discord", "name": "Our server", "on": false, "values": {}})).await.unwrap();
    assert_eq!((off["channels"][0].flag("on"), &off["channels"][0]["saved"]), (false, &json!(["url"])));
    mia.post("/download", json!({"kind": "show", "id": SEVERANCE, "seasons": [1]})).await.unwrap();
    pairr.messages(0).await;
    assert!(admin.delete(&path).await.unwrap().list("channels").is_empty());
    assert_eq!(error(admin.put(&path, json!({"via": "discord", "values": hook})).await), "Someone removed this notification in the meantime.");
}

#[tokio::test]
async fn a_notification_can_be_tried_before_saving() {
    let pairr = Pairr::empty().await;
    let (admin, mia) = (pairr.admin().await, pairr.member("mia", false).await);
    for (via, values) in channels(&pairr.mock) {
        admin.post("/notifications/test", json!({"via": via, "values": values})).await.unwrap();
        assert_eq!(pairr.messages(1).await[0].0, via);
    }
    assert!(admin.get("/notifications").await.list("channels").is_empty(), "trying doesn't save");

    let expected = [
        ("discord", "url", pairr.mock.url("discord/api/webhooks/1/wrong"), "Discord refused the message: Unknown Webhook"),
        ("email", "password", "wrong".into(), "The mail server refused the message: 5.7.8 Username and password not accepted"),
        ("email", "to", "nobody@example.com".into(), "The mail server refused the message: 5.1.1 No such user here"),
        ("telegram", "token", "1:wrong".into(), "Telegram refused the message: Unauthorized"),
        ("slack", "url", pairr.mock.url("slack/services/T0/B0/wrong"), "Slack refused the message: no_team"),
        ("ntfy", "token", "wrong".into(), "ntfy refused the message: forbidden"),
        ("pushover", "token", "wrong".into(), "Pushover refused the message: application token is invalid"),
        ("gotify", "token", "wrong".into(), "Gotify refused the message: you need to provide a valid access token"),
    ];
    for (via, key, wrong, message) in expected {
        let mut values = channels(&pairr.mock).into_iter().find(|(v, _)| *v == via).unwrap().1;
        values[key] = json!(wrong);
        assert_eq!(error(admin.post("/notifications/test", json!({"via": via, "values": values})).await), message);
    }
    // Nothing listens there, and the message doesn't give the secret away.
    let gone = json!({"url": "http://127.0.0.1:9/hook/top-secret"});
    let failure = error(admin.post("/notifications/test", json!({"via": "webhook", "values": gone})).await);
    assert!(failure.starts_with("Webhook can't be reached: ") && !failure.contains("top-secret"), "{failure}");

    for reply in [
        mia.send(Method::GET, "/notifications", None).await,
        mia.post("/notifications", json!({"via": "webhook", "values": {"url": "http://example.com"}})).await,
        mia.post("/notifications/test", json!({"via": "webhook", "values": {"url": "http://example.com"}})).await,
        mia.put("/notifications", json!({"address": "http://example.com"})).await,
    ] {
        assert_eq!(reply.unwrap_err().0, StatusCode::FORBIDDEN);
    }
    let page = admin.put("/notifications", json!({"address": "pairr.example.com/"})).await.unwrap();
    assert_eq!(page.text("address"), "http://pairr.example.com");
}
