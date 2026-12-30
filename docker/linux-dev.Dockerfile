# Linux development and test image: Rust, Bubblewrap, and the tools the tests use.
#   scripts/linux-test.sh            # run the Rust workspace tests in it
FROM rust:1-bookworm@sha256:2c873f08f668851095c2df73442a1a3097ba696d5a3ad46b05b52b69cf6b2e19
RUN apt-get update \
 && apt-get install -y --no-install-recommends bubblewrap curl python3 python3-venv ca-certificates git \
 && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy
# Tests run as an unprivileged user, like real users; bwrap needs user namespaces, not root.
RUN useradd -m -u 1000 dev && mkdir -p /home/dev/target /home/dev/cargo-home && chown -R dev:dev /home/dev
USER dev
ENV CARGO_HOME=/home/dev/cargo-home CARGO_TARGET_DIR=/home/dev/target
WORKDIR /src
