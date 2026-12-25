#!/usr/bin/env bash
#
# Build Hburn as an AppImage.
#
#   packaging/linux/build-appimage.sh [--skip-build]
#
# Produces dist/Hburn-<version>-x86_64.AppImage.
#
# Requires appimagetool on PATH:
#   https://github.com/AppImage/appimagetool/releases
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${HERE}/../.." && pwd)"
DIST="${ROOT}/dist"
APPDIR="${ROOT}/target/appimage/Hburn.AppDir"

if ! command -v appimagetool >/dev/null 2>&1; then
    echo "error: appimagetool is not on PATH." >&2
    echo "  https://github.com/AppImage/appimagetool/releases" >&2
    exit 1
fi

# Read the version from the workspace rather than repeating it here, so the
# filename cannot drift from what the binary reports.
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "${ROOT}/Cargo.toml" | head -1)"
ARCH="$(uname -m)"

if [[ "${1:-}" != "--skip-build" ]]; then
    echo "==> building hburn ${VERSION} (release)"
    cargo build --release -p hburn-app --manifest-path "${ROOT}/Cargo.toml"
fi

BIN="${ROOT}/target/release/hburn"
[[ -x "${BIN}" ]] || { echo "error: ${BIN} not found; drop --skip-build" >&2; exit 1; }

echo "==> staging AppDir"
rm -rf "${APPDIR}"
mkdir -p "${APPDIR}/usr/bin" \
         "${APPDIR}/usr/share/applications" \
         "${APPDIR}/usr/share/mime/packages" \
         "${APPDIR}/usr/share/metainfo" \
         "${APPDIR}/usr/share/icons/hicolor/256x256/apps"

install -m755 "${BIN}" "${APPDIR}/usr/bin/hburn"
# Strip: the release profile keeps symbols, which is ~10MB of AppImage for
# backtraces that a released build is not going to be debugged from anyway.
strip "${APPDIR}/usr/bin/hburn" 2>/dev/null || true

install -m755 "${HERE}/AppRun"           "${APPDIR}/AppRun"
install -m644 "${HERE}/hburn.desktop"    "${APPDIR}/usr/share/applications/hburn.desktop"
install -m644 "${HERE}/hburn.xml"        "${APPDIR}/usr/share/mime/packages/hburn.xml"
install -m644 "${HERE}/hburn.appdata.xml" "${APPDIR}/usr/share/metainfo/hburn.appdata.xml"

# appimagetool wants the desktop file and icon at the AppDir root as well.
cp "${APPDIR}/usr/share/applications/hburn.desktop" "${APPDIR}/hburn.desktop"
install -m644 "${ROOT}/icons/hburn.png" \
    "${APPDIR}/usr/share/icons/hicolor/256x256/apps/hburn.png"
cp "${APPDIR}/usr/share/icons/hicolor/256x256/apps/hburn.png" "${APPDIR}/hburn.png"
# Some desktops look for .DirIcon instead of reading the desktop file.
cp "${APPDIR}/hburn.png" "${APPDIR}/.DirIcon"

echo "==> packing"
mkdir -p "${DIST}"
OUT="${DIST}/Hburn-${VERSION}-${ARCH}.AppImage"
rm -f "${OUT}"
# No FUSE in most CI containers, and appimagetool only needs it to *run* an
# AppImage, not to build one.
ARCH="${ARCH}" appimagetool --no-appstream "${APPDIR}" "${OUT}"

chmod +x "${OUT}"
echo "==> ${OUT}"
ls -lh "${OUT}"
