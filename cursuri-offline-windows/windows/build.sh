#!/bin/bash
# Compilează CursuriOffline.exe pentru Windows pe un Linux cu: mingw-w64, glslc, libvulkan-dev, spirv-headers, libclang.
set -euo pipefail
cd "$(dirname "$0")/.."
export SHIM_DIR="$PWD/target/shim"
mkdir -p "$SHIM_DIR/include"
cp -ru /usr/include/vulkan /usr/include/vk_video "$SHIM_DIR/include/"
[ -d /usr/include/spirv ] && cp -ru /usr/include/spirv "$SHIM_DIR/include/"
x86_64-w64-mingw32-gcc-posix -O2 -D_WIN32_WINNT=0x0A00 -I"$SHIM_DIR/include" -c windows/vulkan_shim.c -o "$SHIM_DIR/shim.o"
x86_64-w64-mingw32-ar rcs "$SHIM_DIR/libvulkan.a" "$SHIM_DIR/shim.o"
# Bibliotecile C++ intră în program: pe un PC obișnuit nu există libstdc++-6.dll.
for l in libstdc++.a libwinpthread.a libgcc_eh.a; do cp -u "$(x86_64-w64-mingw32-g++-posix -print-file-name=$l)" "$SHIM_DIR/"; done
export CMAKE_TOOLCHAIN_FILE="$PWD/windows/toolchain.cmake"
# Instrucțiunile rapide ale procesorului; fără ele, transcrierea e de câteva ori mai lentă.
export GGML_SSE42=ON GGML_AVX=ON GGML_AVX2=ON GGML_FMA=ON GGML_F16C=ON GGML_BMI2=ON
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-g++-posix
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C target-feature=+crt-static -L native=$SHIM_DIR -C link-arg=-static"
export BINDGEN_EXTRA_CLANG_ARGS_x86_64_pc_windows_gnu="-isystem /usr/x86_64-w64-mingw32/include"
cargo build --release --target x86_64-pc-windows-gnu "$@"

# Oprește-te dacă programul cere biblioteci care nu fac parte din Windows.
exe=target/x86_64-pc-windows-gnu/release/CursuriOffline.exe
if [ -f "$exe" ] && x86_64-w64-mingw32-objdump -p "$exe" | grep "DLL Name" | grep -iE "libstdc|libgcc|libwinpthread|vulkan"; then
    echo "Programul depinde de biblioteci care lipsesc de pe un PC obișnuit" >&2
    exit 1
fi
