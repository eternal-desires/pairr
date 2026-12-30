//! Tells the admins when someone requests something: on Discord, by email, on their phones and so on.
//!
//! Every service is described once, in `Via::service`. The settings page builds its forms from that, so a
//! new service needs an entry there and a message in `App::post`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lettre::message::header::{HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::clean_url;
use crate::app::App;
use crate::error::{Error, Result};
use crate::store::{Kind, Request};
use crate::util::{Json, now, random_hex};

/// How long one attempt may take.
const PATIENCE: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------- the services

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    #[default]
    Discord,
    Email,
    Telegram,
    Slack,
    Ntfy,
    Pushover,
    Gotify,
    Webhook,
}

const ALL: [Via; 8] =
    [Via::Discord, Via::Email, Via::Telegram, Via::Slack, Via::Ntfy, Via::Pushover, Via::Gotify, Via::Webhook];

/// Something to fill in.
#[derive(Clone, Copy, Debug, Serialize)]
struct Field {
    key: &'static str,
    label: &'static str,
    hint: &'static str,
    example: &'static str,
    initial: &'static str,
    optional: bool,
    /// Goes in but never comes back out: the page only learns whether there is one.
    secret: bool,
    /// The values to choose from, with their names.
    options: &'static [(&'static str, &'static str)],
    /// Only matters while another field has one of these values.
    only: Option<(&'static str, &'static [&'static str])>,
    #[serde(skip)]
    url: bool,
}

const fn field(key: &'static str, label: &'static str) -> Field {
    Field {
        key,
        label,
        hint: "",
        example: "",
        initial: "",
        optional: false,
        secret: false,
        options: &[],
        only: None,
        url: false,
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Service {
    name: &'static str,
    /// One line for choosing between them.
    what: &'static str,
    /// Where to get what the form asks for.
    help: &'static str,
    fields: &'static [Field],
}

const SERVER: Field = Field { url: true, ..field("server", "Server") };

impl Via {
    fn service(self) -> Service {
        match self {
            Via::Discord => Service {
                name: "Discord",
                what: "A message in a channel",
                help: "In Discord, open the channel's settings, then Integrations > Webhooks > New Webhook, and copy its address.",
                fields: const {
                    &[
                    Field { example: "https://discord.com/api/webhooks/...", secret: true, url: true, ..field("url", "Webhook address") },
                    Field {
                        optional: true,
                        options: &[
                            ("", "Nobody"),
                            ("here", "Everyone who is online (@here)"),
                            ("everyone", "Everyone (@everyone)"),
                            ("role", "A role"),
                            ("user", "One person"),
                        ],
                        ..field("mention", "Mention")
                    },
                    Field {
                        hint: "A long number. With developer mode on, Discord has \"Copy ID\" in the right-click menu of roles and people.",
                        only: Some(("mention", &["role", "user"])),
                        ..field("mentionId", "ID of the role or person")
                    },
                    ]
                },
            },
            Via::Email => Service {
                name: "Email",
                what: "To one or more addresses",
                help: "Pairr sends through a mail account of yours. Your provider lists these values under \"SMTP\".",
                fields: const {
                    &[
                    Field { example: "smtp.gmail.com", ..field("host", "Mail server") },
                    Field {
                        initial: "starttls",
                        options: &[
                            ("starttls", "STARTTLS, usually on port 587"),
                            ("tls", "TLS, usually on port 465"),
                            ("none", "None, only for a server in your own network"),
                        ],
                        ..field("security", "Encryption")
                    },
                    Field { example: "The usual one", optional: true, ..field("port", "Port") },
                    Field { optional: true, ..field("user", "User name") },
                    Field {
                        optional: true,
                        secret: true,
                        hint: "Gmail and some others want an app password here, not the normal one.",
                        ..field("password", "Password")
                    },
                    Field { example: "pairr@example.com", ..field("from", "From") },
                    Field { example: "you@example.com", hint: "Put commas between several addresses.", ..field("to", "To") },
                    ]
                },
            },
            Via::Telegram => Service {
                name: "Telegram",
                what: "A message from your own bot",
                help: "Write /newbot to @BotFather in Telegram to make a bot. Then write something to the new bot, because it can't start a chat itself.",
                fields: const {
                    &[
                    Field { example: "123456789:ABC...", secret: true, ..field("token", "Bot token") },
                    Field { hint: "Your own ID, which @userinfobot tells you, or that of a group with the bot in it.", ..field("chat", "Chat ID") },
                    ]
                },
            },
            Via::Slack => Service {
                name: "Slack",
                what: "A message in a channel",
                help: "Make an app at api.slack.com/apps, switch on Incoming Webhooks, add one to a channel and copy its address.",
                fields: const { &[Field { example: "https://hooks.slack.com/services/...", secret: true, url: true, ..field("url", "Webhook address") }] },
            },
            Via::Ntfy => Service {
                name: "ntfy",
                what: "On your phone, free and without an account",
                help: "Install the ntfy app and subscribe to a topic with a name that you make up.",
                fields: const {
                    &[
                    Field { initial: "https://ntfy.sh", ..SERVER },
                    Field { hint: "On ntfy.sh, whoever knows the name can read along. Pick one that nobody guesses.", ..field("topic", "Topic") },
                    Field { optional: true, secret: true, hint: "Only if the topic is protected.", ..field("token", "Access token") },
                    ]
                },
            },
            Via::Pushover => Service {
                name: "Pushover",
                what: "On your phone",
                help: "Your user key is on the start page of pushover.net. Make an application there too, to get its token.",
                fields: const {
                    &[
                    Field { secret: true, ..field("user", "User or group key") },
                    Field { secret: true, ..field("token", "Application token") },
                    ]
                },
            },
            Via::Gotify => Service {
                name: "Gotify",
                what: "On your phone, from your own server",
                help: "In Gotify, make an application under Apps and copy its token.",
                fields: const {
                    &[
                    Field { example: "http://192.168.1.10:8080", ..SERVER },
                    Field { secret: true, ..field("token", "Application token") },
                    ]
                },
            },
            Via::Webhook => Service {
                name: "Webhook",
                what: "For Home Assistant, n8n and your own scripts",
                help: "Pairr sends a POST request with the details as JSON. The README lists the fields.",
                fields: const {
                    &[
                    Field { example: "http://192.168.1.10:8123/api/webhook/...", secret: true, url: true, ..field("url", "Address") },
                    Field { optional: true, secret: true, example: "Bearer ...", ..field("authorization", "Authorization header") },
                    ]
                },
            },
        }
    }
}

// ---------------------------------------------------------------- what is saved

/// One place where messages go. There can be several of the same service.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Channel {
    pub id: u64,
    pub via: Via,
    pub name: String,
    pub on: bool,
    /// Whether to also tell when someone downloads without needing approval.
    pub downloads: bool,
    pub values: BTreeMap<String, String>,
}

impl Channel {
    fn value(&self, key: &str) -> &str {
        self.values.get(key).map_or("", String::as_str)
    }

    /// Where it goes, without anything secret.
    fn target(&self) -> String {
        let host = |key| reqwest::Url::parse(self.value(key)).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
        match self.via {
            Via::Discord | Via::Slack | Via::Pushover => String::new(),
            Via::Email => self.value("to").to_string(),
            Via::Telegram => format!("Chat {}", self.value("chat")),
            Via::Ntfy => format!("{}/{}", host("server"), self.value("topic")),
            Via::Gotify => host("server"),
            Via::Webhook => host("url"),
        }
    }
}

/// What the page sends. For trying out a saved channel, its id is enough.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Form {
    pub id: u64,
    pub via: Via,
    pub name: String,
    pub on: bool,
    pub downloads: bool,
    pub values: Option<BTreeMap<String, String>>,
    /// Where the browser found Pairr. It's used until someone sets another address.
    pub address: String,
}

/// Turns the form into a channel. Secrets that were left empty stay as they are.
fn channel(form: &Form, before: Option<&Channel>) -> Result<Channel> {
    let service = form.via.service();
    let given = form.values.clone().unwrap_or_default();
    let mut values = BTreeMap::new();
    for field in service.fields {
        let mut value = given.get(field.key).map_or("", |v| v.trim()).to_string();
        if let Some((other, wanted)) = field.only
            && !wanted.contains(&given.get(other).map_or("", String::as_str))
        {
            continue;
        }
        if value.is_empty() && field.secret {
            value = before.filter(|b| b.via == form.via).map_or("", |b| b.value(field.key)).to_string();
        }
        if value.is_empty() {
            if !field.optional {
                return Err(Error::bad(format!("\"{}\" is missing.", field.label)));
            }
            continue;
        }
        if value.len() > 2_000 || value.chars().any(char::is_control) {
            return Err(Error::bad(format!("\"{}\" doesn't look right.", field.label)));
        }
        if !field.options.is_empty() && !field.options.iter().any(|(v, _)| *v == value) {
            return Err(Error::bad(format!("\"{}\" has an unknown value.", field.label)));
        }
        if field.url {
            // Some programs insist on the slash at the end.
            let slash = if field.key == "url" && value.ends_with('/') { "/" } else { "" };
            value = clean_url(&value)? + slash;
        }
        values.insert(field.key.to_string(), value);
    }
    let name: String = form.name.trim().chars().take(60).collect();
    let channel = Channel {
        id: form.id,
        via: form.via,
        name: if name.is_empty() { service.name.to_string() } else { name },
        on: form.on,
        downloads: form.downloads,
        values,
    };
    check(&channel)?;
    Ok(channel)
}

/// Finds mistakes that the service would only answer with something cryptic, or not at all.
fn check(channel: &Channel) -> Result<()> {
    let only = |key: &str, allowed: fn(char) -> bool| channel.value(key).chars().all(allowed);
    match channel.via {
        Via::Discord if !channel.value("url").contains("/api/webhooks/") => {
            Err(Error::bad("That isn't the address of a Discord webhook. It looks like https://discord.com/api/webhooks/..."))
        }
        Via::Discord if !only("mentionId", |c| c.is_ascii_digit()) => Err(Error::bad("The ID of a role or person is a long number.")),
        Via::Telegram if !only("token", |c| c.is_ascii_alphanumeric() || ":_-".contains(c)) => {
            Err(Error::bad("That isn't a bot token. It looks like 123456789:ABC..."))
        }
        Via::Ntfy if channel.value("topic").len() > 64 || !only("topic", |c| c.is_ascii_alphanumeric() || "_-".contains(c)) => {
            Err(Error::bad("A topic is a single word of up to 64 letters, digits, - and _."))
        }
        Via::Email => {
            if !channel.value("port").is_empty() && !channel.value("port").parse().is_ok_and(|p: u16| p > 0) {
                return Err(Error::bad("The port has to be a number, like 587."));
            }
            letter(channel, &News::test()).map(|_| ())
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- the message

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    /// Someone needs an approval.
    Requested,
    /// Someone who doesn't need one started a download.
    Started,
    Test,
}

/// What there is to tell.
#[derive(Clone, Debug)]
pub struct News {
    event: Event,
    kind: Kind,
    title: String,
    year: i64,
    seasons: Vec<i64>,
    user: String,
    poster: String,
    /// The page in Pairr, starting with "#".
    page: String,
}

/// Names come from other programs. In a message, each one is a single short line.
fn line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(150).collect::<String>().trim().to_string()
}

/// "seasons 1 to 3, 5 and specials"
fn seasons_text(seasons: &[i64]) -> String {
    let mut numbers: Vec<i64> = seasons.iter().copied().filter(|s| *s > 0).collect();
    numbers.sort();
    numbers.dedup();
    let mut parts: Vec<String> = Vec::new();
    for run in numbers.chunk_by(|a, b| a + 1 == *b) {
        match run {
            [first, _, .., last] => parts.push(format!("{first} to {last}")),
            few => parts.extend(few.iter().map(i64::to_string)),
        }
    }
    if let Some(first) = parts.first_mut() {
        *first = format!("{} {first}", if numbers.len() == 1 { "season" } else { "seasons" });
    }
    if seasons.contains(&0) {
        parts.push("specials".into());
    }
    match parts.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    }
}

impl News {
    /// Only about `seasons`, because a request can grow.
    pub fn about(request: &Request, seasons: Vec<i64>, event: Event) -> News {
        News {
            event,
            kind: request.kind,
            title: line(&request.title),
            year: request.year,
            seasons,
            user: line(&request.user_name),
            poster: Some(&request.poster).filter(|p| p.starts_with("https://")).cloned().unwrap_or_default(),
            page: match (event, request.kind) {
                (Event::Requested, _) => format!("#/requests/{}", request.id),
                (_, Kind::Movie) => format!("#/movie/{}", request.media_id),
                (_, Kind::Show) => format!("#/show/{}", request.media_id),
            },
        }
    }

    fn test() -> News {
        News {
            event: Event::Test,
            kind: Kind::Movie,
            title: String::new(),
            year: 0,
            seasons: Vec::new(),
            user: String::new(),
            poster: String::new(),
            page: "#/requests".into(),
        }
    }

    fn heading(&self) -> String {
        let year = if self.year > 0 { format!(" ({})", self.year) } else { String::new() };
        match self.event {
            Event::Requested => format!("{} requested {}{year}", self.user, self.title),
            Event::Started => format!("{} is downloading {}{year}", self.user, self.title),
            Event::Test => "A test from Pairr".into(),
        }
    }

    fn text(&self) -> String {
        let what = match self.kind {
            Kind::Movie => "Movie".to_string(),
            Kind::Show if self.seasons.is_empty() => "Show".to_string(),
            Kind::Show => format!("Show, {}", seasons_text(&self.seasons)),
        };
        match self.event {
            Event::Requested => format!("{what}. Waiting for your approval."),
            Event::Started => format!("{what}. No approval needed."),
            Event::Test => "It works. New requests will show up here.".into(),
        }
    }

    fn link(&self, address: &str) -> String {
        if address.is_empty() { String::new() } else { format!("{address}/{}", self.page) }
    }
}

fn html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Discord takes a backslash in front of any punctuation. There is a movie called *batteries not included.
fn no_markdown(text: &str) -> String {
    text.chars().flat_map(|c| c.is_ascii_punctuation().then_some('\\').into_iter().chain([c])).collect()
}

/// Leaves out what is empty. The services refuse an empty address.
fn tidy(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let kept = map.into_iter().map(|(k, v)| (k, tidy(v)));
            Value::Object(kept.filter(|(_, v)| !(v.is_null() || v == "" || v.as_object().is_some_and(|o| o.is_empty()))).collect())
        }
        Value::Array(list) => Value::Array(list.into_iter().map(tidy).collect()),
        other => other,
    }
}

