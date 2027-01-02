# A small Linux computer with systemd, logind and polkit, one ordinary user and a stand-in for Claude Code.
FROM debian:trixie-slim
RUN apt-get update \
  && apt-get install -y --no-install-recommends curl dbus dbus-user-session libpam-systemd polkitd procps systemd util-linux \
  && rm -rf /var/lib/apt/lists/* \
  && systemctl mask getty.target console-getty.service systemd-udevd.service systemd-networkd-wait-online.service \
  && mkdir -p /var/log/journal \
  && useradd --create-home --uid 1000 --shell /bin/sh alex \
  && mkdir /home/alex/code \
  && chown alex:alex /home/alex/code \
  && printf '#!/bin/sh\necho "{\\"loggedIn\\": true}"\n' > /usr/local/bin/claude \
  && chmod 755 /usr/local/bin/claude
STOPSIGNAL SIGRTMIN+3
CMD ["/lib/systemd/systemd"]
