#!/usr/bin/env bash
# Set up self-hosted parity runners on a Linux dev box
# (docs/specs/2026-10-19-self-hosted-parity-lane.md, "The sibling Linux dev box").
#
# Run as root on the box. Rerunning is safe: each step checks first.
#
#   setup-linux-runner.sh --runner-user <name> --suite-user <name> \
#     --lease full-suite@<machine> --runners <n> --version <x.y.z> --sha256 <hex> \
#     [--name-prefix parity-linux]
#
# RUNNER_TOKEN in the environment (a registration token from
# `gh api -X POST repos/<owner>/<repo>/actions/runners/registration-token`)
# registers runners that are not configured yet. Without it the script
# prepares everything else and says which runners still need one.
#
# What it sets up:
# - one unprivileged account for every runner on the box, without sudo or a
#   docker group, and with no access to the suite user's files beyond the
#   lock directory;
# - rootless Docker for that account, so the w1c-connection shard's image
#   builds and containers stay out of the box's root Docker engine;
# - an nftables rule refusing that account's traffic to private, link-local
#   and CGNAT (Tailscale) addresses: jobs reach the internet, not the LAN;
# - <n> runners under that account, each with its own HOME, so one job's
#   start hook never removes another job's PostgreSQL directories;
# - Python 3.11 in a shared tool cache, because actions/setup-python ships
#   builds for Ubuntu only;
# - the trailing-dot name localhost. resolving to loopback, as it does on a
#   hosted runner, because the W1-C rows reach a "remote" fixture daemon
#   through it;
# - bounded disk use: a cleanup pass before every job and an hourly one for
#   what the runners share (ops/selfhosted/runner_cleanup.py).
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
[ -f "$here/runner_cleanup.py" ] || { echo "run this from a checkout: runner_cleanup.py must be beside it" >&2; exit 1; }

REPO_URL=https://github.com/Pseudogiant-xr/Pseudolife-MCP
LABEL=pseudolife-parity-linux
# Subordinate IDs for rootless Docker: a full 65536, so an image build can
# switch to any ID a Debian image uses (apt drops to nogroup, 65534). The
# range lies past the 100000+65536 that useradd gives login accounts. An
# unprivileged Proxmox container maps only IDs 0-65535 by default; the
# script refuses until the container's ID map covers this range.
SUBID_START=165536
SUBID_COUNT=65536
LIB=/usr/local/lib/pseudolife-parity-runner
# The native client the lease gate runs, and its release archives' digests
# (SHA256SUMS of that release).
CLIENT_VERSION=0.27.0
CLIENT_SHA256_X86_64=ca6ed9fe7fd55da34954a7e116163776f6fdff5578493095414113a842b42da7
CLIENT_SHA256_AARCH64=504bc5332afe5c563032496ffede70ff852c5a69afa7a9dee4e2dd32a25b4500
# Each runner's directory sits in a root-owned parent, so a job can change a
# runner directory's contents but never swap the directory itself for a
# link before root works on it.
RUNNERS=/srv/pseudolife-parity-runners

runner_user= suite_user= lease= runners= version= sha256= prefix=parity-linux
while [ $# -gt 0 ]; do
  case "$1" in
    --runner-user) runner_user=$2; shift 2 ;;
    --suite-user) suite_user=$2; shift 2 ;;
    --lease) lease=$2; shift 2 ;;
    --runners) runners=$2; shift 2 ;;
    --version) version=$2; shift 2 ;;
    --sha256) sha256=$2; shift 2 ;;
    --name-prefix) prefix=$2; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
for setting in runner_user suite_user lease runners version sha256; do
  if [ -z "${!setting}" ]; then echo "missing --${setting//_/-}" >&2; exit 2; fi
done
if [[ ! "$lease" =~ ^full-suite@[A-Za-z0-9._-]{1,40}$ ]]; then
  echo "--lease must be full-suite@<machine>" >&2; exit 2
fi
if [[ ! "$runners" =~ ^[1-9]$ ]]; then echo "--runners must be 1-9" >&2; exit 2; fi
if [[ ! "$prefix" =~ ^[a-z0-9][a-z0-9-]{0,30}$ ]]; then echo "--name-prefix must be lowercase letters, digits and hyphens" >&2; exit 2; fi
if [[ ! "$runner_user" =~ ^[a-z][a-z0-9-]{0,30}$ ]]; then echo "--runner-user must be a plain account name" >&2; exit 2; fi
id "$suite_user" >/dev/null 2>&1 || { echo "--suite-user $suite_user is not an account on this machine" >&2; exit 2; }
[ "$runner_user" != "$suite_user" ] || { echo "--runner-user must be an account of its own, not the suite user" >&2; exit 2; }
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "--version must look like 2.338.1" >&2; exit 2; }
[[ "$sha256" =~ ^[0-9a-f]{64}$ ]] || { echo "--sha256 must be 64 lowercase hex digits" >&2; exit 2; }
if [ "$(id -u)" -ne 0 ]; then echo "run as root" >&2; exit 1; fi
command -v pwsh >/dev/null || { echo "install PowerShell 7 first (the shards' steps use shell: pwsh)" >&2; exit 1; }
for map in /proc/self/uid_map /proc/self/gid_map; do
  if ! awk -v s=$SUBID_START -v e=$((SUBID_START + SUBID_COUNT)) '$1 <= s && $1 + $3 >= e {found=1} END {exit !found}' "$map"; then
    echo "this machine's $map does not cover IDs $SUBID_START-$((SUBID_START + SUBID_COUNT - 1)), which rootless Docker needs;" \
      "on a Proxmox container, map IDs 0-$((SUBID_START + SUBID_COUNT - 1)) (lxc.idmap: u 0 100000 $((SUBID_START + SUBID_COUNT))" \
      "and the same for g, with root's range in the host's /etc/subuid and /etc/subgid widened to match), restart it, and rerun" >&2
    exit 1
  fi
