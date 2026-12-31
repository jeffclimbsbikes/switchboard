# A small Linux computer with systemd, where `door setup` makes real accounts and a real service.
FROM debian:trixie-slim
RUN apt-get update \
  && apt-get install -y --no-install-recommends curl passwd procps sudo systemd util-linux \
  && rm -rf /var/lib/apt/lists/* \
  && systemctl mask systemd-logind.service getty.target console-getty.service systemd-udevd.service \
     systemd-networkd-wait-online.service
STOPSIGNAL SIGRTMIN+3
CMD ["/lib/systemd/systemd"]
