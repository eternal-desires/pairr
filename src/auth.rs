//! Signing in: Pairr passwords, Jellyfin accounts, sessions and a brake on guessing.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::{Value, json};

use crate::app::App;
use crate::error::{Error, Result};
use crate::store::{Session, User};
use crate::util::{DAY, Json, now, random_hex, sha256_hex};

const COOKIE: &str = "pairr_session";
const SESSION_DAYS: i64 = 60;
pub const MIN_PASSWORD: usize = 8;

/// A made-up hash to check against for unknown names, so that the time taken doesn't give them away.
const NOBODY: &str = "$argon2id$v=19$m=19456,t=2,p=1$MDEyMzQ1Njc4OWFiY2RlZg$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

pub fn hash_password(password: &str) -> Result<String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(Error::bad(format!(
            "The password needs at least {MIN_PASSWORD} characters."
        )));
    }
    let salt = SaltString::encode_b64(random_hex(16).as_bytes())
        .map_err(|e| Error::internal(e.to_string()))?;
    let hash = Argon2::default().hash_password(password.as_bytes(), &salt);
    Ok(hash.map_err(|e| Error::internal(e.to_string()))?.to_string())
}

fn password_fits(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

impl App {
    /// Hashing blocks for a moment, so it runs away from the threads that answer requests.
    pub async fn hash(&self, password: String) -> Result<String> {
        let _permit = self.hashing.acquire().await;
        tokio::task::spawn_blocking(move || hash_password(&password))
            .await
            .map_err(|e| Error::internal(e.to_string()))?
    }

    pub async fn verify(&self, password: String, hash: Option<String>) -> bool {
        let _permit = self.hashing.acquire().await;
        tokio::task::spawn_blocking(move || {
            password_fits(&password, hash.as_deref().unwrap_or(NOBODY)) && hash.is_some()
        })
        .await
        .unwrap_or(false)
    }

    pub async fn sign_in(&self, name: &str, password: &str) -> Result<User> {
        let user = self.store.read(|d| d.local_user(name).cloned());
        let hash = user.as_ref().and_then(|u| u.password.clone());
        let fits = self.verify(password.to_string(), hash).await;
        user.filter(|_| fits).ok_or_else(wrong_password)
    }

    /// Asks Jellyfin whether the password is right. The first time, this creates the Pairr user.
    pub async fn sign_in_with_jellyfin(&self, name: &str, password: &str) -> Result<User> {
        let url = self.store.read(|d| d.settings.jellyfin_url.clone());
        if url.is_empty() {
            return Err(Error::bad("Signing in with Jellyfin isn't set up."));
        }
        let identity = format!(
            r#"MediaBrowser Client="Pairr", Device="Pairr", DeviceId="pairr", Version="{}""#,
            env!("CARGO_PKG_VERSION")
        );
        let response = self
            .http
            .post(format!("{url}/Users/AuthenticateByName"))
            .header(header::AUTHORIZATION, &identity)
            .json(&json!({"Username": name, "Pw": password}))
            .send()
            .await
            .map_err(|_| Error::upstream("Jellyfin can't be reached."))?;
        if [401, 403].contains(&response.status().as_u16()) {
            return Err(wrong_password());
        }
        if !response.status().is_success() {
            let status = response.status();
            return Err(Error::upstream(format!("Jellyfin answered with an error ({status}).")));
        }
        let answer: Value = response
            .json()
            .await
            .map_err(|_| Error::upstream("Jellyfin gave an answer that Pairr doesn't understand."))?;
        let (id, real_name) = (answer["User"].text("Id"), answer["User"].text("Name"));
        if id.is_empty() {
            return Err(Error::upstream("Jellyfin gave an answer that Pairr doesn't understand."));
        }
        // Only the answer was needed, so the session that Jellyfin just opened is closed again.
        let logout = self
            .http
            .post(format!("{url}/Sessions/Logout"))
            .header(
                header::AUTHORIZATION,
                format!(r#"{identity}, Token="{}""#, answer.text("AccessToken")),
            )
            .send();
        tokio::spawn(logout);
        self.store.update(|d| {
            let names = &mut d.settings.jellyfin_admins;
            let promised = names.iter().position(|n| n.to_lowercase() == real_name.to_lowercase());
            if let Some(position) = promised {
                names.remove(position);
            }
            if let Some(user) = d.users.iter_mut().find(|u| u.jellyfin_id.as_deref() == Some(id)) {
                user.name = real_name.to_string();
                user.admin |= promised.is_some();
                return Ok(user.clone());
            }
            let user = User {
                id: d.next_id(),
                name: real_name.to_string(),
                jellyfin_id: Some(id.to_string()),
                admin: promised.is_some(),
                auto_approve: d.settings.jellyfin_auto_approve,
                created: now(),
                ..User::default()
            };
            d.users.push(user.clone());
            Ok(user)
        })
    }

    /// Opens a session and returns the cookie for it.
    pub fn open_session(&self, user_id: u64, secure: bool) -> Result<String> {
        let token = random_hex(32);
        self.store.update(|d| {
            let time = now();
            d.sessions.retain(|s| s.expires > time);
            d.sessions.push(Session {
                hash: sha256_hex(&token),
                user_id,
                expires: time + SESSION_DAYS * DAY,
            });
            Ok(())
        })?;
        Ok(cookie(&token, SESSION_DAYS * DAY, secure))
    }

    pub fn close_session(&self, headers: &HeaderMap) -> Result<()> {
        let Some(hash) = session_hash(headers) else {
            return Ok(());
        };
        self.store.update(|d| {
            d.sessions.retain(|s| s.hash != hash);
            Ok(())
        })
    }

    fn session_user(&self, headers: &HeaderMap) -> Option<User> {
        let hash = session_hash(headers)?;
        let time = now();
        let (user, expires) = self.store.read(|d| {
            let session = d.sessions.iter().find(|s| s.hash == hash && s.expires > time)?;
            Some((d.user(session.user_id)?.clone(), session.expires))
        })?;
        // Sessions in use don't run out. Saving that once a day is enough.
        if expires < time + (SESSION_DAYS - 1) * DAY {
            let extended = self.store.update(|d| {
                for session in d.sessions.iter_mut().filter(|s| s.hash == hash) {
                    session.expires = time + SESSION_DAYS * DAY;
                }
                Ok(())
            });
            if let Err(e) = extended {
                eprintln!("{e}");
            }
        }
        Some(user)
    }
}

fn wrong_password() -> Error {
    Error::new(StatusCode::UNAUTHORIZED, "That name and password don't match.")
}

pub fn cookie(token: &str, seconds: i64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{COOKIE}={token}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax{secure}")
}

fn session_hash(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, token)| sha256_hex(token))
}

