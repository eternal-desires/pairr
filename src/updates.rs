//! Looks for new versions of Pairr on GitHub, and has the server install them.
//!
//! Pairr runs in a container, which can't replace itself. With access to Docker it could, but that is the
//! same as being root on the server. So it only puts a file into its data folder. A small service that
//! setup.sh installs (pairr-update) waits for the file, and does one thing: get the newest release.
//! It leaves its answer in the data folder too.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::app::App;
use crate::error::{Error, Result};
use crate::util::{DAY, Json, now};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const LATEST: &str = "https://api.github.com/repos/eternal-desires/pairr/releases/latest";
const PAGE: &str = "https://github.com/eternal-desires/pairr/releases";

const REQUEST: &str = "update-request";
const RESULT: &str = "update-result";

/// How often it looks by itself.
const EVERY: i64 = 6 * 3_600;

/// What happens by itself. Looking by hand always works.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Install,
    Notify,
    Off,
}

/// The version that was asked for last. The file it's kept in outlives the restart.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tried {
    pub version: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Release {
    pub version: String,
    pub name: String,
    pub notes: String,
    pub url: String,
}

#[derive(Default)]
struct Found {
    latest: Option<Release>,
    checked: i64,
    /// Not before this time, after a check that failed.
    pause: i64,
}

#[derive(Default)]
pub struct Updates(Mutex<Found>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Idle,
    Running,
    /// Nothing on the server picked the request up, or it never finished.
    Stuck,
    Failed,
    /// The new version was installed but didn't start, so the old one runs again.
    Undone,
}

fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|p| p.parse().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

fn is_newer(version: &str, than: &str) -> bool {
    matches!((numbers(version), numbers(than)), (Some(a), Some(b)) if a > b)
}

fn release(answer: &Value) -> Option<Release> {
    let version = answer.text("tag_name").trim_start_matches('v').to_string();
    numbers(&version)?;
    let url = answer.text("html_url");
    Some(Release {
        name: Some(answer.text("name")).filter(|n| !n.is_empty()).unwrap_or(&version).chars().take(100).collect(),
        notes: answer.text("body").chars().take(6_000).collect(),
        url: if url.starts_with("https://github.com/") { url } else { PAGE }.to_string(),
        version,
    })
}

