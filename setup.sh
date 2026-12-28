#!/usr/bin/env bash
# Sets up Pairr on Debian 13 (trixie). Also works on Debian 12 and Ubuntu. install.sh runs this.
#   sudo bash setup.sh            set it up. Later: update and restart it with the saved settings
#   sudo bash setup.sh --build    the same, but build the image from the source code in this folder
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

B=$'\e[1m'; G=$'\e[32m'; Y=$'\e[33m'; R=$'\e[31m'; N=$'\e[0m'
info() { echo "${G}==>${N} ${B}$*${N}"; }
note() { echo "    $*"; }
warn() { echo "${Y}warning:${N} $*"; }
die()  { echo "${R}error:${N} $*" >&2; exit 1; }
ask() { # ask "question" "default" -> REPLY
  local q="$1" d="${2:-}"
  if [ -n "$d" ]; then read -r -p "$q [$d]: " REPLY || true; REPLY="${REPLY:-$d}"
  else read -r -p "$q: " REPLY || true; fi
}
yes() { # yes "question" Y|N
  local d="${2:-Y}" p="[Y/n]"; [ "$d" = N ] && p="[y/N]"
  read -r -p "$1 $p " REPLY || true; REPLY="${REPLY:-$d}"
  [[ "$REPLY" =~ ^[Yy] ]]
}

[ "$(id -u)" -eq 0 ] || die "please run as root:  sudo bash setup.sh"
[ -f docker-compose.yml ] && [ -f pairr-update ] || die "run this from the pairr folder"
BUILD=""
case "${1:-}" in
  --build) BUILD=1; [ -f Dockerfile ] || die "the source code isn't in this folder" ;;
  "") ;;
  *) die "unknown option $1" ;;
esac

. /etc/os-release 2>/dev/null || true
info "Pairr setup on ${PRETTY_NAME:-unknown OS}"
[ "${ID:-}" = debian ] || [ "${ID:-}" = ubuntu ] || warn "untested distribution, continuing anyway"

# ------------------------------------------------------------------ docker
install_docker() {
  info "Installing Docker"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq ca-certificates curl >/dev/null
  local distro="debian"; [ "${ID:-}" = ubuntu ] && distro="ubuntu"
  install -m 0755 -d /etc/apt/keyrings
  if curl -fsSL "https://download.docker.com/linux/$distro/gpg" -o /etc/apt/keyrings/docker.asc; then
    chmod a+r /etc/apt/keyrings/docker.asc
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/$distro ${VERSION_CODENAME:-trixie} stable" \
      > /etc/apt/sources.list.d/docker.list
    apt-get update -qq || true
  fi
  if ! apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin >/dev/null; then
    warn "Docker's own repository didn't work, using the Debian packages instead"
    rm -f /etc/apt/sources.list.d/docker.list
    apt-get update -qq
    apt-get install -y -qq docker.io docker-compose >/dev/null || apt-get install -y -qq docker.io >/dev/null
  fi
  systemctl enable --now docker >/dev/null 2>&1 || true
}
command -v docker >/dev/null 2>&1 || install_docker
systemctl is-active --quiet docker 2>/dev/null || systemctl start docker 2>/dev/null || true
docker info >/dev/null 2>&1 || die "Docker is installed but not running (try: systemctl status docker)"
if ! docker compose version >/dev/null 2>&1 && ! command -v docker-compose >/dev/null 2>&1; then
  apt-get install -y -qq docker-compose-plugin >/dev/null 2>&1 || apt-get install -y -qq docker-compose >/dev/null 2>&1 || true
fi
if docker compose version >/dev/null 2>&1; then DC=(docker compose); else DC=(docker-compose); fi
command -v curl >/dev/null 2>&1 || apt-get install -y -qq curl >/dev/null

