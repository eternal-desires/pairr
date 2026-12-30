//! Pairr with pretend services, to try it or work on the interface without touching a real library:
//!
//!   cargo run --example demo
//!
//! Then open http://localhost:5056 and sign in as "admin" or "mia" with the password "password". Nothing is kept.

#[allow(dead_code)]
#[path = "../tests/mock/mod.rs"]
mod mock;

use std::net::SocketAddr;

use mock::*;
use pairr::api::{Connection, router};
use pairr::app::{App, Options};
use pairr::store::{Kind, Request};
use serde_json::json;

#[tokio::main]
async fn main() {
    let mock = Mock::start("127.0.0.1:0").await;
    {
        let mut world = mock.world();
        for movie in [DUNE, MATRIX, 155, 680, 545_611] {
            world.have_movie(movie, true, true);
        }
        world.have_movie(335_984, false, true);
        world.have_movie(UNRELEASED, false, true);
        world.have_show(BREAKING_BAD, &[1, 2, 3, 4, 5], &[1, 2, 3, 4, 5]);
        world.have_show(SEVERANCE, &[1, 2], &[1, 2]);
        let last_of_us = world.have_show(366_524, &[1, 2], &[1]);
        world.download_season(last_of_us, 2);
        let interstellar = world.have_movie(157_336, false, true);
        world.download_movie(interstellar, "Interstellar.2014.1080p.BluRay.x264-GROUP");
        let max = world.have_movie(76_341, false, true);
        world.download_movie(max, "Mad.Max.Fury.Road.2015.1080p.WEB-DL.x264-GROUP");
        let stuck = world.movie_queue.last_mut().unwrap();
        stuck["status"] = json!("completed");
        stuck["sizeleft"] = json!(1);
        stuck["trackedDownloadState"] = json!("importPending");
        stuck["trackedDownloadStatus"] = json!("warning");
        stuck["statusMessages"] = json!([{"title": "Mad Max", "messages": ["No files found are eligible for import in /downloads/Mad.Max"]}]);
        world.many_releases = true;
        world.search_time = std::time::Duration::from_millis(1800);
        world.speed = std::env::var("DEMO_SPEED").ok().and_then(|s| s.parse().ok()).unwrap_or(30_000_000.0);
    }

    let folder = std::env::temp_dir().join("pairr-demo");
    let _ = std::fs::remove_dir_all(&folder);
    mock.world().release = Some(json!({"tag_name": "v99.0.0", "name": "99.0.0 \"Encore\"", "html_url": "https://github.com/eternal-desires/pairr/releases",
        "body": "- A made-up version, to see what an update looks like\n- Installing it takes ten seconds here,\n  and then doesn't work"}));
    let options = Options {
        tmdb_url: mock.url("tmdb"),
        releases_url: mock.url("github"),
        telegram_url: mock.url("telegram"),
        pushover_url: mock.url("pushover"),
        updater: true,
        ..Options::default()
    };
    let app = App::new(&folder, options).unwrap();
    // Stands in for the service on the server.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if std::fs::remove_file(folder.join("update-request")).is_ok() {
                tokio::time::sleep(std::time::Duration::from_secs(9)).await;
                std::fs::write(folder.join("update-result"), "undone\n").unwrap();
            }
        }
    });
    app.create_user("admin", "password".into(), true, true).await.unwrap();
    app.create_user("mia", "password".into(), false, false).await.unwrap();
    if std::env::var("DEMO_EMPTY").is_err() {
        for (kind, service, key) in [(Kind::Movie, "radarr", RADARR_KEY), (Kind::Show, "sonarr", SONARR_KEY)] {
            let form = Connection { url: mock.url(service), key: key.into(), ..Connection::default() };
            app.connect(kind, form).await.unwrap();
        }
        app.store
            .update(|d| {
                d.settings.tmdb_key = TMDB_KEY.into();
                d.settings.jellyfin_url = mock.url("jellyfin");
                let mia = d.local_user("mia").map(|u| u.id).unwrap_or(0);
                for (kind, media_id, title, year, seasons) in [
                    (Kind::Movie, DUNE_TWO, "Dune: Part Two", 2024, vec![]),
                    (Kind::Show, 153_021, "The Walking Dead", 2010, vec![1, 2, 3]),
                    (Kind::Show, FRIEREN, "Frieren: Beyond Journey's End", 2023, vec![1]),
                ] {
                    let id = d.next_id();
                    d.requests.push(Request {
                        id,
                        user_id: mia,
                        user_name: "mia".into(),
                        kind,
                        media_id,
                        title: title.into(),
                        year,
                        seasons,
                        created: pairr::util::now(),
                        ..Request::default()
                    });
                }
                Ok(())
            })
            .unwrap();
    }
    println!("Radarr {} with the key {RADARR_KEY}\nSonarr {} with the key {SONARR_KEY}", mock.url("radarr"), mock.url("sonarr"));
    println!("Notifications: {} or {} and so on, with the token {MESSAGE_SECRET}", mock.url(&format!("discord/api/webhooks/1/{MESSAGE_SECRET}")), mock.url("gotify"));
    println!("Mail server 127.0.0.1:{} without encryption, user pairr, password {MESSAGE_SECRET}", mock.mail_port);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:5056").await.unwrap();
    println!("Open http://localhost:5056");
    let service = router(app).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, service).await.unwrap();
}
