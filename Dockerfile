# syntax=docker/dockerfile:1

# Bases figées par empreinte : changer ensemble l'étiquette et l'empreinte. La version de Rust est
# celle qu'emploie le dépôt.
ARG RUST_IMAGE=rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819
ARG DEBIAN_IMAGE=debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
ARG NODE_IMAGE=node:22.23.5-alpine3.24@sha256:1314fb30ec37592d5845e5a160d522c0e680972aa534549940b8d73bde88481a

# Les interfaces web : des fichiers statiques, construits sur la machine qui construit.
FROM --platform=$BUILDPLATFORM ${NODE_IMAGE} AS web
RUN npm i -g pnpm@12.25.1
WORKDIR /src
# Les types de l'API sont tirés de sa description.
COPY docs/openapi.json docs/
COPY web web
WORKDIR /src/web
RUN --mount=type=cache,id=arcmail-pnpm-store,target=/root/.local/share/pnpm/store \
    pnpm install --frozen-lockfile \
 && pnpm build

FROM ${RUST_IMAGE} AS build
# Nombre de compilations simultanées, pour une machine partagée.
ARG CARGO_JOBS=default
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY .cargo .cargo
COPY crates crates
# Les dépendances téléchargées et compilées restent dans les caches du constructeur. Le `touch` est
# nécessaire : une source plus ancienne que le dernier passage (date d'un `git archive`) serait
# tenue pour déjà compilée.
RUN --mount=type=cache,id=arcmail-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=arcmail-cargo-target,target=/target,sharing=locked \
    find crates -type f -exec touch {} + \
 && CARGO_TARGET_DIR=/target cargo build --release --locked --jobs "$CARGO_JOBS" -p arcmail-cli \
 && cp /target/release/arcmail /usr/local/bin/arcmail

FROM ${DEBIAN_IMAGE}
# Certificats du système : connexions IMAPS et horodatage. Les listes et archives d'apt restent
# dans des montages temporaires : elles n'entrent pas dans l'image.
# hadolint ignore=DL3008
RUN --mount=type=tmpfs,target=/var/lib/apt/lists \
    --mount=type=tmpfs,target=/var/cache/apt \
    apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends ca-certificates \
 && groupadd --system --gid 10001 arcmail \
 && useradd --system --uid 10001 --gid 10001 --no-create-home --home-dir /nonexistent \
      --shell /usr/sbin/nologin arcmail \
 && install -d -o arcmail -g arcmail -m 0700 /data /backups
COPY --from=build /usr/local/bin/arcmail /usr/local/bin/arcmail
COPY --from=web /src/web/apps/mail/dist /usr/share/arcmail/web/mail
COPY --from=web /src/web/apps/admin/dist /usr/share/arcmail/web/admin
# HOME : la session de `arcmail login` dans le conteneur ne doit pas finir dans les données.
ENV ARCMAIL_DATA_DIR=/data ARCMAIL_LISTEN=0.0.0.0 HOME=/tmp
# Sans ce plafond, la glibc ouvre une réserve de mémoire par fil et ne la rend pas : le pic d'une
# synchronisation double presque, à débit égal.
ENV MALLOC_ARENA_MAX=2
USER 10001:10001
VOLUME /data
# 8484 : consultation ; 8485 : administration.
EXPOSE 8484 8485
HEALTHCHECK --interval=30s --timeout=5s --start-period=120s --start-interval=1s \
  CMD ["bash", "-c", "for p in ${ARCMAIL_PORT:-8484} ${ARCMAIL_ADMIN_PORT:-8485}; do exec 3<>/dev/tcp/127.0.0.1/$p && printf 'GET /readyz HTTP/1.1\\r\\nHost: localhost\\r\\nConnection: close\\r\\n\\r\\n' >&3 && head -n1 <&3 | grep -q ' 200 ' || exit 1; done"]
# `serve` traite SIGTERM : requêtes en cours (30 s au plus), puis fermeture du moteur.
ENTRYPOINT ["arcmail"]
CMD ["serve"]