impl Updates {
    fn look<R>(&self, work: impl FnOnce(&mut Found) -> R) -> R {
        work(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The newest release, if it's newer than this one.
    pub fn newer(&self) -> Option<Release> {
        self.look(|f| f.latest.clone()).filter(|r| is_newer(&r.version, VERSION))
    }
}

impl App {
    /// Asks GitHub. Nothing about this Pairr is sent along.
    pub async fn check_for_updates(&self) -> Result<()> {
        let answer = self.ask_github().await;
        self.updates.look(|f| match answer {
            Ok(latest) => {
                (f.latest, f.checked, f.pause) = (Some(latest), now(), 0);
                Ok(())
            }
            Err(e) => {
                f.pause = now() + 3_600;
                Err(e)
            }
        })
    }

    async fn ask_github(&self) -> Result<Release> {
        let request = self.http.get(&self.options.releases_url).header("Accept", "application/vnd.github+json");
        let response = request.send().await.map_err(|_| Error::upstream("GitHub can't be reached."))?;
        match response.status() {
            status if status.is_success() => {}
            StatusCode::NOT_FOUND => return Err(Error::upstream("GitHub has no releases of Pairr.")),
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
                return Err(Error::upstream("GitHub wants a break from questions. Try again in an hour."));
            }
            status => return Err(Error::upstream(format!("GitHub answered with an error ({status})."))),
        }
        let answer: Value = response.json().await.unwrap_or_default();
        release(&answer).ok_or_else(|| Error::upstream("GitHub gave an answer that Pairr doesn't understand."))
    }

    fn update_file(&self, name: &str) -> PathBuf {
        self.store.folder().join(name)
    }

    pub fn update_stage(&self) -> Stage {
        let tried = self.store.read(|d| d.tried.clone());
        if !is_newer(&tried.version, VERSION) {
            return Stage::Idle;
        }
        let waited = now() - tried.at;
        if self.update_file(REQUEST).exists() {
            return if waited > 60 { Stage::Stuck } else { Stage::Running };
        }
        match fs::read_to_string(self.update_file(RESULT)).unwrap_or_default().trim() {
            "" if waited > 1_800 => Stage::Stuck,
            "" => Stage::Running,
            "undone" => Stage::Undone,
            _ => Stage::Failed,
        }
    }

    /// Asks the server for the update.
    pub fn install_update(&self) -> Result<()> {
        if !self.options.updater {
            return Err(Error::bad("This installation can't update itself. The README says how to do it by hand."));
        }
        let Some(latest) = self.updates.newer() else {
            return Err(Error::bad("Pairr is up to date."));
        };
        if self.update_stage() == Stage::Running {
            return Ok(());
        }
        self.store.update(|d| {
            d.tried = Tried { version: latest.version.clone(), at: now() };
            Ok(())
        })?;
        let _ = fs::remove_file(self.update_file(RESULT));
        println!("Asking the server to install Pairr {}.", latest.version);
        fs::write(self.update_file(REQUEST), &latest.version)
            .map_err(|e| Error::internal(format!("can't ask for the update: {e}")))
    }

    /// Installs a new version if an admin allows that and it's a good moment.
    pub fn install_if_due(&self) -> Result<bool> {
        let (mode, tried) = self.store.read(|d| (d.settings.updates, d.tried.clone()));
        let Some(latest) = self.updates.newer() else {
            return Ok(false);
        };
        if mode != Mode::Install || !self.options.updater {
            return Ok(false);
        }
        // A version that didn't start won't start tomorrow either. Other problems may be gone by then.
        if tried.version == latest.version && (self.update_stage() == Stage::Undone || now() - tried.at < DAY) {
            return Ok(false);
        }
        // Restarting takes a few seconds. Not while someone is approving or searching.
        if now() - self.last_change.load(Ordering::Relaxed) < 300 {
            return Ok(false);
        }
        self.install_update().map(|_| true)
    }

    pub async fn look_for_updates_forever(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if self.store.read(|d| d.settings.updates) == Mode::Off {
                continue;
            }
            let due = self.updates.look(|f| now() >= f.pause && now() - f.checked >= EVERY);
            if due && let Err(e) = self.check_for_updates().await {
                eprintln!("looking for a new version: {e}");
            }
            if let Err(e) = self.install_if_due() {
                eprintln!("{e}");
            }
        }
    }

    pub fn describe_updates(&self) -> Value {
        let (latest, checked) = self.updates.look(|f| (f.latest.clone(), f.checked));
        json!({
            "version": VERSION,
            "codename": crate::api::CODENAME,
            "mode": self.store.read(|d| d.settings.updates),
            "installer": self.options.updater,
            "checked": if checked > 0 { json!(now() - checked) } else { Value::Null },
            "newer": self.updates.newer().is_some(),
            "latest": latest,
            "stage": self.update_stage(),
        })
    }

    /// A version that waits for someone to do something about it.
    pub fn waiting_update(&self) -> Option<String> {
        let latest = self.updates.newer()?;
        let mode = self.store.read(|d| d.settings.updates);
        let by_itself = mode == Mode::Install && self.options.updater;
        let fine = matches!(self.update_stage(), Stage::Idle | Stage::Running);
        (!by_itself || !fine).then_some(latest.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("1.10.0", "1.9.3") && is_newer("2.0.0", "1.99.99"));
        assert!(!is_newer("1.3.0", "1.3.0") && !is_newer("1.2.9", "1.3.0"));
        for odd in ["", "1.4", "1.4.0.1", "1.4.0-beta", "../../x"] {
            assert!(!is_newer(odd, "1.0.0"), "{odd}");
        }
    }

    #[test]
    fn reads_a_release() {
        let answer = json!({"tag_name": "v1.4.0", "name": "", "body": "- One", "html_url": "javascript:alert(1)"});
        let found = release(&answer).unwrap();
        assert_eq!((found.version.as_str(), found.name.as_str(), found.url.as_str()), ("1.4.0", "1.4.0", PAGE));
        assert_eq!(release(&json!({"tag_name": "nightly"})), None);
        assert_eq!(release(&json!("nope")), None);
    }
}
