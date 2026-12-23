#!/bin/bash
# Sur la machine de build, après `dev/vm` (qui envoie le code) :
#   lab.sh up      démarre arcmail-dovecot (127.0.0.1:21430 et 21993)
#   lab.sh watch   tue et relance le conteneur quand le test d'arrêt brutal le demande
#   lab.sh down    l'arrête et efface les mails
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# Vu par le conteneur de test comme /target/arcmail-lab.
dir=$(readlink -f "$here/../../../../..")/target/arcmail-lab
name=arcmail-dovecot
case "${1:-}" in
  up)
    mkdir -p "$dir"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 \
      -subj /CN=localhost -addext subjectAltName=DNS:localhost \
      -addext basicConstraints=critical,CA:FALSE \
      -keyout "$dir/key.pem" -out "$dir/cert.pem" 2>/dev/null
    chmod 644 "$dir/key.pem" "$dir/cert.pem"
    cp "$here/dovecot.conf" "$dir/dovecot.conf"
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker run -d --name "$name" --memory 1g \
      -p 127.0.0.1:21430:143 -p 127.0.0.1:21993:993 \
      -v "$dir/dovecot.conf:/etc/dovecot/dovecot.conf:ro" -v "$dir:/etc/dovecot/arcmail:ro" \
      -v arcmail-dovecot-mail:/srv/vmail dovecot/dovecot:latest >/dev/null
    for _ in $(seq 30); do
      docker exec "$name" doveadm service status >/dev/null 2>&1 && exit 0
      sleep 1
    done
    docker logs "$name"; exit 1 ;;
  watch)
    rm -f "$dir/kill-request" "$dir/kill-done"
    for _ in $(seq 9000); do
      if [ -f "$dir/kill-request" ]; then
        docker kill "$name" >/dev/null
        rm -f "$dir/kill-request"
        sleep 1
        docker start "$name" >/dev/null
        echo "conteneur tué puis relancé"
        touch "$dir/kill-done"
        exit 0
      fi
      sleep 0.2
    done
    echo "aucune demande" >&2; exit 1 ;;
  down)
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker volume rm arcmail-dovecot-mail >/dev/null 2>&1 || true ;;
  *) echo "usage : lab.sh up|watch|down" >&2; exit 2 ;;
esac
