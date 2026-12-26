#!/usr/bin/env bash
#
# Build Hburn as an AppImage.
#
#   packaging/linux/build-appimage.sh [--skip-build] [--runtime-from FILE]
#
# Produces dist/Hburn-<version>-x86_64.AppImage.
#
# Requires appimagetool on PATH:
#   https://github.com/AppImage/appimagetool/releases
#
# Without it, --runtime-from takes the runtime out of an AppImage already on
# hand, such as the previous release, and packs with mksquashfs. An AppImage is
# only that runtime with a squashfs image behind it.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${HERE}/../.." && pwd)"
DIST="${ROOT}/dist"
APPDIR="${ROOT}/target/appimage/Hburn.AppDir"

SKIP_BUILD=
RUNTIME_FROM=
while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-build) SKIP_BUILD=1 ;;
        --runtime-from)
            RUNTIME_FROM="${2:?--runtime-from needs an AppImage}"
            shift
            ;;
        *) echo "error: unknown option $1" >&2; exit 1 ;;
    esac
    shift
done

if [[ -n "${RUNTIME_FROM}" ]]; then
    # "AI" and a 2 at byte 8 mark a type 2 AppImage.
    if [[ "$(od -An -tx1 -j8 -N3 "${RUNTIME_FROM}" | tr -d ' ')" != "414902" ]]; then
        echo "error: ${RUNTIME_FROM} is not a type 2 AppImage." >&2
        exit 1
    fi
    if ! command -v mksquashfs >/dev/null 2>&1; then
        echo "error: mksquashfs is not on PATH (package squashfs-tools)." >&2
        exit 1
    fi
elif ! command -v appimagetool >/dev/null 2>&1; then
    echo "error: appimagetool is not on PATH, and no --runtime-from was given." >&2
    echo "  https://github.com/AppImage/appimagetool/releases" >&2
    exit 1
fi

# Read the version from the workspace rather than repeating it here, so the
# filename cannot drift from what the binary reports.
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "${ROOT}/Cargo.toml" | head -1)"
ARCH="$(uname -m)"

if [[ -z "${SKIP_BUILD}" ]]; then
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
if [[ -n "${RUNTIME_FROM}" ]]; then
    # The runtime is an ELF file ending at its section header table, and the
    # squashfs image starts right after: e_shoff + e_shentsize * e_shnum.
    shoff="$(od -An -tu8 -j40 -N8 "${RUNTIME_FROM}" | tr -d ' ')"
    read -r shentsize shnum < <(od -An -tu2 -j58 -N4 "${RUNTIME_FROM}")
    SQUASHFS="${ROOT}/target/appimage/hburn.squashfs"
    mksquashfs "${APPDIR}" "${SQUASHFS}" \
        -noappend -root-owned -comp zstd -b 128K -quiet -no-progress
    head -c "$((shoff + shentsize * shnum))" "${RUNTIME_FROM}" > "${OUT}"
    cat "${SQUASHFS}" >> "${OUT}"
else
    # No FUSE in most CI containers, and appimagetool only needs it to *run* an
    # AppImage, not to build one.
    ARCH="${ARCH}" appimagetool --no-appstream "${APPDIR}" "${OUT}"
fi

chmod +x "${OUT}"
echo "==> ${OUT}"
ls -lh "${OUT}"