fn discord(channel: &Channel, news: &News, link: &str) -> Value {
    let id = channel.value("mentionId");
    let (content, allowed) = match channel.value("mention") {
        "here" => ("@here".to_string(), json!({"parse": ["everyone"]})),
        "everyone" => ("@everyone".to_string(), json!({"parse": ["everyone"]})),
        "role" => (format!("<@&{id}>"), json!({"parse": [], "roles": [id]})),
        "user" => (format!("<@{id}>"), json!({"parse": [], "users": [id]})),
        _ => (String::new(), json!({"parse": []})),
    };
    // Magenta is a movie and cyan a show, as in Pairr. Violet is for everything else.
    let color = match (news.event, news.kind) {
        (Event::Test, _) => 0x6c5ce7,
        (_, Kind::Movie) => 0xff00c1,
        (_, Kind::Show) => 0x00fff7,
    };
    tidy(json!({
        "username": "Pairr",
        "content": content,
        "allowed_mentions": allowed,
        "embeds": [{
            "title": no_markdown(&news.heading()).chars().take(256).collect::<String>(),
            "description": no_markdown(&news.text()),
            "url": link,
            "color": color,
            "thumbnail": {"url": news.poster},
        }],
    }))
}

fn slack(news: &News, link: &str) -> Value {
    let escape = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let heading = escape(&news.heading());
    let first = if link.is_empty() { format!("*{heading}*") } else { format!("<{}|{heading}>", escape(link)) };
    let mut section = json!({"type": "section", "text": {"type": "mrkdwn", "text": format!("{first}\n{}", escape(&news.text()))}});
    if !news.poster.is_empty() {
        section["accessory"] = json!({"type": "image", "image_url": news.poster, "alt_text": news.title});
    }
    json!({"text": heading, "blocks": [section]})
}

