#!/usr/bin/env bash
# A copy made on Windows may have CRLF line ends: fix this file and run it again. (Must stay
# before any other command: with CRLF only the trailing comment of the next line gets the \r.)
if [ -f "$0" ] && grep -qU $'\r' "$0" 2>/dev/null; then sed -i 's/\r$//' "$0" && exec bash "$0" "$@"; fi #
# Installs the Vice Link dedicated server on Linux as a systemd service (no Docker), in one go:
#
#   sudo bash install.sh                      # asks: server name, max players, owner
#   sudo bash install.sh --binary ./vicelink-server --name "My City" --max-players 32 \
#       --owner "Sam" --yes
#
# Options:
#   --binary <FILE>          install this vicelink-server program (else: download the newest
#                            signed release for this machine; skipped when one is installed)
#   --tag <vX.Y.Z>           download this release instead of the newest
#   --name <TEXT>            server name                     (asked; default "Vice Link Server")
#   --max-players <1-200>    player limit                    (asked; default 16)
#   --owner <NAME>           owner's player name (host_name)  (asked; default none)
#   --port <PORT>            UDP game port (default 27460)
#   --listed yes|no          show it in the in-game Server Browser (asked; default yes)
#   --public-address <IP:PORT>  the address players use (default: this machine's IP)
#   --yes                    take the defaults, ask nothing
#
# Safe to run again: it keeps an existing server.ini, data and program, and only fills in what
# is missing. It never deletes data. Runs on Debian and Ubuntu (apt); other systems need curl,
# openssl and systemd already installed.
#
# Result: user "vicelink", program /opt/vicelink/bin/vicelink-server, data /opt/vicelink/data
# (server.ini, bans.txt, economy.txt, players.txt, server.id, logs/, backups/), settings for the
# server list in /opt/vicelink/server.env, service "vicelink-server", the UDP port opened in
# ufw or firewalld when one is active. Update later with:
#   sudo /opt/vicelink/bin/vicelink-server update --config /opt/vicelink/data/server.ini
set -euo pipefail

BASE="/opt/vicelink"
BIN="$BASE/bin/vicelink-server"
DATA="$BASE/data"
INI="$DATA/server.ini"
ENV_FILE="$BASE/server.env"
UNIT="/etc/systemd/system/vicelink-server.service"
SVC_USER="vicelink"
RELEASES="https://git.gtahub.st"
REPO="NextMP/ViceLink"
MASTER_URL="https://vicelink.vicelink-mp.workers.dev"
# Public half of the Vice Link release signing key (same as RELEASE_PUBLIC_KEY in
# mp-server/src/release.rs). Downloads must carry a SHA256SUMS.txt signed with it.
RELEASE_KEY_PEM='-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAAuQLGBPjHBs9jzEbIHkJ2lCb/LaDnr51a1+tUFq2zdk=
-----END PUBLIC KEY-----'

BINARY="" TAG="" NAME="" MAX="" OWNER="" PORT="27460" LISTED="" PUBLIC_ADDRESS="" YES=0

say() { printf '[install] %s\n' "$*"; }
die() { printf '[install] ERROR: %s\n' "$*" >&2; exit 1; }

while [ "$#" -gt 0 ]; do
    case "$1" in
        --binary) BINARY="${2:?--binary needs a file}"; shift 2 ;;
        --tag) TAG="${2:?--tag needs a tag like v0.20.0}"; shift 2 ;;
        --name) NAME="${2:?--name needs text}"; shift 2 ;;
        --max-players) MAX="${2:?--max-players needs a number}"; shift 2 ;;
        --owner) OWNER="${2:?--owner needs a name}"; shift 2 ;;
        --port) PORT="${2:?--port needs a number}"; shift 2 ;;
        --listed) LISTED="${2:?--listed needs yes or no}"; shift 2 ;;
        --public-address) PUBLIC_ADDRESS="${2:?--public-address needs ip:port}"; shift 2 ;;
        --yes|-y) YES=1; shift ;;
        -h|--help) sed -n '5,32p' "$0"; exit 0 ;;
        *) die "unknown option: $1 (see --help)" ;;
    esac
