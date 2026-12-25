# syntax=docker/dockerfile:1

# Bases figées par empreinte, écrites dans les FROM pour que Dependabot les suive. La version de Rust est
# celle qu'emploie le dépôt.

# Les interfaces web : des fichiers statiques, construits sur la machine qui construit.
FROM --platform=$BUILDPLATFORM node:26.15.1-alpine3.24@sha256:dd6f241b9c59c6b93629e3b597f4581a834bce342b9834a68cd6cb264abe113f AS web
RUN npm i -g pnpm@12.25.1
WORKDIR /src
# Les types de l'API sont tirés de sa description.
COPY docs/openapi.json docs/
COPY web web
WORKDIR /src/web
RUN --mount=type=cache,id=arcmail-pnpm-store,target=/root/.local/share/pnpm/store \
    pnpm install --frozen-lockfile \
 && pnpm build \
 && node licences.mjs /licences

FROM rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819 AS build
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
 && cp /target/release/arcmail /usr/local/bin/arcmail \
 && cargo tree --locked -p arcmail-cli -e normal --prefix none -f '{p}' | awk '/^[^ ]+ v/ { sub("v", "", $2); print $1 "-" $2 }' \
    | sort -u | while read -r crate; do \
        for text in /usr/local/cargo/registry/src/*/"$crate"/[LlCcNn][IiOo][CcPpTt]*; do \
          [ -f "$text" ] && install -D -m 0644 "$text" "/licences/$crate/${text##*/}"; \
        done; done; true

# Ce que l'image finale reçoit en plus du programme. Les dossiers des volumes portent leurs droits.
FROM build AS rootfs
RUN install -d -m 0700 /rootfs/data /rootfs/backups \
 && install -d /libs && cp -L /lib/x86_64-linux-gnu/libgcc_s.so.1 /libs/

# Ni shell, ni gestionnaire de paquets, ni bibliothèque TLS : la glibc, les certificats, les fuseaux
# horaires et Arcmail. Qui entrerait par une faille n'aurait aucun outil sous la main.
FROM gcr.io/distroless/base-nossl-debian13:nonroot@sha256:a6d287ece9070d33e24682f426e24c95f3ee30ca5a5ffc0826d6be87aba0441b
COPY --from=rootfs /libs/ /usr/lib/x86_64-linux-gnu/
COPY --from=build /usr/local/bin/arcmail /usr/local/bin/arcmail
COPY --from=web /src/web/apps/mail/dist /usr/share/arcmail/web/mail
COPY --from=web /src/web/apps/admin/dist /usr/share/arcmail/web/admin
# Les licences de ce que l'image contient, la nôtre comprise.
COPY LICENSE /usr/share/doc/arcmail/
COPY --from=build /licences /usr/share/doc/arcmail/crates
COPY --from=web /licences /usr/share/doc/arcmail/web
COPY --from=rootfs --chown=10001:10001 /rootfs/ /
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
  CMD ["arcmail", "health"]
# `serve` traite SIGTERM : requêtes en cours (30 s au plus), puis fermeture du moteur.
ENTRYPOINT ["arcmail"]
CMD ["serve"]
