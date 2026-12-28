//! Starts the server, and has a few commands for managing users from a shell.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use pairr::api::{self, Connection};
use pairr::app::{App, Options, service};
use pairr::auth::hash_password;
use pairr::error::{Error, Result};
use pairr::store::{Kind, Store};
use pairr::util::random_hex;

const HELP: &str = "\
Pairr: movies and shows from Radarr and Sonarr in one place

  pairr                                  start the server
  pairr user list                        list the users
  pairr user add <name> [--admin] [--approve]
                                         add a user (reads the password from standard input)
  pairr user admin <name> [--jellyfin]   make a user an admin. With --jellyfin, the Jellyfin account
                                         with that name, also if it hasn't signed in yet
  pairr user passwd <name>               set a new password (reads it from standard input)
  pairr user delete <name>               delete a user
  pairr healthcheck                      check whether the server answers

Settings come from the environment, see the README.";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn switched_on(name: &str) -> bool {
    env(name).is_some_and(|v| v == "true" || v == "1")
}

fn data_folder() -> PathBuf {
    env("PAIRR_DATA").unwrap_or_else(|| "data".into()).into()
}

fn address() -> Result<SocketAddr> {
    let text = env("PAIRR_ADDR").unwrap_or_else(|| "0.0.0.0:5056".into());
    text.parse()
        .map_err(|_| Error::bad(format!("PAIRR_ADDR has to look like 0.0.0.0:5056, not {text}")))
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        [] | ["serve"] => serve().await,
        ["healthcheck"] => healthcheck(),
        ["user", ref rest @ ..] => manage_users(rest),
        ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            Ok(())
        }
        ["--version" | "-V"] => {
            println!("Pairr {} \"{}\"", env!("CARGO_PKG_VERSION"), api::CODENAME);
            Ok(())
        }
        _ => Err(Error::bad(HELP)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> Result<()> {
    let options = Options {
        trust_proxy: switched_on("PAIRR_TRUST_PROXY"),
        updater: switched_on("PAIRR_UPDATER"),
        ..Options::default()
    };
    let app = App::new(&data_folder(), options)?;
    first_start(&app).await?;

    let address = address()?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|e| Error::internal(format!("can't listen on {address}: {e}")))?;
    println!("Pairr {} is running on http://{address}", env!("CARGO_PKG_VERSION"));
    let connecting = tokio::spawn(connect_from_environment(app.clone()));
    let keeping = tokio::spawn(app.clone().keep_rules_forever());
    let updating = tokio::spawn(app.clone().look_for_updates_forever());
    let service = api::router(app).into_make_service_with_connect_info::<SocketAddr>();
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
        println!("Stopping");
        // A manual search can run for minutes. Don't wait for that.
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            std::process::exit(0);
        });
    };
    let ended = axum::serve(listener, service).with_graceful_shutdown(stop).await;
    connecting.abort();
    keeping.abort();
    updating.abort();
    ended.map_err(|e| Error::internal(e.to_string()))
}

/// Without any users nobody could sign in, so the first start makes an admin.
async fn first_start(app: &Arc<App>) -> Result<()> {
    if app.store.read(|d| d.admins()) > 0 {
        return Ok(());
    }
    let given = env("PAIRR_ADMIN_PASSWORD");
    let password = given.clone().unwrap_or_else(|| random_hex(8));
    app.create_user("admin", password.clone(), true, true).await?;
    println!("Created the user \"admin\".");
    if given.is_none() {
        println!("Its password is {password}  (change it under Settings > Account)");
    }
    Ok(())
}

/// Takes over the connections that setup.sh found, unless they were set in the interface already.
async fn connect_from_environment(app: Arc<App>) {
    if let Some(url) = env("PAIRR_JELLYFIN_URL") {
        let saved = app.store.update(|d| {
            if d.settings.jellyfin_url.is_empty() {
                d.settings.jellyfin_url = url.trim_end_matches('/').to_string();
            }
            Ok(())
        });
        if let Err(e) = saved {
            eprintln!("{e}");
        }
    }
    for (kind, prefix) in [(Kind::Movie, "PAIRR_RADARR"), (Kind::Show, "PAIRR_SONARR")] {
        let (Some(url), Some(key)) = (env(&format!("{prefix}_URL")), env(&format!("{prefix}_KEY"))) else {
            continue;
        };
        let name = pairr::arr::name(kind);
        // After a reboot, Radarr and Sonarr may need longer to start than Pairr.
        for attempt in 0..20 {
            if app.store.read(|d| service(d, kind).is_set()) {
                break;
            }
            let form = Connection { url: url.clone(), key: key.clone(), ..Connection::default() };
            match app.connect(kind, form).await {
                Ok(()) => {
                    println!("Connected to {name}.");
                    break;
                }
                Err(e) if attempt == 0 => eprintln!("{e} Trying again for a while."),
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    }
}

fn healthcheck() -> Result<()> {
    let mut address = address()?;
    if address.ip().is_unspecified() {
        address.set_ip([127, 0, 0, 1].into());
    }
    let failed = |e: std::io::Error| Error::internal(e.to_string());
    let mut stream = TcpStream::connect(address).map_err(failed)?;
    stream.set_read_timeout(Some(Duration::from_secs(4))).map_err(failed)?;
    stream
        .write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(failed)?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).map_err(failed)?;
    if answer.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(Error::internal("the server doesn't answer properly"))
    }
}