done

[ "$(id -u)" -eq 0 ] || die "run it with sudo: sudo bash $0"
command -v systemctl >/dev/null 2>&1 || die "systemd is needed (or use Docker: setup-vps.sh and deploy.sh)"
[[ "$PORT" =~ ^[0-9]+$ ]] && [ "$PORT" -ge 1 ] && [ "$PORT" -le 65535 ] || die "invalid port: $PORT"
[ -z "$BINARY" ] || [ -f "$BINARY" ] || die "no such file: $BINARY"
case "$LISTED" in ""|yes|no) ;; *) die "--listed must be yes or no" ;; esac

# Asks unless --yes, or there is no terminal (piped in): then the default.
ask() { # ask VAR "question" "default"
    local var="$1" question="$2" def="$3" answer=""
    if [ -n "${!var}" ]; then return; fi
    if [ "$YES" -eq 0 ] && [ -t 0 ]; then
        read -r -p "[install] $question [$def]: " answer || true
    fi
    printf -v "$var" '%s' "${answer:-$def}"
}

# 1. Packages ------------------------------------------------------------------------------
if command -v apt-get >/dev/null 2>&1; then
    missing=()
    for p in curl ca-certificates openssl; do
        dpkg -s "$p" >/dev/null 2>&1 || missing+=("$p")
    done
    if [ "${#missing[@]}" -gt 0 ]; then
        say "Installing ${missing[*]}"
        DEBIAN_FRONTEND=noninteractive apt-get update -q
        DEBIAN_FRONTEND=noninteractive apt-get install -y -q "${missing[@]}"
    fi
else
    say "Not Debian/Ubuntu: make sure curl, openssl and CA certificates are installed"
fi

# 2. User and folders ----------------------------------------------------------------------
if id "$SVC_USER" >/dev/null 2>&1; then
    say "User $SVC_USER exists: kept"
else
    useradd --system --home-dir "$DATA" --no-create-home --shell /usr/sbin/nologin "$SVC_USER"
    say "Created system user $SVC_USER (no login, no password)"
fi
install -d -m 0755 "$BASE" "$BASE/bin"
install -d -m 0750 -o "$SVC_USER" -g "$SVC_USER" "$DATA"

# 3. The program ---------------------------------------------------------------------------
TMP_DL=""
trap '[ -z "$TMP_DL" ] || rm -rf "$TMP_DL"' EXIT
download_release() {
    local arch asset tmp tag="$TAG"
    arch="$(uname -m)"
    asset="vicelink-server-linux-$arch"
    if [ -z "$tag" ]; then
        # Newest stable tag (vX.Y.Z, no -pre). Quotes inside release notes are escaped, so they
        # never match this pattern.
        tag="$(curl -fsSL --proto =https "$RELEASES/api/v1/repos/$REPO/releases?limit=50" \
            | grep -o '"tag_name":"v[0-9]*\.[0-9]*\.[0-9]*"' | cut -d'"' -f4 | sort -V | tail -n 1)"
        [ -n "$tag" ] || die "could not find a release on $RELEASES/$REPO/releases"
    fi
    TMP_DL="$(mktemp -d)"
    tmp="$TMP_DL"
    say "Downloading $asset from release $tag"
    for f in SHA256SUMS.txt SHA256SUMS.txt.sig; do
        curl -fsSL --proto =https --proto-redir =https -o "$tmp/$f" "$RELEASES/$REPO/releases/download/$tag/$f" \
            || die "release $tag has no $f: unsigned releases are not installed"
    done
    printf '%s\n' "$RELEASE_KEY_PEM" > "$tmp/release-key.pem"
    base64 -d "$tmp/SHA256SUMS.txt.sig" > "$tmp/sig.bin" || die "bad signature file in $tag"
    openssl pkeyutl -verify -pubin -inkey "$tmp/release-key.pem" -rawin -in "$tmp/SHA256SUMS.txt" \
        -sigfile "$tmp/sig.bin" >/dev/null 2>&1 \
        || die "SHA256SUMS.txt of $tag is NOT signed with the Vice Link release key: not installed"
    say "SHA256SUMS.txt: signature OK"
    awk -v n="$asset" '{ f = $2; sub(/^\*/, "", f) } f == n { print $1 "  " n }' "$tmp/SHA256SUMS.txt" > "$tmp/want.txt"
    [ -s "$tmp/want.txt" ] || die "release $tag has no $asset (this machine: $arch). Build it (docs/HOSTING.md) and use --binary"
    curl -fsSL --proto =https --proto-redir =https -o "$tmp/$asset" "$RELEASES/$REPO/releases/download/$tag/$asset" \
        || die "download of $asset failed"
    (cd "$tmp" && sha256sum -c --quiet want.txt) || die "$asset does not match the signed SHA256SUMS.txt: not installed"
    say "$asset: SHA-256 OK"
    install -m 0755 "$tmp/$asset" "$BIN"
}