fn telegram(channel: &Channel, news: &News, link: &str) -> Value {
    let mut text = format!("<b>{}</b>\n{}", html(&news.heading()), html(&news.text()));
    if !link.is_empty() {
        text += &format!("\n\n{}", html(link));
    }
    let preview = if news.poster.is_empty() { json!({"is_disabled": true}) } else { json!({"url": news.poster, "prefer_small_media": true}) };
    json!({"chat_id": channel.value("chat"), "text": text, "parse_mode": "HTML", "link_preview_options": preview})
}

/// For programs. Everything is always there, so that scripts don't have to check.
fn details(news: &News, link: &str) -> Value {
    json!({
        "event": news.event,
        "heading": news.heading(),
        "text": news.text(),
        "user": news.user,
        "kind": news.kind,
        "title": news.title,
        "year": news.year,
        "seasons": news.seasons,
        "poster": news.poster,
        "link": link,
    })
}

// ---------------------------------------------------------------- email

fn mailbox(text: &str) -> Result<Mailbox> {
    text.trim().parse().map_err(|_| Error::bad(format!("{} isn't an email address.", text.trim())))
}

/// The message, except for who sends it on. Also finds out whether the addresses are fine.
fn letter(channel: &Channel, news: &News) -> Result<Message> {
    write_letter(channel, news, "")
}

