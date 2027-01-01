# Rust with what the tests need. The repository is mounted at /app.
FROM rust:1.101.0-slim-bookworm AS blackbox
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates gcc git libc6-dev openssl procps && rm -rf /var/lib/apt/lists/*
COPY rust-toolchain.toml /tmp/toolchain/
RUN cd /tmp/toolchain && rustup toolchain install && rm -rf /tmp/toolchain
RUN useradd --create-home --uid 1000 tester \
  && mkdir -p /app/target /usr/local/cargo/registry \
  && chown -R tester /app /usr/local/cargo/registry
USER tester
WORKDIR /app

# The agent tests drive a real Claude Code.
FROM blackbox AS agents
USER root
RUN apt-get update && apt-get install -y --no-install-recommends curl && rm -rf /var/lib/apt/lists/*
USER tester
RUN curl -fsSL https://claude.ai/install.sh | bash
ENV PATH=/home/tester/.local/bin:$PATH
