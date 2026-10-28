#!/bin/bash

# SPDX-License-Identifier: MPL-2.0

# This script is used to generate QEMU arguments for OSDK.
# Usage: `qemu_args.sh [scheme]`
#  - scheme: "normal", "test", "microvm" or "iommu";
# Other arguments are configured via environmental variables:
#  - OVMF: "on" or "off";
#  - OVMF_DIR: directory containing OVMF.fd, OVMF_VARS.fd and microvm/MICROVM.fd;
#  - BOOT_METHOD: "vmm-direct", "grub-rescue-iso" or "grub-qcow2";
#  - BOOT_PROTOCOL: "multiboot", "multiboot2", "pvh", "linux-legacy32", "linux-efi-pe64" or "linux-efi-handover64";
#  - NETDEV: "user", "tap" or "none" ("none" is not supported by microvm);
#  - QEMU_DISPLAY: QEMU display backend, default is "vnc=0.0.0.0:$VNC_PORT", or "none" to disable it;
#  - VHOST: "off" or "on";
#  - VSOCK: "off" or "on";
#  - VIRTIOFS: "off" or "on";
#  - VIRTIOFS_WORK_DIR: work directory used by the virtio-fs daemons;
#  - VIRTIOFS_TAG: mount tag for virtio-fs device;
#  - VIRTIOFS_SCRATCH: "off" or "on", whether to attach a scratch virtio-fs device;
#  - VIRTIOFS_SCRATCH_TAG: mount tag for the scratch virtio-fs device;
#  - INITRAMFS: "on" or "off"; when "off", attach `rootfs.img` as an extra block device.
#  - CONSOLE: "hvc0" to enable virtio console;
#  - SMP: number of CPUs;
#  - MEM: amount of memory, e.g. "8G";
#  - VNC_PORT: VNC display number, default is "42" (TCP port 5942),
#    ignored when QEMU_DISPLAY is set;
#  - EXT4_IMAGE_NAME: the EXT4 disk image selected by the Makefile.
#  - XFSTESTS_NEEDS_BLOCK_DEVICES: "true" or "false", whether to attach
#    the xfstests test and scratch images to the VM.
#  - XFSTESTS_IMAGE_SUFFIX: optional filename suffix selected by the Makefile.
#  - EROFSTEST_NEEDS_BLOCK_DEVICES: "true" or "false", whether to attach
#    erofstest images (erofstest_materials.img, erofstest_scratch.img and
#    erofstest_scratch2.img) to the VM.

OVMF=${OVMF:-"on"}
# Directory holding OVMF.fd, OVMF_VARS.fd and microvm/MICROVM.fd. Defaults to the
# Docker image's path; the Nix dev shell exports this to the Nix store instead.
OVMF_DIR=${OVMF_DIR:-/root/ovmf/release}
VHOST=${VHOST:-"off"}
VSOCK=${VSOCK:-"off"}
VIRTIOFS=${VIRTIOFS:-"off"}
VIRTIOFS_SCRATCH=${VIRTIOFS_SCRATCH:-"off"}
NETDEV=${NETDEV:-"user"}
QEMU_DISPLAY=${QEMU_DISPLAY:-"vnc=0.0.0.0:${VNC_PORT:-42}"}
CONSOLE=${CONSOLE:-"hvc0"}
XFSTESTS_NEEDS_BLOCK_DEVICES=${XFSTESTS_NEEDS_BLOCK_DEVICES:-false}
EROFSTEST_NEEDS_BLOCK_DEVICES=${EROFSTEST_NEEDS_BLOCK_DEVICES:-false}

if [ "$XFSTESTS_NEEDS_BLOCK_DEVICES" != "true" ] && \
   [ "$XFSTESTS_NEEDS_BLOCK_DEVICES" != "false" ]; then
    echo "Invalid XFSTESTS_NEEDS_BLOCK_DEVICES=${XFSTESTS_NEEDS_BLOCK_DEVICES}" 1>&2
    exit 1
fi
if [ "$EROFSTEST_NEEDS_BLOCK_DEVICES" != "true" ] && \
   [ "$EROFSTEST_NEEDS_BLOCK_DEVICES" != "false" ]; then
    echo "invalid EROFSTEST_NEEDS_BLOCK_DEVICES=${EROFSTEST_NEEDS_BLOCK_DEVICES}" 1>&2
    exit 1
