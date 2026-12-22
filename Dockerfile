FROM rust:1-slim-trixie AS build
RUN rustup target add wasm32-unknown-unknown
ADD --checksum=sha256:26fca8a9952e46cd7d8b8b9a2e2c1786c090fc14b8e10b6678ab4d0f9f1a385f https://github.com/trunk-rs/trunk/releases/download/v0.22.2/trunk-x86_64-unknown-linux-gnu.tar.gz /tmp/trunk.tar.gz
RUN tar -xzf /tmp/trunk.tar.gz -C /usr/local/bin
WORKDIR /spectre
COPY . .
RUN cargo build --release --locked -p backend
RUN cd crates/frontend && trunk build --release --locked

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /spectre
COPY --from=build /spectre/target/release/backend /usr/local/bin/spectre
COPY --from=build /spectre/crates/frontend/dist crates/frontend/dist
USER nobody
ENV WEB_ADDRESS=0.0.0.0:3400
EXPOSE 3400
CMD ["spectre"]
