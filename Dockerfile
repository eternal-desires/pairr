# ---- build ----
FROM rust:1-slim-trixie AS build
WORKDIR /src
# The libraries first, with an empty program. Docker keeps this step until Cargo.toml changes, so
# updates only build Pairr itself.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
 && cargo build --release \
 && rm -r src
COPY src ./src
COPY web ./web
RUN touch src/main.rs src/lib.rs && cargo build --release

# ---- runtime ----
FROM debian:trixie-slim
LABEL org.opencontainers.image.title="Pairr" \
      org.opencontainers.image.description="Movies and shows from Radarr and Sonarr in one place" \
      org.opencontainers.image.source="https://github.com/eternal-desires/pairr"
COPY --from=build /src/target/release/pairr /usr/local/bin/pairr
ENV PAIRR_DATA=/data
VOLUME ["/data"]
EXPOSE 5056
# Pairr stops cleanly on an interrupt. As the first process in a container it wouldn't notice SIGTERM.
STOPSIGNAL SIGINT
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["pairr", "healthcheck"]
ENTRYPOINT ["pairr"]