fi
# The rootfs disk uses a different position in the device order when
# INITRAMFS=off. Refuse this configuration so it cannot be formatted as an
# erofstest disk.
if [ "$INITRAMFS" = "off" ] && [ "$EROFSTEST_NEEDS_BLOCK_DEVICES" = "true" ]; then
    echo "erofstest requires INITRAMFS=on" >&2
    exit 1
fi

# Draw all host ports from a single `shuf` invocation,
# so that none of them will conflict with others.
# Stay below 32768, where Linux's default ephemeral port range starts.
mapfile -t RAND_PORTS < <(shuf -i 1024-32767 -n 7)
SSH_RAND_PORT=${SSH_PORT:-${RAND_PORTS[0]}}
NGINX_RAND_PORT=${NGINX_PORT:-${RAND_PORTS[1]}}
REDIS_RAND_PORT=${REDIS_PORT:-${RAND_PORTS[2]}}
IPERF_RAND_PORT=${IPERF_PORT:-${RAND_PORTS[3]}}
LMBENCH_TCP_LAT_RAND_PORT=${LMBENCH_TCP_LAT_PORT:-${RAND_PORTS[4]}}
LMBENCH_TCP_BW_RAND_PORT=${LMBENCH_TCP_BW_PORT:-${RAND_PORTS[5]}}
MEMCACHED_RAND_PORT=${MEMCACHED_PORT:-${RAND_PORTS[6]}}

# Optional QEMU arguments. Opt in them manually if needed.
# QEMU_OPT_ARG_DUMP_PACKETS="-object filter-dump,id=filter0,netdev=net01,file=virtio-net.pcap"

if [ "$NETDEV" = "user" ]; then
    echo "[$1] Forwarded QEMU guest port: $SSH_RAND_PORT->22; $NGINX_RAND_PORT->8080 $REDIS_RAND_PORT->6379 $IPERF_RAND_PORT->5201 $LMBENCH_TCP_LAT_RAND_PORT->31234 $LMBENCH_TCP_BW_RAND_PORT->31236 $MEMCACHED_RAND_PORT->11211" 1>&2
    NETDEV_ARGS="-netdev user,id=net01,hostfwd=tcp::$SSH_RAND_PORT-:22,hostfwd=tcp::$NGINX_RAND_PORT-:8080,hostfwd=tcp::$REDIS_RAND_PORT-:6379,hostfwd=tcp::$IPERF_RAND_PORT-:5201,hostfwd=tcp::$LMBENCH_TCP_LAT_RAND_PORT-:31234,hostfwd=tcp::$LMBENCH_TCP_BW_RAND_PORT-:31236,hostfwd=tcp::$MEMCACHED_RAND_PORT-:11211"
elif [ "$NETDEV" = "tap" ]; then
    THIS_SCRIPT_DIR=$( cd "$( dirname "${BASH_SOURCE[0]}" )" && pwd )
    QEMU_IFUP_SCRIPT_PATH=$THIS_SCRIPT_DIR/net/qemu-ifup.sh
    QEMU_IFDOWN_SCRIPT_PATH=$THIS_SCRIPT_DIR/net/qemu-ifdown.sh
    NETDEV_ARGS="-netdev tap,id=net01,script=$QEMU_IFUP_SCRIPT_PATH,downscript=$QEMU_IFDOWN_SCRIPT_PATH,vhost=$VHOST"
elif [ "$NETDEV" = "none" ]; then
    NETDEV_ARGS="-nic none"
else
    echo "Invalid netdev" 1>&2
    NETDEV_ARGS="-nic none"
fi

VIRTIO_NET_FEATURES=",csum=off,ctrl_guest_offloads=off,ctrl_mac_addr=off,ctrl_rx_extra=off,ctrl_rx=off,ctrl_vlan=off,ctrl_vq=off,event_idx=off,guest_announce=off,guest_csum=off,guest_ecn=off,guest_tso4=off,guest_tso6=off,guest_ufo=off,guest_uso4=off,guest_uso6=off,host_ecn=off,host_tso4=off,host_tso6=off,host_ufo=off,host_uso=off,indirect_desc=off,mrg_rxbuf=off,queue_reset=off"

if [ "$CONSOLE" = "hvc0" ]; then
    # Kernel logs are printed to all consoles. Redirect serial output to a file to avoid duplicate logs.
    CONSOLE_ARGS="-device virtconsole,chardev=mux -serial file:qemu-serial.log"
else
    CONSOLE_ARGS="-serial chardev:mux"
fi

if [ "$INITRAMFS" = "off" ]; then
    ROOTFS_DRIVE_ARGS="-drive if=none,format=raw,id=rootfs,file=./test/initramfs/build/rootfs.img"