fn write_letter(channel: &Channel, news: &News, link: &str) -> Result<Message> {
    let mut from = mailbox(channel.value("from"))?;
    from.name.get_or_insert_with(|| "Pairr".into());
    let id = format!("<{}@{}>", random_hex(16), from.email.domain());
    let mut message = Message::builder()
        .from(from)
        .subject(news.heading())
        .message_id(Some(id))
        .date_now()
        // Keeps "I'm on vacation" answers away.
        .raw_header(HeaderValue::new(HeaderName::new_from_ascii_str("Auto-Submitted"), "auto-generated".into()));
    for to in channel.value("to").split(',').filter(|t| !t.trim().is_empty()) {
        message = message.to(mailbox(to)?);
    }

    let (heading, text) = (news.heading(), news.text());
    let plain = if link.is_empty() { format!("{heading}\n\n{text}\n") } else { format!("{heading}\n\n{text}\n\n{link}\n") };
    let poster = match news.poster.as_str() {
        "" => String::new(),
        url => format!(r#"<td style="padding-right:20px;vertical-align:top"><img src="{}" alt="" width="92" style="display:block;border-radius:4px"></td>"#, html(url)),
    };
    let button = match link {
        "" => String::new(),
        url => format!(r#"<p style="margin:20px 0 0"><a href="{}" style="display:inline-block;padding:10px 18px;border-radius:4px;background:#6c5ce7;color:#ffffff;text-decoration:none">Open in Pairr</a></p>"#, html(url)),
    };
    let page = format!(
        r#"<table role="presentation" cellpadding="0" cellspacing="0" style="font:16px/1.5 system-ui,sans-serif"><tr>{poster}<td style="vertical-align:top"><p style="margin:0 0 6px;font-weight:600">{}</p><p style="margin:0">{}</p>{button}</td></tr></table>"#,
        html(&heading),
        html(&text),
    );
    message.multipart(MultiPart::alternative_plain_html(plain, page)).map_err(|_| Error::bad("\"To\" needs at least one address."))
}

async fn send_letter(channel: &Channel, news: &News, link: &str) -> std::result::Result<(), Failure> {
    let host = channel.value("host");
    let broken = |e: lettre::transport::smtp::Error| Failure::never(format!("\"{host}\" can't be used as a mail server: {}", cause(&e)));
    let letter = write_letter(channel, news, link).map_err(|e| Failure::never(e.message))?;
    let secure = || TlsParameters::new(host.to_string()).map_err(broken);
    let (tls, usual) = match channel.value("security") {
        "none" => (Tls::None, 25),
        "tls" => (Tls::Wrapper(secure()?), 465),
        _ => (Tls::Required(secure()?), 587),
    };
    let mut server = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
        .tls(tls)
        .port(channel.value("port").parse().unwrap_or(usual))
        .timeout(Some(PATIENCE));
    if !channel.value("user").is_empty() {
        server = server.credentials(Credentials::new(channel.value("user").into(), channel.value("password").into()));
    }
    // The limit above is for each step. A server that answers slowly every time could take forever.
    let sent = tokio::time::timeout(3 * PATIENCE, server.build().send(letter)).await;
    let error = match sent {
        Ok(Ok(_)) => return Ok(()),
        Ok(Err(e)) => e,
        Err(_) => return Err(Failure::soon("The mail server didn't answer in time.")),
    };
    let why = cause(&error);
    // The most common mistake. With the two kinds mixed up, one side speaks and the other waits, or
    // hears something that makes no sense.
    if error.is_timeout() || ["InvalidContentType", "incomplete response"].iter().any(|sign| why.contains(sign)) {
        return Err(Failure::soon("The mail server gives no sensible answer. Maybe the kind of encryption doesn't fit the port."));
    }
    Err(if error.is_permanent() || error.is_client() {
        Failure::never(format!("The mail server refused the message: {why}"))
    } else if error.is_transient() {
        Failure::soon(format!("The mail server didn't take the message: {why}"))
    } else if error.is_tls() {
        Failure::never(format!("There's no secure connection to the mail server: {why}"))
    } else {
        Failure::soon(format!("The mail server can't be reached: {why}"))
    })
}

// ---------------------------------------------------------------- sending

#[derive(Clone, Copy, Debug, PartialEq)]
enum Again {
    /// It would only be refused again.
    Never,
    Soon,
    /// The service said when, in seconds.
    After(u64),
}

#[derive(Debug)]
struct Failure {
    message: String,
    again: Again,
    /// Something in the message was wrong, and not the token or the address.
    content: bool,
}

impl Failure {
    fn never(message: impl Into<String>) -> Failure {
        Failure { message: message.into(), again: Again::Never, content: false }
    }
    fn soon(message: impl Into<String>) -> Failure {
        Failure { message: message.into(), again: Again::Soon, content: false }
    }
}

/// The innermost reason. The outer ones say little, and can contain the address with its secret.
fn cause(error: &dyn std::error::Error) -> String {
    let mut inner = error.source();
    while let Some(next) = inner.and_then(|e| e.source()) {
        inner = Some(next);
    }
    line(&inner.map_or_else(|| "no reason given".to_string(), |e| e.to_string()))
}

/// What the service has to say about a refusal. All of them have their own way.
fn reason(status: StatusCode, body: &str) -> String {
    let answer: Value = serde_json::from_str(body).unwrap_or_default();
    let listed = answer.list("errors").first().and_then(Value::as_str).unwrap_or("");
    let named = ["description", "errorDescription", "message", "error"].map(|key| answer.text(key));
    let plain = if answer.is_null() && !body.contains('<') { body } else { "" };
    let said = [listed].into_iter().chain(named).chain([plain]).map(line).find(|t| !t.is_empty());
    said.unwrap_or_else(|| status.to_string())
}

async fn judge(name: &str, sent: reqwest::Result<reqwest::Response>) -> std::result::Result<(), Failure> {
    let response = match sent {
        Ok(response) => response,
        Err(e) if e.is_timeout() => return Err(Failure::soon(format!("{name} didn't answer in time."))),
        Err(e) if e.is_builder() => return Err(Failure::never(format!("The settings for {name} don't work: {}", cause(&e)))),
        Err(e) => return Err(Failure::soon(format!("{name} can't be reached: {}", cause(&e)))),
    };
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    if status.is_redirection() {
        return Err(Failure::never(format!("{name} sent Pairr on to another address. Check the one in the settings, also whether it starts with http or https.")));
    }
    let header = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<f64>().ok());
    let body = response.text().await.unwrap_or_default();
    let message = format!("{name} refused the message: {}", reason(status, &body));
    if status == StatusCode::TOO_MANY_REQUESTS {
        let answer: Value = serde_json::from_str(&body).unwrap_or_default();
        let wait = header.unwrap_or_else(|| answer["parameters"].num("retry_after").max(answer.num("retry_after")));
        return Err(Failure { message, again: Again::After((wait.ceil() as u64).clamp(1, 60)), content: false });
    }
    let again = if status.is_server_error() { Again::Soon } else { Again::Never };
    Err(Failure { message, again, content: status == StatusCode::BAD_REQUEST })
}

/// How the last message went.
#[derive(Clone, Debug)]
struct Outcome {
    /// Empty if it arrived.
    error: String,
    at: i64,
}

#[derive(Default)]
struct Line {
    /// Held while sending, so that messages arrive in order and a service that asks for a break gets one.
    turn: tokio::sync::Mutex<()>,
    last: Mutex<Option<Outcome>>,
}

/// What is remembered about the channels until the next restart.
#[derive(Default)]
pub struct Lines(Mutex<HashMap<u64, Arc<Line>>>);

impl Lines {
    fn of(&self, id: u64) -> Arc<Line> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).entry(id).or_default().clone()
    }

    fn forget(&self, id: u64) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }

    fn last(&self, id: u64) -> Option<Outcome> {
        self.of(id).last.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn note(&self, id: u64, error: &str) {
        let outcome = Outcome { error: error.to_string(), at: now() };
        *self.of(id).last.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
    }
}

