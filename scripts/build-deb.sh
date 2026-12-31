#!/usr/bin/env bash
set -Eeuo pipefail

WORK=""
on_exit() {
    status=$?
    if [[ -n "${WORK:-}" && -d "$WORK" ]]; then
        rm -rf "$WORK"
    fi
    if (( status != 0 )); then
        echo >&2
        echo "ERRO: build interrompido (código $status)." >&2
        echo "Revise a mensagem acima; nenhum .deb foi confirmado como gerado." >&2
        if [[ -t 0 ]]; then
            read -r -p "Pressione Enter para fechar... " _ || true
        fi
    fi
}
trap on_exit EXIT

PROJECT_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$PROJECT_ROOT"

VERSION="27.6.0"
PACKAGE="debian-channel-switcher"
ARCH="$(dpkg --print-architecture)"
BUILD_DEPS=(build-essential cargo rustc rustfmt pkg-config libgtk-4-dev libadwaita-1-dev dpkg-dev curl)

missing=()
for cmd in cargo rustc rustfmt pkg-config dpkg-deb; do
    command -v "$cmd" >/dev/null 2>&1 || missing+=("$cmd")
done
for pkg in build-essential dpkg-dev rustfmt libgtk-4-dev libadwaita-1-dev curl; do
    dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null | grep -q 'install ok installed' || missing+=("$pkg")
done

if ((${#missing[@]})); then
    echo "Dependências de compilação ausentes: ${missing[*]}"
    read -r -p "Instalar dependências com APT? [s/N] " answer
    case "$answer" in
        s|S|sim|SIM)
            sudo apt-get update
            sudo apt-get install --no-install-recommends "${BUILD_DEPS[@]}"
            ;;
        *)
            echo "Build cancelado. Instale as dependências e execute novamente." >&2
            exit 2
            ;;
    esac
fi

for f in Cargo.toml src/main.rs src/backend.rs data/org.rigobr.DebianChannelSwitcher.desktop \
         data/org.rigobr.DebianChannelSwitcher.policy data/org.rigobr.DebianChannelSwitcher.svg; do
    [[ -f "$f" ]] || { echo "Arquivo obrigatório ausente: $f" >&2; exit 1; }
done

if [[ ! -f Cargo.lock ]]; then
    echo "==> Cargo.lock ausente; gerando o arquivo inicial com as dependências atuais"
    cargo generate-lockfile
fi
[[ -s Cargo.lock ]] || { echo "ERRO: Cargo.lock não foi gerado." >&2; exit 1; }
# Reuse compiled dependencies across extracted source versions. This avoids
# rebuilding GTK/libadwaita Rust crates for every release ZIP.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/debian-channel-switcher/cargo-target}"
mkdir -p "$CARGO_TARGET_DIR"
echo "==> Cache Cargo: $CARGO_TARGET_DIR"
echo "==> Verificando formatação Rust"
cargo fmt --all -- --check
echo "==> Executando testes de regressão de todos os targets"
cargo test --locked --all-targets
echo "==> Compilando ${PACKAGE} ${VERSION} (${ARCH})"
cargo build --release --locked

GUI="$CARGO_TARGET_DIR/release/debian-channel-switcher"
BACKEND="$CARGO_TARGET_DIR/release/dcs-backend"
[[ -x "$GUI" ]] || { echo "Executável gráfico não foi gerado." >&2; exit 1; }
[[ -x "$BACKEND" ]] || { echo "Backend não foi gerado." >&2; exit 1; }

# Always put the final .deb in the user's ~/Downloads directory.
# Cargo's target/ folder stays inside the extracted project and stores build artifacts only.
DOWNLOAD_DIR="$HOME/Downloads"
mkdir -p "$DOWNLOAD_DIR"
DOWNLOAD_DIR="$(cd -- "$DOWNLOAD_DIR" && pwd -P)"
[[ -d "$DOWNLOAD_DIR" && -w "$DOWNLOAD_DIR" ]] || {
    echo "Pasta Downloads não existe ou não permite gravação: $DOWNLOAD_DIR" >&2
    exit 1
}

WORK="$(mktemp -d)"
ROOT="$WORK/pkg"
mkdir -p "$ROOT/DEBIAN" \
    "$ROOT/usr/bin" \
    "$ROOT/usr/lib/debian-channel-switcher" \
    "$ROOT/usr/share/applications" \
    "$ROOT/usr/share/icons/hicolor/scalable/apps" \
    "$ROOT/usr/share/polkit-1/actions"

install -m 0755 "$GUI" "$ROOT/usr/bin/$PACKAGE"
install -m 0755 "$BACKEND" "$ROOT/usr/lib/debian-channel-switcher/dcs-backend"
install -m 0644 data/org.rigobr.DebianChannelSwitcher.desktop "$ROOT/usr/share/applications/"
install -m 0644 data/org.rigobr.DebianChannelSwitcher.svg "$ROOT/usr/share/icons/hicolor/scalable/apps/debian-channel-switcher.svg"
install -m 0644 data/org.rigobr.DebianChannelSwitcher.policy "$ROOT/usr/share/polkit-1/actions/"

# GTK4 and libadwaita are the direct GUI runtime dependencies.
# Their Debian packages pull their own transitive shared-library dependencies.
SHLIBS="libgtk-4-1, libadwaita-1-0, curl, gpgv, debian-archive-keyring"

cat > "$ROOT/DEBIAN/control" <<EOF
Package: $PACKAGE
Version: $VERSION
Section: admin
Priority: optional
Architecture: $ARCH
Maintainer: Rigo <rigo@localhost>
Depends: ${SHLIBS}, polkitd, pkexec, apt
Description: Manage Debian APT channels and mirrors
 GTK4/libadwaita utility to inspect and switch Debian Testing/Sid channels,
 discover signed mirrors, and preserve third-party repository sources.
EOF

chmod 0755 "$ROOT/DEBIAN"
OUTPUT="$DOWNLOAD_DIR/${PACKAGE}_${VERSION}_${ARCH}.deb"
TMP_OUTPUT="$OUTPUT.tmp"
rm -f "$TMP_OUTPUT"
dpkg-deb --root-owner-group --build "$ROOT" "$TMP_OUTPUT"
dpkg-deb --info "$TMP_OUTPUT" >/dev/null
mv -f "$TMP_OUTPUT" "$OUTPUT"
[[ -s "$OUTPUT" ]] || { echo "ERRO: pacote não foi criado em $OUTPUT" >&2; exit 1; }

echo
echo "PACOTE DEBIAN GERADO COM SUCESSO:"
echo "$OUTPUT"
echo "Abra esta pasta no gerenciador de arquivos: $DOWNLOAD_DIR"
echo "Arquitetura: $ARCH"
echo "Tamanho: $(du -h "$OUTPUT" | cut -f1)"
echo
echo "Instalação:"
echo "sudo apt install \"$OUTPUT\""
