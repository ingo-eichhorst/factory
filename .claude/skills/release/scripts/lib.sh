#!/usr/bin/env bash
# Shared by every script in this skill. Nothing here starts, stops or builds
# anything -- it answers "where does this environment live, what port is it
# on, and is it up right now", so the four scripts that do act all agree on
# the answers.

set -euo pipefail

SKILL_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ENVS_CONF="${FACTORY_ENVS_CONF:-$SKILL_DIR/envs.conf}"

# Every environment lives outside the repository. A release must survive a
# branch switch, a `git clean`, and the worktree it was built from being
# removed, so the running instance owns its own copy of the binary and its own
# data directory and never reaches back into a checkout.
ENVS_HOME="${FACTORY_ENVS:-$HOME/factory-envs}"
COMPANY_ROOT="${FACTORY_RELEASE_ROOT:-$HOME/business-factory}"
COMPANY_LABEL="${FACTORY_LAUNCHD_LABEL:-com.business-factory.daemon}"
# One warm cargo cache shared by every release build, so a throwaway build
# worktree does not mean a cold compile every time.
BUILD_CACHE="$ENVS_HOME/.cargo-target"

# Every deployment is recorded with the company daemon (`#185`), whichever
# environment it went to: that is the instance whose Operations tab lists
# them, and the one the `factory` scope this repo is lives in.
RECORD_CLI="${FACTORY_RECORD_CLI:-$HOME/.local/bin/factory}"
RECORD_SCOPE="${FACTORY_RELEASE_SCOPE:-factory}"

HTTP_BINDS="$SKILL_DIR/scripts/http_binds.py"

die() { printf 'error: %s\n' "$*" >&2; exit 1; }
note() { printf '%s\n' "$*" >&2; }

repo_root() {
  git -C "$SKILL_DIR" rev-parse --show-toplevel 2>/dev/null \
    || die "the release skill is not inside a git repository"
}

env_home() { printf '%s/%s\n' "$ENVS_HOME" "$1"; }
mode_for() {
  local mode
  mode="$(conf_field "$1" 4)"
  printf '%s\n' "${mode:-isolated}"
}

env_root() {
  if [ "$(mode_for "$1")" = company ]; then
    printf '%s\n' "$COMPANY_ROOT"
  else
    printf '%s/root\n' "$(env_home "$1")"
  fi
}
env_config() { printf '%s/.factory/config.yaml\n' "$(env_root "$1")"; }
env_bin() {
  if [ "$(mode_for "$1")" = company ]; then
    printf '%s/.local/bin/factory-daemon\n' "$HOME"
  else
    printf '%s/bin/factory-daemon\n' "$(env_home "$1")"
  fi
}
env_cli_bin() { printf '%s/.local/bin/factory\n' "$HOME"; }
env_log() {
  if [ "$(mode_for "$1")" = company ]; then
    printf '%s/.factory/logs/daemon.log\n' "$COMPANY_ROOT"
  else
    printf '%s/daemon.log\n' "$(env_home "$1")"
  fi
}
env_pid()  { printf '%s/daemon.pid\n' "$(env_home "$1")"; }
env_released() { printf '%s/RELEASED\n' "$(env_home "$1")"; }

conf_field() {
  # $1 env, $2 field number. Empty when the environment is not declared.
  [ -r "$ENVS_CONF" ] || return 0
  awk -v want="$1" -v col="$2" '!/^#/ && NF >= 3 && $1 == want { print $col }' "$ENVS_CONF"
}

# A declared environment keeps the port it is declared with. An ad-hoc one --
# a worktree somebody wants to look at before merging -- gets a port derived
# from its name, so the same name always comes back to the same port and two
# different names almost never collide.
port_for() {
  local p
  p="$(conf_field "$1" 2)"
  if [ -n "$p" ]; then printf '%s\n' "$p"; return; fi
  printf '%s\n' $(( 8800 + $(printf '%s' "$1" | cksum | cut -d' ' -f1) % 100 ))
}

