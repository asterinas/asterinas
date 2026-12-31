# Codex binary tests

This directory contains the nextest case list used by the
`llm-coding-agents` NixOS test suite to test the Codex AI agent.

## Files

| File | Purpose |
|---|---|
| `source.nix` | Single source of truth for the codex release (version, URL, hash) |
| `testcases/all.txt` | Nextest cases; `#` disables a case |
| `build-nextest-archive.sh` | Builds the host-side nextest archive |
| `README.md` | This file |

## How it works

The nextest archive is built on the host, outside the guest:

```sh
test/nixos/tests/llm-coding-agents/codex/build-nextest-archive.sh
```

`source.nix` is the single source of truth for the codex release. The script
fetches the official tarball from it and uses the same nixpkgs as the image
(the one pinned by `distro/nixpkgs.nix`), so the test binaries use the NixOS
glibc. It writes `target/codex/codex-nextest-archive.tar.zst`, so enabling
another case in `testcases/all.txt` does not require rebuilding it. The build
uses the fixed guest paths `/opt/codex-tests/src` and
`/opt/codex-tests/archive/target`, because the test binaries bake them in at
compile time. The script therefore needs a writable `/opt`, as in the dev
container. CI runs this script before `make nixos` only when the archive is
not restored from the cache (see "CI usage" below).

The `llm-coding-agents` `extra_config.nix` reads the same `source.nix` for the
source tree baked into the image, extracts the archive, and adds a writable
copy of the source tree for `--workspace-remap`. `codex_full_suite` runs the
nextest cases against the `codex` binary built from that same source archive,
so the guest only needs `cargo-nextest` and does no compilation.

## Test target

| Test | Binary under test |
|---|---|
| `codex_full_suite` | the `codex` binary built from the source archive |

## Case list format

One case per line:

```text
<binary-id> | <test-name>
```

Lines starting with `#` are disabled. To enable a case, remove the leading
`# ` and keep the `<binary-id> | <test-name>` format. The list currently
contains the `kind = test` nextest cases for the packages that spawn the
released binary (`codex-cli`, `codex-app-server`, `codex-tui`, `codex-exec`,
`codex-linux-sandbox`).

The cases come from:

```sh
cd codex-rs
cargo nextest list \
  -p codex-cli -p codex-app-server -p codex-tui \
  -p codex-exec -p codex-linux-sandbox \
  --message-format json
```

Only `kind = test` suites are listed.

## CI usage

Daily and manual runs run the `llm-coding-agents` suite on a self-hosted
runner. `codex_full_suite` runs the enabled cases in `testcases/all.txt`:

```sh
test/nixos/tests/llm-coding-agents/codex/build-nextest-archive.sh
make nixos NIXOS_TEST_SUITE=llm-coding-agents NIXOS_DISK_SIZE_IN_MB=40960 RELEASE=1
SMP=4 MEM=16G make run_nixos NIXOS_TEST_SUITE=llm-coding-agents \
  NIXOS_TEST_TIMEOUT=60min
```

The nextest archive is kept in the GitHub Actions cache (`actions/cache`),
keyed by `source.nix`, `build-nextest-archive.sh`, `flake.lock` and
`distro/nixpkgs.nix`, i.e., by everything that determines its content.
CI restores it before the steps above, runs `build-nextest-archive.sh` only
on a cache miss, and saves a freshly built archive back to the cache right
after it is built, before `make nixos`.
