# Multi-stage image for the SLOP web app + Remote MCP (Streamable HTTP) server.
# Build from the repository root:
#   docker build -f app/Dockerfile -t slop-app .

FROM rust:1.94-bookworm AS rust-builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY cli ./cli
RUN cargo build --release -p slop

FROM node:24-bookworm-slim AS runtime
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates gcc libc6-dev git \
  && rm -rf /var/lib/apt/lists/*

WORKDIR /app
RUN corepack enable && corepack prepare pnpm@12.29.0 --activate

COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY app/package.json ./app/package.json
RUN pnpm install --frozen-lockfile --ignore-scripts

COPY --from=rust-builder /src/target/release/slop /usr/local/bin/slop
COPY slop.toml ./
COPY quint ./quint
COPY firmware ./firmware
COPY plugins ./plugins
COPY app ./app

RUN mkdir -p /app/out && chown -R node:node /app
USER node

ENV HOST=0.0.0.0 \
    PORT=5173 \
    SLOP_BIN=/usr/local/bin/slop

EXPOSE 5173

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD node -e "fetch('http://127.0.0.1:' + (process.env.PORT || 5173) + '/healthz').then(r => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))"

CMD ["node", "app/server/main.mjs"]