fi

EXT4_IMAGE_NAME=${EXT4_IMAGE_NAME:-ext4-nojournal.img}
EXT4_DRIVE_ARGS="-drive if=none,format=raw,id=x3,file=./test/initramfs/build/$EXT4_IMAGE_NAME"

if [ "${XFSTESTS_FS_TYPE:-}" = "virtiofs" ]; then
    VIRTIOFS_TAG=${XFSTESTS_TEST_DEV:-aster-virtiofs}
    VIRTIOFS_SCRATCH_TAG=${XFSTESTS_SCRATCH_DEV:-aster-virtiofs-scratch}
else
    VIRTIOFS_TAG=${VIRTIOFS_TAG:-"aster-virtiofs"}
    VIRTIOFS_SCRATCH_TAG=${VIRTIOFS_SCRATCH_TAG:-"aster-virtiofs-scratch"}
fi

if [ "$VIRTIOFS_SCRATCH" = "on" ] && [ "$VIRTIOFS" != "on" ]; then
    echo "VIRTIOFS_SCRATCH=on requires VIRTIOFS=on" 1>&2
    exit 1
fi

if [ "$VIRTIOFS" = "on" ] && [ -z "${VIRTIOFS_WORK_DIR:-}" ]; then
    echo "VIRTIOFS_WORK_DIR must be set when VIRTIOFS=on" 1>&2
    exit 1
fi

# These paths must match the work directories passed to tools/run_virtiofsd.sh.
VIRTIOFS_SOCKET="$VIRTIOFS_WORK_DIR/vfs.sock"
VIRTIOFS_SCRATCH_SOCKET="$VIRTIOFS_WORK_DIR/scratch/vfs.sock"

if [ "$1" = "riscv" ]; then
    # NOTE: The initramfs assumes that ext2.img, exfat.img, and ltp_dev.img appear as
    # `/dev/vda`, `/dev/vdb`, and `/dev/vdc`, respectively. RISC-V virtio-mmio
    # block devices are discovered in reverse command-line order, so list them
    # in the reverse of the desired device-node order.
    # When booting without initramfs, `rootfs.img` is placed before these devices
    # so that it is discovered after them as `/dev/vdd`.
    # TODO: Once UUID-based mounting is implemented, this strict ordering will no longer be required.
    if [ "$INITRAMFS" = "off" ]; then
        ROOTFS_RISCV_DEVICE_ARGS="-device virtio-blk-device,drive=rootfs"
    fi

    QEMU_ARGS="\
        -cpu rv64,svpbmt=true,zkr=true \
        -machine virt \
        -m ${MEM:-8G} \
        -smp ${SMP:-1} \
        --no-reboot \
        -nographic \
        -display none \
        -monitor chardev:mux \
        -chardev stdio,id=mux,mux=on,signal=off,logfile=qemu.log \
        $ROOTFS_DRIVE_ARGS \
        -drive if=none,format=raw,id=x0,file=./test/initramfs/build/ext2.img \
        -drive if=none,format=raw,id=x1,file=./test/initramfs/build/exfat.img \
        -drive if=none,format=raw,id=x2,file=./test/initramfs/build/ltp_dev.img \
        $EXT4_DRIVE_ARGS \
        $ROOTFS_RISCV_DEVICE_ARGS \
        -device virtio-blk-device,drive=x3,serial=vext4 \
        -device virtio-blk-device,drive=x2 \
        -device virtio-blk-device,drive=x1 \
        -device virtio-blk-device,drive=x0 \
        -device virtio-keyboard-device \
        -device virtio-serial-device \
        $CONSOLE_ARGS \
    "
    echo $QEMU_ARGS
    exit 0
fi

if [ "$1" = "aarch64" ]; then
    # QEMU in KVM mode on a native aarch64 host only accepts host-compatible
    # CPU models (e.g. `host` or `max`).
    if [ "${ENABLE_KVM:-1}" = "1" ] && [ -e /dev/kvm ] && [ "$(uname -m)" = "aarch64" ]; then
        CPU_MODEL=host
    else
        CPU_MODEL=cortex-a72
    fi
    QEMU_ARGS="\
        -cpu ${CPU_MODEL} \
        -machine virt,gic-version=3 \
        -m ${MEM:-8G} \
        -smp ${SMP:-1} \
        --no-reboot \
        -nographic \
        -display none \
        -monitor chardev:mux \
        -chardev stdio,id=mux,mux=on,signal=off,logfile=qemu.log \
        -drive if=none,format=raw,id=x0,file=./test/initramfs/build/ext2.img \
        -drive if=none,format=raw,id=x1,file=./test/initramfs/build/exfat.img \
        -drive if=none,format=raw,id=x2,file=./test/initramfs/build/ltp_dev.img \
        $EXT4_DRIVE_ARGS \
        -device virtio-blk-device,drive=x3,serial=vext4 \
        -device virtio-blk-device,drive=x2 \
        -device virtio-blk-device,drive=x1 \
        -device virtio-blk-device,drive=x0 \
        -device virtio-keyboard-device \
        -device virtio-serial-device \
        $CONSOLE_ARGS \
    "
    echo $QEMU_ARGS
    exit 0