fn read_password() -> Result<String> {
    let input = std::io::stdin();
    if input.is_terminal() {
        print!("Password (it shows while you type): ");
        let _ = std::io::stdout().flush();
    }
    let mut line = String::new();
    input.lock().read_line(&mut line).map_err(|e| Error::internal(e.to_string()))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn manage_users(args: &[&str]) -> Result<()> {
    let store = Store::open(&data_folder())?;
    let gone = |name: &str| Error::missing(format!("There's no user called {name} with a Pairr password."));
    match args {
        ["list"] => store.read(|d| {
            for user in &d.users {
                let role = if user.admin { "admin" } else { "member" };
                let source = if user.jellyfin_id.is_some() { "Jellyfin" } else { "Pairr" };
                println!("{:<24} {role:<7} {source}", user.name);
            }
            for name in &d.settings.jellyfin_admins {
                println!("{name:<24} admin   Jellyfin, from the first time signing in");
            }
        }),
        ["add", name, flags @ ..] => {
            if let Some(unknown) = flags.iter().find(|f| !["--admin", "--approve"].contains(f)) {
                return Err(Error::bad(format!("unknown option {unknown}")));
            }
            let password = read_password()?;
            let hash = hash_password(&password)?;
            store.update(|d| {
                if d.local_user(name).is_some() {
                    return Err(Error::bad(format!("There's already a user called {name}.")));
                }
                let id = d.next_id();
                d.users.push(pairr::store::User {
                    id,
                    name: name.to_string(),
                    password: Some(hash),
                    admin: flags.contains(&"--admin"),
                    auto_approve: flags.contains(&"--approve"),
                    created: pairr::util::now(),
                    ..Default::default()
                });
                Ok(())
            })?;
            println!("Added {name}.");
        }
        ["admin", name] => {
            store.update(|d| {
                let id = d.local_user(name).map(|u| u.id).ok_or_else(|| gone(name))?;
                for user in d.users.iter_mut().filter(|u| u.id == id) {
                    user.admin = true;
                }
                Ok(())
            })?;
            println!("{name} is an admin now.");
        }
        ["admin", name, "--jellyfin"] | ["admin", "--jellyfin", name] => {
            if name.trim().is_empty() {
                return Err(Error::bad(HELP));
            }
            let known = store.update(|d| {
                let same = |other: &str| other.to_lowercase() == name.to_lowercase();
                let user = d.users.iter_mut().find(|u| u.jellyfin_id.is_some() && same(&u.name));
                if let Some(user) = user {
                    user.admin = true;
                    return Ok(true);
                }
                if !d.settings.jellyfin_admins.iter().any(|n| same(n)) {
                    d.settings.jellyfin_admins.push(name.to_string());
                }
                Ok(false)
            })?;
            if known {
                println!("The Jellyfin account {name} is an admin now.");
            } else {
                println!("{name} hasn't signed in with Jellyfin yet, and becomes an admin the first time.");
            }
        }
        ["passwd", name] => {
            store.read(|d| d.local_user(name).map(|_| ())).ok_or_else(|| gone(name))?;
            let hash = hash_password(&read_password()?)?;
            store.update(|d| {
                let id = d.local_user(name).map(|u| u.id).ok_or_else(|| gone(name))?;
                d.sessions.retain(|s| s.user_id != id);
                for user in d.users.iter_mut().filter(|u| u.id == id) {
                    user.password = Some(hash.clone());
                }
                Ok(())
            })?;
            println!("Changed the password of {name}.");
        }
        ["delete", name] => {
            store.update(|d| {
                let id = d.local_user(name).map(|u| u.id).ok_or_else(|| gone(name))?;
                d.users.retain(|u| u.id != id);
                d.sessions.retain(|s| s.user_id != id);
                if d.admins() == 0 {
                    return Err(Error::bad("There has to be at least one admin."));
                }
                Ok(())
            })?;
            println!("Deleted {name}.");
        }
        _ => return Err(Error::bad(HELP)),
    }
    Ok(())
}
