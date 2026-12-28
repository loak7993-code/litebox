# syntax=docker/dockerfile:1
FROM rust:1.82-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN useradd --system --create-home --home-dir /data --shell /usr/sbin/nologin litebox \
    && mkdir -p /data \
    && chown litebox:litebox /data
COPY --from=build /src/target/release/litebox /usr/local/bin/litebox
USER litebox
ENV LITEBOX_HOME=/data
WORKDIR /data
EXPOSE 7830
ENTRYPOINT ["litebox"]
CMD ["serve", "--addr", "0.0.0.0:7830"]