setting() { sed -n "s/^$1=//p" .env | tail -n1; }
set_setting() { # name value
  if grep -q "^$1=" .env; then sed -i "s|^$1=.*|$1=$2|" .env
  else [ -z "$(tail -c1 .env)" ] || echo >> .env; echo "$1=$2" >> .env; fi
}
get_image() {
  if [ -n "$BUILD" ]; then
    info "Building Pairr (the first time takes a few minutes)"
    local image; image="$(setting PAIRR_IMAGE)"
    docker build -t "${image:-ghcr.io/eternal-desires/pairr:latest}" . || die "building failed"
  else
    info "Downloading Pairr"
    "${DC[@]}" pull || die "the download failed. Check the internet connection and run this again."
  fi
}
# Pairr can't replace itself from inside its container. It puts a file into its data folder when there is a
# new version and it may install it, and systemd starts pairr-update then.
install_updater() {
  if [ ! -d /run/systemd/system ]; then
    set_setting PAIRR_UPDATER false
    warn "this system doesn't use systemd, so Pairr can't update itself. Run this script again to update."
    return
  fi
  local here="${PWD//%/%%}"
  install -m 0755 pairr-update /usr/local/sbin/pairr-update
  (umask 022
  printf '# The folder that Pairr is in\nDIR=%q\n' "$PWD" > /etc/default/pairr-update
  cat > /etc/systemd/system/pairr-update.path <<EOF
[Unit]
Description=Waits for Pairr to ask for an update

[Path]
PathExists=$here/data/update-request

[Install]
WantedBy=multi-user.target
EOF
  cat > /etc/systemd/system/pairr-update.service <<EOF
[Unit]
Description=Updates Pairr to the newest release
Wants=network-online.target
After=docker.service network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/pairr-update
TimeoutStartSec=30min
EOF
  )
  systemctl daemon-reload
  systemctl enable pairr-update.path >/dev/null 2>&1
  systemctl restart pairr-update.path
  set_setting PAIRR_UPDATER true
}
start() {
  info "Starting Pairr"
  "${DC[@]}" up -d --force-recreate
  local port bind host shown
  port="$(setting PAIRR_PORT)"; port="${port:-5056}"
  bind="$(setting PAIRR_BIND)"; bind="${bind:-0.0.0.0}"
  host="$bind"; [ "$bind" = 0.0.0.0 ] && host=127.0.0.1
  for _ in $(seq 1 30); do
    if curl -fsS -m 3 "http://$host:$port/api/health" >/dev/null 2>&1; then
      sleep 2
      docker logs pairr 2>&1 | grep -E "^Connected to|Trying again" | sed 's/^/    /' || true
      shown="$host"
      [ "$bind" = 0.0.0.0 ] && shown="$(hostname -I 2>/dev/null | awk '{print $1}')"
      echo
      info "Pairr is running:  http://${shown:-<server-ip>}:$port"
      if [ "$host" = 127.0.0.1 ] && [ "$bind" != 0.0.0.0 ]; then
        note "Only this server can open that address. Point your reverse proxy at it."
      elif command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q '^Status: active'; then
        note "Your firewall (ufw) is on. To open Pairr from other devices:  sudo ufw allow $port/tcp"
      fi
      [ "$(setting PAIRR_UPDATER)" != true ] || note "New versions install themselves. You can change that in Pairr under Settings > Updates."
      note "Pairr is in $PWD    Logs: docker logs -f pairr    Restart: docker restart pairr"
      return 0
    fi
    sleep 1
  done
  warn "Pairr didn't answer. Its log says:"
  docker logs --tail 40 pairr 2>&1 | sed 's/^/    /'
  exit 1
}

# ------------------------------------------------------------------ re-run = update
if [ -f .env ]; then
  info "Existing configuration found (.env)"
  if yes "Update Pairr and restart it with these settings?" Y; then
    get_image
    install_updater
    start
    exit 0
  fi
  yes "Go through the setup again and overwrite .env?" N || exit 0
fi