impl App {
    /// Tells everyone who wants to know, in the background. Whoever made the request doesn't wait for it.
    pub fn tell_admins(self: &Arc<Self>, news: News) {
        let ids: Vec<u64> = self.store.read(|d| {
            let wanted = d.settings.channels.iter().filter(|c| c.on && (c.downloads || news.event == Event::Requested));
            wanted.map(|c| c.id).collect()
        });
        for id in ids {
            let (app, news) = (self.clone(), news.clone());
            tokio::spawn(async move { app.deliver(id, news).await });
        }
    }

    /// Tries a few times, because a server that restarts is back after a minute.
    async fn deliver(&self, id: u64, news: News) {
        let mut waits = self.options.retries.iter();
        loop {
            // Read again each time: maybe someone just fixed the settings, or removed the channel.
            let channel = self.store.read(|d| d.settings.channels.iter().find(|c| c.id == id && c.on).cloned());
            let Some(channel) = channel else {
                return;
            };
            let failure = {
                let line = self.lines.of(id);
                let _turn = line.turn.lock().await;
                self.send_patiently(&channel, &news).await
            };
            let Err(failure) = failure else {
                return self.lines.note(id, "");
            };
            match waits.next() {
                Some(wait) if failure.again != Again::Never => tokio::time::sleep(*wait).await,
                _ => {
                    eprintln!("notification \"{}\" failed: {}", channel.name, failure.message);
                    return self.lines.note(id, &failure.message);
                }
            }
        }
    }

