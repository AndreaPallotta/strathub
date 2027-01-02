#!/usr/bin/env bash
# Prepare an Ubuntu paper host in explicit, repeatable phases.
set -Eeuo pipefail

usage() {
  cat <<'EOF'
Usage:
  bootstrap-paper-host.sh [--check]
  bootstrap-paper-host.sh [--dry-run] --prepare
  bootstrap-paper-host.sh [--dry-run] --authorize-root-key PUBLIC_KEY_FILE
  bootstrap-paper-host.sh [--dry-run] --harden-access --confirm-root-key-canary

The default is a read-only host check. Run each mutating phase explicitly as
root. Before hardening, independently verify a fresh root SSH login with the
installed key, then pass --confirm-root-key-canary. The script only manages
SSH port 22 and does not reset an active firewall.
EOF
}

ROOT=${STRATHUB_BOOTSTRAP_ROOT:-/}
ACTION=check
DRY_RUN=false
CANARY=false
KEY_FILE=
CHECK_EXPLICIT=false

fail() { printf 'bootstrap-paper-host: %s\n' "$*" >&2; exit 1; }
path() { printf '%s%s' "${ROOT%/}" "$1"; }
say() { printf '%s\n' "$*"; }
do_run() {
  if [[ "$DRY_RUN" == true ]]; then
    printf 'DRY-RUN:'; printf ' %q' "$@"; printf '\n'
  else
    "$@"
  fi
}
need_root() {
  [[ "$ROOT" != / || "$(id -u)" == 0 ]] || fail 'mutating phases require root'
}

while (($#)); do
  case "$1" in
    --check) [[ "$ACTION" == check && "$CHECK_EXPLICIT" == false ]] || fail 'choose one action'; CHECK_EXPLICIT=true ;;
    --prepare) [[ "$ACTION" == check && "$CHECK_EXPLICIT" == false ]] || fail 'choose one action'; ACTION=prepare ;;
    --authorize-root-key)
      [[ "$ACTION" == check && "$CHECK_EXPLICIT" == false && $# -ge 2 ]] || fail 'choose one action and provide a public key file'
      ACTION=authorize; KEY_FILE=$2; shift ;;
    --harden-access) [[ "$ACTION" == check && "$CHECK_EXPLICIT" == false ]] || fail 'choose one action'; ACTION=harden ;;
    --confirm-root-key-canary) CANARY=true ;;
    --dry-run) DRY_RUN=true ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown option: $1" ;;
  esac
  shift
done

[[ "$ROOT" == / || -d "$ROOT" ]] || fail 'test root must already exist'
[[ "$ROOT" == / || "$DRY_RUN" == true || "${STRATHUB_BOOTSTRAP_TEST_MODE:-}" == mocked ]] || fail 'mutations below an alternate test root require mocked commands'
[[ "$ACTION" != harden || "$CANARY" == true ]] || fail 'hardening requires --confirm-root-key-canary after an independent fresh key-only root login'
[[ "$ACTION" == harden || "$CANARY" == false ]] || fail '--confirm-root-key-canary is only valid with --harden-access'
[[ "$ACTION" != authorize || -r "$KEY_FILE" ]] || fail 'cannot read supplied public key'

check_platform() {
  local os_id= os_version= arch
  if [[ "$ROOT" == / ]]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    os_id=${ID:-}; os_version=${VERSION_ID:-}
    arch=$(dpkg --print-architecture)
  else
    [[ -r "$(path /etc/os-release)" ]] || fail 'missing fixture /etc/os-release'
    # shellcheck disable=SC1090
    . "$(path /etc/os-release)"
    os_id=${ID:-}; os_version=${VERSION_ID:-}; arch=${STRATHUB_BOOTSTRAP_ARCH:-amd64}
  fi
  [[ "$os_id" == ubuntu && ( "$os_version" == 24.04 || "$os_version" == 26.04 ) && "$arch" == amd64 ]] || fail "supported host is Ubuntu 24.04 or 26.04 x86_64 (found ${os_id:-?} ${os_version:-?} ${arch:-?})"
  say "Platform: Ubuntu $os_version x86_64"
}

