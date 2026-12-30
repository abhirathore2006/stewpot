# Stewpot as a service, with the web app. See docs/deploy.md.
#   docker compose -f docker/compose.yaml up --build -d
FROM rust:1-trixie@sha256:6b610a3d7898d4531aee71ec90b7ac072f128c323e5719af8ff8a97fd1fbe663 AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
    cargo build --release --locked -p stewpot-cli && cp target/release/stewpot /stewpot

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
# git and curl are for the agents; bubblewrap is their sandbox; tini reaps what they leave behind.
RUN apt-get update \
 && apt-get install -y --no-install-recommends bubblewrap ca-certificates curl git tini \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 1000 --home-dir /data --no-create-home --shell /bin/bash stewpot \
 && install -d -o stewpot -g stewpot -m 0700 /data \
 && install -d -o stewpot -g stewpot /work
COPY --from=build /stewpot /usr/local/bin/stewpot
# Sessions belong to a user name. Refuse to run agents' commands without a sandbox.
ENV HOME=/data USER=stewpot STEWPOT_REQUIRE_SANDBOX=1
USER stewpot
WORKDIR /work
VOLUME ["/data", "/work"]
EXPOSE 7343
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --start-interval=1s CMD ["curl", "-fsS", "-o", "/dev/null", "http://127.0.0.1:7340/readyz"]
ENTRYPOINT ["tini", "--", "stewpot"]
CMD ["service", "--health", "127.0.0.1:7340", "--web", "0.0.0.0:7343", "--web-behind-proxy", "--web-url", "http://127.0.0.1:7343"]