if [ -n "$BINARY" ]; then
    install -m 0755 "$BINARY" "$BIN"
    say "Installed $BINARY as $BIN"
elif [ -x "$BIN" ] && [ -z "$TAG" ]; then
    say "$BIN exists: kept (update it with: sudo $BIN update --config $INI)"
else
    download_release
fi
"$BIN" --version >/dev/null 2>&1 || die "$BIN does not run on this machine (wrong system or CPU type?)"
say "Program: $("$BIN" --version)"

# 4. Settings ------------------------------------------------------------------------------
if [ -f "$INI" ]; then
    say "$INI exists: kept as it is"
else
    ask NAME "Server name" "Vice Link Server"
    ask MAX "Most players at once (1-200; above 64 needs a strong machine)" "16"
    ask OWNER "Owner's player name (shown as the host; blank = none)" ""
    [[ "$MAX" =~ ^[0-9]+$ ]] && [ "$MAX" -ge 1 ] && [ "$MAX" -le 200 ] || die "max players must be 1 to 200, not $MAX"
    ADMIN_PW="$("$BIN" gen-password)"
    settings=("name=$NAME" "max_players=$MAX" "port=$PORT" "admin_password=$ADMIN_PW")
    [ -z "$OWNER" ] || settings+=("host_name=$OWNER")
    "$BIN" new-config "$INI" "${settings[@]}" >/dev/null
    chown "$SVC_USER:$SVC_USER" "$INI"
    chmod 0600 "$INI"
    say "Wrote $INI"
    say "Admin password for /login in game (also in server.ini, keep it private):"
    printf '\n    %s\n\n' "$ADMIN_PW"
fi

# Server list settings: flags and environment only (not in server.ini).
if [ -f "$ENV_FILE" ]; then
    say "$ENV_FILE exists: kept"
else
    ask LISTED "Show it in the in-game Server Browser? (yes/no)" "yes"
    case "$LISTED" in yes|no) ;; *) die "answer yes or no, not $LISTED" ;; esac
    if [ "$LISTED" = "yes" ]; then
        # The address the system would use to reach the internet (no packet is sent).
        guess="$(ip -4 route get 192.0.2.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' | head -n 1)"
        ask PUBLIC_ADDRESS "Public address players connect to (check it in your provider's panel)" "${guess:-203.0.113.7}:$PORT"
        [[ "$PUBLIC_ADDRESS" =~ ^[0-9.]+:[0-9]+$ ]] || die "public address must look like 203.0.113.7:$PORT"
        printf 'MP_PUBLIC=true\nMP_MASTER_URL=%s\nMP_PUBLIC_ADDRESS=%s\n' "$MASTER_URL" "$PUBLIC_ADDRESS" > "$ENV_FILE.tmp"
    else
        printf 'MP_PUBLIC=false\n' > "$ENV_FILE.tmp"
    fi
    chmod 0600 "$ENV_FILE.tmp"
    mv "$ENV_FILE.tmp" "$ENV_FILE"
    say "Wrote $ENV_FILE"
