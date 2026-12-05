# AppArmor conformance tests

The AppArmor 5.0.2 upstream regression directory is packaged from the same source as the parser.
The runner executes the unmodified upstream `e2e.sh` twice in one guest,
retaining its assertions and verifying the parser cache and `raw_data` digest.

Run in the Asterinas development environment:

```sh
make run_kernel AUTO_TEST=conformance CONFORMANCE_TEST_SUITE=apparmor SCHEME=apparmor
```

Only the upstream `e2e.sh` script is selected here.
Securityfs permission, snapshot lifetime, transactional write-offset, and invalid-ABI tests
live under `test/initramfs/src/regression/security/apparmor`.
`CONFORMANCE_TEST_SELECTOR` may be empty, `e2e`, or `e2e.sh`.
