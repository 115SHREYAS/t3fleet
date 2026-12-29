#!/usr/bin/env bash
# Run on the Ubuntu build host. All installations, caches and build output are private to T3 Fleet.
set -euo pipefail
umask 077
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd "$root"
if [[ -z ${T3FLEET_PRIVATE_BUILD:-} ]]; then
  node_dir=$(dirname "$(command -v node)")
  rust_dir=$(dirname "$(command -v rustup)")
  tools=${T3FLEET_TOOLS:-"$HOME/.t3fleet-build"}
  [[ "$tools" = /* && ! -L "$tools" && "$tools" != "$HOME" && "$tools" != "$root" ]]
  mkdir -p "$tools"
  [[ -O "$tools" && "$(stat -c %a "$tools")" == 700 ]]
  exec env -i T3FLEET_PRIVATE_BUILD="$tools" HOME="$tools/home" LANG=C.UTF-8 \
    PATH="$tools/llvm/bin:$tools/nsis/usr/bin:$tools/cargo/bin:$node_dir:$rust_dir:/usr/local/bin:/usr/bin:/bin" \
    bash --noprofile --norc "$root/scripts/boat.sh" "$@"
fi
tools=$T3FLEET_PRIVATE_BUILD
export CARGO_HOME="$tools/cargo" RUSTUP_HOME="$tools/rustup" RUSTUP_TOOLCHAIN=1.94.1
export XDG_CONFIG_HOME="$HOME/.config" XDG_CACHE_HOME="$tools/cache" TMPDIR="$tools/tmp"
export npm_config_cache="$tools/npm" npm_config_fund=false npm_config_audit=false
export NSISDIR="$tools/nsis/usr/share/nsis" TAURI_CLI_NO_UPDATE_NOTIFIER=true
export CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$tools/target"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-clang
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-clang AR_x86_64_pc_windows_gnu=llvm-ar
target=x86_64-pc-windows-gnu
bin="$CARGO_TARGET_DIR/$target/release"
mkdir -p "$tools"/{downloads,home,tmp,cache,cargo,rustup,logs}
fetch() {
  local file="$tools/downloads/${1##*/}"
  if [[ ! -f "$file" ]] || ! echo "$2  $file" | sha256sum -c --status; then
    curl --fail --silent --show-error --location --retry 3 --max-time 240 "$1" -o "$file.part"
    echo "$2  $file.part" | sha256sum --check
    mv -f -- "$file.part" "$file"
  fi
}
setup() {
  [[ $(uname -sm) == 'Linux x86_64' ]]
  rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --target "$target" --no-self-update
  local llvm=llvm-mingw-20261215-ucrt-ubuntu-22.04-x86_64.tar.xz
  local nsis=nsis_3.09-4ubuntu1_amd64.deb common=nsis-common_3.09-4ubuntu1_all.deb
  fetch "https://github.com/mstorsjo/llvm-mingw/releases/download/20261215/$llvm" 7f4e94c4c3a22644d55d161c15c3c0cb4aae2373a83af87e460bb8c0af7058be
  if [[ ! -f "$tools/llvm/.ready" ]]; then
    mkdir -p "$tools/llvm"
    tar -xJf "$tools/downloads/$llvm" -C "$tools/llvm" --strip-components=1
    # Rust's windows-gnu target requests GCC runtime names. Use LLVM's matching static libraries.
    local lib="$tools/llvm/x86_64-w64-mingw32/lib"
    ln -sfn "$tools/llvm/lib/clang/23/lib/windows/libclang_rt.builtins-x86_64.a" "$lib/libgcc.a"
    ln -sfn libunwind.a "$lib/libgcc_eh.a"
    touch "$tools/llvm/.ready"
  fi
  fetch "https://archive.ubuntu.com/ubuntu/pool/universe/n/nsis/$nsis" 9e061bef1a8b611aeb2ea76d9a3bd7722b960ca1a9dff8e38d2ab51e5a8f5e5b
  fetch "https://archive.ubuntu.com/ubuntu/pool/universe/n/nsis/$common" 49471b9debdee4751ebb4caf6b705cc4c678eebfaecefbe56362258893f85859
  for pkg in "$nsis" "$common"; do dpkg-deb -x "$tools/downloads/$pkg" "$tools/nsis"; done
  npm --prefix apps/desktop ci
  cargo fetch --locked --target "$target"
}
status() {
  rustc -V; cargo -V; rustup target list --installed; node -v
  x86_64-w64-mingw32-clang --version | sed -n '1,2p'
  makensis -VERSION; echo
  npm --prefix apps/desktop run tauri -- --version
}
compile() {
  cargo build --release --locked --target "$target" -p t3fleet-mcp
  local resources="$root/apps/desktop/resources"
  mkdir -p "$resources/skills"
  cp "$bin/t3fleet-mcp.exe" "$resources/"
  cp -R skills/t3fleet "$resources/skills/"
  cp -R optional "$resources/"
  npm --prefix apps/desktop run build
  cargo build --release --locked --target "$target" -p t3fleet --features custom-protocol
}
package() {
  (cd apps/desktop && npm run tauri -- bundle --ci --target "$target" --bundles nsis --no-sign)
  local version
  version=$(node -p "require('./apps/desktop/tauri.conf.json').version")
  local packages=("$bin"/bundle/nsis/"T3 Fleet"_"${version}"_x64-setup.exe)
  if [[ ${#packages[@]} != 1 || ! -s "${packages[0]}" ]]; then
    echo "Expected a single NSIS installer for version $version in $bin/bundle/nsis" >&2
    exit 1
  fi
  mkdir -p artifacts
  # The GNU Windows build dynamically loads this DLL. Tauri includes it in NSIS automatically.
  cp "$bin/t3fleet.exe" "$bin/t3fleet-mcp.exe" "$bin/WebView2Loader.dll" "${packages[0]}" artifacts/
  (cd artifacts && sha256sum t3fleet.exe t3fleet-mcp.exe WebView2Loader.dll "${packages[0]##*/}" > SHA256SUMS && cat SHA256SUMS)
}
case "${1:-status}" in
  setup) setup; status ;;
  status) status ;;
  compile) compile ;;
  package) package ;;
  build) compile; package ;;
  all) setup; status; compile; package ;;
  test)
    cargo test --locked --workspace
    node --test tests/workflow.test.mjs
    npm --prefix apps/desktop test
    ;;
  *) echo "Usage: bash scripts/boat.sh {setup|status|compile|package|build|all|test}" >&2; exit 2 ;;
esac
