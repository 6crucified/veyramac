#!/usr/bin/env bash
# Builds chiaki-ng's C library (PlayStation Remote Play protocol, pairing and
# session only; no GUI/CLI/decoder) natively for arm64 and installs headers and
# static libraries into ThirdParty/chiaki/.
#
# No Homebrew needed: every native dependency is built from source for arm64
# (json-c, miniupnpc, Mbed TLS via chiaki's own FetchContent options; libevent
# from its release tarball). Python is used only to provide protoc and the
# nanopb generator inside a private venv.
#
# Pin matches upstream Veyra (THIRD_PARTY_NOTICES.md): chiaki-ng
# 0e16950165f06e5c3291537c2eeba6e852be7120. chiaki-ng is AGPL-3.0-only with an
# OpenSSL linking exception; see licenses/ and ThirdParty/chiaki/COPYING.
#
# Once ThirdParty/chiaki/lib/libchiaki.a exists, Package.swift compiles the
# Remote Play session backend (PIXEL_HAS_CHIAKI).
set -euo pipefail

PIN=0e16950165f06e5c3291537c2eeba6e852be7120
LIBEVENT_VER=2.1.12-stable
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$ROOT/.build-chiaki"
DEPS="$WORK/deps"
PREFIX="$ROOT/ThirdParty/chiaki"
JOBS="$(sysctl -n hw.ncpu)"
export MACOSX_DEPLOYMENT_TARGET=14.0
COMMON=(-DCMAKE_BUILD_TYPE=Release -DCMAKE_OSX_ARCHITECTURES=arm64
        -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 -DCMAKE_POLICY_VERSION_MINIMUM=3.5)

mkdir -p "$WORK/bin" "$DEPS"

echo "==> Python venv (protoc + nanopb generator)"
[ -x "$WORK/venv/bin/python" ] || /usr/bin/python3 -m venv "$WORK/venv"
"$WORK/venv/bin/pip" install -q --upgrade pip
# cmake from PyPI is a native arm64 build; a Rosetta (x86_64) cmake cannot drive
# the arm64-only Command Line Tools (xcrun fails to load).
"$WORK/venv/bin/pip" install -q "protobuf>=4,<6" "grpcio-tools>=1.60,<1.70" "cmake>=3.28,<4"
cat > "$WORK/bin/protoc" <<EOF
#!/bin/sh
exec "$WORK/venv/bin/python" -m grpc_tools.protoc "\$@"
EOF
chmod +x "$WORK/bin/protoc"
CMAKE_BIN="$("$WORK/venv/bin/python" -c 'import cmake; print(cmake.CMAKE_BIN_DIR)')"
export PATH="$WORK/bin:$CMAKE_BIN:$PATH"
file "$CMAKE_BIN/cmake" | grep -q arm64 || { echo "need arm64 cmake, got: $(file "$CMAKE_BIN/cmake")" >&2; exit 1; }
# Never let pkg-config see a foreign-arch (e.g. Rosetta Homebrew) library.
export PKG_CONFIG_LIBDIR="$DEPS/lib/pkgconfig"
export PKG_CONFIG_PATH="$DEPS/lib/pkgconfig"

if [ ! -f "$DEPS/lib/libevent.a" ]; then
  echo "==> libevent $LIBEVENT_VER (arm64, static)"
  cd "$WORK"
  [ -f "libevent-$LIBEVENT_VER.tar.gz" ] || curl -fsSLO "https://github.com/libevent/libevent/releases/download/release-$LIBEVENT_VER/libevent-$LIBEVENT_VER.tar.gz"
  rm -rf "libevent-$LIBEVENT_VER"; tar xzf "libevent-$LIBEVENT_VER.tar.gz"
  cmake -S "libevent-$LIBEVENT_VER" -B libevent-build "${COMMON[@]}" \
    -DCMAKE_INSTALL_PREFIX="$DEPS" -DEVENT__LIBRARY_TYPE=STATIC \
    -DEVENT__DISABLE_OPENSSL=ON -DEVENT__DISABLE_MBEDTLS=ON -DEVENT__DISABLE_TESTS=ON \
    -DEVENT__DISABLE_SAMPLES=ON -DEVENT__DISABLE_BENCHMARK=ON -DEVENT__DISABLE_REGRESS=ON >/dev/null
  cmake --build libevent-build -j"$JOBS" --target install >/dev/null
fi

if [ ! -d "$WORK/src/.git" ]; then
  echo "==> Cloning chiaki-ng"
  git clone --filter=blob:none https://github.com/streetpea/chiaki-ng.git "$WORK/src"
fi
cd "$WORK/src"
git checkout -q "$PIN"
git submodule update --init --depth 1 third-party/nanopb third-party/jerasure third-party/gf-complete third-party/curl