done
for tool in docker dockerd-rootless-setuptool.sh; do
  command -v "$tool" >/dev/null || { echo "install Docker Engine with its rootless extras first ($tool is missing)" >&2; exit 1; }
done

# Programs run as the account may be ones a job replaced, so they get only
# the variables named here: root's environment (a registration token
# included) is dropped while still root, before runuser starts anything.
run_as() { env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LANG=C.UTF-8 runuser -u "$runner_user" -- env -C "$runner_home" \
  HOME="$runner_home" XDG_RUNTIME_DIR="/run/user/$runner_uid" LANG=C.UTF-8 \
  DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$runner_uid/bus" PATH="$runner_home/.local/bin:/usr/local/bin:/usr/bin:/bin" "$@"; }

echo "== packages"
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq uidmap slirp4netns dbus-user-session acl nftables curl locales \
  libnss-myhostname python3 >/dev/null
locales=$(locale -a)
grep -qi '^en_US.utf8$' <<<"$locales" || { sed -i 's/^# *en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen; locale-gen; }

echo "== localhost. resolves to loopback"
# The W1-C connect and pair rows reach a fixture daemon "on another machine"
# as http://localhost.:<port>, which the resolver must answer with loopback
# (rust/cli_harness/rows/connect.py). Hosted Ubuntu's systemd-resolved does;
# a Debian box with "hosts: files dns" asks its public resolver, which does
# not, and both arms fail the same way (found 2026-10-28). nss-myhostname
# answers localhost and localhost. locally, for every account on the box.
# Debian's package adds itself to the hosts line when it installs; a line
# it left alone gets it after "files".
if ! getent ahosts localhost. >/dev/null; then
  grep -q '^hosts:' /etc/nsswitch.conf || { echo "/etc/nsswitch.conf has no hosts line" >&2; exit 1; }
  [ -e /etc/nsswitch.conf.before-parity-runner ] || cp -p /etc/nsswitch.conf /etc/nsswitch.conf.before-parity-runner
  grep -qE '^hosts:.*[[:space:]]myhostname([[:space:]]|$)' /etc/nsswitch.conf \
    || sed -i -E 's/^(hosts:[[:space:]]+files)([[:space:]]|$)/\1 myhostname\2/' /etc/nsswitch.conf
fi
# getent exits 2 for a name it cannot resolve; under pipefail that would end
# the script here, before the message below names the fix.
resolved=$({ getent ahosts localhost. || true; } | awk '{print $1}' | sort -u | paste -sd' ' -)
case " $resolved " in
  *" 127.0.0.1 "*) echo "localhost. -> $resolved" ;;
  *) echo "localhost. does not resolve to 127.0.0.1 (got: ${resolved:-nothing}); check the hosts line of /etc/nsswitch.conf" >&2; exit 1 ;;
esac

echo "== account"
if ! id "$runner_user" >/dev/null 2>&1; then
  useradd --create-home --shell /bin/bash "$runner_user"
fi
runner_uid=$(id -u "$runner_user")
runner_home=$(getent passwd "$runner_user" | cut -d: -f6)
uid_min=$(awk '$1 == "UID_MIN" {print $2}' /etc/login.defs 2>/dev/null)
if [ "$runner_uid" -lt "${uid_min:-1000}" ] || [ "$(passwd -S "$runner_user" | awk '{print $2}')" != L ] \
   || [ "$(id -nG "$runner_user")" != "$runner_user" ] || [ "$(id -g "$runner_user")" -lt "${uid_min:-1000}" ]; then
  echo "$runner_user must be an ordinary account with a locked password and only its own group;" \
    "pick a new name and the script creates it" >&2
  exit 1
fi
chmod 0700 "$runner_home"
# Nothing of the account's runs outside the runner units and its user
# manager, both of which wait for the egress table.
for deny in /etc/cron.deny /etc/at.deny; do
  grep -qx "$runner_user" "$deny" 2>/dev/null || echo "$runner_user" >> "$deny"
