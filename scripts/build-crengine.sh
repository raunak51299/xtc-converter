set -euo pipefail
cd "$(dirname "$0")/.."
cmake -S third_party/crengine-ng -B build/crengine -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DUSE_COLOR_BACKBUFFER=OFF \
  -DGRAY_BACKBUFFER_BITS=8 \
  -DCRE_BUILD_STATIC=ON -DCRE_BUILD_SHARED=OFF \
  -DWITH_LIBUNIBREAK=ON \
  -DCMAKE_INSTALL_PREFIX="$PWD/build/crengine-install"
cmake --build build/crengine -j
cmake --install build/crengine
