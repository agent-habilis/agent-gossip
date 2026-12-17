FROM oven/bun:alpine
WORKDIR /app
COPY . .
# build-webapp.ts reads the crate version from ../../crates, outside this
# context; the named `crates` context supplies it at the same relative path.
COPY --from=crates agent-gossip/Cargo.toml /crates/agent-gossip/Cargo.toml
# web/out is the document root and is gitignored, so the image has to build its
# own — and .dockerignore keeps a stale local one from being copied over it.
RUN bun install --frozen-lockfile && bun run build
# 3000 is the site, behind the tunnel. 9090 is /metrics: documentation only,
# nothing publishes it on the host, and Alloy scrapes it over the Docker bridge.
EXPOSE 3000
EXPOSE 9090
CMD ["bun", "web/server.ts"]