done
# A locked password does not stop a key login under PAM, and a job can
# write the account's authorized_keys, so sshd refuses the account outright.
if command -v sshd >/dev/null && [ -d /etc/ssh/sshd_config.d ]; then
  sshd_conf=/etc/ssh/sshd_config.d/pseudolife-parity-runner.conf
  # sshd -t and -T need the privilege separation directory, which exists
  # only while the service runs.
  install -d -m 0755 /run/sshd
  if [ "$(cat "$sshd_conf" 2>/dev/null)" != "DenyUsers $runner_user" ]; then
    sshd -t || { echo "sshd's configuration does not check before this script changes it; fix it (sshd -t) and rerun" >&2; exit 1; }
    echo "DenyUsers $runner_user" > "$sshd_conf"
    if ! sshd -t; then
      rm -f "$sshd_conf"
      echo "sshd's configuration does not check with $sshd_conf added; it is removed again" >&2
      exit 1
    fi
    # A restart, not a reload: Debian's sshd is socket-activated, and on a
    # reload it re-executes, cannot bind the socket's port and exits. Open
    # sessions are separate processes and survive the restart; a service the
    # socket has not started yet reads the file when it does.
    for unit in ssh.service sshd.service; do
      if systemctl cat "$unit" >/dev/null 2>&1; then systemctl try-restart "$unit"; break; fi
    done
  fi
  effective=$(sshd -T -C "user=$runner_user,host=localhost,addr=192.0.2.1")
  if ! grep -qiE "^denyusers( [^ ]+)* $runner_user( |\$)" <<<"$effective"; then
    echo "sshd does not apply $sshd_conf (its sshd_config may not include sshd_config.d/*.conf);" \
      "deny $runner_user in sshd_config and rerun" >&2
    exit 1
  fi
fi
if awk -F: -v s=$SUBID_START -v e=$((SUBID_START + SUBID_COUNT)) '$3>=s && $3<e {found=1} END {exit !found}' /etc/passwd; then
  echo "an account's UID falls in the subordinate range $SUBID_START+$SUBID_COUNT" >&2; exit 1
fi
# useradd's default range may not be this one, so the account's range is
# replaced rather than kept.
for file in /etc/subuid /etc/subgid; do
  if awk -F: -v me="$runner_user" -v uid="$runner_uid" -v s=$SUBID_START -v e=$((SUBID_START + SUBID_COUNT)) \
       '$1 != me && $1 != uid && $2 < e && $2 + $3 > s {found=1} END {exit !found}' "$file"; then
    echo "another account's range in $file overlaps $SUBID_START+$SUBID_COUNT" >&2; exit 1
  fi
