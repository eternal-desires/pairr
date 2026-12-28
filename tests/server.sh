#!/usr/bin/env bash
# Installs Pairr next to the real Radarr and Sonarr, uses it, and updates it twice: once to a version that
# works and once to one that doesn't. Meant for a machine that is thrown away afterwards, like the ones that
# GitHub Actions uses. Needs Docker, systemd, sudo and the internet.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")/.."
[ "${CI:-}" = true ] || { echo "This changes the machine that it runs on, so it only runs in CI." >&2; exit 1; }

step() { echo; echo "=== $*"; }
fail() { echo "FAILED: $*" >&2; exit 1; }
explain() {
  docker ps -a
  docker logs --tail 60 pairr
  sudo journalctl -u pairr-update --no-pager | tail -n 80
}
trap '[ $? = 0 ] || explain' EXIT
same() { [ "$1" = "$2" ] || fail "$3: expected \"$2\", got \"$1\""; }
until_ok() { # seconds command...
  local end=$((SECONDS + $1)); shift
  until "$@" >/dev/null 2>&1; do [ "$SECONDS" -lt "$end" ] || fail "waited too long for: $*"; sleep 2; done
}

step "Tools, a registry and the image"
sudo apt-get update -qq
sudo apt-get install -y -qq expect jq sqlite3 >/dev/null
docker run -d --name registry -p 127.0.0.1:5000:5000 registry:3 >/dev/null
IMAGE=localhost:5000/pairr:latest
docker build -q -t "$IMAGE" .
until_ok 30 curl -fsS http://localhost:5000/v2/
docker push -q "$IMAGE"

step "Radarr and Sonarr"
sudo mkdir -p /srv/{radarr,sonarr} /srv/media/{movies,kids,tv,anime}
sudo chmod -R 777 /srv/media
docker run -d --name radarr -p 7878:7878 -v /srv/radarr:/config -v /srv/media:/media lscr.io/linuxserver/radarr:latest >/dev/null
docker run -d --name sonarr -p 8989:8989 -v /srv/sonarr:/config -v /srv/media:/media lscr.io/linuxserver/sonarr:latest >/dev/null
declare -A PORT=([radarr]=7878 [sonarr]=8989) KEY
arr() { # radarr GET movie [body]
  curl -fsS -X "$2" -H "X-Api-Key: ${KEY[$1]}" -H 'Content-Type: application/json' "http://localhost:${PORT[$1]}/api/v3/$3" ${4:+-d "$4"}
}
for name in radarr sonarr; do
  until_ok 120 sudo grep -q '<ApiKey>..*</ApiKey>' "/srv/$name/config.xml"
  KEY[$name]="$(sudo sed -n 's:.*<ApiKey>\(.*\)</ApiKey>.*:\1:p' "/srv/$name/config.xml")"
  until_ok 120 arr "$name" GET system/status
  echo "$name $(arr "$name" GET system/status | jq -r .version)"
  # An indexer as Prowlarr adds it. Added switched off and then switched on, so that nobody tests it.
  indexer="$(arr "$name" GET indexer/schema | jq '[.[] | select(.implementation == "Torznab")][0]
    | .name = "Nyaa (Prowlarr)" | .enableRss = false | .enableAutomaticSearch = false | .enableInteractiveSearch = false
    | .fields |= map(if .name == "baseUrl" then .value = "http://localhost:9/" elif .name == "apiKey" then .value = "the-secret-key" else . end)')"
  indexer="$(arr "$name" POST 'indexer?forceSave=true' "$indexer")"
  arr "$name" PUT "indexer/$(jq .id <<<"$indexer")?forceSave=true" "$(jq '.enableRss = true | .enableAutomaticSearch = true | .enableInteractiveSearch = true' <<<"$indexer")" >/dev/null
done
arr radarr POST rootfolder '{"path": "/media/movies"}' >/dev/null
arr radarr POST rootfolder '{"path": "/media/kids"}' >/dev/null
arr sonarr POST rootfolder '{"path": "/media/tv"}' >/dev/null
arr sonarr POST rootfolder '{"path": "/media/anime"}' >/dev/null

