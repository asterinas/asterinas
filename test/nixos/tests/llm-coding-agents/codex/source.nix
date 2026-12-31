# SPDX-License-Identifier: MPL-2.0
#
# Source of truth for the codex release used by the tests. Both
# extra_config.nix (the source tree baked into the image) and
# build-nextest-archive.sh (the nextest archive built on the host) read this
# file bytes.

rec {
  version = "0.166.0";
  url = "https://github.com/openai/codex/archive/refs/tags/rust-v${version}.tar.gz";
  hash = "sha256-cYyG3NcQSRnyggqnnbD6AIO18kCqFtpwT0PkrPe1ROU=";
}