done
# Changing an existing range first ends everything of the account's, and
# removes its rootless Docker storage, which belongs to the old IDs. A file
# a job left owned by an old ID (a setuid program, say) would still run as
# that ID, so every range the account ever had stays in the egress table:
# the retired ranges are recorded in a root-owned file.
want="$runner_user:$SUBID_START:$SUBID_COUNT"
install -d -m 0755 "$LIB"
retired=$LIB/retired-subids
# newuidmap honours a line keyed by the account's UID as well as its name.
old_lines=$({ grep -hE "^($runner_user|$runner_uid):" /etc/subuid /etc/subgid 2>/dev/null || true; } | paste -sd' ' -)
if [ -n "$old_lines" ] && [ "$old_lines" != "$want $want" ]; then
  echo "the account's subordinate IDs change ($old_lines); stopping its runners and processes first"
  old_range=$(awk -F: -v me="$runner_user" -v uid="$runner_uid" '$1 == me || $1 == uid {print $2, $3}' /etc/subuid /etc/subgid | sort -u)
  docker_data="$runner_home/.local/share/docker"
  # Kept even if nothing seems to have run under it, since every sign of use
  # is a file a job can delete; a later account given the same range is
  # then filtered too, which refuses traffic rather than allowing it.
  printf '%s\n' "$old_range" >> "$retired"
  sort -u -o "$retired" "$retired"
  systemctl stop "pseudolife-$prefix-*.service"
  if [ -e "$docker_data" ] || [ -L "$docker_data" ]; then
    systemctl start "user@$runner_uid.service"
    for _ in $(seq 30); do [ -S "/run/user/$runner_uid/bus" ] && break; sleep 1; done
    run_as systemctl --user stop docker.service 2>/dev/null || true
    # Removed as the account, inside its own user namespace while the old
    # range is still mapped, so root never deletes in a directory the
    # account controls. Whether it worked is checked below.
    run_as rootlesskit rm -rf "$docker_data" || true
  fi
  systemctl stop "user@$runner_uid.service"
  for _ in $(seq 10); do
    left=$(ps -eo uid=,gid= | awk -v me="$runner_uid" -v ranges="$old_range" '
      BEGIN { n = split(ranges, r, "[ \n]+") }
      { for (f = 1; f <= 2; f++) { id = $f + 0; if (f == 1 && id == me) { print; next }
          for (i = 1; i + 1 <= n; i += 2) if (id >= r[i] && id < r[i] + r[i + 1]) { print; next } } }')
    [ -z "$left" ] && break
    sleep 1
  done
  if [ -n "$left" ]; then
    echo "processes of $runner_user or of its old subordinate IDs are still running; stop them and rerun (the subordinate ID range is unchanged)" >&2
    exit 1
  fi
  if [ -e "$docker_data" ] || [ -L "$docker_data" ]; then
    echo "$docker_data could not be removed as $runner_user; remove it and rerun (the subordinate ID range is unchanged)" >&2
    exit 1
  fi
fi
echo "== egress: no LAN for $runner_user"
while read -r keyword server _ || [ -n "${keyword:-}" ]; do
  [ "$keyword" = nameserver ] || continue
  if [[ "$server" == *:* || "$server" =~ ^(127\.|10\.|172\.(1[6-9]|2[0-9]|3[01])\.|192\.168\.|169\.254\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.) ]]; then
    echo "resolver $server is IPv6, local, private or on the tailnet, which the runner account may not reach;" \
      "point /etc/resolv.conf at a public IPv4 resolver first" >&2
    exit 1
  fi
done < /etc/resolv.conf
# The account's subordinate IDs count too: a job can map itself onto one in
# a user namespace that keeps this network namespace.
# The current range and every retired one, merged into intervals that do not
# overlap (nft refuses overlapping elements in one set).
id_ranges=$({ echo "$SUBID_START $SUBID_COUNT"; if [ -s "$retired" ]; then cat "$retired"; fi; } \
  | awk '$1 ~ /^[0-9]+$/ && $2 ~ /^[1-9][0-9]*$/ {print $1, $1 + $2 - 1}' | sort -n -k1,1 \
  | awk 'NR == 1 {s = $1; e = $2; next} $1 <= e + 1 {if ($2 > e) e = $2; next}
         {printf "%s%d-%d", sep, s, e; sep = ", "; s = $1; e = $2} END {printf "%s%d-%d", sep, s, e}')
ids="$runner_uid, $id_ranges"
# This box's own services (any socket listening now that another account
# owns) are refused on every local address. A port in use cannot be one a
# job's own server binds; rerun this script after adding a service.
# Prints "any <port>" for a wildcard listener, "4 <address> <port>" or
# "6 <address> <port>" for one bound to a loopback address. Listeners on
# other addresses are already covered by the ranges above. A listener bound
# to one address is refused on that address only, so a job's own server on
# another loopback address and the same port still works.
listening() {
  ss "-Hl${1}ne" | awk -v me="$runner_uid" -v sub_low="$SUBID_START" -v sub_high="$((SUBID_START + SUBID_COUNT - 1))" '{
    owner = 0
    for (i = 1; i <= NF; i++) if ($i ~ /^uid:/) owner = substr($i, 5) + 0
    if (owner == me || (owner >= sub_low && owner <= sub_high)) next
    local = $4; port = local; sub(/.*:/, "", port); address = substr(local, 1, length(local) - length(port) - 1)
    sub(/%.*/, "", address); gsub(/[][]/, "", address)
    if (port !~ /^[0-9]+$/) next
    if (address == "*" || address == "0.0.0.0" || address == "::") { print "any", port; next }
    if (address ~ /^127\./) print 4, address, port
    else if (address == "::1") print 6, address, port
  }' | sort -u
}
local_rules=""
for proto in t u; do
  name=$([ "$proto" = t ] && echo tcp || echo udp)
  any=$(listening "$proto" | awk '$1 == "any" {print $2}' | sort -nu | paste -sd, -)
  [ -z "$any" ] || local_rules+="    meta skuid { $ids } fib daddr type local $name dport { $any } counter reject
"
  while read -r family address port; do
    match=$([ "$family" = 4 ] && echo "ip daddr $address" || echo "ip6 daddr $address")
    local_rules+="    meta skuid { $ids } $match $name dport $port counter reject
"
  done < <(listening "$proto" | awk '$1 != "any"')
done
# The private ranges, each written in two parts: the tree's identifier
# guard (tests/test_release_ux.py) flags private addresses, and these
# generic blocks are none.
private="10.0"".0.0/8, 172.16"".0.0/12, 192.168"".0.0/16"
cat > /etc/pseudolife-runner-egress.nft.new <<NFT
table inet pseudolife_runner_egress
delete table inet pseudolife_runner_egress
table inet pseudolife_runner_egress {
  chain output {
    type filter hook output priority 0; policy accept;
    meta skuid { $ids } ip daddr { $private, 169.254.0.0/16, 100.64.0.0/10, 224.0.0.0/4, 255.255.255.255 } counter reject
    meta skuid { $ids } meta nfproto ipv6 ip6 daddr != ::1 counter reject
$local_rules  }
}
NFT
# Checked as a separate file and renamed into place, because /etc/nftables.conf
# includes the live one and a reload may read it at any moment.
nft -c -f /etc/pseudolife-runner-egress.nft.new
mv /etc/pseudolife-runner-egress.nft.new /etc/pseudolife-runner-egress.nft
# The stock /etc/nftables.conf starts with "flush ruleset", so a reload of
# nftables.service would drop the table until this unit reloaded it after.
# Including the table there loads it in the same transaction as the flush,
# so the account is never unfiltered. The name is written as a pattern
# because nft refuses a plain include of a missing file, which would leave
# the box's whole ruleset unloaded if the table's file were ever removed;
# a pattern matching no file is allowed.
nft_conf=/etc/nftables.conf
include_line='include "/etc/pseudolife-runner-egress.n[f]t"'
if [ -f "$nft_conf" ] && ! grep -qxF "$include_line" "$nft_conf"; then
  [ -e "$nft_conf.before-parity-runner" ] || cp -p "$nft_conf" "$nft_conf.before-parity-runner"
  cp -p "$nft_conf" "$nft_conf.parity-edit"
  printf '\n# The parity runner account'\''s egress table (ops/selfhosted/setup-linux-runner.sh).\n%s\n' \
    "$include_line" >> "$nft_conf"
  if ! nft -c -f "$nft_conf"; then
    mv "$nft_conf.parity-edit" "$nft_conf"
    echo "$nft_conf does not check with the egress table included; it is restored unchanged" >&2
    exit 1
  fi
  rm -f "$nft_conf.parity-edit"
fi
cat > /etc/systemd/system/pseudolife-runner-egress.service <<UNIT
[Unit]
Description=Keep the parity runner account off the local network
# Loaded before any network comes up. /etc/nftables.conf includes the table
# (above), so a reload or restart of nftables.service reloads it with the
# rest of the ruleset. A restart propagates (PartOf=) to this unit, and from
# it to the runners and the account's user manager, which start again with
# the table loaded; a stop of nftables.service stops them all.
DefaultDependencies=no
Before=network-pre.target
Wants=network-pre.target
After=nftables.service
ReloadPropagatedFrom=nftables.service
PartOf=nftables.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/nft -f /etc/pseudolife-runner-egress.nft
# The file replaces the table in one transaction, so a reload never leaves
# the account unfiltered. There is no ExecStop: stopping the unit leaves the
# table in place, because processes outside the runner units (the account's
# rootless Docker and its containers) would otherwise lose the filter.
# Removing it is a deliberate `nft delete table inet pseudolife_runner_egress`.
ExecReload=/usr/sbin/nft -f /etc/pseudolife-runner-egress.nft

[Install]
WantedBy=multi-user.target
UNIT
# The account's user manager starts its rootless Docker; at boot it waits
# for the table, and does not start if the table fails to load.
install -d -m 0755 "/etc/systemd/system/user@$runner_uid.service.d"
cat > "/etc/systemd/system/user@$runner_uid.service.d/pseudolife-runner-egress.conf" <<UNIT
[Unit]
Requires=pseudolife-runner-egress.service
After=pseudolife-runner-egress.service
UNIT
systemctl daemon-reload
systemctl enable pseudolife-runner-egress.service >/dev/null 2>&1
systemctl reload-or-restart pseudolife-runner-egress.service

# Only now, with the table above naming the new range, may the account's
# lines name it: whatever starts as the account afterwards, even after a run
# that stopped partway, is filtered.
for file in /etc/subuid /etc/subgid; do
  sed -i -E "/^($runner_user|$runner_uid):/d" "$file"
  echo "$want" >> "$file"
done

echo "== suite lock directory"
suite_home=$(getent passwd "$suite_user" | cut -d: -f6)
[[ "$suite_home" =~ ^/[A-Za-z0-9/._-]+$ ]] || { echo "the suite user's home path has characters this script does not quote" >&2; exit 1; }
locks="$suite_home/.pseudolife-mcp/locks"
runuser -u "$suite_user" -- mkdir -p "$locks"
[ -s "$locks/full-suite.lease" ] || runuser -u "$suite_user" -- sh -c "echo '$lease' > '$locks/full-suite.lease'"
named=$(head -n 1 "$locks/full-suite.lease")
[ "$named" = "$lease" ] || echo "note: $locks/full-suite.lease names $named, not $lease; the runners use $lease"
[ -e "$locks/full-suite.lock" ] || runuser -u "$suite_user" -- touch "$locks/full-suite.lock"
# The account reads the lock directory through a read-only bind mount, so it
# needs no search right on the suite user's home, where it could otherwise
# read any file whose path it guessed.
setfacl -x "u:$runner_user" "$suite_home/.pseudolife-mcp" 2>/dev/null || true
# An entry with no rights, so a home that others may search (0755) is still
# closed to the account.
setfacl -m "u:$runner_user:---" "$suite_home"
setfacl -m "u:$runner_user:rx" "$locks"
setfacl -d -m "u:$runner_user:r" "$locks"
find "$locks" -maxdepth 1 -type f -exec setfacl -m "u:$runner_user:r" {} +
runner_locks=$LIB/locks
install -d -m 0755 "$LIB"
mountpoint -q "$runner_locks" || install -d -m 0755 "$runner_locks"
cat > /etc/systemd/system/pseudolife-parity-locks.service <<UNIT
[Unit]
Description=The suite lock directory, read-only, for the parity runners

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'mountpoint -q $runner_locks || { mount --bind $locks $runner_locks && mount -o remount,bind,ro $runner_locks; }'
ExecStop=/bin/umount $runner_locks

[Install]
WantedBy=multi-user.target
UNIT
systemctl daemon-reload
systemctl enable pseudolife-parity-locks.service >/dev/null 2>&1
systemctl start pseudolife-parity-locks.service
[ -e "$runner_locks/full-suite.lock" ] || { echo "the lock directory bind mount failed" >&2; exit 1; }

# The account's user manager starts only after the egress table and the
# account's sub-ID lines agree.
loginctl enable-linger "$runner_user"
systemctl start "user@$runner_uid.service"
for _ in $(seq 30); do [ -S "/run/user/$runner_uid/bus" ] && break; sleep 1; done

echo "== tools for $runner_user"
if [ ! -x "$runner_home/.local/bin/uv" ]; then
  run_as sh -c 'curl -LsSf https://astral.sh/uv/install.sh | env UV_NO_MODIFY_PATH=1 sh' >/dev/null
fi
# The lease gate's client: the native release archive, checked against the
# digest pinned here (the release's SHA256SUMS line) before root extracts it
# into its own directory; the account copies the binary into its PATH. A
# client an earlier version installed with `uv tool install` goes first, so
# it cannot shadow this one.
case $(uname -m) in
  x86_64) client_target=x86_64-unknown-linux-gnu client_sha256=$CLIENT_SHA256_X86_64 ;;
  aarch64) client_target=aarch64-unknown-linux-gnu client_sha256=$CLIENT_SHA256_AARCH64 ;;
  *) echo "no native client release for $(uname -m)" >&2; exit 1 ;;