fi

( set -a; . "$ENV_FILE"; "$BIN" --check-config --config "$INI" ) \
    || die "the settings above do not pass; fix $INI or $ENV_FILE and run this again"

# 5. Service (same as vicelink-server.service in this folder) ------------------------------
cat > "$UNIT.tmp" <<EOF
# Written by Vice Link install.sh. Logs: journalctl -u vicelink-server -f, and $DATA/logs/.
# Console without a terminal: echo "say hi" | sudo tee $DATA/console.cmd
[Unit]
Description=Vice Link dedicated server
Wants=network-online.target
After=network-online.target
# A server that keeps failing to start (port taken, ...) is given up after 5 tries in 2 minutes.
StartLimitIntervalSec=120
StartLimitBurst=5

[Service]
Type=simple
User=$SVC_USER
Group=$SVC_USER
WorkingDirectory=$DATA
EnvironmentFile=-$ENV_FILE
# Tells the server that systemd starts it again after \`restart\` (shown by \`status\`).
Environment=VICELINK_SUPERVISOR=systemd
ExecStart=$BIN --config $INI --no-tunnel --no-upnp
# SIGTERM saves, tells players, leaves the server list and exits 0.
KillSignal=SIGTERM
TimeoutStopSec=30
# Exit 75 = restart (\`restart\`, the end of an update countdown): started again, with the new
# program after an update. Exit 0 = \`shutdown\` or \`stop\`: stays stopped. A crash: started again.
Restart=on-failure
RestartForceExitStatus=75
SuccessExitStatus=75
# Exit 2 = the settings are wrong: starting again would fail the same way.
RestartPreventExitStatus=2
RestartSec=3
StandardInput=null

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ReadWritePaths=$DATA

[Install]
WantedBy=multi-user.target
EOF
mv "$UNIT.tmp" "$UNIT"
systemctl daemon-reload
systemctl enable vicelink-server >/dev/null 2>&1
started=0
since="$(date '+%Y-%m-%d %H:%M:%S')"
if systemctl is-active --quiet vicelink-server; then
    say "Service already running: kept (restart it with: sudo systemctl restart vicelink-server)"
else
    systemctl start vicelink-server
    started=1
    say "Service started"
fi

# 6. Firewall ------------------------------------------------------------------------------
if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q "Status: active"; then
    ufw allow "$PORT/udp" >/dev/null
    say "ufw: $PORT/udp open"
elif command -v firewall-cmd >/dev/null 2>&1 && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd --quiet --permanent --add-port="$PORT/udp" && firewall-cmd --quiet --reload
    say "firewalld: $PORT/udp open"
else
    say "No active firewall here (setup-vps.sh turns ufw on safely)."
fi
say "Also open $PORT/udp in your provider's cloud firewall if it has one (Aruba, AWS, Oracle...)."

# 7. Health check --------------------------------------------------------------------------
ok=$(( 1 - started ))
for _ in $(seq 1 $(( 15 * started ))); do
    if journalctl -u vicelink-server --since "$since" --no-pager 2>/dev/null | grep -q "listening on UDP port"; then
        ok=1
        break
    fi
    systemctl is-active --quiet vicelink-server && sleep 1 || break
done
if [ "$ok" -eq 1 ] || systemctl is-active --quiet vicelink-server; then
    say "Running. Logs: journalctl -u vicelink-server -f"
else
    journalctl -u vicelink-server -n 20 --no-pager || true
    die "the service did not start (see the lines above)"
fi
say "Console: echo \"say hello\" | sudo tee $DATA/console.cmd   Update: sudo $BIN update --config $INI"
