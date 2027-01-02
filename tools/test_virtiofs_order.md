<!-- SPDX-License-Identifier: MPL-2.0 -->

# VirtIO-FS device model and tag order regression

This test builds on PR #4174's existing VirtIO bus, `virtiofs` driver binding,
and lookup by mount tag. It does not implement a new driver or root filesystem.
The default device regression runs `virtio_fs` without arguments and accepts
zero or one filesystem function. It discovers functions in the canonical
`/sys/devices` tree, including PCI and MMIO placement, checks both directions
of bus/driver links, and checks that the tree and bus membership agree.
It checks attribute permissions and absence of the sysfs `dev` attribute;
it does not scan `/dev` for device nodes. Missing required sysfs directories fail.

With `--two-shares`, the guest requires exactly two functions, mounts `fs-alpha`
then `fs-beta`, checks the same filename `marker` for `alpha-marker\n` and
`beta-marker\n`, and unmounts and removes the mount directories even after a
marker failure. This is an explicit separate test, not a requirement for
ordinary no-share regression boots.

Use a Linux development environment with Python 3, a static x86_64 C compiler,
cpio, QEMU system x86, and virtiofsd (the project kernel-dev image includes the
relevant tools). All paths below must be on dedicated storage. Run commands
from the repository root, and use a fresh absolute work directory:

```sh
export WORK=/your/dedicated/storage/virtiofs-run
mkdir "$WORK"
# On x86_64 Linux use CC=gcc; on ARM Linux install/use the x86_64 cross compiler.
CC=x86_64-linux-gnu-gcc bash tools/build_virtiofs_test_initramfs.sh "$WORK/two"
CC=x86_64-linux-gnu-gcc bash tools/build_virtiofs_test_initramfs.sh "$WORK/normal" normal
```

The delivered builder creates the complete dedicated initramfs, containing
`/init` and `/virtio_fs`. This path deliberately differs from the standard
regression image's `/test/fs/sysfs/device/virtio_fs`; neither path includes
`/test/regression`. Its init mounts sysfs, proc and devtmpfs, creates `/mnt`,
waits for the test, checks mount-directory cleanup, prints `FS_INIT_STATUS`
with the actual test exit status, and powers off. It needs no BusyBox or
untracked init source. The normal image uses the same setup without
`--two-shares`.

For Linux, download the exact reference kernel used by the project's Dockerfile:

```sh
curl -fL https://raw.githubusercontent.com/asterinas/linux_binary_cache/8e6e8ad382aac7e605d7a058811d09bce478cd7d/6.16.0/vmlinuz -o "$WORK/vmlinuz"
sudo python3 tools/test_virtiofs_order.py --work-dir "$WORK/linux" -- \
  qemu-system-x86_64 -machine q35 -accel tcg -cpu max -m 1G -smp 1 \
  -nographic -no-reboot -monitor none \
  -object memory-backend-memfd,id=mem,size=1G,share=on -numa node,memdev=mem \
  -kernel "$WORK/vmlinuz" -initrd "$WORK/two/initramfs.cpio" \
  -append 'console=ttyS0 rdinit=/init'
```

For Asterinas, follow the repository's toolchain/development setup (including
`VDSO_LIBRARY_DIR`) and build OSDK and the kernel. Set external cache locations
before building, and keep the source path free of directory names ending in
`src` because the baseline component metadata parser splits on `src/`:

```sh
export CARGO_TARGET_DIR="$WORK/target" TMPDIR="$WORK/tmp"
mkdir "$TMPDIR"
OSDK_LOCAL_DEV=1 cargo install cargo-osdk --path osdk --force
(cd kernel && cargo osdk build --target-arch x86_64 --boot-method vmm-direct \
  --initramfs "$WORK/two/initramfs.cpio" --kcmd-args=earlycon --kcmd-args=console=ttyS0)
sudo python3 tools/test_virtiofs_order.py --work-dir "$WORK/asterinas" --success-exit-code 33 -- \
  qemu-system-x86_64 -machine q35 -accel tcg -cpu max -m 1G -smp 1 \
  -nographic -no-reboot -monitor none \
  -object memory-backend-memfd,id=mem,size=1G,share=on -numa node,memdev=mem \
  -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
  -kernel "$WORK/target/osdk/asterinas/asterinas-osdk-bin.elf" \
  -initrd "$WORK/two/initramfs.cpio" \
  -append 'earlycon console=ttyS0 loglevel=warn init=/init'
```

Asterinas uses debug-exit success status 33; Linux powers off with status 0.
Both still require all guest assertions and `FS_INIT_STATUS 0`. Reserve PCI
slots `00:10.0` and `00:11.0`, and attach no other filesystem devices in the
base command. The harness starts two independent backends each boot, preserving
tag/socket/directory identity and swapping only their PCI addresses in round
two. It saves full QEMU argv and mappings, backend logs and guest serial output.
It requires both device paths, distinct virtio indices, exact result counts,
fixed marker order and actual tag order reversal when sorted by guest virtioN.
Missing, duplicate, incomplete or unchanged evidence fails.

The work directory must not exist. This protects old markers, sockets and
results before any write. Cleanup terminates and reaps private guest/backend
process groups on failure, timeout or interruption. Once a new work directory
is created, a failed run records FAIL. A rejected existing directory is left
untouched, including any old result; always check the command exit status. Host regressions and privileged Linux sysfs namespace fixtures are
separate from real guest tests:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 tools/test_virtiofs_order_test.py -v
sudo python3 tools/test_virtiofs_sysfs.py --work-dir "$WORK/sysfs-fixtures"
```

For ordinary zero/single-share boots use the normal initramfs and no harness
(the harness is intentionally dual-share only). With one share, start one
virtiofsd and attach one vhost-user-fs-pci device with shared RAM as above.
The guest reports `FS_COUNT 0` or `FS_COUNT 1` and `FS_INIT_STATUS 0`.