esac
client_name="pseudolife-mcp-$CLIENT_VERSION-$client_target.tar.gz"
client_archive="$LIB/$client_name"
if [ ! -f "$client_archive" ]; then
  curl -fsSL -o "$client_archive.part" "https://github.com/Pseudogiant-xr/Pseudolife-MCP/releases/download/v$CLIENT_VERSION/$client_name"
  echo "$client_sha256  $client_archive.part" | sha256sum -c --quiet - || { rm -f "$client_archive.part"; echo "native client checksum mismatch" >&2; exit 1; }
  mv "$client_archive.part" "$client_archive"
fi
client_dir="$LIB/native-client-$CLIENT_VERSION"
if [ ! -x "$client_dir/pseudolife-mcp" ]; then
  rm -rf "$client_dir.part"
  install -d -m 0755 "$client_dir.part"
  tar -xzf "$client_archive" -C "$client_dir.part" --no-same-owner pseudolife-mcp
  chmod 0755 "$client_dir.part/pseudolife-mcp"
  mv "$client_dir.part" "$client_dir"
fi
if run_as uv tool list 2>/dev/null | grep -q '^pseudolife-mcp '; then
  run_as uv tool uninstall pseudolife-mcp >/dev/null
fi
run_as install -d -m 0755 "$runner_home/.local/bin"
run_as install -m 0755 "$client_dir/pseudolife-mcp" "$runner_home/.local/bin/pseudolife-mcp"
run_as pseudolife-mcp lease check --help >/dev/null