    /// Waits when the service says that it's too much at once.
    async fn send_patiently(&self, channel: &Channel, news: &News) -> std::result::Result<(), Failure> {
        for _ in 0..5 {
            match self.send(channel, news).await {
                Err(Failure { again: Again::After(seconds), .. }) => tokio::time::sleep(Duration::from_secs(seconds)).await,
                done => return done,
            }
        }
        self.send(channel, news).await
    }

    async fn send(&self, channel: &Channel, news: &News) -> std::result::Result<(), Failure> {
        match self.post(channel, news).await {
            // Some services fetch the poster themselves, and refuse the message if they can't. Better
            // without a poster than not at all.
            Err(failure) if failure.content && !news.poster.is_empty() => {
                self.post(channel, &News { poster: String::new(), ..news.clone() }).await
            }
            done => done,
        }
    }

    async fn post(&self, channel: &Channel, news: &News) -> std::result::Result<(), Failure> {
        let link = &news.link(&self.store.read(|d| d.settings.address.clone()));
        let value = |key| channel.value(key);
        let request = match channel.via {
            Via::Email => return send_letter(channel, news, link).await,
            // Without "wait", Discord doesn't say when it drops a message.
            Via::Discord => self.http.post(value("url")).query(&[("wait", "true")]).json(&discord(channel, news, link)),
            Via::Slack => self.http.post(value("url")).json(&slack(news, link)),
            Via::Telegram => {
                let url = format!("{}/bot{}/sendMessage", self.options.telegram_url, value("token"));
                self.http.post(url).json(&telegram(channel, news, link))
            }
            Via::Ntfy => {
                let picture = if news.kind == Kind::Movie { "clapper" } else { "tv" };
                let request = self.http.post(value("server")).json(&tidy(json!({
                    "topic": value("topic"), "title": news.heading(), "message": news.text(), "tags": [picture], "click": link, "icon": news.poster,
                })));
                if value("token").is_empty() { request } else { request.bearer_auth(value("token")) }
            }
            Via::Pushover => self.http.post(format!("{}/1/messages.json", self.options.pushover_url)).json(&tidy(json!({
                "token": value("token"), "user": value("user"), "title": news.heading(), "message": news.text(),
                "url": link, "url_title": if link.is_empty() { "" } else { "Open in Pairr" },
            }))),
            Via::Gotify => self.http.post(format!("{}/message", value("server"))).header("X-Gotify-Key", value("token")).json(&tidy(json!({
                // From 4 on, the app makes a sound.
                "title": news.heading(), "message": news.text(), "priority": 5,
                "extras": {"client::notification": {"click": {"url": link}, "bigImageUrl": news.poster}},
            }))),
            Via::Webhook => {
                let request = self.http.post(value("url")).json(&details(news, link));
                if value("authorization").is_empty() { request } else { request.header("Authorization", value("authorization")) }
            }
        };
        judge(channel.via.service().name, request.timeout(PATIENCE).send().await).await
    }

    // ------------------------------------------------------------ settings