# ------------------------------------------------------------------ finding what is already running
# Address on this server that leads to a port inside a container. Empty if there is none.
container_address() { # container port
  local mode line ip
  mode="$(docker inspect -f '{{.HostConfig.NetworkMode}}' "$1" 2>/dev/null || true)"
  case "$mode" in
    host) echo "localhost:$2"; return ;;
    container:*) container_address "${mode#container:}" "$2"; return ;;   # behind a VPN container
  esac
  line="$(docker port "$1" "$2/tcp" 2>/dev/null | head -n1 || true)"
  [ -n "$line" ] || return 0
  ip="${line%:*}"
  case "$ip" in 0.0.0.0|::|"[::]"|127.0.0.1) ip=localhost ;; esac
  echo "$ip:${line##*:}"
}
xml() { # file tag
  sed -n "s:.*<$2>\(.*\)</$2>.*:\1:p" "$1" 2>/dev/null | head -n1 | tr -d '\r'
}
answers() { # name url key
  # The key goes through standard input, so that it doesn't show up in the process list.
  printf 'header = "X-Api-Key: %s"\n' "$3" | curl -fsS -m 8 -K - "$2/api/v3/system/status" 2>/dev/null \
    | grep -qiE "\"appName\": *\"$1\""
}
base_path() { # config.xml -> /radarr or nothing
  local base; base="$(xml "$1" UrlBase)"; base="${base#/}"; base="${base%/}"
  [ -z "$base" ] || echo "/$base"
}
containers_of() { # radarr -> names of running containers with that image, the plainest name first
  docker ps --format '{{.Names}}\t{{.Image}}' 2>/dev/null | awk -F'\t' -v n="$1" 'tolower($2) ~ n { print length($1) "\t" $1 }' | sort -n | cut -f2 || true
}

