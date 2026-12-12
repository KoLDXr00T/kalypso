# kalypso-server: KALYPSO's core with its UI served to a browser, for running KALYPSO in a
# container. Run it with compose.yml, which gives it a Docker engine for agent sandboxes.

# The UI.
FROM docker.io/library/node:24-slim AS ui
WORKDIR /src
COPY package.json package-lock.json ./
RUN npm ci
COPY index.html tsconfig.json vite.config.ts ./
COPY src ./src
RUN npm run build

# The server. The crate is also the desktop app, so building it needs WebKit's headers;
# the kalypso-server binary itself links only libc and D-Bus.
FROM docker.io/library/rust:1-trixie AS server
RUN apt-get update \
    && apt-get install -y --no-install-recommends libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev libdbus-1-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY runner ./runner
COPY src-tauri ./src-tauri
COPY --from=ui /src/dist ./dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/src-tauri/target \
    cd src-tauri \
    && cargo build --release --locked --bin kalypso-server \
    && cp target/release/kalypso-server /usr/local/bin/

FROM docker.io/library/debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libdbus-1-3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=server /usr/local/bin/kalypso-server /usr/local/bin/
COPY --from=ui /src/dist /usr/share/kalypso/web
# Not root. The data folder and its socket folder belong to this user, so a new volume
# mounted there starts out owned by it too.
RUN groupadd --system --gid 10001 kalypso \
    && useradd --system --uid 10001 --gid 10001 --home-dir /var/lib/kalypso --shell /usr/sbin/nologin kalypso \
    && install -d -o kalypso -g kalypso -m 0700 /var/lib/kalypso \
    && install -d -o kalypso -g kalypso -m 0755 /var/lib/kalypso/run
USER kalypso
# All addresses inside the container, so a published port reaches it. Which addresses can
# reach that port is decided where it is published: compose.yml publishes it on this machine only.
ENV KALYPSO_DATA_DIR=/var/lib/kalypso \
    KALYPSO_WEB_DIR=/usr/share/kalypso/web \
    KALYPSO_LISTEN=0.0.0.0:8420
VOLUME /var/lib/kalypso
EXPOSE 8420
ENTRYPOINT ["kalypso-server"]