echo "== rootless Docker"
if ! run_as systemctl --user is-active --quiet docker; then
  run_as dockerd-rootless-setuptool.sh install
fi
run_as env DOCKER_HOST="unix:///run/user/$runner_uid/docker.sock" docker info --format '{{.SecurityOptions}}' | grep -q rootless \
  || { echo "rootless Docker did not come up" >&2; exit 1; }

echo "== Python 3.11 tool cache"
toolcache="$runner_home/toolcache"
if ! ls "$toolcache"/Python/3.11.*/x64.complete >/dev/null 2>&1; then
  run_as uv python install --quiet 3.11
  source_dir=$(dirname "$(dirname "$(readlink -f "$(run_as uv python find 3.11 --managed-python)")")")
  full=$(run_as "$source_dir/bin/python3" -c 'import platform; print(platform.python_version())')
  run_as mkdir -p "$toolcache/Python/$full"
  run_as cp -a "$source_dir" "$toolcache/Python/$full/x64"
  run_as rm -f "$toolcache/Python/$full/x64/lib/python3.11/EXTERNALLY-MANAGED"
  run_as touch "$toolcache/Python/$full/x64.complete"
fi
# The shards' steps call `python`, which Debian does not provide.
for bin in "$toolcache"/Python/3.11.*/x64/bin; do
  [ -e "$bin/python" ] || run_as ln -s python3 "$bin/python"
