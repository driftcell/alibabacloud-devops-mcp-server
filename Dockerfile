# syntax=docker/dockerfile:1

FROM rust:1.100.1-slim-trixie AS builder
WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential \
    && rm -rf /var/lib/apt/lists/*

COPY . .

# NOTE: Railway requires cache mount IDs to include its service ID. Cache mounts
# are omitted here to keep this Dockerfile portable across different builders.
RUN cargo build --release --locked \
    && cp target/release/yunxiao-mcp-server /app/yunxiao-mcp-server

FROM debian:trixie-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/yunxiao-mcp-server /usr/local/bin/yunxiao-mcp-server
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/yunxiao-mcp-server"]
