# syntax=docker/dockerfile:1

# NOTE: "rust-starter" is the template's placeholder binary name.
# Once the project name is finalized, replace every occurrence of "rust-starter"
# in this Dockerfile with the new binary name, then remove this note.

FROM rust:1-slim-trixie AS builder
WORKDIR /app

COPY . .

RUN --mount=type=cache,target=/app/target/ \
    --mount=type=cache,target=/var/cache/cargo \
    CARGO_HOME=/var/cache/cargo cargo build --release \
    && cp target/release/rust-starter /app/rust-starter

FROM debian:trixie-slim AS runtime
COPY --from=builder /app/rust-starter /usr/local/bin/rust-starter
ENTRYPOINT ["/usr/local/bin/rust-starter"]
