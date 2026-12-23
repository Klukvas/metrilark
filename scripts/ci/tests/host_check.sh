#!/usr/bin/env bash
# Inside a Debian 12 container (infra_host_test.py, METRILARK_HOST_CHECK=1):
# nft -c (with the node's included rules), sshd -t of the SSH drop-in and
# systemd-analyze verify of the units and drop-ins of every rendered node
# under /r. The actor and host binaries are stand-ins: verify only needs an
# executable. Also (4-09 H1): apply.sh's refusal of the test gate files, the
# operator node key step, and the AuthorizedKeysFile line sshd reports.
# shellcheck disable=SC1090,SC1091 # the rendered apply.sh is sourced, named at run time
set -e
apt-get update -qq >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends nftables systemd python3-minimal openssh-server openssh-client tang >/dev/null 2>&1
for b in metrilark-journal-readback metrilark-seed-sink metrilark-host; do install -D -m 0755 /dev/null /usr/local/lib/metrilark/bin/$b; done
rc=0
mkdir -p /run/sshd

# apply.sh is sourced, not run (it only calls main when executed). Each case
# is its own subshell: die() exits it.
gate_case() { # $1 apply.sh, rest: what to create under /etc/metrilark first
  local script=$1; shift
  rm -rf /etc/metrilark && mkdir -p /etc/metrilark
  for f in "$@"; do case $f in link:*) ln -s /nonexistent "/etc/metrilark/${f#link:}" ;; *) : >"/etc/metrilark/$f" ;; esac; done
  ( source "$script"; test_gate_absent ) >/dev/null 2>&1
}
gate_checks() {
  local script=$1
  gate_case "$script" || { echo "gate: refused a node with no gate file"; rc=1; }
  for f in node-environment recovery.json recovery-compare.json link:node-environment link:recovery.json; do
    if gate_case "$script" "$f"; then echo "gate: $f was accepted by apply.sh"; rc=1; fi
  done
  rm -rf /etc/metrilark
}
key_checks() { # $1 rendered node directory
  local node=$1 blob copy=/tmp/node-copy
  rm -rf "$copy" /root/.ssh /etc/ssh/metrilark && cp -r "$node" "$copy"
  ssh-keygen -q -t ed25519 -N "" -f /tmp/node-key
  # The rendered file carries PENDING-6-01: nothing is installed, a stale key goes.
  mkdir -p /etc/ssh/metrilark && : >/etc/ssh/metrilark/authorized_keys.root
  ( source "$copy/host/apply.sh"; node_step_key ) >/dev/null || { echo "key: PENDING failed"; rc=1; }
  [ ! -e /etc/ssh/metrilark/authorized_keys.root ] || { echo "key: a stale key file stayed"; rc=1; }
  sed -i "s|PENDING-6-01|$(cut -d' ' -f1,2 /tmp/node-key.pub)|" "$copy/host/etc/ssh/metrilark/authorized_keys.root"
  blob=$(cut -d' ' -f2 /tmp/node-key.pub)
  ( source "$copy/host/apply.sh"; node_step_key ) >/dev/null || { echo "key: a good key was refused"; rc=1; }
  [ "$(stat -c '%U:%G %a' /etc/ssh/metrilark/authorized_keys.root)" = "root:root 644" ] || { echo "key: wrong owner or mode"; rc=1; }
  [ "$(stat -c '%U:%G %a' /etc/ssh/metrilark)" = "root:root 755" ] || { echo "key: wrong directory owner or mode"; rc=1; }
  # The same key in root's own file, bare or with options and a comment: refused,
  # and the key installed before is gone (a failed validation closes the channel).
  mkdir -p /root/.ssh
  for held in "ssh-ed25519 $blob" "command=\"/bin/true\",no-pty ssh-ed25519 $blob operator@laptop" "# note" ; do
    # A good key is in force first, so a refusal shows whether it is removed.
    : >/root/.ssh/authorized_keys
    ( source "$copy/host/apply.sh"; node_step_key ) >/dev/null || { echo "key: a good key was refused"; rc=1; }
    printf '%s\n' "$held" >/root/.ssh/authorized_keys
    ( source "$copy/host/apply.sh"; node_step_key ) >/dev/null 2>&1 && accepted=1 || accepted=0
    case $held in "#"*) [ "$accepted" = 1 ] || { echo "key: refused a root file without the key"; rc=1; } ;;
      *) [ "$accepted" = 0 ] || { echo "key: accepted a key that root's own file also holds"; rc=1; }
         [ ! -e /etc/ssh/metrilark/authorized_keys.root ] || { echo "key: a refused key left the old key file in force"; rc=1; } ;;
    esac
  done
  rm -rf /root/.ssh
  # Another key type, a comment, or a second line: refused, nothing installed.
  ssh-keygen -q -t ecdsa -N "" -f /tmp/node-ecdsa
  cp "$copy/host/etc/ssh/metrilark/authorized_keys.root" /tmp/node-line
  for bad in "$(sed "s|ssh-ed25519 $blob|$(cut -d' ' -f1,2 /tmp/node-ecdsa.pub)|" /tmp/node-line)" \
             "$(sed "s|\$| operator|" /tmp/node-line)" "$(cat /tmp/node-line) x"; do
    printf '%s\n' "$bad" >"$copy/host/etc/ssh/metrilark/authorized_keys.root"
    ( source "$copy/host/apply.sh"; node_step_key ) >/dev/null 2>&1 && { echo "key: accepted a line that is not one ed25519 key"; rc=1; }
    [ ! -e /etc/ssh/metrilark/authorized_keys.root ] || { echo "key: a refused line left a key file"; rc=1; }
  done
  cp /tmp/node-line "$copy/host/etc/ssh/metrilark/authorized_keys.root"
  echo "ssh-ed25519 $blob" >>"$copy/host/etc/ssh/metrilark/authorized_keys.root"
  if ( source "$copy/host/apply.sh"; node_step_key ) >/dev/null 2>&1; then echo "key: accepted a two-line file"; rc=1; fi
  rm -rf /etc/ssh/metrilark /tmp/node-key /tmp/node-key.pub /tmp/node-ecdsa /tmp/node-ecdsa.pub /tmp/node-line "$copy"
}