echo "==> Configure chiaki-ng @ $PIN"
# chiaki's lib/CMakeLists.txt calls pkg_search_module(LIBEVENT) whenever a
# pkg-config is on PATH, and that call fails to configure with CMake 3.31.
# Hide pkg-config (Homebrew's pkgconf on GitHub runners) so libevent is found
# through CMAKE_PREFIX_PATH, as on a machine without pkg-config.
NO_PKGCONFIG_PATH="$(printf '%s' "$PATH" | tr ':' '\n' | while read -r d; do [ -x "$d/pkg-config" ] || printf '%s\n' "$d"; done | paste -sd: -)"
PATH="$NO_PKGCONFIG_PATH" cmake -S . -B "$WORK/build" "${COMMON[@]}" \
  -DCMAKE_PREFIX_PATH="$DEPS" \
  -DCMAKE_IGNORE_PREFIX_PATH="/opt/homebrew;/usr/local" \
  -DPYTHON_EXECUTABLE="$WORK/venv/bin/python" \
  -DCHIAKI_ENABLE_TESTS=OFF -DCHIAKI_ENABLE_CLI=OFF -DCHIAKI_ENABLE_GUI=OFF \
  -DCHIAKI_ENABLE_BOREALIS=OFF -DCHIAKI_ENABLE_STEAM_SHORTCUT=OFF \
  -DCHIAKI_ENABLE_FFMPEG_DECODER=OFF -DCHIAKI_ENABLE_PI_DECODER=OFF \
  -DCHIAKI_ENABLE_SETSU=OFF -DCHIAKI_ENABLE_STEAMDECK_NATIVE=OFF \
  -DCHIAKI_ENABLE_SPEEX=OFF -DCHIAKI_LIB_ENABLE_OPUS=OFF \
  -DCHIAKI_USE_SYSTEM_JERASURE=OFF -DCHIAKI_USE_SYSTEM_NANOPB=OFF -DCHIAKI_USE_SYSTEM_CURL=OFF \
  -DCHIAKI_LIB_ENABLE_MBEDTLS=ON -DCHIAKI_LIB_MBEDTLS_EXTERNAL_PROJECT=ON -DMBEDTLS_FATAL_WARNINGS=OFF \
  -DCHIAKI_LIB_JSONC_EXTERNAL_PROJECT=ON -DCHIAKI_LIB_MINIUPNPC_EXTERNAL_PROJECT=ON \
  -DCURL_ENABLE_SSL=OFF -DCURL_USE_LIBPSL=OFF -DUSE_LIBIDN2=OFF -DCURL_ZLIB=OFF \
  -DCURL_BROTLI=OFF -DCURL_ZSTD=OFF -DUSE_NGHTTP2=OFF -DCURL_USE_LIBSSH2=OFF

echo "==> Build"
cmake --build "$WORK/build" --target chiaki-lib -j"$JOBS"

echo "==> Install into $PREFIX"
rm -rf "$PREFIX"; mkdir -p "$PREFIX/include" "$PREFIX/lib"
cp -R lib/include/chiaki "$PREFIX/include/"
# chiaki's public headers include Mbed TLS headers (ChiakiECDH embeds its
# contexts). Ship the exact version chiaki was built against so a different
# system copy (e.g. Homebrew 3.x) can never change struct sizes.
cp -R "$WORK/build/_deps/mbedtls-src/include/mbedtls" "$WORK/build/_deps/mbedtls-src/include/psa" "$PREFIX/include/"
find "$WORK/build" -name '*.a' -exec cp {} "$PREFIX/lib/" \;
cp "$DEPS/lib/libevent.a" "$PREFIX/lib/"   # libevent.a already contains libevent_core
[ -f "$PREFIX/lib/libchiaki.a" ] || { echo "libchiaki.a not produced" >&2; ls "$PREFIX/lib"; exit 1; }
cp COPYING "$PREFIX/COPYING" 2>/dev/null || cp LICENSE* "$PREFIX/" 2>/dev/null || true
echo "$PIN" > "$PREFIX/PIN"
# Struct layouts in chiaki's public headers depend on its compile definitions
# (e.g. CHIAKI_LIB_ENABLE_MBEDTLS changes ChiakiSession). Package.swift applies
# these to the bridge so both sides agree on every offset.
sed -n 's/^C_DEFINES = //p' "$WORK/build/lib/CMakeFiles/chiaki-lib.dir/flags.make" | tr ' ' '\n' | grep '^-D' > "$PREFIX/DEFINES"
echo "==> Done:"; ls -1 "$PREFIX/lib"; lipo -info "$PREFIX/lib/libchiaki.a"
