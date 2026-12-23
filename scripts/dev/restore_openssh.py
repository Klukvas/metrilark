"""Opt-in OpenSSH fixture for the isolated restore runner.

Build the local test image once (the build needs Debian package access):
docker build --pull=false -t metrilark-restore-ssh:bookworm - < scripts/dev/restore_openssh.Dockerfile
python3 -I scripts/dev/restore_hours_host.py --selected --openssh

Loopback SSH covers the source check, four replay phases, archive pin,
hourly collection and independent recheck after the first operator exits.
Use --ordered instead of --selected to stop and restart the server during
step 15 and require a new verified report before release.
The actual drill has no external network. The image contains no test keys.
"""
import subprocess

IMAGE = "metrilark-restore-ssh:bookworm"

# Force every authenticated request through the normal unprivileged test
# relay. The original command is one argument, never evaluated by a shell.
PREPARE = r"""
for iface in /sys/class/net/*; do
    test "$iface" = /sys/class/net/lo || test "$(( $(cat "$iface/flags") & 1 ))" = 0
done
test "$(id -u restore-check)" = 22006
umask 077
dir=/usr/local/bin/preflight-keys
mkdir -m 0700 "$dir"
cd "$dir"
for name in host operator; do
    ssh-keygen -q -t ed25519 -N '' -C fixture -f "$name"
done
cat >relay <<'RELAY'
#!/bin/sh
cd /usr/local/bin/restore-operator && exec /usr/bin/setpriv --reuid=22006 --regid=22006 --clear-groups --no-new-privs ./relay "$SSH_ORIGINAL_COMMAND"
RELAY
chmod 0700 relay
printf 'restrict,command="/usr/local/bin/preflight-keys/relay" %s\n' "$(cat operator.pub)" > authorized_keys
cat >sshd_config <<'CONFIG'
ListenAddress 127.0.0.1
Port 22
LogLevel ERROR
HostKey /usr/local/bin/preflight-keys/host
PidFile /usr/local/bin/preflight-keys/server.pid
AuthorizedKeysFile /usr/local/bin/preflight-keys/authorized_keys
AllowUsers root
UsePAM yes
PermitRootLogin forced-commands-only
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitTTY no
DisableForwarding yes
PermitUserRC no
PrintLastLog no
PrintMotd no
ForceCommand /usr/local/bin/preflight-keys/relay
CONFIG
/usr/sbin/sshd -t -f "$dir/sshd_config"
"""


def prepare(docker: list[str], runner: str) -> None:
    network = subprocess.check_output(
        [*docker, "inspect", "--format", "{{.HostConfig.NetworkMode}}", runner], text=True,
    ).strip()
    if network != "none":
        raise RuntimeError("OpenSSH fixture requires network isolation")
    subprocess.run([*docker, "exec", runner, "bash", "-euC", "-c", PREPARE],
                   check=True, timeout=15)
