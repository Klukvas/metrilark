FROM rust:1.99.1-slim-bookworm@sha256:f2c004e3d2d8b547e8cf7ffbc29205385f4e71d23e53e4e383065db5e9f822cd
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends openssh-client openssh-server \
    && rm -f /etc/ssh/ssh_host_* && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 22006 --no-create-home --shell /usr/sbin/nologin restore-check \
    && mkdir -p /run/sshd && command -v setpriv
# The read-only runner has no writable system login banner.
RUN sed -i '/pam_motd\.so.*motd=\/run\/motd.dynamic/s/$/ noupdate/' /etc/pam.d/sshd
