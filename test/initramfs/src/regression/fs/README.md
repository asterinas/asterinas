# Filesystem regression tests

`run_test.sh` is the entry point used by the outer regression runner. The
filesystem suite runs serially and stops at the first failed invocation.

* `generic/<operation>/` contains behavior tests grouped by operation.
* `specific/<filesystem>/` contains implementation-specific behavior tests.
* `tests.list` declares the ordered invocations, their profile and options.
* `profiles/` prepares and releases the resources supplied to an invocation.
* `common/` contains helpers shared by filesystem tests, and `lib/` contains
  the runner's resource helpers.

The manifest format is `id|target|profile|variant|options|group|optional_if`.
`options` currently permits `-`, `TEST_DIRECT=0`, or `TEST_DIRECT=1`; it is not
shell code. The `path-arg` variant passes the profile directory as the first
argument. A guard belongs to one invocation and does not turn an unexpected
setup failure into a skip.

```sh
./run_test.sh --list
./run_test.sh --check
./run_test.sh --case 'read-eof-*'
./run_test.sh --profile ext2
```

Profiles supply `FS_TEST_DIR`, `FS_SCRATCH` and, where needed, `FS_AUX_DIR`.
The ext2 and exfat profiles require those filesystems already mounted at
`/ext2` and `/exfat`. The ramfs profile requires `/tmp` to be ramfs. Tests
must put their owned files under the provided directories. The legacy `system`
profile is a transitional exception for tests whose mount, device, credential
or namespace topology has not yet been migrated.

C cases use the existing regression framework in `../common/test.h`.
Setup and cleanup retain the positional `FN_SETUP` convention; tests use
`FN_TEST` and the existing `TEST_*` and `CHECK*` macros. Migration to the
framework proposed in #4238 is separate from this reorganization.

`--check` verifies selected staged executable paths, known profiles, manifest
fields, duplicate invocation IDs and target/profile/variant combinations, and
installed targets without a manifest entry or explicit classification.
`procfs/meminfo` remains built but is not selected, as in the previous suite.