fi

source "$(dirname "$0")/q35_devices.conf" || exit 1

if [ "$1" = "tdx" ]; then
    TDX_OBJECT='{ "qom-type": "tdx-guest", "id": "tdx0", "sept-ve-disable": true, "quote-generation-socket": { "type": "vsock", "cid": "1", "port": "4050" } }'
    if [ "$INITRAMFS" = "off" ]; then
        ROOTFS_TDX_DEVICE_ARGS="-device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_TDX_ROOTFS_SLOT},drive=rootfs,serial=vrootfs,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off"
    fi

    QEMU_ARGS="\
        -m ${MEM:-8G} \
        -smp ${SMP:-1} \
        -vga none \
        -nographic \
        -monitor pty \
        -nodefaults \
        -bios ${OVMF_DIR}/OVMF.fd \
        -cpu host,-kvm-steal-time,pmu=off \
        -machine q35,kernel-irqchip=split,confidential-guest-support=tdx0 \
        -object '$TDX_OBJECT' \
        -drive if=none,format=raw,id=x0,file=./test/initramfs/build/ext2.img \
        -drive if=none,format=raw,id=x1,file=./test/initramfs/build/exfat.img \
        -drive if=none,format=raw,id=x2,file=./test/initramfs/build/ltp_dev.img \
        $ROOTFS_DRIVE_ARGS \
        $EXT4_DRIVE_ARGS \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_EXT2_SLOT},drive=x0,serial=vext2,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_EXFAT_SLOT},drive=x1,serial=vexfat,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_LTP_SLOT},drive=x2,serial=vltpdev,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_EXT4_SLOT},drive=x3,serial=vext4,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off \
        $ROOTFS_TDX_DEVICE_ARGS \
        -device virtio-net-pci,netdev=net01,disable-legacy=on,disable-modern=off$VIRTIO_NET_FEATURES \
        -device virtio-keyboard-pci,disable-legacy=on,disable-modern=off \
        $NETDEV_ARGS \
        $QEMU_OPT_ARG_DUMP_PACKETS \
        -chardev stdio,id=mux,mux=on,logfile=qemu.log \
        -device virtio-serial,romfile= \
        $CONSOLE_ARGS \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
        -monitor chardev:mux \
        -d guest_errors \
    "
    echo $QEMU_ARGS
    exit 0
fi

COMMON_QEMU_ARGS="\
    -cpu Icelake-Server,+x2apic,+vmx \
    -smp ${SMP:-1} \
    -m ${MEM:-8G} \
    --no-reboot \
    -nographic \
    -display $QEMU_DISPLAY \
    -monitor chardev:mux \
    -chardev stdio,id=mux,mux=on,signal=off,logfile=qemu.log \
    $NETDEV_ARGS \
    $QEMU_OPT_ARG_DUMP_PACKETS \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -drive if=none,format=raw,id=x0,file=./test/initramfs/build/ext2.img \
    -drive if=none,format=raw,id=x1,file=./test/initramfs/build/exfat.img \
    -drive if=none,format=raw,id=x2,file=./test/initramfs/build/ltp_dev.img \
    $EXT4_DRIVE_ARGS \
    $ROOTFS_DRIVE_ARGS \
"