policy_for() {
  local p
  p="$(conf_field "$1" 3)"
  printf '%s\n' "${p:-any}"
}

standing_envs() {
  [ -r "$ENVS_CONF" ] || return 0
  awk '!/^#/ && NF >= 3 { print $1 }' "$ENVS_CONF"
}

known_envs() {
  { standing_envs; [ -d "$ENVS_HOME" ] && find "$ENVS_HOME" -maxdepth 1 -mindepth 1 -type d \
      ! -name '.*' -exec basename {} \; ; } 2>/dev/null | sort -u
}

# Is this environment kept off the LAN? Its config decides, because that is
# what the daemon listens on. Where the config cannot be read, RELEASED does.
# With neither, yes: the LAN is only ever something a person asked for.
loopback_only() {
  local lan
  if lan="$(python3 "$HTTP_BINDS" lan "$(env_config "$1")" "$(port_for "$1")" 2>/dev/null)"; then
    [ -z "$lan" ]
  else
    case "$(released_field "$1" bind || true)" in
      ''|127.0.0.1) return 0 ;;
      *) return 1 ;;
    esac
  fi
}

env_bind() {
  # A loopback-only environment is on 127.0.0.1 whatever the LAN does. On the
  # LAN, the company service follows the machine's current address. Isolated
  # environments keep the address they were released with so ensure.sh never
  # silently widens or narrows their reach. The one exception is an address
  # this host has lost (a new DHCP lease): ensure.sh then moves the environment
  # from that LAN address to the current one, writes it to RELEASED, and says
  # so -- see released_address_gone.
  if loopback_only "$1"; then
    printf '127.0.0.1\n'
  elif [ "$(mode_for "$1")" = company ]; then
    lan_ipv4 || true
  else
    released_field "$1" bind || true
  fi
}

released_field() {
  local f
  f="$(env_released "$1")"
  [ -r "$f" ] || return 1
  # The value is everything after the first ": ", timestamps and paths with
  # colons in them included.
  awk -v key="$2" '{ i = index($0, ": ") }
    i && substr($0, 1, i - 1) == key { print substr($0, i + 2); found = 1 }
    END { exit !found }' "$f"
}

# Loopback, wildcard, tailnet, link-local and public addresses are all not
# this: they are never something ensure.sh moves an environment from or to.
is_private_ipv4() {
  case "$1" in
    *[!0-9.]*) return 1 ;;
    10.*|192.168.*|172.1[6-9].*|172.2[0-9].*|172.3[01].*) return 0 ;;
    *) return 1 ;;
  esac
}

# No tool to ask with counts as "yes": not knowing is no reason to move.
host_has_ipv4() {
  if command -v ifconfig >/dev/null 2>&1; then
    ifconfig 2>/dev/null | awk -v want="$1" '
      $1 == "inet" { sub(/^addr:/, "", $2); if ($2 == want) found = 1 }
      END { exit !found }'
  elif command -v ip >/dev/null 2>&1; then
    ip -4 -o addr show 2>/dev/null | awk -v want="$1" '
      { split($4, a, "/"); if (a[1] == want) found = 1 }
      END { exit !found }'
  fi
}

# Is this an isolated environment released on a LAN address that this host no
# longer has? Its daemon cannot start there, and one still running is not
# reachable there.
released_address_gone() {
  local bind
  [ "$(mode_for "$1")" != company ] || return 1
  ! loopback_only "$1" || return 1
  bind="$(released_field "$1" bind || true)"
  is_private_ipv4 "$bind" || return 1
  ! host_has_ipv4 "$bind"
}

