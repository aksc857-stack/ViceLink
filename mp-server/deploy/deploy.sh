#!/usr/bin/env bash
# A copy made on Windows may have CRLF line ends: fix this file and run it again. (Must stay
# before any other command: with CRLF only the trailing comment of the next line gets the \r.)
if [ -f "$0" ] && grep -qU $'\r' "$0" 2>/dev/null; then sed -i 's/\r$//' "$0" && exec bash "$0" "$@"; fi #
# Updates (or first starts) the Vice Link server in Docker to a git tag, unattended:
#
#   deploy.sh <git-tag> ["reason shown to players"]
#   ssh deploy@<vps> sudo /opt/vicelink/src/mp-server/deploy/deploy.sh v0.15.0 "New weapons"
#
#  1. Fetches the tag and builds the new image while the old server keeps running.
#  2. Tells every player "Server update in 60 s: <reason>" (default: "Vice Link <ver> is out! Update yours…") (update-notice through console.cmd),
#     waits for the clean exit (saved, players told, left the server list).
#  3. Backs up the data folder, swaps the image, starts it.
#  4. Health check: within 30 s the log must show the server listening, and it must stay up.
#     On failure the previous image (and source) come back automatically.
# Every step is logged to the console and to /opt/vicelink/deploy.log.
# Settings: mp-server/deploy/.env (see .env.example). Overrides: VICELINK_BASE, NOTICE_SECONDS.
set -euo pipefail

# Needs root (or passwordless sudo, as setup-vps.sh gives the admin user) for Docker and the data folder.
if [ "$(id -u)" -ne 0 ]; then
    exec sudo -- "$0" "$@"
fi

TAG="${1:-}"
[ -n "$TAG" ] || { echo "usage: $0 <git-tag> [\"reason\"]" >&2; exit 2; }
REASON="${2:-Vice Link ${TAG#v} is out! Update yours to keep playing here}"
REASON="${REASON//[$'\r\n\t']/ }"
NOTICE_SECONDS="${NOTICE_SECONDS:-60}"
BASE="${VICELINK_BASE:-/opt/vicelink}"
SRC="$BASE/src"
DEPLOY_DIR="$SRC/mp-server/deploy"
BACKUPS="$BASE/deploy-backups"
KEEP_BACKUPS=14
IMAGE="vicelink-mp-server"
CONTAINER="vicelink-mp"
HEALTH_SECONDS=30

LOG_FILE="$BASE/deploy.log"
log() { printf '%s [deploy] %s\n' "$(date -u '+%Y-%m-%d %H:%M:%S')" "$*" | tee -a "$LOG_FILE"; }
die() { log "FAILED: $*"; exit 1; }

[[ "$NOTICE_SECONDS" =~ ^[0-9]+$ ]] || die "NOTICE_SECONDS must be a number"
[ -d "$SRC/.git" ] || die "no git checkout in $SRC (see setup-vps.sh)"
[ -f "$DEPLOY_DIR/.env" ] || die "missing $DEPLOY_DIR/.env (copy .env.example and edit it)"

exec 9>"$BASE/deploy.lock"
flock -n 9 || die "another deploy is running"

# DATA_DIR from .env (the same default as docker-compose.yml).
DATA_DIR="$(sed -n 's/^[[:space:]]*DATA_DIR[[:space:]]*=[[:space:]]*//p' "$DEPLOY_DIR/.env" | tail -n 1 | tr -d '\r"')"
DATA_DIR="${DATA_DIR:-$BASE/data}"
[ -d "$DATA_DIR" ] || die "data folder $DATA_DIR does not exist"

