#!/usr/bin/env bash
# E2E local/CI : serveur Minecraft vanilla 1.21.1 (flat, offline) + bot pendant N secondes.
# Critères de succès :
#   - le bot se connecte et entre dans le monde ("dans le monde"),
#   - aucun fichier crash-*.log (aucun panic),
#   - metrics.json contient une section "panics" (sauvegarde périodique OK).
#
# Usage : scripts/e2e.sh [duree_s] [level-type] [seed]   (défaut : 60 flat)
#   scripts/e2e.sh 60 flat          -> monde flat (rapide, spawn dégagé)
#   scripts/e2e.sh 90 default 42    -> monde normal seed fixe (arbres, minerais)
# Variables : JAVA (binaire java), si absent -> "java" du PATH.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRATE="$ROOT/librebot-rs"
DUREE="${1:-60}"
LEVEL="${2:-flat}"
SEED="${3:-}"
PORT=25599
JAVA_BIN="${JAVA:-java}"
WORK="$(mktemp -d /tmp/librebot-e2e.XXXXXX)"
BOT_OUT="$WORK/bot.log"
SERVER_OUT="$WORK/server.log"

cleanup() {
  [ -n "${SERVER_PID:-}" ] && kill "$SERVER_PID" 2>/dev/null || true
  wait "${SERVER_PID:-0}" 2>/dev/null || true
}
trap cleanup EXIT

echo "[e2e] workspace: $WORK"

# --- 1. server.jar 1.21.1 : cache local (plusieurs dossiers) ou téléchargement Mojang ---
SERVER_JAR="$WORK/server.jar"
CACHE=""
for d in mc-server-flat mc-server-1211 mc-server; do
  [ -f "$ROOT/$d/server.jar" ] && CACHE="$ROOT/$d/server.jar" && break
done
if [ -n "$CACHE" ]; then
  cp "$CACHE" "$SERVER_JAR"
  echo "[e2e] server.jar repris du cache local $CACHE"
else
  echo "[e2e] téléchargement du server.jar 1.21.1 (manifest Mojang)…"
  # fetch avec retry (3 tentatives, backoff) : le réseau Mojang peut être flaky en CI
  fetch() { # fetch <url> <dest> <tentatives>
    local url="$1" dest="$2" tries="${3:-3}" n=1
    until curl -fsSL --retry 3 --connect-timeout 15 "$url" -o "$dest"; do
      n=$((n + 1))
      [ "$n" -gt "$tries" ] && { echo "[e2e] ÉCHEC téléchargement $url"; return 1; }
      echo "[e2e] retry $n/$tries pour $url…"
      sleep $((n * 5))
    done
  }
  MANIFEST="$WORK/manifest.json"
  fetch "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json" "$MANIFEST" 5
  # extrait l'url de la version 1.21.1 (python3 si dispo, sinon grep/sed)
  if command -v python3 >/dev/null 2>&1; then
    VERSION_URL=$(python3 - "$MANIFEST" << 'PYEOF'
import json, sys
m = json.load(open(sys.argv[1]))
print(next(x for x in m["versions"] if x["id"] == "1.21.1")["url"])
PYEOF
)
  else
    VERSION_URL=$(grep -o '"id": *"1.21.1"[^}]*"url": *"[^"]*"' "$MANIFEST" | grep -o 'https\?://[^"]*' | head -1)
  fi
  [ -n "$VERSION_URL" ] || { echo "[e2e] ÉCHEC: url 1.21.1 introuvable dans le manifest"; exit 1; }
  fetch "$VERSION_URL" "$WORK/version.json" 5
  if command -v python3 >/dev/null 2>&1; then
    SERVER_URL=$(python3 - "$WORK/version.json" << 'PYEOF'
import json, sys
print(json.load(open(sys.argv[1]))["downloads"]["server"]["url"])
PYEOF
)
  else
    SERVER_URL=$(grep -o '"server": *{[^}]*"url": *"[^"]*"' "$WORK/version.json" | grep -o 'https\?://[^"]*' | head -1)
  fi
  [ -n "$SERVER_URL" ] || { echo "[e2e] ÉCHEC: url server.jar introuvable"; exit 1; }
  fetch "$SERVER_URL" "$SERVER_JAR" 5
fi

# --- 2. config serveur : flat, offline, port dédié ---
cd "$WORK"
echo "eula=true" > eula.txt
cat > server.properties << EOF
server-port=$PORT
online-mode=false
level-type=minecraft\\:$LEVEL
spawn-protection=0
max-players=2
motd=librebot-e2e
view-distance=8
simulation-distance=8
enable-command-block=false
EOF
if [ -n "$SEED" ]; then
  echo "level-seed=$SEED" >> server.properties
fi
echo "[e2e] monde: level-type=$LEVEL seed=${SEED:-auto}"

echo "[e2e] démarrage du serveur (port $PORT)…"
"$JAVA_BIN" -Xmx1G -jar server.jar nogui > "$SERVER_OUT" 2>&1 &
SERVER_PID=$!

# attendre que le port réponde (max 240 s : génération d'un monde normal lente)
echo -n "[e2e] attente du port $PORT "
for _ in $(seq 1 240); do
  if (echo > "/dev/tcp/127.0.0.1/$PORT") 2>/dev/null; then
    echo " OK"
    break
  fi
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo " ÉCHEC (serveur mort)"; tail -20 "$SERVER_OUT"; exit 1
  fi
  echo -n "."
  sleep 1
done
(echo > "/dev/tcp/127.0.0.1/$PORT") 2>/dev/null || { echo "[e2e] port jamais ouvert"; tail -20 "$SERVER_OUT"; exit 1; }

# --- 3. build du bot ---
echo "[e2e] build du bot…"
(cd "$CRATE" && cargo build --quiet)

# --- 4. run du bot pendant $DUREE s ---
echo "[e2e] bot pendant ${DUREE}s…"
cd "$WORK"   # metrics.json / logs / crash-*.log partent d'ici
set +e
timeout "${DUREE}s" "$CRATE/target/debug/librebot" --host 127.0.0.1 --port "$PORT" --username LibreBot > "$BOT_OUT" 2>&1
CODE=$?
set -e
echo "[e2e] bot terminé (code $CODE — 124 = timeout attendu)"

# --- 5. assertions ---
echo "[e2e] assertions…"
grep -q "dans le monde" "$BOT_OUT" || { echo "[e2e] ÉCHEC : le bot n'est pas entré dans le monde"; tail -30 "$BOT_OUT"; exit 1; }
echo "[e2e] OK : connexion + entrée dans le monde"
if ls crash-*.log >/dev/null 2>&1; then
  echo "[e2e] ÉCHEC : fichiers crash présents :"; ls crash-*.log; exit 1
fi
echo "[e2e] OK : aucun panic (pas de crash-*.log)"
grep -q "panics" metrics.json || { echo "[e2e] ÉCHEC : pas de métriques dans metrics.json"; cat metrics.json; exit 1; }
echo "[e2e] OK : métriques persistées :"
grep '"panics"' metrics.json
grep -q '"panics": 0' metrics.json || { echo "[e2e] ÉCHEC : panics > 0"; exit 1; }
echo "[e2e] SUCCÈS"