ensure_safe_dir() {
  local dir=$1 owner=$2 group=$3 mode=$4
  local probe
  probe=$dir
  while [[ "$probe" != / && "$probe" != "$ROOT" ]]; do
    [[ ! -L "$probe" ]] || fail "refusing symlink path component: $probe"
    probe=$(dirname "$probe")
  done
  if [[ -L "$dir" ]]; then fail "refusing symlink path: $dir"; fi
  if [[ -e "$dir" ]]; then
    [[ -d "$dir" ]] || fail "expected directory: $dir"
    [[ "$(stat -c %U "$dir")" == "$owner" && "$(stat -c %G "$dir")" == "$group" ]] || fail "existing directory has unexpected ownership: $dir"
    dir_mode=$(stat -c %a "$dir")
    case "$mode" in
      0700) [[ $((8#$dir_mode & 0077)) -eq 0 ]] || fail "existing private directory is too permissive: $dir" ;;
      0750) [[ $((8#$dir_mode & 0027)) -eq 0 ]] || fail "existing directory is too permissive: $dir" ;;
      *) [[ $((8#$dir_mode & 0022)) -eq 0 ]] || fail "existing directory is group/world writable: $dir" ;;
    esac
    say "Preserving existing directory: $dir"
    return
  fi
  do_run install -d -o "$owner" -g "$group" -m "$mode" "$dir"
}

check_dir() {
  local dir=$1 owner=$2 group=$3 mode=$4 actual
  [[ -d "$dir" && ! -L "$dir" ]] || return 1
  [[ "$(stat -c %U "$dir")" == "$owner" && "$(stat -c %G "$dir")" == "$group" ]] || return 1
  actual=$(stat -c %a "$dir")
  case "$mode" in
    0700) [[ $((8#$actual & 0077)) -eq 0 ]] ;;
    0750) [[ $((8#$actual & 0027)) -eq 0 ]] ;;
    *) [[ $((8#$actual & 0022)) -eq 0 ]] ;;
  esac
}

validate_ssh_effective() {
  local effective=$1 expected
  for expected in 'permitrootlogin prohibit-password' 'pubkeyauthentication yes' 'authenticationmethods publickey' 'passwordauthentication no' 'kbdinteractiveauthentication no'; do
    if [[ "$expected" == 'permitrootlogin prohibit-password' ]] && grep -Fxq 'permitrootlogin without-password' <<<"$effective"; then continue; fi
    grep -Fxq "$expected" <<<"$effective" || return 1
  done
}

validate_ufw_active() {
  local status=$1 inbound
  grep -Eq 'Default: deny \(incoming\)' <<<"$status" || return 1
  inbound=$(grep ' IN ' <<<"$status" || true)
  [[ "$(wc -l <<<"$inbound")" == 2 ]] || return 1
  awk '$1 == "22/tcp" && $2 == "ALLOW" && $3 == "IN" && $4 == "Anywhere" {v4++}
       $1 == "22/tcp" && $2 == "(v6)" && $3 == "ALLOW" && $4 == "IN" && $5 == "Anywhere" && $6 == "(v6)" {v6++}
       END {exit !(v4 == 1 && v6 == 1)}' <<<"$inbound"
}

check_platform
if [[ "$ACTION" == check ]]; then
  missing=0
  for package in python3 ca-certificates curl unattended-upgrades ufw; do
    if dpkg-query -W -f='${Status}' "$package" 2>/dev/null | grep -qx 'install ok installed'; then say "Installed: $package"; else say "Missing: $package"; missing=1; fi
  done
  if dpkg-query -W -f='${Status}' chrony 2>/dev/null | grep -qx 'install ok installed' || systemctl is-active --quiet systemd-timesyncd.service; then say 'Clock synchronization provider is installed/active.'; else say 'Clock synchronization provider is missing.'; missing=1; fi
  for account in strathub-deploy strathub-paper; do
    entry=$(getent passwd "$account" || true)
    IFS=: read -r _ _ uid gid _ home shell <<<"$entry"
    expected_home=/var/lib/strathub-deploy
    [[ "$account" != strathub-paper ]] || expected_home=/var/lib/strathub-paper
    group_entry=$(getent group "$account" || true)
    private_gid=$(cut -d: -f3 <<<"$group_entry")
    memberships=$(id -G "$account" 2>/dev/null || true)
    if [[ "$uid" =~ ^[1-9][0-9]{0,2}$ && "$gid" == "$private_gid" && "$home" == "$expected_home" && "$shell" == /usr/sbin/nologin && "$(passwd -S "$account" 2>/dev/null | awk '{print $2}')" == L && "$memberships" == "$gid" ]]; then say "Locked private account: $account"; else say "Missing or incompatible account: $account"; missing=1; fi
  done
  if check_dir "$(path /opt/strathub/releases)" root root 0755 \
      && check_dir "$(path /opt/strathub)" root root 0755 \
      && check_dir "$(path /opt/strathub/service)" root root 0755 \
      && check_dir "$(path /var/lib/strathub-paper)" strathub-paper strathub-paper 0700 \
      && check_dir "$(path /var/lib/strathub-paper/trials)" strathub-paper strathub-paper 0700 \
      && check_dir "$(path /var/log/strathub-paper)" strathub-paper strathub-paper 0750 \
      && check_dir "$(path /var/lib/strathub-deploy)" strathub-deploy strathub-deploy 0750 \
      && check_dir "$(path /var/lib/strathub-deploy/staging)" strathub-deploy strathub-deploy 0700; then
    say 'Required release, service, trial, log, and staging directories have safe ownership and modes.'
  else say 'One or more required directories are missing or have unsafe ownership/mode.'; missing=1; fi
  if [[ "$ROOT" == / ]] && { systemctl is-active --quiet chrony.service || systemctl is-active --quiet systemd-timesyncd.service; }; then say 'Time synchronization service is active.'; else say 'Time synchronization service is not active.'; missing=1; fi
  if [[ "$ROOT" == / ]] && systemctl is-active --quiet apt-daily-upgrade.timer; then say 'Unattended security updates are active.'; else say 'Unattended security updates are not active.'; missing=1; fi
  if [[ "$ROOT" == / ]]; then
    if command -v sshd >/dev/null && sshd -t >/dev/null 2>&1 && [[ -f /root/.ssh/authorized_keys ]] && validate_ssh_effective "$(sshd -T 2>/dev/null)"; then say 'SSH key-only policy: active.'; else say 'SSH key-only policy: not yet verified (informational).'; fi
    check_status=$(ufw status verbose 2>/dev/null || true)
    if validate_ufw_active "$check_status"; then say 'UFW SSH-only policy: active.'; else say 'UFW SSH-only policy: not yet verified (informational).'; fi
  fi
  if ((missing)); then say 'Read-only check found prerequisites to address; use --prepare for base setup.'; exit 1; fi
  say 'Read-only check complete.'
  exit 0
fi
need_root

if [[ "$ACTION" == prepare ]]; then
  root_entry=$(getent passwd root || true)
  [[ "$(cut -d: -f3 <<<"$root_entry")" == 0 && "$(cut -d: -f4 <<<"$root_entry")" == 0 && "$(cut -d: -f6 <<<"$root_entry")" == /root ]] || fail 'existing root account identity is unexpected; inspect manually'
  packages=(python3 ca-certificates curl unattended-upgrades ufw)
  if ! systemctl is-active --quiet systemd-timesyncd.service && ! systemctl is-active --quiet chrony.service; then packages+=(chrony); fi
  if [[ "$DRY_RUN" == true ]]; then
    do_run apt-get update
    do_run apt-get install -y --no-install-recommends "${packages[@]}"
  else
    apt-get update
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${packages[@]}"
  fi

  for account in strathub-deploy strathub-paper; do
    if getent passwd "$account" >/dev/null; then
      entry=$(getent passwd "$account")
      IFS=: read -r _ _ uid gid _ home shell <<<"$entry"
      expected_home=/var/lib/strathub-deploy
      [[ "$account" != strathub-paper ]] || expected_home=/var/lib/strathub-paper
      group_entry=$(getent group "$account" || true)
      private_gid=$(cut -d: -f3 <<<"$group_entry")
      memberships=$(id -G "$account")
      [[ "$uid" =~ ^[1-9][0-9]{0,2}$ && "$gid" == "$private_gid" && "$gid" != 0 && "$home" == "$expected_home" && "$shell" == /usr/sbin/nologin && "$memberships" == "$gid" ]] || fail "$account exists with unexpected UID, private group, supplementary groups, home, or login shell; inspect manually"
      [[ "$(passwd -S "$account" | awk '{print $2}')" == L ]] || fail "$account is not locked; inspect manually"
      say "Preserving existing locked nologin account: $account"
    else
      home=/var/lib/strathub-deploy
      [[ "$account" != strathub-paper ]] || home=/var/lib/strathub-paper
      do_run useradd --system --home-dir "$home" --no-create-home --shell /usr/sbin/nologin --user-group "$account"
      do_run passwd -l "$account"
    fi
  done

  # New paths get explicit ownership. Existing trees are never recursively
  # chowned or chmodded, preserving recordings and operator data.
  ensure_safe_dir "$(path /opt/strathub)" root root 0755
  ensure_safe_dir "$(path /opt/strathub/releases)" root root 0755
  ensure_safe_dir "$(path /opt/strathub/service)" root root 0755
  ensure_safe_dir "$(path /var/lib/strathub-paper)" strathub-paper strathub-paper 0700
  ensure_safe_dir "$(path /var/lib/strathub-paper/trials)" strathub-paper strathub-paper 0700
  ensure_safe_dir "$(path /var/log/strathub-paper)" strathub-paper strathub-paper 0750
  ensure_safe_dir "$(path /var/lib/strathub-deploy)" strathub-deploy strathub-deploy 0750
  ensure_safe_dir "$(path /var/lib/strathub-deploy/staging)" strathub-deploy strathub-deploy 0700

  if [[ " ${packages[*]} " == *' chrony '* ]]; then do_run systemctl enable --now chrony.service; fi
  do_run systemctl enable --now apt-daily.timer apt-daily-upgrade.timer
  say 'Prepare phase complete.'
  exit 0
fi

if [[ "$ACTION" == authorize ]]; then
  [[ "$(awk 'NF {n++} END {print n+0}' "$KEY_FILE")" == 1 ]] || fail 'provide exactly one non-empty public key line'
  ssh-keygen -l -f "$KEY_FILE" >/dev/null 2>&1 || fail 'ssh-keygen could not validate the supplied public key'
  key_line=$(awk 'NF {print; exit}' "$KEY_FILE")
  [[ "$key_line" =~ ^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521))[[:space:]]+[A-Za-z0-9+/=]+([[:space:]]|$) ]] || fail 'public key must be one supported OpenSSH public key line'
  ssh_dir=$(path /root/.ssh)
  auth=$(path /root/.ssh/authorized_keys)
  [[ ! -L "$ssh_dir" && ! -L "$auth" ]] || fail 'refusing symlink in root SSH key path'
  if [[ ! -d "$ssh_dir" ]]; then do_run install -d -o root -g root -m 0700 "$ssh_dir"; fi
  if [[ -d "$ssh_dir" ]]; then
    [[ "$(stat -c %U "$ssh_dir")" == root && $((8#$(stat -c %a "$ssh_dir") & 0022)) -eq 0 ]] || fail 'root SSH directory ownership or permissions are unsafe'
  fi
  if [[ -e "$auth" ]]; then [[ -f "$auth" ]] || fail 'root authorized_keys is not a regular file'; fi
  if [[ -f "$auth" ]]; then
    [[ "$(stat -c %U "$auth")" == root && $((8#$(stat -c %a "$auth") & 0022)) -eq 0 ]] || fail 'root authorized_keys ownership or permissions are unsafe'
  fi
  if [[ -f "$auth" ]] && grep -Fqx -- "$key_line" "$auth"; then
    say 'Supplied root public key already exists; no change.'
  elif [[ "$DRY_RUN" == true ]]; then
    say "Would append supplied public key to $auth"
  else
    [[ -e "$auth" ]] || install -o root -g root -m 0600 /dev/null "$auth"
    if [[ -s "$auth" ]] && [[ "$(tail -c 1 "$auth" | od -An -t x1 | tr -d ' \n')" != 0a ]]; then printf '\n' >>"$auth"; fi
    printf '%s\n' "$key_line" >> "$auth"
    say "Added supplied public key to $auth"
  fi
  exit 0
fi

if [[ "$ACTION" == harden ]]; then
  [[ -f "$(path /root/.ssh/authorized_keys)" ]] || fail 'root authorized_keys is missing; authorize and verify the key first'
  [[ -x "$(command -v sshd || true)" ]] || fail 'sshd is required'
  sshd -t || fail 'current sshd configuration is invalid'
  ss -H -ltn '( sport = :22 )' | grep -q . || fail 'cannot verify an active TCP port 22 listener'
  firewall_status=$(ufw status 2>/dev/null) || fail 'could not inspect UFW state'
  if grep -qx 'Status: active' <<<"$firewall_status"; then firewall_active=true
  elif grep -qx 'Status: inactive' <<<"$firewall_status"; then firewall_active=false
  else fail 'UFW returned an unknown state; refusing firewall changes'; fi
  dropin=$(path /etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf)
  [[ ! -L "$dropin" ]] || fail 'refusing symlink at managed sshd drop-in'
  if systemctl is-active --quiet firewalld.service || systemctl is-active --quiet nftables.service || systemctl is-active --quiet iptables.service; then fail 'another firewall service is active; refusing to change firewall policy'; fi
  [[ "$(awk -F= '/^[[:space:]]*IPV6=/ {gsub(/["[:space:]]/,"",$2); print $2; exit}' "$(path /etc/default/ufw)" 2>/dev/null || true)" == yes ]] || fail 'UFW IPv6 support must already be enabled; refusing a single-family firewall'
  if [[ "$firewall_active" == true ]]; then
    firewall_status=$(ufw status verbose 2>/dev/null) || fail 'could not inspect active UFW rules'
    validate_ufw_active "$firewall_status" || fail 'active UFW is not exactly default-deny with verified TCP/22 allows for IPv4 and IPv6; refusing to alter it'
  else
    for rules_file in "$(path /etc/ufw/user.rules)" "$(path /etc/ufw/user6.rules)"; do
      if [[ -f "$rules_file" ]] && grep -q '^### tuple ###' "$rules_file"; then fail 'inactive UFW has saved user rules; refusing to replace or layer over them'; fi
    done
    saved_rules=$(ufw show added 2>/dev/null) || fail 'could not inspect saved UFW rules'
    if grep -q '^ufw ' <<<"$saved_rules"; then fail 'inactive UFW has saved user rules; refusing to replace or layer over them'; fi
    for family in iptables ip6tables; do
      rules=$($family -S INPUT 2>/dev/null) || fail "could not inspect $family input rules"
      grep -qx -- '-P INPUT ACCEPT' <<<"$rules" || fail "$family input policy is not plain accept; refusing to change existing rules"
      if grep -q '^-A INPUT ' <<<"$rules"; then fail "$family has pre-existing input rules; refusing to replace or layer over them"; fi
    done
  fi

  [[ "$DRY_RUN" == true ]] && { say 'Would install SSH key-only policy, validate effective settings, reload sshd, and configure UFW if inactive.'; exit 0; }
  ssh_dir=$(path /etc/ssh/sshd_config.d)
  [[ -d "$ssh_dir" ]] || fail 'sshd drop-in directory does not exist'
  if [[ -e "$dropin" ]]; then
    expected=$(printf '%s\n' 'PermitRootLogin prohibit-password' 'PubkeyAuthentication yes' 'AuthenticationMethods publickey' 'PasswordAuthentication no' 'KbdInteractiveAuthentication no')
    [[ "$(cat "$dropin")" == "$expected" ]] || fail 'managed drop-in exists with different content; inspect it manually'
    effective=$(sshd -T) || fail 'could not inspect effective sshd settings'
    validate_ssh_effective "$effective" || fail 'effective sshd policy does not enforce key-only root access'
    say 'Managed SSH policy is already installed and valid.'
    if [[ "$firewall_active" == true ]]; then say 'Existing UFW policy already meets the managed inbound requirements.'; exit 0; fi
  fi
  tmp=$(mktemp "${dropin}.XXXXXX")
  created_dropin=false
  cleanup() {
    rm -f "$tmp"
    if [[ "$created_dropin" == true ]]; then
      rm -f "$dropin"
      sshd -t >/dev/null 2>&1 && systemctl reload ssh.service >/dev/null 2>&1 || true
    fi
  }
  trap cleanup EXIT
  cat >"$tmp" <<'EOF'
PermitRootLogin prohibit-password
PubkeyAuthentication yes
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
EOF
  chown root:root "$tmp"; chmod 0644 "$tmp"
  if [[ ! -e "$dropin" ]]; then install -m 0644 -o root -g root "$tmp" "$dropin"; created_dropin=true; fi
  if ! sshd -t; then fail 'sshd rejected managed policy; managed drop-in will be removed'
  fi
  effective=$(sshd -T) || fail 'could not inspect effective sshd settings'
  validate_ssh_effective "$effective" || fail 'effective sshd policy does not enforce key-only root access'
  systemctl reload ssh.service || fail 'sshd reload failed; managed drop-in will be removed'
  if [[ "$firewall_active" == false ]]; then
    ufw default deny incoming
    ufw allow 22/tcp comment 'StratHub SSH administration'
    ufw --force enable
    firewall_status=$(ufw status verbose 2>/dev/null) || fail 'could not verify UFW after enabling it'
    grep -qx 'Status: active' <<<"$firewall_status" && validate_ufw_active "$firewall_status" || fail 'UFW is not exactly default-deny with verified TCP/22 allows for IPv4 and IPv6'
  fi
  created_dropin=false
  trap - EXIT
  rm -f "$tmp"
  say 'SSH key-only policy reloaded; inbound firewall is default deny with TCP/22 allowed.'
fi
