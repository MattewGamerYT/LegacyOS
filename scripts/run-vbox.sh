#!/usr/bin/env bash
set -euo pipefail

VM_NAME="LegacyOS-x86_64"
ISO="$(pwd)/dist/legacyos-x86_64.iso"

[ -f "$ISO" ] || ./scripts/make-iso.sh

if ! command -v VBoxManage >/dev/null 2>&1; then
  echo "Oracle VirtualBox (VBoxManage) not found in PATH."
  exit 1
fi

if ! VBoxManage showvminfo "$VM_NAME" >/dev/null 2>&1; then
  VBoxManage createvm --name "$VM_NAME" --ostype "Other_64" --register
  VBoxManage modifyvm "$VM_NAME" \
    --cpus 2 --memory 2048 --vram 64 \
    --firmware efi --ioapic on --pae on --longmode on \
    --graphicscontroller vmsvga \
    --audio-controller hda --audio-out on \
    --nic1 nat --nictype1 82540EM \
    --boot1 dvd --boot2 none
  VBoxManage storagectl "$VM_NAME" --name "SATA" --add sata --controller IntelAhci
fi

VBoxManage storageattach "$VM_NAME" --storagectl "SATA" --port 0 --device 0 --type dvddrive --medium "$ISO"
VBoxManage startvm "$VM_NAME"