    pub fn describe_channels(&self) -> Value {
        let (channels, address) = self.store.read(|d| (d.settings.channels.clone(), d.settings.address.clone()));
        let services: Vec<Value> = ALL
            .iter()
            .map(|via| {
                let mut service = json!(via.service());
                service["via"] = json!(via);
                service
            })
            .collect();
        let channels: Vec<Value> = channels
            .iter()
            .map(|c| {
                let secret = |key: &str| c.via.service().fields.iter().any(|f| f.key == key && f.secret);
                let (secrets, open): (Vec<_>, Vec<_>) = c.values.iter().partition(|(key, _)| secret(key));
                json!({
                    "id": c.id,
                    "via": c.via,
                    "name": c.name,
                    "on": c.on,
                    "downloads": c.downloads,
                    "target": c.target(),
                    "values": open.into_iter().collect::<BTreeMap<_, _>>(),
                    "saved": secrets.into_iter().map(|(key, _)| key).collect::<Vec<_>>(),
                    "last": self.lines.last(c.id).map(|o| json!({"error": o.error, "ago": (now() - o.at).max(0)})),
                })
            })
            .collect();
        json!({"services": services, "channels": channels, "address": address})
    }

    /// Whether the last message didn't arrive somewhere.
    pub fn is_failing(&self) -> bool {
        let ids: Vec<u64> = self.store.read(|d| d.settings.channels.iter().filter(|c| c.on).map(|c| c.id).collect());
        ids.into_iter().any(|id| self.lines.last(id).is_some_and(|o| !o.error.is_empty()))
    }

    /// Adds a channel, or changes the one with the form's id.
    pub fn save_channel(&self, form: &Form) -> Result<()> {
        let address = clean_url(&form.address).unwrap_or_default();
        self.store.update(|d| {
            let place = d.settings.channels.iter().position(|c| c.id == form.id);
            if place.is_none() && form.id != 0 {
                return Err(Error::missing("Someone removed this notification in the meantime."));
            }
            let mut next = channel(form, place.map(|p| &d.settings.channels[p]))?;
            match place {
                Some(place) => d.settings.channels[place] = next,
                None if d.settings.channels.len() >= 50 => return Err(Error::bad("That's enough notifications.")),
                None => {
                    next.id = d.next_id();
                    d.settings.channels.push(next);
                }
            }
            if d.settings.address.is_empty() {
                d.settings.address = address;
            }
            Ok(())
        })?;
        self.lines.forget(form.id);
        Ok(())
    }

    pub fn remove_channel(&self, id: u64) -> Result<()> {
        self.store.update(|d| {
            d.settings.channels.retain(|c| c.id != id);
            Ok(())
        })?;
        self.lines.forget(id);
        Ok(())
    }

