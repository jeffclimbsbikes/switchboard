# A machine of the test network: an ordinary small Linux with two people and the door's account.
FROM debian:trixie-slim AS machine
RUN apt-get update \
  && apt-get install -y --no-install-recommends avahi-daemon ca-certificates curl gawk libnss-mdns openssl procps socat sqlite3 \
  && rm -rf /var/lib/apt/lists/*
# Otherwise every `.local` lookup first asks Docker's name server for a zone `local`, and waits 8 s for nothing.
RUN echo .local >/etc/mdns.allow && sed -i 's/^hosts:.*/hosts: files mdns4 dns/' /etc/nsswitch.conf
RUN useradd -m -s /bin/bash alex && useradd -m -s /bin/bash sam \
  && useradd -m -s /usr/sbin/nologin switchboard-door \
  && for u in alex sam; do install -d -o "$u" -g "$u" -m 0711 "/run/switchboard/$u"; done \
  && install -d -o switchboard-door -g switchboard-door /etc/switchboard
ENV PATH=/sb:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin
CMD ["sleep", "infinity"]

# Drives the machines through the Docker socket.
FROM machine AS runner
COPY --from=docker:cli /usr/local/bin/docker /usr/local/bin/docker

# Only for the opt-in scenario with a real model.
FROM machine AS model
RUN curl -fsSL https://claude.ai/install.sh | bash && cp -L /root/.local/bin/claude /usr/local/bin/claude
