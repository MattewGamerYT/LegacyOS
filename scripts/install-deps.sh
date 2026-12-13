#!/usr/bin/env bash
set -euo pipefail

echo "=== LegacyOS Native x86_64 Kernel Dependency Installer ==="

if command -v apt-get >/dev/null 2>&1; then
  sudo apt-get update
  sudo apt-get install -y build-essential git curl xorriso mtools dosfstools nasm
elif command -v pacman >/dev/null 2>&1; then
  sudo pacman -S --needed --noconfirm base-devel git curl xorriso mtools dosfstools nasm
elif command -v dnf >/dev/null 2>&1; then
  sudo dnf install -y git curl xorriso mtools dosfstools nasm gcc
fi

if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
  source "$HOME/.cargo/env"
fi

rustup toolchain install nightly
rustup component add --toolchain nightly rust-src llvm-tools-preview clippy rustfmt
rustup target add --toolchain nightly x86_64-unknown-none

CACHE_DIR="${HOME}/.cache/legacyos/limine"
mkdir -p boot/limine "$CACHE_DIR"

LIMINE_FILES=(limine limine-bios.sys limine-bios-cd.bin limine-uefi-cd.bin BOOTX64.EFI)
MISSING=0
for f in "${LIMINE_FILES[@]}"; do
  if [ ! -f "boot/limine/$f" ] && [ -f "$CACHE_DIR/$f" ]; then
    cp "$CACHE_DIR/$f" "boot/limine/$f"
  fi
  if [ ! -f "boot/limine/$f" ]; then
    MISSING=1
  fi
done

if [ "$MISSING" -eq 1 ]; then
  rm -rf boot/limine-tmp
  git clone https://github.com/limine-bootloader/limine.git --branch=v8.x-binary --depth=1 boot/limine-tmp
  make -C boot/limine-tmp
  for f in "${LIMINE_FILES[@]}"; do
    cp "boot/limine-tmp/$f" "boot/limine/$f"
    cp "boot/limine-tmp/$f" "$CACHE_DIR/$f"
  done
  chmod +x boot/limine/limine "$CACHE_DIR/limine"
  rm -rf boot/limine-tmp
fi

echo "[OK] Native x86_64 kernel toolchain and Limine v8 ready (no QEMU)."