/// Anyone who is signed in.
pub struct SignedIn(pub User);

/// Only admins.
pub struct Admin(pub User);

impl FromRequestParts<Arc<App>> for SignedIn {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<SignedIn> {
        app.session_user(&parts.headers)
            .map(SignedIn)
            .ok_or_else(|| Error::new(StatusCode::UNAUTHORIZED, "Please sign in."))
    }
}

impl FromRequestParts<Arc<App>> for Admin {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Admin> {
        let SignedIn(user) = SignedIn::from_request_parts(parts, app).await?;
        if user.admin {
            Ok(Admin(user))
        } else {
            Err(Error::forbidden("Only an admin can do that."))
        }
    }
}

/// Where a request came from.
pub struct Client {
    pub ip: IpAddr,
    pub https: bool,
}

impl FromRequestParts<Arc<App>> for Client {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Client> {
        let direct = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or(IpAddr::from([0, 0, 0, 0]), |info| info.0.ip());
        if !app.options.trust_proxy {
            return Ok(Client {
                ip: direct,
                https: false,
            });
        }
        let last = |name: &str| {
            let value = parts.headers.get_all(name).iter().next_back()?.to_str().ok()?;
            Some(value.rsplit(',').next()?.trim().to_string())
        };
        Ok(Client {
            // The last address is the one that the proxy itself saw. Those before it can be made up.
            ip: last("x-forwarded-for").and_then(|ip| ip.parse().ok()).unwrap_or(direct),
            https: last("x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https")),
        })
    }
}

/// Counts failed sign-ins, per address and per name from that address.
#[derive(Default)]
pub struct Attempts(Mutex<HashMap<String, (u32, Instant)>>);

const WINDOW: Duration = Duration::from_secs(15 * 60);
const PER_NAME: u32 = 8;
const PER_ADDRESS: u32 = 30;

impl Attempts {
    fn keys(ip: IpAddr, name: &str) -> [(String, u32); 2] {
        let name = name.to_lowercase();
        [(format!("{ip}"), PER_ADDRESS), (format!("{ip} {name}"), PER_NAME)]
    }

    /// Counts the attempt before the password is checked, so that many at once don't slip through.
    pub fn begin(&self, ip: IpAddr, name: &str) -> Result<()> {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        counts.retain(|_, (_, start)| start.elapsed() < WINDOW);
        let keys = Self::keys(ip, name);
        if keys.iter().any(|(key, limit)| counts.get(key).is_some_and(|(n, _)| n >= limit)) {
            return Err(Error::new(
                StatusCode::TOO_MANY_REQUESTS,
                "Too many attempts. Try again in 15 minutes.",
            ));
        }
        for (key, _) in keys {
            counts.entry(key).or_insert((0, Instant::now())).0 += 1;
        }
        Ok(())
    }

    pub fn succeeded(&self, ip: IpAddr, name: &str) {
        let mut counts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let [(address, _), (name, _)] = Self::keys(ip, name);
        counts.remove(&name);
        if let Some((count, _)) = counts.get_mut(&address) {
            *count = count.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords() {
        let hash = hash_password("correct horse").unwrap();
        assert!(password_fits("correct horse", &hash));
        assert!(!password_fits("wrong horse", &hash));
        assert!(!password_fits("correct horse", "not a hash"));
        assert!(hash_password("short").is_err());
        assert!(PasswordHash::new(NOBODY).is_ok());
    }

    #[test]
    fn guessing_is_slowed_down() {
        let attempts = Attempts::default();
        let (ip, other) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2]));
        for _ in 0..PER_NAME {
            attempts.begin(ip, "Ada").unwrap();
        }
        assert!(attempts.begin(ip, "ada").is_err());
        assert!(attempts.begin(ip, "bob").is_ok());
        assert!(attempts.begin(other, "ada").is_ok());
        attempts.succeeded(ip, "ada");
        assert!(attempts.begin(ip, "ada").is_ok());
    }

    #[test]
    fn finds_the_cookie() {
        let mut headers = HeaderMap::new();
        assert!(session_hash(&headers).is_none());
        headers.insert(header::COOKIE, "a=b; pairr_session=token; c=d".parse().unwrap());
        assert_eq!(session_hash(&headers), Some(sha256_hex("token")));
    }
}