compose() { docker compose --project-directory "$DEPLOY_DIR" -f "$DEPLOY_DIR/docker-compose.yml" "$@"; }
running() { [ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null || echo false)" = "true" ]; }

log "Deploying $TAG (reason: $REASON)"

# 1. Source and build (old server still running) ------------------------------------------
PREV_REF="$(git -C "$SRC" rev-parse HEAD)"
log "Fetching tags"
git -C "$SRC" fetch --quiet --tags --force origin
git -C "$SRC" rev-parse -q --verify "refs/tags/$TAG^{commit}" >/dev/null || die "tag $TAG not found"
git -C "$SRC" -c advice.detachedHead=false checkout --quiet --detach "refs/tags/$TAG"
log "Source at $TAG ($(git -C "$SRC" rev-parse --short HEAD))"

log "Building image $IMAGE:$TAG"
if ! docker build -q -f "$SRC/mp-server/deploy/Dockerfile" -t "$IMAGE:$TAG" "$SRC" >>"$LOG_FILE" 2>&1; then
    git -C "$SRC" checkout --quiet --detach "$PREV_REF"
    die "build failed (see $LOG_FILE); the running server was not touched"
fi
log "Build done"

# 2. Countdown and clean stop -------------------------------------------------------------
if running; then
    # The exit after the countdown (code 75, "restart") must not restart the old image.
    docker update --restart=no "$CONTAINER" >/dev/null
    since="$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    log "Announcing: update in $NOTICE_SECONDS s"
    printf 'update-notice %s %s\n' "$NOTICE_SECONDS" "$REASON" > "$DATA_DIR/console.cmd.tmp"
    mv "$DATA_DIR/console.cmd.tmp" "$DATA_DIR/console.cmd"
    deadline=$(( $(date +%s) + NOTICE_SECONDS + 60 ))
    while running && [ "$(date +%s)" -lt "$deadline" ]; do
        sleep 2
    done
    if docker logs --since "$since" "$CONTAINER" 2>&1 | grep -q "Shut down cleanly"; then
        log "Old server shut down cleanly"
    else
        log "No clean exit seen in time: stopping it (SIGTERM, still a clean shutdown)"
        rm -f "$DATA_DIR/console.cmd"
    fi
    compose stop >>"$LOG_FILE" 2>&1 || true
else
    log "No server running: first start"
fi

# 3. Backup, swap, start ------------------------------------------------------------------
# The server is stopped from here on: if anything below fails unexpectedly, start it again.
trap 'log "Unexpected error; starting the server again"; compose up -d --no-build >>"$LOG_FILE" 2>&1 || true' ERR
mkdir -p "$BACKUPS"
stamp="$(date -u '+%Y-%m-%d_%H%M%S')"
backup="$BACKUPS/data-$stamp-before-$TAG.tgz"
tar -C "$DATA_DIR" --exclude=./logs --exclude=./backups -czf "$backup" .
log "Backed up $DATA_DIR to $backup"
find "$BACKUPS" -maxdepth 1 -name 'data-*.tgz' -printf '%f\n' | sort | head -n "-$KEEP_BACKUPS" | while IFS= read -r old; do
    rm -f -- "$BACKUPS/$old"
done

have_prev=0
if docker image inspect "$IMAGE:current" >/dev/null 2>&1; then
    docker tag "$IMAGE:current" "$IMAGE:previous"
    have_prev=1
fi
docker tag "$IMAGE:$TAG" "$IMAGE:current"

start_and_check() {
    local since
    since="$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    compose up -d --no-build --force-recreate >>"$LOG_FILE" 2>&1 || return 1
    local end=$(( $(date +%s) + HEALTH_SECONDS ))
    while [ "$(date +%s)" -lt "$end" ]; do
        if docker logs --since "$since" "$CONTAINER" 2>&1 | grep -q "listening on UDP port"; then
            sleep 5
            running || return 1
            if docker logs --since "$since" "$CONTAINER" 2>&1 | grep -q "listed in the public server browser"; then
                log "Health: listening and listed in the server browser"
            else
                log "Health: listening (not listed yet; check 'docker logs $CONTAINER' for the server list)"
            fi
            return 0
        fi
        running || return 1
        sleep 2
    done
    return 1
}

log "Starting $IMAGE:$TAG"
trap - ERR
if start_and_check; then
    log "Deployed $TAG"
    exit 0
fi

# 4. Rollback -----------------------------------------------------------------------------
log "Health check failed; last log lines:"
docker logs --tail 20 "$CONTAINER" 2>&1 | tee -a "$LOG_FILE" || true
if [ "$have_prev" -eq 1 ]; then
    log "Rolling back to the previous image"
    compose stop >>"$LOG_FILE" 2>&1 || true
    docker tag "$IMAGE:previous" "$IMAGE:current"
    git -C "$SRC" checkout --quiet --detach "$PREV_REF"
    if start_and_check; then
        die "$TAG did not start; the previous version is running again"
    fi
    die "$TAG did not start and the previous version did not either; restore $backup by hand"
fi
die "$TAG did not start and there is no previous image to go back to"
