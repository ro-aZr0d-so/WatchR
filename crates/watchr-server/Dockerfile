# Build from the repository root:
#   docker build -f crates/watchr-server/Dockerfile -t watchr-server .
FROM rust:1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p watchr-server \
    && cp target/release/watchr-server /usr/local/bin/watchr-server

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN useradd --system --uid 10001 --home-dir /data watchr \
    && mkdir -p /data && chown watchr /data
COPY --from=build /usr/local/bin/watchr-server /usr/local/bin/watchr-server
USER watchr
ENV WATCHR_BIND=0.0.0.0:8080 \
    WATCHR_DATABASE_PATH=/data/watchr-server.db \
    RUST_LOG=info,sqlx=warn
VOLUME /data
EXPOSE 8080
CMD ["watchr-server"]
