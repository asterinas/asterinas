#!/bin/bash
# SPDX-License-Identifier: MPL-2.0

# Build the 10 positive Squashfs regression images into --out using a single
# deterministic shell script with no hardcoded byte blobs or binary patches.
# Note: python3 is invoked solely to set the empty xattr user.empty on a.txt
# because mksquashfs 4.7.5 -pf rejects empty xattr values.

set -euo pipefail
export LC_ALL=C

# Cross-file contract with sqfs_test.h: SQFS_EPOCH, these pattern tags
# (SQFS_TAG_*), and the mk_image table below (mkfs_time SQFS_EPOCH + 1..10,
# compressor, and block size) must stay synchronized with sqfs_test.h.
SQFS_EPOCH=1700000000
SQFS_TAG_F_4K=1
SQFS_TAG_F_ONEBLOCK=2
SQFS_TAG_SHARED_A=3
SQFS_TAG_SHARED_B=4
SQFS_TAG_SHARED_C=5
SQFS_TAG_EXACT128K=6
SQFS_TAG_MULTI=7

mksquashfs_bin=""
stage=""

main() {
	local out_dir=""

	while [ "$#" -gt 0 ]; do
		case "$1" in
		--mksquashfs)
			[ "$#" -ge 2 ] || usage
			mksquashfs_bin="$2"
			shift 2
			;;
		--out)
			[ "$#" -ge 2 ] || usage
			out_dir="$2"
			shift 2
			;;
		*)
			usage
			;;
		esac
	done

	[ -n "$mksquashfs_bin" ] && [ -n "$out_dir" ] || usage

	if [ ! -x "$mksquashfs_bin" ]; then
		die "mksquashfs is not executable: $mksquashfs_bin"
	fi
	command -v python3 >/dev/null || die "python3 is required to set empty xattr user.empty"

	local script_dir src_root out_real
	script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
	src_root=$(realpath -m "$script_dir/../../..")
	out_real=$(realpath -m "$out_dir")

	case "$out_real" in
	"" | "/" | "$src_root" | "$src_root"/* | "$script_dir" | "$script_dir"/*)
		die "--out must not point inside $src_root or /: $out_real"
		;;
	esac

	mkdir -p "$out_real"
	rm -rf "$out_real/_stage"
	stage="$out_real/_stage"
	mkdir -p "$stage/trees" "$stage/images"
	trap 'rm -rf "$stage"' EXIT

	build_base_tree
	build_frag_tree
	build_sparse_trees
	build_mixed_tree
	build_large_dir_tree

	# Cross-file contract with sqfs_image_specs in sqfs_test.h: each image uses a
	# distinct mkfs_time (1700000001..1700000010 = SQFS_EPOCH + 1..10) so setup can
	# match /dev/vd* devices unambiguously; keep compressor and block size in sync.
	mk_image base_plain.sqfs      base      $((SQFS_EPOCH + 1))  -comp gzip -b 128K -no-fragments -noI -noD -pf "$stage/trees/base.pseudo"
	mk_image gzip_frag.sqfs       frag      $((SQFS_EPOCH + 2))  -comp gzip -b 128K
	mk_image gzip_b4k_sparse.sqfs sparse_4k $((SQFS_EPOCH + 3))  -comp gzip -b 4096 -no-fragments
	mk_image gzip_mixed.sqfs      mixed     $((SQFS_EPOCH + 4))  -comp gzip -b 4096 -pf "$stage/trees/mixed.pseudo"
	mk_image gzip_large_dir.sqfs  large_dir $((SQFS_EPOCH + 5))  -comp gzip -b 4096
	mk_image lz4_frag.sqfs        frag      $((SQFS_EPOCH + 6))  -comp lz4 -b 128K
	mk_image lz4_hc_frag.sqfs     frag      $((SQFS_EPOCH + 7))  -comp lz4 -Xhc -b 128K
	mk_image lz4_b4k_sparse.sqfs  sparse_4k $((SQFS_EPOCH + 8))  -comp lz4 -b 4096 -no-fragments
	mk_image lz4_b1m_sparse.sqfs  sparse_1m $((SQFS_EPOCH + 9))  -comp lz4 -b 1M -no-fragments
	mk_image lz4_mixed_noix.sqfs  mixed     $((SQFS_EPOCH + 10)) -comp lz4 -b 4096 -noI -noX -pf "$stage/trees/mixed.pseudo"

	"$mksquashfs_bin" -version | sed -n '1p' >"$stage/.stamp"
	rm -f "$out_real"/*.sqfs "$out_real/.stamp"
	mv "$stage/images/"*.sqfs "$out_real/"
	mv "$stage/.stamp" "$out_real/.stamp"
}

build_base_tree() {
	local root="$stage/trees/base"
	mkdir -p -m 0755 "$root" "$root/sub"
	printf 'root file\n' >"$root/f_root.txt"
	: >"$root/f_empty.bin"
	printf 'squashfs zero slice corpus\n' >"$root/f_small.txt"
	printf 'nested file\n' >"$root/sub/f_nested.txt"
	gen_pattern "$root/f_4k.bin" "$SQFS_TAG_F_4K" 4096
	gen_pattern "$root/f_oneblock.bin" "$SQFS_TAG_F_ONEBLOCK" 100000
	chmod 0644 "$root/f_root.txt" "$root/f_empty.bin" "$root/f_small.txt" "$root/sub/f_nested.txt"

	cat >"$stage/trees/base.pseudo" <<'EOF'
f_root.txt m 0644 0 0
f_empty.bin m 0644 0 0
f_small.txt m 0600 1234 5678
f_4k.bin m 0644 0 0
f_oneblock.bin m 0644 0 0
sub m 0750 1000 1001
sub/f_nested.txt m 0640 42 43
EOF
}

build_frag_tree() {
	local root="$stage/trees/frag"
	mkdir -p -m 0755 "$root"
	gen_pattern "$root/t_shared_a.txt" "$SQFS_TAG_SHARED_A" 100
	gen_pattern "$root/t_shared_b.txt" "$SQFS_TAG_SHARED_B" 200
	gen_pattern "$root/t_shared_c.txt" "$SQFS_TAG_SHARED_C" 300
	: >"$root/t_empty.bin"
	chmod 0644 "$root/t_empty.bin"
	gen_pattern "$root/t_exact128k.bin" "$SQFS_TAG_EXACT128K" 131072
	gen_pattern "$root/t_multi.bin" "$SQFS_TAG_MULTI" 267144
}

build_sparse_trees() {
	local s4="$stage/trees/sparse_4k"
	local s1="$stage/trees/sparse_1m"
	mkdir -p -m 0755 "$s4" "$s1"

	for spec in f_hole100:100 f_hole5000:5000 f_hole10000:10000 f_hole64k:65536 f_hole100001:100001; do
		local name="${spec%%:*}"
		local size="${spec#*:}"
		truncate -s "$size" "$s4/$name"
		chmod 0644 "$s4/$name"
	done

	truncate -s 16384 "$s4/f_midhole16k"
	write_filled_range "$s4/f_midhole16k" 0 4096 M
	write_filled_range "$s4/f_midhole16k" 12288 4096 N
	chmod 0644 "$s4/f_midhole16k"

	truncate -s 16000 "$s4/f_tailhole16000"
	write_filled_range "$s4/f_tailhole16000" 0 4096 T
	chmod 0644 "$s4/f_tailhole16000"

	truncate -s 5000 "$s4/f_eof5000"
	write_filled_range "$s4/f_eof5000" 0 5000 E
	chmod 0644 "$s4/f_eof5000"

	truncate -s 12582912 "$s4/f_bighole12m"
	write_filled_range "$s4/f_bighole12m" 0 4096 G
	chmod 0644 "$s4/f_bighole12m"

	cp -a "$s4/." "$s1/"
	truncate -s 5368709120 "$s1/f_hole5g"
	chmod 0644 "$s1/f_hole5g"
}

build_mixed_tree() {
	local root="$stage/trees/mixed"
	mkdir -p -m 0755 "$root" "$root/xdir" "$root/bigdir"
	printf 'alpha\n' >"$root/a.txt"
	printf 'beta\n' >"$root/b.txt"
	printf 'x\n' >"$root/longselinux.txt"
	printf 'plain\n' >"$root/plain.txt"
	printf 'hard\n' >"$root/hard1.txt"
	ln "$root/hard1.txt" "$root/hard2.txt"
	truncate -s 100 "$root/sparse.bin"
	printf 'd\n' >"$root/xdir/f.txt"
	chmod 0644 "$root/a.txt" "$root/b.txt" "$root/longselinux.txt" \
		"$root/plain.txt" "$root/hard1.txt" "$root/sparse.bin" "$root/xdir/f.txt"

	for i in $(seq -w 0 399); do
		printf 'e\n' >"$root/bigdir/d$i"
		chmod 0644 "$root/bigdir/d$i"
	done

	# mksquashfs 4.7.5 -pf rejects empty xattr values ("user.empty=" and "user.empty=0x").
	python3 -c 'import os, sys; os.setxattr(sys.argv[1], "user.empty", b"")' "$root/a.txt"

	local long_val sel_long
	long_val=$(write_repeat_char 900 L)
	sel_long=$(write_repeat_char 200 S)

	cat >"$stage/trees/mixed.pseudo" <<EOF
link s 0777 0 0 plain.txt
dev c 0644 0 0 5 1
ldev c 0644 0 0 5 2
fifo i 0644 0 0 f
lfifo i 0644 0 0 f
sock i 0755 0 0 s
ldev x trusted.overlay.opaque=y
lfifo x trusted.overlay.opaque=y
xdir x trusted.overlay.opaque=y
a.txt x user.short=hello
a.txt x user.long=$long_val
a.txt x security.selinux=system_u:object_r:etc_t:s0
a.txt x trusted.overlay.opaque=y
longselinux.txt x security.selinux=$sel_long
EOF
}

build_large_dir_tree() {
	local root="$stage/trees/large_dir"
	local suffix
	suffix=$(write_repeat_char 234 x)
	mkdir -p -m 0755 "$root" "$root/large" "$root/medium"
	for i in $(seq -w 0 299); do
		: >"$root/large/e0${i}_${suffix}"
		chmod 0644 "$root/large/e0${i}_${suffix}"
	done
	for i in $(seq -w 0 199); do
		: >"$root/medium/e0${i}_${suffix}"
		chmod 0644 "$root/medium/e0${i}_${suffix}"
	done
}

mk_image() {
	local name="$1"
	local tree="$2"
	local mkfs_time="$3"
	shift 3
	"$mksquashfs_bin" "$stage/trees/$tree" "$stage/images/$name" \
		-noappend -all-root -processors 1 \
		-inode-time "$SQFS_EPOCH" -mkfs-time "$mkfs_time" \
		-pseudo-override -no-progress -exit-on-error "$@" >/dev/null
}

# Write <len> deterministic bytes with unique 16-byte lines "%06d:%08x\n".
gen_pattern() {
	local path="$1"
	local tag="$2"
	local len="$3"

	awk -v tag="$tag" -v len="$len" 'BEGIN {
		pos = 0
		for (i = 0; pos < len; i++) {
			line = sprintf("%06d:%08x\n", tag, i)
			rem = len - pos
			if (rem >= 16) {
				printf "%s", line
			} else {
				printf "%s", substr(line, 1, rem)
			}
			pos += 16
		}
	}' >"$path"
	chmod 0644 "$path"
}

write_repeat_char() {
	local count="$1"
	local ch="$2"
	if [ "$count" -le 0 ]; then
		return 0
	fi
	dd if=/dev/zero bs="$count" count=1 status=none | tr '\0' "$ch"
}

write_filled_range() {
	local path="$1"
	local offset="$2"
	local len="$3"
	local ch="$4"
	[ $((offset % 4096)) -eq 0 ] || die "unaligned offset: $offset"
	dd if=/dev/zero bs="$len" count=1 status=none |
		tr '\0' "$ch" |
		dd of="$path" bs=4096 seek="$((offset / 4096))" conv=notrunc status=none
}

die() {
	echo "Error: $*" >&2
	exit 1
}

usage() {
	echo "Usage: $0 --mksquashfs <PATH> --out <DIR>" >&2
	exit 2
}

main "$@"
