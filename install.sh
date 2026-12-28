#!/usr/bin/env bash
# Installs Pairr, or updates it:
#   curl -fsSL https://github.com/eternal-desires/pairr/releases/latest/download/install.sh | sudo bash
# It goes to /opt/pairr. For another folder:  ... | sudo PAIRR_DIR=/srv/pairr bash
#
# This only fetches the few files that the server needs, and then runs setup.sh from there.
set -euo pipefail

die() { echo "error: $*" >&2; exit 1; }

# Everything is in a function, so that a download that breaks off halfway doesn't run half a script.
main() {
  local from="${PAIRR_RELEASE:-https://github.com/eternal-desires/pairr/releases/latest/download}"
  local dir="${PAIRR_DIR:-}" new file
  [ "$(id -u)" -eq 0 ] || die "please run this as root, with sudo"
  command -v curl >/dev/null 2>&1 || die "curl is missing:  sudo apt install curl"

  # An installation that is there already stays where it is.
  if [ -z "$dir" ] && command -v docker >/dev/null 2>&1; then
    dir="$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' pairr 2>/dev/null || true)"
  fi
  dir="${dir:-/opt/pairr}"

  new="$(mktemp -d)"
  curl -fsSL "$from/pairr-server.tar.gz" -o "$new/files.tar.gz" || die "can't download Pairr from $from"
  tar -xzf "$new/files.tar.gz" -C "$new" --no-same-owner
  mkdir -p "$dir"
  for file in setup.sh docker-compose.yml pairr-update .env.example; do
    [ -f "$new/$file" ] || die "the download is missing $file"
    if [ "$file" = docker-compose.yml ] && [ -f "$dir/$file" ] && ! cmp -s "$new/$file" "$dir/$file"; then
      cp "$dir/$file" "$dir/$file.old"
      echo "The docker-compose.yml from before is now docker-compose.yml.old."
    fi
    install -m 0644 "$new/$file" "$dir/$file"
  done
  rm -f "${new:?}"/{files.tar.gz,setup.sh,docker-compose.yml,pairr-update,.env.example}
  rmdir "${new:?}" 2>/dev/null || true

  cd "$dir"
  # Standard input is this script, so the questions have to be asked on the terminal.
  if { : </dev/tty; } 2>/dev/null; then exec bash setup.sh </dev/tty; fi
  exec bash setup.sh
}
main "$@"
