# The image CD builds and deploys: the server (src/server) and the client.
FROM oven/bun:1.4.4 AS client-builder

WORKDIR /app

COPY package.json bun.lock ./
COPY tsconfig.json tsconfig.node.json ./
COPY vite.config.ts eslint.config.js ./
COPY src src
COPY scripts scripts
# Read by the tests, which check it against the variables the server reads.
COPY .env.example ./

# The client is TypeScript: its checks, then its build.
RUN bun install --frozen-lockfile
RUN bun run lint
RUN bun run typecheck
RUN bun run test
RUN bun run build-client

FROM rust:1.97.0-slim-trixie AS server-builder

WORKDIR /app

# rust-toolchain.toml names the image's Rust version, and adds Clippy to it.
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY src/server src/server
# The benchmark's price history, which the server's calculations build in.
COPY src/client/public/static-data/voo_price_history.csv src/client/public/static-data/voo_price_history.csv

# The checks CI runs on the server, but for the conformance suite, which
# needs a database. Tested in release, which builds the dependencies once.
RUN cargo clippy --locked --all-targets -- -D warnings
RUN cargo test --locked --release
RUN cargo build --locked --release --bin budget-server --bin budget-healthcheck

# The Debian release the server is built on.
FROM debian:trixie-slim

# The root certificates Plaid, SimpleFin and the other upstreams are checked against.
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates \
  && rm -rf /var/lib/apt/lists/*

# The unprivileged user the server runs as.
RUN useradd --uid 1000 --user-group --no-create-home --shell /usr/sbin/nologin budget

WORKDIR /app

# The server serves the client from ../client beside its own directory.
COPY --from=client-builder /app/build/client ./build/client
COPY --from=server-builder /app/target/release/budget-server /app/target/release/budget-healthcheck ./build/server/

USER budget

HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 \
  CMD ["/app/build/server/budget-healthcheck"]

CMD ["/app/build/server/budget-server"]