done

echo "== runners"
# Root never runs, or writes into, a file a job could have replaced: the
# release is root's, registration runs from a fresh root-owned extraction,
# the hook and the service units are root's, and .env and .path are written
# as the account.
tarball="$LIB/actions-runner-linux-x64-$version.tar.gz"
if [ ! -f "$tarball" ]; then
  curl -fsSL -o "$tarball.part" "https://github.com/actions/runner/releases/download/v$version/actions-runner-linux-x64-$version.tar.gz"
  echo "$sha256  $tarball.part" | sha256sum -c --quiet - || { rm -f "$tarball.part"; echo "runner checksum mismatch" >&2; exit 1; }
  mv "$tarball.part" "$tarball"
fi
hook=$LIB/job-started.sh
install -d -m 0755 -o root -g root "$RUNNERS"
install -m 0644 -o root -g root "$here/runner_cleanup.py" "$LIB/runner_cleanup.py"
cat > "$hook.part" <<'HOOK'
#!/usr/bin/env bash
# Remove the previous job's PostgreSQL data directories under this runner's
# own HOME. It stops only a postgres owned by this account whose working
# directory is the cluster's own data directory (a postmaster runs in its
# data directory), so a reused PID belonging to another runner's cluster
# is left alone. Then trim this runner's checkout and caches against their
# caps (runner_cleanup.py; it never fails the job).
set -u
me=$(id -un)
for dir in "$HOME"/pl-cli-lease-postgres-*/; do
  [ -d "$dir" ] || continue
  while IFS= read -r pidfile; do
    pid=$(head -n 1 "$pidfile")
    data=$(dirname "$(readlink -f "$pidfile")")
    if [[ "$pid" =~ ^[0-9]+$ ]] && [ "$(stat -c %U "/proc/$pid" 2>/dev/null)" = "$me" ] \
       && [ "$(readlink "/proc/$pid/cwd" 2>/dev/null)" = "$data" ]; then
      kill -INT "$pid"
      for _ in $(seq 30); do [ -d "/proc/$pid" ] || break; sleep 1; done
    fi
  done < <(find "$dir" -maxdepth 4 -name postmaster.pid)
  rm -rf -- "$dir"
done
if [ -n "${PSEUDOLIFE_PARITY_RUNNER_DIR:-}" ]; then
  /usr/bin/python3 -I /usr/local/lib/pseudolife-parity-runner/runner_cleanup.py \
    --runner "$PSEUDOLIFE_PARITY_RUNNER_DIR" --home "$HOME" --log "$HOME/parity-cleanup.jsonl"
fi
exit 0
HOOK
chmod 0755 "$hook.part"
mv "$hook.part" "$hook"
missing=()
for index in $(seq "$runners"); do
  dir="$RUNNERS/$index"
  home="$runner_home/homes/$index"
  service="pseudolife-$prefix-$index.service"
  if [ ! -f "$dir/.runner" ]; then
    if [ -z "${RUNNER_TOKEN:-}" ]; then missing+=("$prefix-$index"); continue; fi
    # A fresh extraction, owned by root until registration is done, so no
    # file a job wrote ever sees the token. config.sh reads the token from
    # its environment, keeping it off every command line.
    systemctl stop "$service" 2>/dev/null || true
    rm -rf -- "$dir"
    install -d -m 0700 "$dir"
    tar xzf "$tarball" -C "$dir"
    (
      cd "$dir"
      export ACTIONS_RUNNER_INPUT_TOKEN="$RUNNER_TOKEN" RUNNER_ALLOW_RUNASROOT=1
      ./config.sh --unattended --replace --url "$REPO_URL" --name "$prefix-$index" \
        --labels "$LABEL" --work _work </dev/null
    )
    chown -R "$runner_user:" "$dir"
  fi
  run_as mkdir -p "$home"
  # The job's HOME is the runner's own, so lease_ci.py's data directories
  # and the start hook stay per runner.
  before=$(run_as sh -c 'cat "$1/.env" "$1/.path" 2>/dev/null' sh "$dir" ; cat "/etc/systemd/system/pseudolife-$prefix-$index.service" 2>/dev/null || true)
  run_as tee "$dir/.env" >/dev/null <<ENV