# Add drives for the selected conformance suite.
if [ "$XFSTESTS_NEEDS_BLOCK_DEVICES" = "true" ]; then
    COMMON_QEMU_ARGS="$COMMON_QEMU_ARGS \
    -drive if=none,format=raw,id=x4,file=./test/initramfs/build/xfstests_test${XFSTESTS_IMAGE_SUFFIX}.img \
    -drive if=none,format=raw,id=x5,file=./test/initramfs/build/xfstests_scratch${XFSTESTS_IMAGE_SUFFIX}.img \
"
elif [ "$EROFSTEST_NEEDS_BLOCK_DEVICES" = "true" ]; then
    # erofstest inputs are prepared on the host; the guest copies images to scratch disks.
    COMMON_QEMU_ARGS="$COMMON_QEMU_ARGS \
    -drive if=none,format=raw,id=x4,file=./test/initramfs/build/erofstest_materials.img,readonly=on \
    -drive if=none,format=raw,id=x5,file=./test/initramfs/build/erofstest_scratch.img \
    -drive if=none,format=raw,id=x6,file=./test/initramfs/build/erofstest_scratch2.img \
"
fi

if [ "$1" = "iommu" ]; then
    if [ "$OVMF" = "off" ]; then
        echo "Warning: OVMF is off, enabling it for IOMMU support." 1>&2
        OVMF="on"
    fi
    IOMMU_DEV_EXTRA=",iommu_platform=on,ats=on"
    IOMMU_EXTRA_ARGS="\
        -device intel-iommu,intremap=on,device-iotlb=on \
        -device ioh3420,id=pcie.0,chassis=1 \
    "
    # TODO: Add support for enabling IOMMU on AMD platforms
fi

if [ "$INITRAMFS" = "off" ]; then
    ROOTFS_MICROVM_DEVICE_ARGS="-device virtio-blk-device,drive=rootfs,serial=vrootfs"
    ROOTFS_Q35_DEVICE_ARGS="-device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_ROOTFS_SLOT},drive=rootfs,serial=vrootfs,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA"
fi

# The virtio-net device needs the net01 backend, which NETDEV=none does not create.
Q35_NETWORK_DEVICE_ARGS=""
if [ "$NETDEV" = "user" ] || [ "$NETDEV" = "tap" ]; then
    Q35_NETWORK_DEVICE_ARGS="-device virtio-net-pci,bus=pcie.0,addr=0x${Q35_NET_SLOT},netdev=net01,disable-legacy=on,disable-modern=off$VIRTIO_NET_FEATURES$IOMMU_DEV_EXTRA"
fi

if [ "$1" = "microvm" ]; then
    QEMU_ARGS="\
        $COMMON_QEMU_ARGS \
        -machine microvm,rtc=on \
        -nodefaults \
        -no-user-config \
        -device virtio-blk-device,drive=x0,serial=vext2 \
        -device virtio-blk-device,drive=x1,serial=vexfat \
        -device virtio-blk-device,drive=x2,serial=vltpdev \
        -device virtio-blk-device,drive=x3,serial=vext4 \
        $ROOTFS_MICROVM_DEVICE_ARGS \
        -device virtio-keyboard-device \
        -device virtio-net-device,netdev=net01 \
        -device virtio-serial-device \
        $CONSOLE_ARGS \
    "
else
    QEMU_ARGS="\
        $COMMON_QEMU_ARGS \
        -machine q35,kernel-irqchip=split \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_EXT2_SLOT},drive=x0,serial=vext2,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_EXFAT_SLOT},drive=x1,serial=vexfat,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_LTP_SLOT},drive=x2,serial=vltpdev,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_EXT4_SLOT},drive=x3,serial=vext4,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        $ROOTFS_Q35_DEVICE_ARGS \
        -object rng-random,id=rng0,filename=/dev/urandom \
        -device virtio-rng-pci,bus=pcie.0,addr=0x${Q35_RNG_SLOT},disable-legacy=on,disable-modern=off,rng=rng0,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        $Q35_NETWORK_DEVICE_ARGS \
        -device virtio-serial-pci,bus=pcie.0,addr=0x${Q35_CONSOLE_SLOT},disable-legacy=on,disable-modern=off$IOMMU_DEV_EXTRA \
        -drive if=none,format=raw,id=nvme0n1,file=./test/initramfs/build/nvme0n1.img \
        -device nvme,bus=pcie.0,addr=0x${Q35_NVME_SLOT},drive=nvme0n1,serial=nvme0n1 \
        $CONSOLE_ARGS \
        $IOMMU_EXTRA_ARGS \
    "
fi

# Add devices for the selected conformance suite.
if [ "$XFSTESTS_NEEDS_BLOCK_DEVICES" = "true" ]; then
    if [ "$1" = "microvm" ]; then
        QEMU_ARGS="$QEMU_ARGS \
        -device virtio-blk-device,drive=x4,serial=vxfstest \
        -device virtio-blk-device,drive=x5,serial=vxfsscratch \
    "
    else
        QEMU_ARGS="$QEMU_ARGS \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_XFSTESTS_TEST_SLOT},drive=x4,serial=vxfstest,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        -device virtio-blk-pci,bus=pcie.0,addr=0x${Q35_XFSTESTS_SCRATCH_SLOT},drive=x5,serial=vxfsscratch,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
    "
    fi