for e in staging production; do for n in main secondary; do
  gate_checks /r/$e/$n/host/apply.sh
  key_checks /r/$e/$n
  sshd -T -f /dev/stdin <<<"Include /r/$e/$n/host/etc/ssh/sshd_config.d/10-metrilark.conf" | grep -q '^authorizedkeysfile /etc/ssh/metrilark/authorized_keys\.%u ' \
    || { echo "$e/$n: sshd does not report the AuthorizedKeysFile line"; rc=1; }
  # The node's own input rules, where nftables.conf includes them.
  rm -rf /etc/nftables.d && mkdir -p /etc/nftables.d
  if [ -d /r/$e/$n/host/etc/nftables.d ]; then cp /r/$e/$n/host/etc/nftables.d/* /etc/nftables.d/; fi
  nft -c -f /r/$e/$n/host/etc/nftables.conf || rc=1
  sshd -t -f /dev/stdin <<<"Include /r/$e/$n/host/etc/ssh/sshd_config.d/10-metrilark.conf" || rc=1
  mkdir -p /tmp/u/$e-$n && find /r/$e/$n/host/etc/systemd/system -maxdepth 1 -type f -exec cp {} /tmp/u/$e-$n/ \;
  # Drop-ins of packaged units (Tang's socket) go where systemd reads them.
  rm -rf /etc/systemd/system/tangd.socket.d
  dropins=()
  for d in "/r/$e/$n/host/etc/systemd/system"/*.d; do
    [ -d "$d" ] || continue
    cp -r "$d" /etc/systemd/system/ && dropins+=("$(basename "$d" .d)")
  done
  out=$(SYSTEMD_LOG_LEVEL=notice systemd-analyze verify --man=no /tmp/u/$e-$n/* "${dropins[@]}" 2>&1) || rc=1
  [ -z "$out" ] || { echo "$e/$n: $out"; rc=1; }
  echo "checked $e/$n"
done; done
# The single-host profile (stage 6), when the harness rendered it to /r/single/single: its gate checks,
# the single ruleset (nft -c, and only 22/80/443 through apply.sh's own check) and the units it keeps.
single_checks() {
  local node=/r/single/single host=/r/single/single/host
  gate_checks "$host/apply.sh"
  ( source "$host/apply.sh"; single_firewall_check "$host/etc/nftables-single.conf" ) >/dev/null 2>&1 \
    || { echo "single: the single ruleset admits more than 22/80/443"; rc=1; }
  sed 's/tcp dport 22 accept/tcp dport 22 accept\n\t\ttcp dport 5432 accept/' "$host/etc/nftables-single.conf" >/tmp/single-bad.nft
  ( source "$host/apply.sh"; single_firewall_check /tmp/single-bad.nft ) >/dev/null 2>&1 \
    && { echo "single: a ruleset opening 5432 was accepted"; rc=1; }
  rm -rf /etc/nftables.d && mkdir -p /etc/nftables.d
  nft -c -f "$host/etc/nftables-single.conf" || rc=1
  mkdir -p /tmp/u/single && find "$host/etc/systemd/system" -maxdepth 1 -type f \
    ! -name 'metrilark-status-page.*' ! -name 'metrilark-tang-check.*' -exec cp {} /tmp/u/single/ \;
  out=$(SYSTEMD_LOG_LEVEL=notice systemd-analyze verify --man=no /tmp/u/single/* 2>&1) || rc=1
  [ -z "$out" ] || { echo "single: $out"; rc=1; }
  echo "checked single ($node)"
}
if [ -d /r/single/single ]; then single_checks; fi
exit $rc