# $1 env, $2 the address it was released on, $3 the one to use from now on.
# The config first: if RELEASED is not reached, the next run does it again.
rebind_released() {
  local env="$1" old="$2" new="$3" file
  is_private_ipv4 "$old" && is_private_ipv4 "$new" || return 1
  python3 "$HTTP_BINDS" rebind "$(env_config "$env")" "$old" "$new" || return 1
  file="$(env_released "$env")"
  awk -v bind="bind: $new" -v url="lan_url: http://$new:$(port_for "$env")" '
    /^bind: / { print bind; next }
    /^lan_url: / { print url; seen = 1; next }
    { print }
    END { if (!seen) print url }' "$file" > "$file.new" && mv "$file.new" "$file"
}

pid_of() {
  local f
  f="$(env_pid "$1")"
  [ -r "$f" ] || return 1
  local pid
  pid="$(cat "$f")"
  [ -n "$pid" ] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  printf '%s\n' "$pid"
}

is_running() {
  if [ "$(mode_for "$1")" = company ]; then
    launchctl print "gui/$(id -u)/$COMPANY_LABEL" 2>/dev/null \
      | grep -q 'state = running'
  else
    pid_of "$1" >/dev/null 2>&1
  fi
}

lan_ipv4() {
  local iface addr
  if command -v route >/dev/null 2>&1 && command -v ipconfig >/dev/null 2>&1; then
    iface="$(route -n get default 2>/dev/null | awk '/interface:/{print $2; exit}')"
    if [ -n "$iface" ]; then
      addr="$(ipconfig getifaddr "$iface" 2>/dev/null || true)"
      if [ -n "$addr" ]; then printf '%s\n' "$addr"; return 0; fi
    fi
  fi
  if command -v ip >/dev/null 2>&1; then
    iface="$(ip route show default 2>/dev/null | awk 'NR == 1 { print $5 }')"
    if [ -n "$iface" ]; then
      addr="$(ip -4 -o addr show dev "$iface" scope global 2>/dev/null | awk 'NR == 1 { split($4, a, "/"); print a[1] }')"
      if [ -n "$addr" ]; then printf '%s\n' "$addr"; return 0; fi
    fi
  fi
  return 1
}

http_base() {
  local bind
  bind="$(env_bind "$1")"
  bind="${bind:-$(lan_ipv4)}"
  printf 'http://%s:%s\n' "$bind" "$(port_for "$1")"
}

loopback_base() { printf 'http://127.0.0.1:%s\n' "$(port_for "$1")"; }

# Every release writes this interface. An instance on the LAN that was last
# released before that was so has only its LAN address until its next release.
has_loopback() {
  python3 "$HTTP_BINDS" has-loopback "$(env_config "$1")" "$(port_for "$1")" 2>/dev/null
}

tailscale_bin() {
  if command -v tailscale >/dev/null 2>&1; then
    command -v tailscale
  elif [ -x /Applications/Tailscale.app/Contents/MacOS/Tailscale ]; then
    printf '%s\n' /Applications/Tailscale.app/Contents/MacOS/Tailscale
  else
    return 1
  fi
}

tailscale_dns_name() {
  local bin
  bin="$(tailscale_bin)" || return 1
  "$bin" status --json 2>/dev/null | python3 -c '
import json, sys
name = json.load(sys.stdin).get("Self", {}).get("DNSName", "").rstrip(".")
if not name:
    raise SystemExit(1)
print(name)
'
}

tailscale_url() {
  local name
  name="$(tailscale_dns_name)" || return 1
  printf 'https://%s:%s\n' "$name" "$(port_for "$1")"
}

# Serve proxies to the loopback interface, which a new DHCP lease does not
# move. The LAN address is the target only for an instance without one: sending
# Serve to a loopback port nobody listens on would cut the route it repairs.
configure_tailscale_serve() {
  local env="$1" local_url="${2:-}" bin port target
  bin="$(tailscale_bin)" || { note "Tailscale CLI is unavailable"; return 1; }
  port="$(port_for "$env")"
  if loopback_only "$env" || has_loopback "$env"; then
    target="$(loopback_base "$env")"
    wait_for_http "$target" \
      || { note "$env: its loopback interface did not answer: $target; Tailscale Serve is unchanged"; return 1; }
  else
    target="${local_url:-$(http_base "$env")}"
    note "$env has no loopback interface until its next release; Tailscale Serve stays on $target"
  fi
  "$bin" serve --bg --yes --https="$port" "$target" >/dev/null
}

