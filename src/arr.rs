//! Talks to Radarr and Sonarr. Both have the same API apart from the names of things.

use std::time::Duration;

use reqwest::{Client, Method, StatusCode};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::store::{Kind, Service};
use crate::util::Json;

/// Searching indexers can take minutes, everything else should be quick.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(150);

pub fn http_client() -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(40))
        // Following redirects would send the API key along to wherever they point.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Pairr")
        .build()
        .expect("building the HTTP client")
}

pub fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Movie => "Radarr",
        Kind::Show => "Sonarr",
    }
}

pub struct Arr {
    name: &'static str,
    base: String,
    key: String,
    http: Client,
}

impl Arr {
    pub fn new(kind: Kind, service: &Service, http: Client) -> Result<Arr> {
        let name = name(kind);
        if !service.is_set() {
            return Err(Error::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                format!("{name} isn't connected yet. An admin can do that in Settings."),
            ));
        }
        Ok(Arr {
            name,
            base: format!("{}/api/v3/", service.url.trim_end_matches('/')),
            key: service.key.clone(),
            http,
        })
    }

    pub async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.send(Method::GET, path, query, None).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.send(Method::POST, path, &[], Some(body)).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Result<Value> {
        self.send(Method::PUT, path, &[], Some(body)).await
    }

    pub async fn delete(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.send(Method::DELETE, path, query, None).await
    }

    /// Checks the address and key, and that it's the right one of the two. Returns the version.
    pub async fn check(&self) -> Result<String> {
        let status = self.get("system/status", &[]).await?;
        match status.text("appName") {
            app if app.eq_ignore_ascii_case(self.name) => Ok(status.text("version").to_string()),
            "" => Err(self.not_the_api()),
            other => Err(Error::upstream(format!(
                "That's the address of {other}, not {}.",
                self.name
            ))),
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("X-Api-Key", &self.key)
            .query(query);
        if path == "release" {
            request = request.timeout(SEARCH_TIMEOUT);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| self.no_answer(&e))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| self.no_answer(&e))?;
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text).map_err(|_| self.not_the_api());
        }
        Err(self.refused(status, &text))
    }

    fn no_answer(&self, error: &reqwest::Error) -> Error {
        eprintln!("{}: {}", self.name, chain(error));
        Error::upstream(if error.is_timeout() {
            format!("{} took too long to answer.", self.name)
        } else if error.is_builder() {
            format!("The address set for {} isn't valid.", self.name)
        } else {
            format!("{} can't be reached. Check that it's running and that its address in Settings is right.", self.name)
        })
    }

    fn not_the_api(&self) -> Error {
        Error::upstream(format!(
            "Something answered at that address, but not {0}. If {0} has a URL base, add it, like http://server:7878/radarr.",
            self.name
        ))
    }

    fn refused(&self, status: StatusCode, text: &str) -> Error {
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Error::upstream(format!("{} didn't accept the API key.", self.name));
        }
        if status.is_redirection() {
            return self.not_the_api();
        }
        let detail = reason(text);
        eprintln!("{} answered {status}: {detail}", self.name);
        if detail.is_empty() {
            return Error::upstream(format!("{} answered with an error ({status}).", self.name));
        }
        Error::upstream(format!("{}: {detail}", self.name))
    }
}

/// Error messages come as `{"message": ...}` or, for invalid input, as a list with one per field.
fn reason(text: &str) -> String {
    let Ok(body) = serde_json::from_str::<Value>(text) else {
        return String::new();
    };
    if let Some(problems) = body.as_array() {
        let messages: Vec<&str> = problems
            .iter()
            .map(|p| p.text("errorMessage"))
            .filter(|m| !m.is_empty())
            .collect();
        return messages.join(" ");
    }
    body.text("message").to_string()
}

fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        assert_eq!(
            reason(r#"[{"propertyName":"Path","errorMessage":"Path is taken"},{"errorMessage":"Bad id"}]"#),
            "Path is taken Bad id"
        );
        assert_eq!(reason(r#"{"message":"NotFound"}"#), "NotFound");
        assert_eq!(reason("<html>"), "");
    }
}
