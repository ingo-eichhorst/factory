#!/usr/bin/env bash
# Bring the standing environments back up if they are not running.
#
#   ensure.sh [env ...]
#
# This restarts what was last released -- the binary already installed in the
# environment's own directory -- and never builds anything. A machine that
# rebooted, or a daemon that died, comes back on the same commit it was on,
# which is the only honest thing to do without being told to release something
# newer. The one thing it changes is an isolated environment's LAN address,
# when this host no longer has the one it was released on: it moves to the
# current one, and the output says so. An environment that is loopback only
# has none, is checked on 127.0.0.1 and through Tailscale, and stays that way.
#
# Exits non-zero if anything that should be running is not, so it is safe to
# put on a timer.

set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

# bash 3.2 is what ships on macOS, so no `mapfile` here.
targets=("$@")
if [ ${#targets[@]} -eq 0 ]; then
  while IFS= read -r env; do
    [ -n "$env" ] && targets[${#targets[@]}]="$env"
  done <<EOF
$(standing_envs)
EOF
fi
[ ${#targets[@]} -gt 0 ] || die "no environments declared in $ENVS_CONF"

failed=0
for env in "${targets[@]}"; do
  if is_running "$env"; then
    if ! action="$(recovery_begin "$env" 'verify and repair routes for a running daemon' 'verify local HTTP and repair configured Tailscale Serve routes')"; then
      note "$env: could not persist a recovery start; no route repair was attempted"
      failed=1
      continue
    fi
    local_ok=false; routes_ok=''; code=1; tries=''
    if released_address_gone "$env"; then
      # A running daemon is not restarted here: that is a person's call.
      note "$env is running on $(env_bind "$env"), which this host no longer has. A restart moves it to the current LAN address: stop.sh $env, then ensure.sh $env"
      tries=1
    fi
    if wait_for_http "$(http_base "$env")" "$tries"; then local_ok=true; fi
    if [[ "$local_ok" = true ]]; then
      routes_ok=false
      if verify_network_access "$env"; then routes_ok=true; code=0; fi
    fi
    if [[ "$code" -eq 0 ]]; then
      note "$env already running on $(tailscale_url "$env") and $(http_base "$env")"
    else
      note "$env is running but is not reachable through every required network route"
      failed=1
    fi
    if ! recovery_end "$action" "$code" "$local_ok" "$routes_ok" 'ensure.sh observed its local HTTP and required-route probes'; then
      note "$env: finish receipt could not be persisted; action $action remains awaiting a receipt"
      failed=1
    fi
    continue
  fi

  bin="$(env_bin "$env")"
  if [ ! -x "$bin" ]; then
    note "$env has never been released -- nothing to start (release.sh $env <ref>)"
    failed=1
    continue
  fi

  port="$(port_for "$env")"
  bind="$(env_bind "$env")"; bind="${bind:-$(lan_ipv4 || true)}"
  if [ -z "$bind" ]; then
    note "$env: cannot determine its LAN address"
    failed=1
    continue
  fi
  moved_from=''; rebound=''
  if released_address_gone "$env"; then
    moved_from="$bind"
    bind="$(lan_ipv4 || true)"
    if ! is_private_ipv4 "$bind"; then
      note "$env: this host no longer has $moved_from, and there is no other private LAN address to move to${bind:+ ($bind is not one)}; not started"
      failed=1
      continue
    fi
    rebound="rebind it from $moved_from, which this host no longer has, to $bind; "
  fi
  if [ "$(mode_for "$env")" != company ]; then
    held=''
    if ! port_is_free "$bind" "$port"; then held="$bind:$port"; fi
    if has_loopback "$env" && ! port_is_free 127.0.0.1 "$port"; then held="127.0.0.1:$port"; fi
    if [ -n "$held" ]; then
      note "$env: $held is held by something else"
      failed=1
      continue
    fi
  fi

  if ! action="$(recovery_begin "$env" 'installed daemon was not running' "${rebound}restart the installed daemon and verify configured network routes")"; then
    note "$env: could not persist a recovery start; no restart was attempted"
    failed=1
    continue
  fi

  launch_code=0
  if [ -n "$moved_from" ] && ! rebind_released "$env" "$moved_from" "$bind"; then
    note "$env: could not rebind it from $moved_from to $bind; not started"
    launch_code=1
  elif [ "$(mode_for "$env")" = company ]; then
    launchctl kickstart -k "gui/$(id -u)/$COMPANY_LABEL" || launch_code=$?
  else
    [ -z "$moved_from" ] \
      || note "$env rebound from $moved_from, which this host no longer has, to $bind"
    nohup "$bin" --root "$(env_root "$env")" run >>"$(env_log "$env")" 2>&1 &
    echo $! > "$(env_pid "$env")" || launch_code=$?
  fi

  local_ok=''; routes_ok=''; code=1
  if [[ "$launch_code" -eq 0 ]]; then
    local_ok=false
    if wait_for_http "$(http_base "$env")"; then local_ok=true; fi
  fi
  if [[ "$local_ok" = true ]]; then
    routes_ok=false
    if verify_network_access "$env"; then routes_ok=true; code=0; fi
  fi
  if [[ "$code" -eq 0 ]]; then
    note "$env restarted on $(tailscale_url "$env") and $(http_base "$env") at $(released_field "$env" commit | cut -c1-9 || true)"
  else
    note "$env restart did not verify every required route; last lines of $(env_log "$env"):"
    tail -10 "$(env_log "$env")" >&2 || true
    failed=1
  fi
  if ! recovery_end "$action" "$code" "$local_ok" "$routes_ok" "ensure.sh launch status $launch_code; observed local HTTP and required-route probes"; then
    note "$env: finish receipt could not be persisted; action $action remains awaiting a receipt"
    failed=1
  fi
done

exit "$failed"