# The Tailscale URL, and the address the environment is on locally: the LAN
# one, or loopback for an environment that is loopback only.
verify_network_access() {
  local env="$1" local_url="${2:-}" tail_url
  local_url="${local_url:-$(http_base "$env")}"
  configure_tailscale_serve "$env" "$local_url" || return 1
  tail_url="$(tailscale_url "$env")" \
    || { note "$env: cannot determine its Tailscale URL"; return 1; }
  wait_for_http "$tail_url" \
    || { note "$env: Tailscale URL did not answer: $tail_url"; return 1; }
  wait_for_http "$local_url" \
    || { note "$env: local URL did not answer: $local_url"; return 1; }
}

port_is_free() {
  ! lsof -nP -iTCP@"$1":"$2" -sTCP:LISTEN >/dev/null 2>&1
}

# What the environment shows to a browser that has not logged in. Everything
# under /api needs a login; the start page answers 200 either way.
start_page() { curl --noproxy '*' -fsS --max-time 2 "$1/" 2>/dev/null; }

# Any web server answers on `/`, so the page has to be Factory's own.
factory_answers() {
  case "$(start_page "$1" || true)" in
    *'<title>Factory'*) return 0 ;;
    *) return 1 ;;
  esac
}

# The login page says when there is no password to log in with yet: until there
# is one, no browser gets past it.
lacks_password() {
  case "$(start_page "$1" || true)" in
    *'data-login="unset"'*) return 0 ;;
    *) return 1 ;;
  esac
}

# Poll rather than sleep a fixed amount: a daemon that is up in 200ms should
# not cost two seconds, and one that is wedged should be reported as wedged
# rather than waited on forever.
wait_for_http() {
  local url="$1" tries="${2:-100}"
  local i=0
  while [ "$i" -lt "$tries" ]; do
    if factory_answers "$url"; then return 0; fi
    i=$((i + 1))
    sleep 0.1 2>/dev/null || sleep 1
  done
  return 1
}

wait_for_exit() {
  local pid="$1" tries="${2:-100}"
  local i=0
  while [ "$i" -lt "$tries" ]; do
    kill -0 "$pid" 2>/dev/null || return 0
    i=$((i + 1))
    sleep 0.1 2>/dev/null || sleep 1
  done
  return 1
}

# `factory` against the company daemon, for recording a deployment. A run
# that calls release.sh keeps its own FACTORY_TOKEN, so the deployment is
# recorded as that run's.
record() {
  [ -x "$RECORD_CLI" ] || return 1
  FACTORY_ROOT="$COMPANY_ROOT" "$RECORD_CLI" --root "$COMPANY_ROOT" "$@"
}

# Offline receipts do not reach the socket: even the recording daemon can
# be the dead environment this script is about to restart.
recovery_begin() {
  local env="$1" reason="$2" command="$3" commit
  local args=(recovery-journal start --scope "$RECORD_SCOPE" --env "$env"
    --source ensure.sh --actor "$(id -un)" --reason "$reason" --command "$command")
  commit="$(released_field "$env" commit || true)"
  if [[ -n "$commit" ]]; then args+=(--commit "$commit"); fi
  record "${args[@]}"
}

recovery_end() {
  local id="$1" exit_code="$2" local_http="$3" network_routes="$4" detail="$5"
  local args
  args=(recovery-journal finish "$id" --exit-code "$exit_code" --detail "$detail")
  if [[ -n "$local_http" ]]; then args+=(--local-http "$local_http"); fi
  if [[ -n "$network_routes" ]]; then args+=(--network-routes "$network_routes"); fi
  record "${args[@]}" >/dev/null
}