FOUND_URL=""; FOUND_KEY=""
find_arr() { # Radarr 7878 -> FOUND_URL, FOUND_KEY
  local name="$1" low port container folder file address data
  low="${name,,}"; FOUND_URL=""; FOUND_KEY=""
  while read -r container; do
    [ -n "$container" ] || continue
    folder="$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/config"}}{{.Source}}{{end}}{{end}}' "$container" 2>/dev/null || true)"
    file="$folder/config.xml"
    [ -n "$folder" ] && [ -f "$file" ] || continue
    port="$(xml "$file" Port)"; port="${port:-$2}"
    address="$(container_address "$container" "$port")"
    if [ -z "$address" ]; then
      warn "The container $container doesn't publish its port $port, so nothing outside Docker can reach it."
      note "Add  ports: [\"$port:$port\"]  to it in its docker-compose.yml, then connect it in Pairr's settings."
      continue
    fi
    FOUND_URL="http://$address$(base_path "$file")"; FOUND_KEY="$(xml "$file" ApiKey)"
    answers "$name" "$FOUND_URL" "$FOUND_KEY" && return 0
  done < <(containers_of "$low")

  data="$(systemctl show -p ExecStart "$low" 2>/dev/null | grep -oE -- '-data=[^ ;]+' | head -n1 | cut -d= -f2- || true)"
  for file in ${data:+"$data/config.xml"} "/var/lib/$low/config.xml" "/var/lib/$name/config.xml" "/opt/$name/config.xml" \
              "/opt/$low/config.xml" "/root/.config/$name/config.xml" /home/*/".config/$name/config.xml"; do
    [ -f "$file" ] || continue
    port="$(xml "$file" Port)"
    FOUND_URL="http://localhost:${port:-$2}$(base_path "$file")"; FOUND_KEY="$(xml "$file" ApiKey)"
    answers "$name" "$FOUND_URL" "$FOUND_KEY" && return 0
  done
  return 0
}

URL=""; KEY=""
connect_arr() { # Radarr 7878 -> URL, KEY (both empty to do it later)
  local name="$1"
  find_arr "$name" "$2"
  URL="$FOUND_URL"; KEY="$FOUND_KEY"
  if [ -n "$URL" ] && answers "$name" "$URL" "$KEY"; then
    note "$name: found at $URL, and its API key works"
    return
  fi
  while :; do
    ask "Address of $name, for example http://localhost:$2 (leave empty to do it later in Pairr)" "$URL"
    URL="${REPLY%/}"
    [ -n "$URL" ] || { KEY=""; return; }
    [[ "$URL" == http://* || "$URL" == https://* ]] || URL="http://$URL"
    read -r -s -p "API key, in $name under Settings > General (hidden while you type): " KEY || true; echo
    if [[ "$URL$KEY" =~ [[:space:]\'\"\$\\] ]]; then warn "that has characters which don't belong there"
    elif answers "$name" "$URL" "$KEY"; then note "$name answers"; return
    else warn "$name didn't answer at $URL with that key"; fi
    yes "Try again?" Y || { URL=""; KEY=""; return; }
  done
}

jellyfin_answers() { curl -fsS -m 5 "$1/System/Info/Public" 2>/dev/null | grep -q '"ServerName"'; }
find_jellyfin() { # -> FOUND_URL
  local container address
  FOUND_URL=""
  while read -r container; do
    [ -n "$container" ] || continue
    address="$(container_address "$container" 8096)"
    [ -n "$address" ] && jellyfin_answers "http://$address" && { FOUND_URL="http://$address"; return 0; }
  done < <(containers_of jellyfin)
  if jellyfin_answers http://localhost:8096; then FOUND_URL=http://localhost:8096; fi
}

echo
info "Looking for Radarr, Sonarr and Jellyfin"
connect_arr Radarr 7878; RADARR_URL="$URL"; RADARR_KEY="$KEY"
connect_arr Sonarr 8989; SONARR_URL="$URL"; SONARR_KEY="$KEY"
find_jellyfin
JELLYFIN_URL=""
if [ -n "$FOUND_URL" ]; then
  note "Jellyfin: found at $FOUND_URL"
  if yes "Let everyone sign in to Pairr with their Jellyfin account?" Y; then JELLYFIN_URL="$FOUND_URL"; fi
else
  note "Jellyfin: not found. You can turn on signing in with Jellyfin later in Pairr's settings."
fi

# ------------------------------------------------------------------ questions
echo
port_taken() {
  [ -n "$(ss -ltnH "sport = :$1" 2>/dev/null)" ] && ! docker ps --format '{{.Names}}' 2>/dev/null | grep -qx pairr
}
while :; do
  ask "Port for Pairr" 5056; PORT="$REPLY"
  if ! [[ "$PORT" =~ ^[0-9]{4,5}$ ]] || [ "$PORT" -lt 1024 ] || [ "$PORT" -gt 65535 ]; then warn "pick a number from 1024 to 65535"
  elif port_taken "$PORT"; then warn "something else already uses port $PORT"
  else break; fi
done
BIND=0.0.0.0; TRUST=false
if yes "Will a reverse proxy (Caddy, nginx, Traefik...) pass visitors on to Pairr?" N; then
  TRUST=true
  if yes "Should Pairr only be reachable through it? (answer no if the proxy runs in Docker or on another machine)" Y; then BIND=127.0.0.1; fi
fi

ADMIN=""; ADMIN_PW=""
if [ ! -f data/pairr.json ]; then
  echo
  info "Create the admin account"
  ask "Name" admin; ADMIN="$REPLY"
  while :; do
    read -r -s -p "Password (at least 8 characters, hidden while you type): " ADMIN_PW || true; echo
    read -r -s -p "Repeat it: " again || true; echo
    [ "${#ADMIN_PW}" -ge 8 ] && [ "$ADMIN_PW" = "$again" ] && break
    [ -n "$ADMIN_PW$again" ] || die "no password given"
    warn "both have to match and be at least 8 characters long"
  done
fi

# ------------------------------------------------------------------ write config
# Pairr only touches its own data folder, so any ordinary user will do.
PUID="${SUDO_UID:-1000}"; PGID="${SUDO_GID:-1000}"
[ "$PUID" != 0 ] || { PUID=1000; PGID=1000; }
umask 077
cat > .env <<EOF
# Pairr settings - edit, then run: sudo bash setup.sh   (see .env.example for what they mean)
PAIRR_PORT=$PORT
PAIRR_BIND=$BIND
PAIRR_TRUST_PROXY=$TRUST
PUID=$PUID
PGID=$PGID
# These only fill in what isn't set in Pairr yet
PAIRR_RADARR_URL=$RADARR_URL
PAIRR_RADARR_KEY=$RADARR_KEY
PAIRR_SONARR_URL=$SONARR_URL
PAIRR_SONARR_KEY=$SONARR_KEY
PAIRR_JELLYFIN_URL=$JELLYFIN_URL
EOF
[ -z "${PAIRR_IMAGE:-}" ] || echo "PAIRR_IMAGE=$PAIRR_IMAGE" >> .env
chmod 600 .env
mkdir -p data
chown -R "$PUID:$PGID" data

echo
get_image
install_updater
if [ -n "$ADMIN" ]; then
  printf '%s\n' "$ADMIN_PW" | "${DC[@]}" run --rm -T pairr user add "$ADMIN" --admin --approve \
    || die "could not create the admin account"
fi
start