elif [ "$EROFSTEST_NEEDS_BLOCK_DEVICES" = "true" ]; then
    if [ "$1" = "microvm" ]; then
        QEMU_ARGS="$QEMU_ARGS \
        -device virtio-blk-device,drive=x4,serial=verofstestmaterials \
        -device virtio-blk-device,drive=x5,serial=verofstestscratch \
        -device virtio-blk-device,drive=x6,serial=verofstestscratch2 \
    "
    else
        QEMU_ARGS="$QEMU_ARGS \
        -device virtio-blk-pci,bus=pcie.0,addr=0xa,drive=x4,serial=verofstestmaterials,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        -device virtio-blk-pci,bus=pcie.0,addr=0xb,drive=x5,serial=verofstestscratch,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
        -device virtio-blk-pci,bus=pcie.0,addr=0xd,drive=x6,serial=verofstestscratch2,disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off$IOMMU_DEV_EXTRA \
    "
    fi
fi

if [ "$VIRTIOFS" = "on" ]; then
    echo "[$1] Enabled virtio-fs: tag=$VIRTIOFS_TAG, socket=$VIRTIOFS_SOCKET" 1>&2
    QEMU_ARGS="
        $QEMU_ARGS \
        -object memory-backend-memfd,id=mem0,size=${MEM:-8G},share=on \
        -numa node,memdev=mem0 \
        -chardev socket,id=char0,path=$VIRTIOFS_SOCKET \
        -device vhost-user-fs-pci,chardev=char0,tag=$VIRTIOFS_TAG \
    "

    if [ "$VIRTIOFS_SCRATCH" = "on" ]; then
        echo "[$1] Enabled scratch virtio-fs: tag=$VIRTIOFS_SCRATCH_TAG, socket=$VIRTIOFS_SCRATCH_SOCKET" 1>&2
        QEMU_ARGS="
            $QEMU_ARGS \
            -chardev socket,id=char1,path=$VIRTIOFS_SCRATCH_SOCKET \
            -device vhost-user-fs-pci,chardev=char1,tag=$VIRTIOFS_SCRATCH_TAG \
        "
    fi
fi

if [ "$VSOCK" = "on" ]; then
    # RAND_CID=$(shuf -i 3-65535 -n 1)
    RAND_CID=3
    echo "[$1] Launched QEMU VM with CID $RAND_CID" 1>&2
    if [ "$1" = "microvm" ]; then
        QEMU_ARGS="$QEMU_ARGS \
            -device vhost-vsock-device,guest-cid=$RAND_CID \
        "
    else
        QEMU_ARGS="$QEMU_ARGS \
            -device vhost-vsock-pci,id=vhost-vsock-pci0,guest-cid=$RAND_CID,disable-legacy=on,disable-modern=off$IOMMU_DEV_EXTRA \
        "
    fi
fi

# When using direct ELF boot, OVMF depends on the boot protocol:
# linux-efi-* protocols require OVMF; other protocols (e.g. multiboot) do not.
if [ "$BOOT_METHOD" = "vmm-direct" ]; then
    if [ "$BOOT_PROTOCOL" = "linux-efi-pe64" ] || [ "$BOOT_PROTOCOL" = "linux-efi-handover64" ]; then
        OVMF="on"
    else
        OVMF="off"
    fi
fi

# When using `grub-rescue-iso` or `grub-qcow2` boot, OVMF must be enabled.
# Currently, the project's `grub-mkrescue` (in container image) only contained
# `x86_64-efi` platform modules — no `i386-pc`. This meant the generated ISO/qcow2
# could only be loaded by OVMF.
if [ "$BOOT_METHOD" = "grub-rescue-iso" ] || [ "$BOOT_METHOD" = "grub-qcow2" ]; then
    OVMF="on"
fi

if [ "$OVMF" = "on" ]; then
    if [ "$1" = "microvm" ]; then
        QEMU_ARGS="${QEMU_ARGS} \
            -bios ${OVMF_DIR}/microvm/MICROVM.fd \
        "
    else
        QEMU_ARGS="${QEMU_ARGS} \
            -bios ${OVMF_DIR}/OVMF.fd \
        "
    fi
fi

echo $QEMU_ARGS