LANG=en_US.UTF-8
HOME=$home
PSEUDOLIFE_PARITY_LEASE=$lease
PSEUDOLIFE_PARITY_LOCK_DIR=$runner_locks
ACTIONS_RUNNER_HOOK_JOB_STARTED=$hook
PSEUDOLIFE_PARITY_RUNNER_DIR=$dir
# The tests' default bench address (127.0.0.1:5433) is where a hosted job
# finds nothing and skips its optional real-PostgreSQL controls. Here the
# runners share one loopback, and another job's disposable cluster can hold
# 5433 (the eval shard failed on one, 2026-10-25/26), so the default is a
# port nothing can listen on. A shard that starts its own cluster
# (lease_ci.py) overrides this through GITHUB_ENV.
PSEUDOLIFE_TEST_PG_HOST_PORT=127.0.0.1:9
AGENT_TOOLSDIRECTORY=$toolcache
RUNNER_TOOL_CACHE=$toolcache
DOCKER_HOST=unix:///run/user/$runner_uid/docker.sock
XDG_RUNTIME_DIR=/run/user/$runner_uid
ENV
  echo "$runner_home/.local/bin:/usr/local/bin:/usr/bin:/bin" | run_as tee "$dir/.path" >/dev/null
  run_as chmod 0600 "$dir/.credentials" "$dir/.credentials_rsaparams" "$dir/.runner"
  # The unit is written here rather than by the runner's svc.sh, which root
  # would otherwise run from the account's directory. An earlier svc.sh unit
  # for this runner is replaced.
  legacy="actions.runner.$(basename "$(dirname "$REPO_URL")")-$(basename "$REPO_URL").$prefix-$index.service"
  if [ -f "/etc/systemd/system/$legacy" ]; then
    systemctl disable --now "$legacy" >/dev/null 2>&1 || true
    rm -f "/etc/systemd/system/$legacy"
  fi
  cat > "/etc/systemd/system/$service" <<UNIT
[Unit]
Description=GitHub Actions parity runner $prefix-$index
After=network-online.target pseudolife-runner-egress.service pseudolife-parity-locks.service
Wants=network-online.target
BindsTo=pseudolife-runner-egress.service
Requires=pseudolife-parity-locks.service

[Service]
# Refuse to start unless the egress table is loaded.
ExecStartPre=+/usr/sbin/nft list table inet pseudolife_runner_egress
ExecStart=$dir/bin/runsvc.sh
User=$runner_user
WorkingDirectory=$dir
# The runner gets SIGTERM to finish or cancel its job; whatever is left in
# the unit's cgroup (a job's detached children included) is then killed, so
# no process of the unit outlives it and the egress table it is bound to.
# Work a job handed to the account's user manager (a container, a user
# service) stops with that manager, which requires the table too.
KillMode=mixed
KillSignal=SIGTERM
TimeoutStopSec=5min

[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  systemctl enable "$service" >/dev/null 2>&1
  after=$(run_as sh -c 'cat "$1/.env" "$1/.path" 2>/dev/null' sh "$dir" ; cat "/etc/systemd/system/$service")
  if [ "$before" != "$after" ] || ! systemctl is-active --quiet "$service"; then
    systemctl restart "$service"
    echo "runner $prefix-$index: $(systemctl is-active "$service") (restarted)"
  else
    echo "runner $prefix-$index: unchanged"
  fi
done

echo "== disk cleanup for what the runners share"
# Hourly, as the account and only with the egress table loaded, like every
# other process of the account: its rootless Docker (the pinned image
# spared), its old entries in /tmp, and uv's cache. Each pass appends one
# JSON line to the log; journalctl -u pseudolife-parity-cleanup shows the
# summary line.
cat > /etc/systemd/system/pseudolife-parity-cleanup.service <<UNIT
[Unit]
Description=Trim the parity runner account's shared caches (runner_cleanup.py)
After=pseudolife-runner-egress.service user@$runner_uid.service
BindsTo=pseudolife-runner-egress.service

[Service]
Type=oneshot
ExecStartPre=+/usr/sbin/nft list table inet pseudolife_runner_egress
User=$runner_user
Environment=HOME=$runner_home XDG_RUNTIME_DIR=/run/user/$runner_uid DOCKER_HOST=unix:///run/user/$runner_uid/docker.sock
Environment=PATH=$runner_home/.local/bin:/usr/local/bin:/usr/bin:/bin
ExecStart=/usr/bin/python3 -I $LIB/runner_cleanup.py --shared --disk $RUNNERS --temp /tmp --log $runner_home/parity-cleanup.jsonl
Nice=10
IOSchedulingClass=idle
UNIT
cat > /etc/systemd/system/pseudolife-parity-cleanup.timer <<UNIT
[Unit]
Description=Hourly trim of the parity runner account's shared caches

[Timer]
OnCalendar=hourly
RandomizedDelaySec=5min
Persistent=true

[Install]
WantedBy=timers.target
UNIT
systemctl daemon-reload
systemctl enable --now pseudolife-parity-cleanup.timer >/dev/null 2>&1
systemctl start pseudolife-parity-cleanup.service
journalctl -u pseudolife-parity-cleanup.service -n 30 -o cat --no-pager | grep '^runner_cleanup' | tail -n 1 || true

if [ ${#missing[@]} -gt 0 ]; then
  echo "not registered yet: ${missing[*]}; rerun with RUNNER_TOKEN set"
fi
