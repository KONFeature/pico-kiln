#!/bin/bash
# build.sh with the size profile via env (so Cargo.toml diffs stay clean)
export CARGO_PROFILE_RELEASE_OPT_LEVEL=s CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_PANIC=abort CARGO_PROFILE_RELEASE_STRIP=true
exec "$(dirname "$0")/build.sh" "$@"