step "Installing"
mkdir -p dist
tar -czf dist/pairr-server.tar.gz setup.sh docker-compose.yml pairr-update .env.example
install_it() { expect tests/install.exp "cat install.sh | sudo PAIRR_RELEASE=file://$PWD/dist PAIRR_IMAGE=$IMAGE bash" connected; }
install_it
pairr() { # GET /path [body]
  curl -fsS -b jar -c jar -X "$1" -H 'X-Pairr: 1' -H 'Content-Type: application/json' "http://localhost:5056/api$2" ${3:+-d "$3"}
}
pairr POST /login '{"name": "admin", "password": "a long password"}' >/dev/null
connected() { pairr GET /settings | jq -e '.movie.connected and .show.connected'; }
until_ok 60 connected
same "$(pairr GET /updates | jq -r .installer)" true "the updater is known"
same "$(sudo stat -c '%a %U' /opt/pairr/.env)" "600 root" "only root reads the settings"

step "The real GitHub"
pairr POST /updates/check | jq . || echo "no release yet"

step "Download rules in the real Radarr and Sonarr"
same "$(pairr PUT /rules '{"minSeeders": 5, "indexers": {"Nyaa": "first"}}' | jq -c .problems)" "[]" "saving the rules"
for name in radarr sonarr; do
  same "$(arr "$name" GET indexer | jq -c '.[0] | [.priority, .enableRss, (.fields[] | select(.name == "minimumSeeders") | .value)]')" "[10,true,5]" "$name has the rules"
  # The key only goes to Pairr as asterisks. It has to be the same as before in the database.
  sudo sqlite3 "/srv/$name/$name.db" 'select Settings from Indexers' | grep -q the-secret-key || fail "$name lost the API key of its indexer"
done
pairr PUT /rules '{"minSeeders": 5, "indexers": {"Nyaa": "never"}}' >/dev/null
same "$(arr radarr GET indexer | jq -c '.[0] | [.enableRss, .enableAutomaticSearch, .enableInteractiveSearch]')" "[false,false,true]" "never automatically"

step "Folders"
same "$(pairr GET '/search?q=the%20matrix' | jq '[.results[] | select(.kind == "movie" and .id == 603)] | length')" 1 "searching"
pairr POST /download '{"kind": "movie", "id": 603, "rootFolder": "/media/kids"}' >/dev/null
matrix() { arr radarr GET 'movie?tmdbId=603' | jq -r '.[0].path'; }
[[ "$(matrix)" == /media/kids/* ]] || fail "the movie went to $(matrix)"
same "$(pairr PUT /place/movie/603 '{"rootFolder": "/media/movies"}' | jq .moving)" true "moving"
moved() { [[ "$(matrix)" == /media/movies/* ]]; }
until_ok 60 moved
pairr PUT /settings/show '{"animeFolder": "/media/anime"}' >/dev/null
pairr POST /download '{"kind": "show", "id": 424536, "seasons": [1]}' >/dev/null
frieren="$(arr sonarr GET 'series?tvdbId=424536' | jq -r '.[0].path')"
[[ "$frieren" == /media/anime/* ]] || fail "the anime went to $frieren"

# New versions only go to the registry, so the updater has to download them.
publish() { # Dockerfile lines
  docker tag "$IMAGE" keep
  printf 'FROM keep\n%s\n' "$1" | docker build -q -t "$IMAGE" -
  docker push -q "$IMAGE"
  docker tag keep "$IMAGE"
}
ask() { docker exec pairr sh -c 'echo 99.0.0 > /data/update-request'; }
answered() { sudo test -s /opt/pairr/data/update-result && sudo test ! -L /opt/pairr/data/update-result; }
answer() { until_ok 300 answered; sudo cat /opt/pairr/data/update-result; sudo rm /opt/pairr/data/update-result; }
label() { docker inspect -f '{{index .Config.Labels "test"}}' pairr; }

step "Asking for an update when there is none"
# Something bad in Pairr's container could put a link in place of the answer. Root must not follow it.
docker exec pairr ln -s /etc/pairr-was-here /data/update-result
ask
same "$(answer)" current "nothing to download"
sudo test ! -e /etc/pairr-was-here || fail "it followed the link"

step "An update that works"
publish 'LABEL test=two'
ask
same "$(answer)" updated "updating"
same "$(label)" two "the new version runs"
until_ok 60 connected

step "Running the installer again"
settings="$(sudo sha256sum /opt/pairr/.env)"
install_it
same "$(sudo sha256sum /opt/pairr/.env)" "$settings" "the settings stay"
same "$(label)" two "the same version"
until_ok 60 connected

step "An update that doesn't start"
publish $'LABEL test=broken\nENTRYPOINT ["false"]'
ask
same "$(answer)" undone "going back"
until_ok 60 connected
same "$(label)" two "the version from before runs again"
echo; echo "Everything works."