    /// Sends a test, also with values that aren't saved yet, and says what went wrong.
    pub async fn try_channel(&self, form: &Form) -> Result<()> {
        let saved = self.store.read(|d| d.settings.channels.iter().find(|c| c.id == form.id).cloned());
        let target = match (&form.values, &saved) {
            (None, Some(saved)) => saved.clone(),
            _ => channel(form, saved.as_ref())?,
        };
        let sent = self.send(&target, &News::test()).await;
        if form.values.is_none() {
            self.lines.note(target.id, sent.as_ref().err().map_or("", |f| f.message.as_str()));
        }
        sent.map_err(|f| Error::upstream(f.message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn news(kind: Kind, title: &str, seasons: &[i64]) -> News {
        let request = Request {
            id: 12,
            user_name: "mia".into(),
            kind,
            media_id: 603,
            title: title.into(),
            year: 1999,
            poster: "https://image.tmdb.org/t/p/w342/a.jpg".into(),
            ..Request::default()
        };
        News::about(&request, seasons.to_vec(), Event::Requested)
    }

    fn form(via: Via, values: &[(&str, &str)]) -> Form {
        let values = values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Form { via, on: true, values: Some(values), ..Form::default() }
    }

    #[test]
    fn describes_seasons() {
        for (seasons, text) in [
            (&[1][..], "season 1"),
            (&[2, 1], "seasons 1 and 2"),
            (&[1, 2, 3, 5], "seasons 1 to 3 and 5"),
            (&[1, 3, 0], "seasons 1, 3 and specials"),
            (&[4, 0], "season 4 and specials"),
            (&[0], "specials"),
        ] {
            assert_eq!(seasons_text(seasons), text);
        }
    }

    #[test]
    fn says_what_happened() {
        let show = news(Kind::Show, "Severance", &[1, 2]);
        assert_eq!(show.heading(), "mia requested Severance (1999)");
        assert_eq!(show.text(), "Show, seasons 1 and 2. Waiting for your approval.");
        assert_eq!(show.link("https://pairr.example.com"), "https://pairr.example.com/#/requests/12");
        assert_eq!(show.link(""), "");
        assert_eq!(news(Kind::Movie, "A\r\nBcc: b", &[]).title, "A  Bcc: b");
    }

    #[test]
    fn titles_stay_text_everywhere() {
        let odd = news(Kind::Movie, "*batteries <@1> & @everyone", &[]);
        let channel = Channel::default();
        let message = discord(&channel, &odd, "");
        assert_eq!(message["embeds"][0].text("title"), r"mia requested \*batteries \<\@1\> \& \@everyone \(1999\)");
        assert_eq!(message["allowed_mentions"], json!({"parse": []}));
        assert!(message.get("content").is_none() && message["embeds"][0].get("url").is_none(), "nothing empty is sent");
        assert!(telegram(&channel, &odd, "").text("text").contains("*batteries &lt;@1&gt; &amp; @everyone"));
        assert!(slack(&odd, "")["blocks"][0]["text"].text("text").contains("*batteries &lt;@1&gt; &amp; @everyone"));
    }

    #[test]
    fn mentions_only_who_was_chosen() {
        let url = ("url", "https://discord.com/api/webhooks/1/x");
        let role = channel(&form(Via::Discord, &[url, ("mention", "role"), ("mentionId", "42")]), None).unwrap();
        let message = discord(&role, &News::test(), "");
        assert_eq!(message.text("content"), "<@&42>");
        assert_eq!(message["allowed_mentions"], json!({"parse": [], "roles": ["42"]}));
        assert!(channel(&form(Via::Discord, &[url, ("mention", "user")]), None).is_err(), "nobody was chosen");
        let nobody = channel(&form(Via::Discord, &[url, ("mentionId", "42")]), None).unwrap();
        assert_eq!(nobody.value("mentionId"), "");
    }

    #[test]
    fn checks_what_was_filled_in() {
        let mail = [("host", "mail"), ("security", "starttls"), ("from", "pairr@example.com"), ("to", "a@example.com, Bo <b@example.com>")];
        assert!(channel(&form(Via::Email, &mail), None).is_ok());
        for (via, values, wrong) in [
            (Via::Discord, &[("url", "https://example.com/x")][..], "Discord webhook"),
            (Via::Slack, &[("url", "ftp://example.com")], "http://"),
            (Via::Telegram, &[("token", "1:a/../b"), ("chat", "1")], "bot token"),
            (Via::Telegram, &[("token", "1:a")], "\"Chat ID\" is missing"),
            (Via::Ntfy, &[("server", "ntfy.sh"), ("topic", "two words")], "single word"),
            (Via::Email, &[("host", "mail"), ("security", "tls"), ("from", "pairr"), ("to", "a@example.com")], "pairr isn't an email address"),
            (Via::Email, &[("host", "mail"), ("security", "tls"), ("from", "p@example.com"), ("to", " , ")], "at least one"),
            (Via::Email, &[("host", "mail"), ("security", "odd"), ("from", "p@example.com"), ("to", "a@example.com")], "unknown value"),
            (Via::Email, &[("host", "mail"), ("security", "tls"), ("port", "0"), ("from", "p@example.com"), ("to", "a@example.com")], "port"),
        ] {
            let error = channel(&form(via, values), None).unwrap_err().message;
            assert!(error.contains(wrong), "{error}");
        }
    }

    #[test]
    fn keeps_secrets_that_were_left_empty() {
        let before = channel(&form(Via::Gotify, &[("server", "gotify.lan/"), ("token", "secret")]), None).unwrap();
        assert_eq!(before.value("server"), "http://gotify.lan");
        let after = channel(&form(Via::Gotify, &[("server", "https://gotify.lan"), ("token", "")]), Some(&before)).unwrap();
        assert_eq!((after.value("server"), after.value("token")), ("https://gotify.lan", "secret"));
        assert!(channel(&form(Via::Pushover, &[("user", "u"), ("token", "")]), Some(&before)).is_err(), "it's for another service");
        let hook = channel(&form(Via::Webhook, &[("url", "http://ha.lan/hook/")]), None).unwrap();
        assert_eq!(hook.value("url"), "http://ha.lan/hook/");
    }

    #[test]
    fn writes_a_letter() {
        let mail = channel(
            &form(Via::Email, &[("host", "mail"), ("security", "none"), ("from", "pairr@example.com"), ("to", "a@example.com,b@example.com")]),
            None,
        )
        .unwrap();
        let odd = news(Kind::Movie, "Amélie <b>", &[]);
        let text = String::from_utf8(write_letter(&mail, &odd, "https://pairr.example.com/#/requests/12").unwrap().formatted()).unwrap();
        for part in ["From: Pairr <pairr@example.com>", "To: a@example.com, b@example.com", "@example.com>\r\n", "Auto-Submitted: auto-generated", "multipart/alternative"] {
            assert!(text.contains(part), "{part} in {text}");
        }
        let (_, page) = text.split_once("text/html").unwrap();
        assert!(page.contains("&lt;b&gt;") && !page.contains("<b>"), "titles aren't HTML");
    }

    #[test]
    fn finds_the_reason() {
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(reason(bad, r#"{"message": "Unknown Webhook", "code": 10015}"#), "Unknown Webhook");
        assert_eq!(reason(bad, r#"{"token": "invalid", "errors": ["application token is invalid"], "status": 0}"#), "application token is invalid");
        assert_eq!(reason(bad, r#"{"ok": false, "error_code": 401, "description": "Unauthorized"}"#), "Unauthorized");
        assert_eq!(reason(bad, r#"{"code": 40301, "http": 403, "error": "forbidden"}"#), "forbidden");
        assert_eq!(reason(bad, "no_team"), "no_team");
        assert_eq!(reason(bad, "<html>nginx</html>"), "400 Bad Request");
    }
}
