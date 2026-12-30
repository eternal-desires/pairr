# Pairr

Movies and shows in one place. Pairr puts **Radarr** and **Sonarr** behind a single page, where the people
you share your server with search for something, ask for it and see when it's there. A small, self-hosted
alternative to Seerr (Overseerr / Jellyseerr).

![Approving a request: a list of releases to pick from, with sorting and filters](docs/approve.jpg)

## Install

On a server with Debian or Ubuntu:

```bash
curl -fsSL https://github.com/eternal-desires/pairr/releases/latest/download/install.sh | sudo bash
```

It installs Docker if that's missing, finds Radarr, Sonarr and Jellyfin on the server, and asks a few
questions. Then it tells you the address to open. More under [Installing](#installing).

New versions install themselves. More under [Updates](#updates).

## Features

- One search box for movies and shows. Results from both are mixed, best match first
- Download a movie, a whole show or only the seasons you pick, with the default quality and folder or
  others
- Choose a release by hand: size, seeders, leechers, languages, score, and why Radarr or Sonarr would
  skip it. Sort by seeders, peers, indexer, size or age, and filter by name, indexer, quality and seeders
- Conditions for automatic downloads: a least number of seeders, and which indexers to prefer, use last or
  never use without someone picking
- A folder of its own for anime, another folder for a single title, and moving titles that are in the
  library already, with their files
- One live download list for both, including downloads that Pairr didn't start. Shows what is stuck and
  why. Admins can cancel a download or have another release tried
- The library of both with filters, recently added, and what comes out soon
- Trending and recommended movies from Radarr. Trending shows with a free TMDB key (optional)
- Sign in with Jellyfin or with a Pairr password
- Members' downloads can wait for an admin's approval, or start right away, per person
- Approving opens a list of what the indexers have, and the admin picks the download. For a show, one
  or more per season. Radarr or Sonarr can still choose, for all of it or for the seasons that are left
- Tells the admins about new requests: Discord, email, Telegram, Slack, ntfy, Pushover, Gotify or a webhook
- Works on phones, and can be added to the home screen
- Updates itself, and goes back if a new version does not start
- One small program and one data file. No database, no Node

## Installing

You need a server with Debian 12 or 13, or Ubuntu, and Radarr or Sonarr that it can reach. Ordinary (x86-64)
and ARM servers both work, a Raspberry Pi with a 64-bit system too.

The [installer](install.sh) puts Pairr into `/opt/pairr` and:

1. installs Docker if it's missing,
2. finds Radarr, Sonarr and Jellyfin, in Docker or installed directly, and reads the addresses and API
   keys from their own settings. It asks for what it can't find,
3. asks for a port (5056 unless you pick another; Seerr uses 5055, so both can run side by side),
   whether there is a reverse proxy, and a name and password for the admin,
4. downloads the image, installs a small service for updates, and starts Pairr.

For another folder, end the command with `| sudo PAIRR_DIR=/srv/pairr bash` instead.

### With Docker Compose

If you'd rather do it yourself, or your server runs something else than Debian or Ubuntu, take
[docker-compose.yml](docker-compose.yml) and [.env.example](.env.example):

```bash
cp .env.example .env && chmod 600 .env     # then fill it in
mkdir -p data && sudo chown 1000:1000 data # PUID and PGID from .env
docker compose up -d
docker logs pairr                          # shows the admin password of the first start
```

Pairr installed like this can't update itself, but it shows when there is a new version. Update it with
`docker compose pull && docker compose up -d`.

### Removing it

```bash
sudo systemctl disable --now pairr-update.path
sudo rm /etc/systemd/system/pairr-update.{path,service} /usr/local/sbin/pairr-update /etc/default/pairr-update
cd /opt/pairr && sudo docker compose down
```

Radarr and Sonarr stay as they are. `/opt/pairr` has your settings and users, delete it if you don't need
them any more.

## Updates

Pairr looks for a new release on GitHub every six hours, and installs it when nobody has done anything in
Pairr for five minutes. Under **Settings > Updates** you can check at once, see what's new, install it with a
click, or have Pairr only tell the admins or not look at all. Checking sends nothing about you or your server.

If a new version doesn't start, the one before it comes back by itself, and Pairr waits for the next one.

Other ways to update: `sudo pairr-update` on the server, or running the install command again. The latter also
brings the newest `docker-compose.yml` and update service, and keeps your settings. Put changes of your own into
`docker-compose.override.yml`, because `docker-compose.yml` gets replaced.

To stay on one version, add `PAIRR_IMAGE=ghcr.io/eternal-desires/pairr:1.3.0` to `.env` and run
`docker compose up -d`.

How it works: a container can't replace itself, unless it gets access to Docker, and with that it could do
anything on the server. So Pairr only puts a file into its data folder, `update-request`. systemd sees
the file and runs `/usr/local/sbin/pairr-update`, which can do nothing but get the newest image.
`journalctl -u pairr-update` shows what it did.

## Settings

Radarr, Sonarr, Jellyfin, TMDB, notifications and users are managed in Pairr under **Settings**. `.env`
holds the rest:

| Name | Default | |
|---|---|---|
| `PAIRR_PORT` | `5056` | Port, 1024 or higher |
| `PAIRR_BIND` | `0.0.0.0` | `127.0.0.1` makes Pairr reachable only from the server itself |
| `PAIRR_TRUST_PROXY` | `false` | `true` behind a reverse proxy, and only then |
| `PUID`, `PGID` | `1000` | User that Pairr runs as. It owns `./data` and needs no access to your media |
| `PAIRR_RADARR_URL`, `_KEY` | | Fill in Settings when Radarr isn't connected yet |
| `PAIRR_SONARR_URL`, `_KEY` | | The same for Sonarr |
| `PAIRR_JELLYFIN_URL` | | The same for signing in with Jellyfin |

If you disconnect something in Settings for good, clear its lines in `.env` too. Otherwise the next
start connects it again.

### Who may do what

| | Member | Member without approval | Admin |
|---|---|---|---|
| Search, library, download list | yes | yes | yes |
| Movies and seasons | asks for them | downloads | downloads |
| Quality, folder, picking a release, cancelling | | | yes |
| Approving, settings, users | | | yes |

People who sign in with Jellyfin start as members, also if they are Jellyfin admins. An admin can
change that under Settings > Users, or from the command line (below), even before they first sign in.

### Approving

To search for a title, Radarr and Sonarr need to have it. So opening the list adds it to them, switched
off, so that nothing downloads by itself. If the request is denied or withdrawn, Pairr takes the title out
again. It never deletes files. Results are kept for 15 minutes; "Search again" asks the indexers anew.

"Change" at the top of the list picks another folder or quality for this title.

### Notifications

Under Settings > Notifications, "Add" lists where Pairr can tell the admins about a new request. You can add
as many as you like, also several of the same kind.

| | What you need |
|---|---|
| Discord | A webhook of the channel. Pairr can mention a role or a person with it |
| Email | A mail account that sends the messages (SMTP). For Gmail, an [app password](https://myaccount.google.com/apppasswords) |
| Telegram | A bot, from @BotFather, and the ID of the chat |
| Slack | The address of an incoming webhook |
| ntfy | A topic, on ntfy.sh or your own server |
| Pushover | Your user key and the token of an application |
| Gotify | Your server and the token of an application |
| Webhook | Any address that takes a POST request |

- **"Send a test"** tells you right away what's wrong, if something is.
- **Pairr's address** is where the links in the messages go. Pairr takes it from your browser when you add the
  first notification. If you did that at home and read messages elsewhere, put in the public address.
- **Downloads that need no approval** are announced too, unless you untick that. What admins download
  themselves never is.
- A message that doesn't get through is sent again after 10 seconds and after another minute. After that,
  Settings gets a badge and shows the reason.

The webhook gets this as JSON. `event` is `requested`, `started` (a download that needed no approval) or
`test`, `kind` is `movie` or `show`, and all fields are always there:

```json
{
  "event": "requested",
  "heading": "mia requested Severance (2022)",
  "text": "Show, seasons 1 and 2. Waiting for your approval.",
  "user": "mia",
  "kind": "show",
  "title": "Severance",
  "year": 2022,
  "seasons": [1, 2],
  "poster": "https://...",
  "link": "https://pairr.example.com/#/requests/12"
}
```

### Folders

Pairr offers the root folders that Radarr and Sonarr have (there: Settings > Media Management). Add the
missing ones there first. In Pairr, under Settings > Sonarr, "Folder for anime" is where new shows go that
Sonarr lists as anime. Shows that are in the library stay where they are until an admin moves them, with
"Change folder or quality" on the show's page. Radarr and Sonarr do the moving, with the files.

### Automatic downloads

Radarr and Sonarr choose what to download, so Pairr writes these conditions into their indexers. They hold
for everything the two download by themselves, also when Pairr isn't involved.

- **Seeders, at least:** torrents with fewer are skipped. The two have no such condition for peers.
- **Preferred, Normal, Last resort:** decides between releases of the same quality and score. If the
  indexers are on the same step, more seeders win. In Radarr and Sonarr this is the indexer priority: 10,
  25 and 40. A number that already means the same is left alone.
- **Never automatically:** switches off RSS and automatic search for the indexer. It still shows up when
  someone chooses a release by hand.

Prowlarr puts its own values back when it syncs. Pairr checks every ten minutes, and before each search
that it starts, and sets yours again. In between, a download that Radarr or Sonarr start by themselves can
slip through. An indexer that is switched off altogether stays off. "Stop managing this" makes Pairr forget
the conditions; the current values stay in Radarr and Sonarr.

## Reverse proxy

Set `PAIRR_TRUST_PROXY=true`, so that Pairr knows each visitor's address and marks its cookie as
HTTPS-only. Pairr needs its own (sub)domain.

Caddy:

```
pairr.example.com {
    reverse_proxy 127.0.0.1:5056
}
```

nginx:

```nginx
location / {
    proxy_pass http://127.0.0.1:5056;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_read_timeout 200s;   # searching for releases by hand can take a while
}
```

If the proxy runs in its own Docker network, keep `PAIRR_BIND=0.0.0.0` and use the server's address
instead of `127.0.0.1`.

## Users from the command line

```bash
docker exec pairr pairr user list
echo 'the password' | docker exec -i pairr pairr user add mia             # --admin, --approve
echo 'the password' | docker exec -i pairr pairr user passwd admin        # locked out
docker exec pairr pairr user delete mia
docker exec pairr pairr user admin mia                                   # make mia an admin
docker exec pairr pairr user admin mia --jellyfin                        # the Jellyfin account mia
```

`--approve` means that this person's downloads need no approval. A Jellyfin account and a Pairr account
with the same name are two different users. With `--jellyfin`, an account that hasn't signed in to Pairr
yet becomes an admin when it does.

## When something doesn't work

- **"Radarr can't be reached":** Pairr shares the server's network, so `http://localhost:7878` works if
  it works on the server: `curl -I http://localhost:7878`. A Radarr container has to publish its port
  (`ports: ["7878:7878"]`). Behind a VPN container such as gluetun, that container publishes it.
- **Pairr doesn't open from other devices:** allow the port in the firewall, `sudo ufw allow 5056/tcp`.
- **A download stays on "Searching":** Radarr or Sonarr found nothing it likes. "Choose a release" shows
  everything your indexers have, and why each one was skipped.
- **Everything else:** `docker logs pairr`.

Pairr connects to one Radarr and one Sonarr. A second pair, for example for 4K, isn't supported.

**Backup:** copy `data/pairr.json`. It holds the API keys, the tokens and passwords for notifications, and
the hashes of the users' passwords, so keep it private.

## Security

Passwords are stored as Argon2 hashes, and sessions only as hashes. Repeated wrong passwords are slowed
down. API keys, tokens and download links stay on the server and are never sent to a browser. The container
runs as an ordinary user with a read-only file system. The page loads its fonts from Google Fonts, and posters
from the addresses that Radarr and Sonarr give (TMDB and TheTVDB). Pairr itself asks GitHub for new versions,
unless you turn that off. Notifications contain the name of whoever asked, the title and a link to your Pairr,
and only go to the services that you add.

## Development

Rust, with the interface in `web/` as plain JavaScript and CSS. There is no build step for it.

```bash
cargo test                  # everything, against stand-ins for Radarr, Sonarr, Jellyfin and TMDB
cargo run --example demo    # Pairr with made-up services on http://localhost:5056, no server needed
```

The demo's users are `admin` and `mia`, both with the password `password`.

HTTPS needs a C compiler. On Windows, that means Rust's MSVC toolchain and the Visual Studio Build Tools.

| | |
|---|---|
| `src/arr.rs` | Talks to Radarr and Sonarr |
| `src/media.rs` | Turns their answers into one list of titles, states and downloads |
| `src/actions.rs` | Adding, searching, picking releases, moving, cancelling |
| `src/rules.rs` | The conditions for automatic downloads |
| `src/notify.rs` | Telling the admins about requests. A new service only needs changes here |
| `src/api.rs`, `src/auth.rs` | What the page calls, signing in |
| `src/updates.rs`, `pairr-update` | Looking for a new version, and the script on the server that installs it |
| `src/store.rs` | The data file |
| `tests/api.rs` | End-to-end tests, with the stand-ins in `tests/mock` |

`tests/server.sh` installs Pairr next to the real Radarr and Sonarr, uses it with a real mail server, ntfy and
Gotify, and updates it. It changes the machine that it runs on, so it only runs on GitHub.

To run your own build on a server, clone the repository there and use `sudo bash setup.sh --build`.

**Releasing:** set the version in `Cargo.toml` and its codename there and in `src/api.rs`, describe it in
`CHANGELOG.md`, and push a tag like `v1.3.0`. GitHub runs the tests, builds the images and makes the release.
