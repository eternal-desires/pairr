//! Everything Pairr remembers, kept in one JSON file.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::notify::Channel;
use crate::rules::Rules;
use crate::updates::{Mode, Tried};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    pub settings: Settings,
    pub users: Vec<User>,
    pub sessions: Vec<Session>,
    pub requests: Vec<Request>,
    pub previews: Vec<Preview>,
    pub last_id: u64,
    /// The last update that Pairr asked the server for.
    pub tried: Tried,
}

impl Data {
    pub fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    pub fn user(&self, id: u64) -> Option<&User> {
        self.users.iter().find(|u| u.id == id)
    }

    /// Finds a user who signs in with a Pairr password. Jellyfin users can share a name with one.
    pub fn local_user(&self, name: &str) -> Option<&User> {
        self.users
            .iter()
            .find(|u| u.jellyfin_id.is_none() && u.name.eq_ignore_ascii_case(name))
    }

    pub fn admins(&self) -> usize {
        self.users.iter().filter(|u| u.admin).count()
    }

    pub fn preview(&self, kind: Kind, media_id: i64) -> Option<&Preview> {
        self.previews.iter().find(|p| p.kind == kind && p.media_id == media_id)
    }

    /// Previews that no open request needs any more.
    pub fn old_previews(&self) -> Vec<Preview> {
        let open = |p: &Preview| {
            let mut pending = self.requests.iter().filter(|r| r.decision == Decision::Pending);
            pending.any(|r| r.kind == p.kind && r.media_id == p.media_id)
        };
        self.previews.iter().filter(|p| !open(p)).cloned().collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub radarr: Service,
    pub sonarr: Service,
    pub jellyfin_url: String,
    /// Whether people who sign in with Jellyfin for the first time can download without approval.
    pub jellyfin_auto_approve: bool,
    /// Names of Jellyfin accounts that become admins when they sign in for the first time. A name is
    /// taken off the list then, so it can't make a second account an admin later.
    pub jellyfin_admins: Vec<String>,
    pub tmdb_key: String,
    pub rules: Rules,
    pub updates: Mode,
    /// Where the admins hear about new requests.
    pub channels: Vec<Channel>,
    /// Where people open Pairr, for the links in messages.
    pub address: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Service {
    pub url: String,
    pub key: String,
    pub profile_id: i64,
    pub root_folder: String,
    /// Where new anime shows go in Sonarr. Empty if they go where the others do.
    pub anime_folder: String,
}

impl Service {
    pub fn is_set(&self) -> bool {
        !self.url.is_empty() && !self.key.is_empty()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct User {
    pub id: u64,
    pub name: String,
    /// An Argon2 hash, for users who sign in with a Pairr password.
    pub password: Option<String>,
    pub jellyfin_id: Option<String>,
    pub admin: bool,
    pub auto_approve: bool,
    pub created: i64,
}

impl User {
    pub fn can_download(&self) -> bool {
        self.admin || self.auto_approve
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// SHA-256 of the cookie, so that a copy of this file can't be used to sign in.
    pub hash: String,
    pub user_id: u64,
    pub expires: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Movie,
    Show,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    #[default]
    Pending,
    Approved,
    Denied,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Request {
    pub id: u64,
    pub user_id: u64,
    /// Kept so that the list still makes sense after the user is deleted.
    pub user_name: String,
    pub kind: Kind,
    /// TMDB id for movies, TVDB id for shows.
    pub media_id: i64,
    pub title: String,
    pub year: i64,
    pub poster: String,
    pub seasons: Vec<i64>,
    pub decision: Decision,
    pub reason: String,
    pub decided_by: String,
    pub created: i64,
}

/// Radarr and Sonarr only search for titles that they have. To let an admin see the releases before
/// approving a request, Pairr adds the title switched off, and remembers here that it did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preview {
    pub kind: Kind,
    pub media_id: i64,
    /// Its id in Radarr or Sonarr.
    pub id: i64,
}

type Stamp = Option<(SystemTime, u64)>;

struct Inner {
    data: Data,
    stamp: Stamp,
}

pub struct Store {
    path: PathBuf,
    inner: Mutex<Inner>,
}

impl Store {
    pub fn open(folder: &Path) -> Result<Store> {
        fs::create_dir_all(folder)
            .map_err(|e| Error::internal(format!("can't create {}: {e}", folder.display())))?;
        let path = folder.join("pairr.json");
        let data = load(&path)?;
        let store = Store {
            inner: Mutex::new(Inner {
                data,
                stamp: stamp(&path),
            }),
            path,
        };
        // Finds out now, not at the first sign-in, that the folder isn't writable.
        store.update(|_| Ok(()))?;
        Ok(store)
    }

    pub fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    pub fn read<R>(&self, look: impl FnOnce(&Data) -> R) -> R {
        look(&self.lock().data)
    }

    /// Changes the data and saves it. If the closure or the save fails, nothing changes.
    pub fn update<R>(&self, change: impl FnOnce(&mut Data) -> Result<R>) -> Result<R> {
        let mut inner = self.lock();
        let mut next = inner.data.clone();
        let answer = change(&mut next)?;
        save(&self.path, &next)
            .map_err(|e| Error::internal(format!("can't save {}: {e}", self.path.display())))?;
        inner.data = next;
        inner.stamp = stamp(&self.path);
        Ok(answer)
    }

    /// The command line (`pairr user ...`) changes the file while the server runs, so the file is read
    /// again whenever something else has written it.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let current = stamp(&self.path);
        if current.is_some() && current != inner.stamp {
            match load(&self.path) {
                Ok(data) => {
                    inner.data = data;
                    inner.stamp = current;
                }
                Err(e) => eprintln!("keeping the data in memory: {e}"),
            }
        }
        inner
    }
}

fn stamp(path: &Path) -> Stamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn load(path: &Path) -> Result<Data> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| Error::internal(format!("{} is damaged: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Data::default()),
        Err(e) => Err(Error::internal(format!("can't read {}: {e}", path.display()))),
    }
}

/// Writes a new file and swaps it in, so that a power cut leaves either the old or the new version.
fn save(path: &Path, data: &Data) -> std::io::Result<()> {
    let temporary = path.with_extension("json.new");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(data)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        std::env::temp_dir().join(format!("pairr-store-{}", crate::util::random_hex(6)))
    }

    #[test]
    fn keeps_data_and_undoes_failed_changes() {
        let folder = folder();
        let store = Store::open(&folder).unwrap();
        store
            .update(|d| {
                let id = d.next_id();
                d.users.push(User {
                    id,
                    name: "Ada".into(),
                    ..User::default()
                });
                Ok(())
            })
            .unwrap();
        let failed: Result<()> = store.update(|d| {
            d.users.clear();
            Err(Error::bad("no"))
        });
        assert!(failed.is_err());
        assert_eq!(store.read(|d| d.users.len()), 1);
        assert!(Store::open(&folder).unwrap().read(|d| d.local_user("ada").is_some()));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn sees_changes_from_another_process() {
        let folder = folder();
        let server = Store::open(&folder).unwrap();
        let command_line = Store::open(&folder).unwrap();
        command_line
            .update(|d| {
                d.users.push(User::default());
                Ok(())
            })
            .unwrap();
        assert_eq!(server.read(|d| d.users.len()), 1);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn refuses_a_damaged_file() {
        let folder = folder();
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("pairr.json"), "{ nope").unwrap();
        assert!(Store::open(&folder).is_err());
        assert_eq!(fs::read_to_string(folder.join("pairr.json")).unwrap(), "{ nope");
        fs::remove_dir_all(folder).unwrap();
    }
}
